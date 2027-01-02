//! What text looks like, as data: a terminal's own text size (the
//! `textsize` scene) and the color schemes (the `themes` scene). The real
//! fonts (`glyphs`) stay a scene: the test platform has none.

use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};

/// A terminal's grid and its box (w, h) in world units.
fn grid_and_box(h: &mut Harness, name: &str) -> ((u16, u16), (f32, f32)) {
    let id = h.id(name);
    h.read(|v| {
        let i = v.node_index(id).expect("a node");
        let s = v.session_of(i).expect("attached");
        (v.terminals[s].grid_size(), (v.nodes[i].size.width, v.nodes[i].size.height))
    })
}

fn font(h: &mut Harness, name: &str) -> Option<f32> {
    let id = h.id(name);
    h.read(|v| v.nodes[v.node_index(id).expect("a node")].font)
}

/// The `textsize` scene: a terminal's text bigger (its box is kept and the
/// grid refits), its menu, maximized, smaller, back, and reset.
#[gpui::test]
fn the_textsize_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("sh").at(0., 0.).grid(80, 24)));
    h.update(|v, _| v.show_minimap = false);
    h.fit_all();
    h.click("sh");
    let base = crate::terminal::base_font_size();
    let (grid0, box0) = grid_and_box(&mut h, "sh");
    assert_eq!(grid0, (80, 24), "step 1: where it starts");
    assert_eq!(font(&mut h, "sh"), None);
    assert!(h.unsaved("sh").is_empty(), "nothing to save yet");

    // Step 2: ⌘= four times: a bigger font, the same box, fewer cells in it.
    for _ in 0..4 {
        h.keys("cmd-=");
    }
    let big = font(&mut h, "sh").expect("a font of its own");
    assert!(big > base, "bigger than the configured {base}: {big}");
    let (grid1, box1) = grid_and_box(&mut h, "sh");
    assert!(grid1.0 < grid0.0 && grid1.1 < grid0.1, "the grid refits: {grid0:?} -> {grid1:?}");
    assert!((box1.0 - box0.0).abs() < box0.0 * 0.05 && (box1.1 - box0.1).abs() < box0.1 * 0.08, "the box is kept: {box0:?} -> {box1:?}");
    assert_eq!(h.unsaved("sh"), vec!["font", "grid"], "both the font and the grid are to be saved");
    assert!(h.status().starts_with(&format!("Text {big:.0} pt")), "status: {}", h.status());

    // Step 3: its menu, Text size: the submenu, its cursor on the current row.
    let id = h.id("sh");
    h.update(|v, _| v.toggle_node_menu(id));
    h.keys("down right");
    let (rows, _) = h.read(|v| v.menu_titles()).expect("the menu is open");
    let labels: Vec<&str> = rows.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, vec!["Bigger", "Smaller", &format!("Back to {base:.0} pt")], "step 3: the text size rows");
    h.keys("escape");
    assert!(h.read(|v| v.node_menu.is_some()), "Esc goes back to the list first");
    h.keys("escape");
    assert!(h.read(|v| v.node_menu.is_none()));

    // Step 4: maximized, a step smaller: the font moves, the box it goes back to doesn't.
    h.keys("cmd-enter");
    assert_eq!(h.maximized().as_deref(), Some("sh"));
    h.keys("cmd--");
    let smaller = font(&mut h, "sh");
    assert!(smaller.is_none_or(|f| f < big), "a step down: {smaller:?} from {big}");
    assert_eq!(h.maximized().as_deref(), Some("sh"), "still maximized");

    // Step 6: back in its box, whose size is what it was.
    h.keys("cmd-enter");
    assert_eq!(h.maximized(), None);
    let (grid2, box2) = grid_and_box(&mut h, "sh");
    // The box snaps to whole cells of the new font, so it is the same to within a cell.
    assert!((box2.0 - box1.0).abs() < 0.02 * box1.0 && (box2.1 - box1.1).abs() < 0.02 * box1.1, "the box it went back to: {box1:?} -> {box2:?}");
    assert!(grid2.0 > grid1.0, "a smaller font takes more cells in the same box: {grid1:?} -> {grid2:?}");

    // Step 7: ⌘0: the configured size, the first grid, the first box, nothing left to save.
    h.keys("cmd-0");
    assert_eq!(font(&mut h, "sh"), None, "reset");
    let (grid3, box3) = grid_and_box(&mut h, "sh");
    assert_eq!(grid3, grid0, "the first grid again");
    assert!((box3.0 - box0.0).abs() < 1. && (box3.1 - box0.1).abs() < 1., "and the first box: {box0:?} -> {box3:?}");
    assert!(h.unsaved("sh").iter().all(|f| *f != "font"), "the configured size is saved as no font: {:?}", h.unsaved("sh"));
    assert_eq!(h.sent("sh"), b"", "none of it was typed");
}

/// Holds [`crate::theme::switching_lock`] and puts the default scheme back when a test that switched schemes ends, even by a panic
/// (the scheme on screen is the process's: other tests read it).
struct Scheme(#[allow(dead_code, reason = "held for the test, never read")] std::sync::MutexGuard<'static, ()>);

impl Drop for Scheme {
    fn drop(&mut self) {
        crate::theme::set(battleground_config::theme::DEFAULT_SCHEME);
    }
}

/// What a terminal's frame says its background is, as a hex number.
fn terminal_background(h: &mut Harness, name: &str) -> u32 {
    let id = h.id(name);
    h.update(|v, _| {
        let i = v.node_index(id).expect("a node");
        let s = v.session_of(i).expect("attached");
        let bg: gpui::Rgba = v.terminals[s].frame().background.into();
        ((bg.r * 255.).round() as u32) << 16 | ((bg.g * 255.).round() as u32) << 8 | (bg.b * 255.).round() as u32
    })
}

/// The `themes` scene: ⌘K → Color scheme…, each scheme shown as the
/// cursor moves over it (a terminal's frame takes its background; the canvas's own colors are not read by any test), Esc puts
/// the first back, Enter keeps one and writes it to `bg-view`.
#[gpui::test]
fn the_themes_scene(cx: &mut TestAppContext) {
    let _restore = Scheme(crate::theme::switching_lock());
    let first = battleground_config::theme::DEFAULT_SCHEME;
    crate::theme::set(first);
    let mut h = Harness::new(cx, Scene::new().terminal(term("sh").at(0., 0.)));
    let schemes = &crate::settings::loaded().schemes;
    assert!(schemes.len() >= 3, "the built-in schemes: {:?}", schemes.iter().map(|s| &s.name).collect::<Vec<_>>());
    let bg = |name: &str| schemes.iter().find(|s| s.name == name).expect("a scheme").colors.background;
    assert_eq!(terminal_background(&mut h, "sh"), bg(first), "step 0: the terminal has the default scheme's background");

    // Steps 2…: the palette on Color scheme…: each row down shows that scheme, and nothing is written.
    h.keys("cmd-k");
    h.type_text("color scheme");
    h.keys("enter");
    assert_eq!(crate::theme::current(), first, "opening the list changes nothing");
    let at = schemes.iter().position(|s| s.name == first).expect("in the list");
    for step in 1..schemes.len() {
        h.keys("down");
        let name = &schemes[(at + step) % schemes.len()].name;
        assert_eq!(&crate::theme::current(), name, "down {step}: shows {name}");
        assert_eq!(terminal_background(&mut h, "sh"), bg(name), "the terminal takes {name}'s background");
    }
    assert!(h.unsent().iter().all(|u| !matches!(u, crate::canvas::writes::Unsent::View { key: "theme", .. })), "looking writes nothing");
    let distinct: std::collections::BTreeSet<u32> = schemes.iter().map(|s| s.colors.background).collect();
    assert!(distinct.len() > 1, "the schemes really differ");

    // Esc: the first one is back.
    h.keys("escape");
    assert_eq!(crate::theme::current(), first, "Esc puts back the scheme the list opened on");
    assert_eq!(terminal_background(&mut h, "sh"), bg(first));
    assert!(h.read(|v| v.palette.is_none()));
    assert!(h.take_unsent().is_empty(), "and still nothing written");

    // Enter on another scheme keeps it, and writes it as this computer's choice.
    let other = schemes.iter().find(|s| s.colors.background != bg(first)).expect("a scheme that differs").name.clone();
    h.keys("cmd-k");
    h.type_text("color scheme");
    h.keys("enter");
    h.type_text(&other);
    h.keys("enter");
    assert_eq!(crate::theme::current(), other, "Enter keeps it");
    assert_eq!(terminal_background(&mut h, "sh"), bg(&other));
    let written: Vec<_> = h.unsent().into_iter().filter(|u| matches!(u, crate::canvas::writes::Unsent::View { key: "theme", .. })).collect();
    assert_eq!(written, vec![crate::canvas::writes::Unsent::View { key: "theme", value: serde_json::Value::from(other.clone()) }], "the choice is the one write");
    assert_eq!(h.written_view()["theme"], serde_json::Value::from(other));
}

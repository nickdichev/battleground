//! A terminal's whole grid stays in sight: the warning strips lie over its
//! body instead of taking rows from it, a new cell size refits every box,
//! and "Refit" puts one right again by hand.

use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};
use crate::canvas::palette::Cmd;

/// The body below the named terminal's header, on screen, and the height
/// its grid needs there.
fn body_and_need(h: &mut Harness, name: &str) -> (f32, f32) {
    h.draw();
    let body = h.cx.debug_bounds("terminal-body").expect("the terminal's body is drawn");
    let id = h.id(name);
    let need = h.read(|v| {
        let i = v.node_index(id).expect("a node");
        let s = v.session_of(i).expect("attached");
        let (_, rows) = v.terminals[s].grid_size();
        let scale = v.text_scale(i);
        let z = v.camera.zoom;
        (rows as f32 * v.cell_of(i).1 + 2. * crate::terminal::padding() * scale) * z
    });
    (f32::from(body.size.height), need)
}

#[gpui::test]
fn a_warning_strip_leaves_the_last_rows_in_sight(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("claude").at(0., 0.).grid(80, 24)));
    h.update(|v, _| v.show_minimap = false);
    let (before, need) = body_and_need(&mut h, "claude");
    // The box's two border lines are all it may lose.
    assert!(before + 2.5 >= need, "the body holds the grid: {before} for {need}");

    // A line drop leaves "the last N typed bytes may not have arrived".
    let id = h.id("claude");
    h.update(|v, _| {
        let a = v.nodes[v.node_index(id).unwrap()].addr.clone().expect("an address");
        v.lost_keys.insert(a.clone(), (120, None));
        v.down_terms.insert(a);
    });
    let (with_strip, _) = body_and_need(&mut h, "claude");
    assert_eq!(with_strip, before, "the strips take no height from the body");
}

#[gpui::test]
fn refit_tells_the_program_its_size_again(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("claude").at(0., 0.).grid(80, 24)));
    h.click("claude");
    let id = h.id("claude");
    let resizes = |h: &mut Harness| h.read(|v| v.terminals[v.session_of(v.node_index(id).unwrap()).unwrap()].take_resizes());
    resizes(&mut h);
    // Its box gone wrong (as a stale cell size left it).
    h.update(|v, _| {
        let i = v.node_index(id).unwrap();
        v.nodes[i].size.height -= 60.;
    });
    h.update(|v, cx| v.run_command(Cmd::RefitTerminal, String::new(), cx));
    // One row shorter and back: a resize to the same size sends no SIGWINCH.
    assert_eq!(resizes(&mut h), vec![(80, 23), (80, 24)]);
    let (grid, size, want) = h.read(|v| {
        let i = v.node_index(id).unwrap();
        let s = v.session_of(i).unwrap();
        let g = v.terminals[s].grid_size();
        (g, v.nodes[i].size, v.grid_node_size(i, g.0, g.1))
    });
    assert_eq!(grid, (80, 24), "the grid is kept");
    assert_eq!(size, want, "the box fits the grid again");
    assert!(h.status().starts_with("Refitted at 80×24"), "status: {}", h.status());

    // From its menu too.
    h.update(|v, _| v.toggle_node_menu(id));
    let (rows, _) = h.read(|v| v.menu_titles()).expect("the menu is open");
    let k = rows.iter().position(|(l, _)| l.starts_with("Refit")).expect("a Refit row");
    h.keys(&vec!["down"; k].join(" "));
    h.keys("enter");
    assert_eq!(resizes(&mut h), vec![(80, 23), (80, 24)]);
    assert!(h.read(|v| v.node_menu.is_none()), "the menu closes");
}

#[gpui::test]
fn a_new_line_height_refits_every_box(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("claude").at(0., 0.).grid(80, 24)));
    let id = h.id("claude");
    let (cell0, size0) = h.read(|v| (v.cell, v.nodes[v.node_index(id).unwrap()].size));
    h.update(|v, cx| v.set_setting("font.line-height", Some(battleground_config::Value::Num(1.6)), cx));
    let (cell1, size1, grid, want) = h.read(|v| {
        let i = v.node_index(id).unwrap();
        let g = v.terminals[v.session_of(i).unwrap()].grid_size();
        (v.cell, v.nodes[i].size, g, v.grid_node_size(i, g.0, g.1))
    });
    assert!(cell1.1 > cell0.1, "the cell is measured again: {cell0:?} -> {cell1:?}");
    assert_eq!(grid, (80, 24), "the grid is kept");
    assert_eq!(size1, want, "the box fits the grid at the new cell");
    assert!(size1.height > size0.height, "taller rows, a taller box: {size0:?} -> {size1:?}");
}

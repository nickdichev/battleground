//! Picking and laying out nodes: sizes, arrangements, minimize and
//! maximize, the palette, the lasso and the wand.
//!
//! These are the `layout` family of screenshot scenes (`sizes`, `arrange`,
//! `windows`, `tools`, `wand`, `keys`, `agents`), ported (item 5.7 of
//! docs/plan.md): one test per scene, each step asserting what the scene
//! only drew or printed. What the scene made through the core is the
//! `Scene` a test starts from; steps no input reaches call the view, as
//! the scene did.

use gpui::{Modifiers, TestAppContext};

use crate::canvas::harness::{Harness, Scene, region_key, term};
use crate::canvas::writes::Unsent;

type Rect = (f32, f32, f32, f32);

/// An orchestrator and its three workers, scattered, and a terminal of
/// nobody's: what the `arrange`, `windows`, `tools` and `agents` scenes
/// ran on (made by hand on the core before them).
fn team() -> Scene {
    let t = |name: &str, x: f64, y: f64| term(name).at(x, y).grid(80, 24);
    Scene::new()
        .terminal(t("orch", 0., 0.).role("orchestrator"))
        .terminal(t("w1", 1300., 250.).role("worker").child_of("orch"))
        .terminal(t("w2", 350., 1100.).role("worker").child_of("orch"))
        .terminal(t("w3", 1800., 1300.).role("worker").child_of("orch"))
        .terminal(t("solo", -1400., 900.))
}

const WORKERS: [&str; 3] = ["w1", "w2", "w3"];

/// The named terminal's grid (columns, rows).
fn grid(h: &mut Harness, name: &str) -> (u16, u16) {
    let id = h.id(name);
    h.read(|v| v.node_index(id).and_then(|i| v.session_of(i)).map(|s| v.terminals[s].grid_size())).expect("a terminal")
}

fn minimized(h: &mut Harness, name: &str) -> bool {
    let id = h.id(name);
    h.read(|v| v.node_index(id).is_some_and(|i| v.nodes[i].minimized))
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// No two of the named terminals overlap.
fn assert_apart(h: &mut Harness, names: &[&str]) {
    let rects: Vec<Rect> = names.iter().map(|n| h.rect(n)).collect();
    for (i, a) in rects.iter().enumerate() {
        for (j, b) in rects.iter().enumerate().skip(i + 1) {
            assert!(!overlap(*a, *b), "{} {a:?} overlaps {} {b:?}", names[i], names[j]);
        }
    }
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn names(n: &[&str]) -> Vec<String> {
    sorted(n.iter().map(|s| s.to_string()).collect())
}

/// ⇧-click each named terminal's header, as picking them does.
fn pick(h: &mut Harness, names: &[&str]) {
    for n in names {
        h.click_header(n, Modifiers::shift());
    }
}

/// The `sizes` scene: a selection made the same size, smaller, larger,
/// fitted to the view, and reflowed after one grew.
#[gpui::test]
fn the_sizes_scene(cx: &mut TestAppContext) {
    // Steps 0–1: three terminals of different sizes, scattered and
    // overlapping, all picked, none focused.
    let scene = Scene::new().terminal(term("a").at(0., 0.).grid(60, 18)).terminal(term("b").at(500., 100.).grid(130, 40)).terminal(term("c").at(-300., 600.).grid(90, 26));
    let mut h = Harness::new(cx, scene);
    let all = ["a", "b", "c"];
    h.fit_all();
    h.update(|v, _| v.set_focused_node(None));
    pick(&mut h, &all);
    assert_eq!(sorted(h.selected()), names(&all));

    // Step 2: ⌘L S: each the size of the largest (nothing is focused), then
    // reflowed apart.
    h.keys("cmd-l s");
    h.settle();
    for n in all {
        assert_eq!(grid(&mut h, n), (130, 40), "{n} is the largest's size");
    }
    assert_apart(&mut h, &all);

    // Step 3: ⌘L −: all smaller, still the same.
    h.keys("cmd-l -");
    h.settle();
    let small = grid(&mut h, "a");
    assert!(small.0 < 130 && small.1 < 40, "smaller: {small:?}");
    assert!(all.iter().all(|n| grid(&mut h, n) == small));

    // Step 4: ⌘L = twice: larger than before the smaller step.
    h.keys("cmd-l =");
    h.keys("cmd-l =");
    h.settle();
    let large = grid(&mut h, "a");
    assert!(large.0 > 130 && large.1 > 40, "larger: {large:?}");
    assert_apart(&mut h, &all);

    // Step 5: zoomed out, ⌘L F: the three fill the canvas on screen in a
    // grid of same-sized cells.
    h.update(|v, _| v.camera.zoom = 0.5);
    h.keys("cmd-l f");
    h.settle();
    assert_apart(&mut h, &all);
    let (vw, vh, left, cam) = h.read(|v| (v.last_viewport.0, v.last_viewport.1, v.sidebar_width(), v.camera));
    for n in all {
        let (x, y, w, hh) = h.rect(n);
        let (a, b) = (cam.world_to_screen(gpui::point(x, y)), cam.world_to_screen(gpui::point(x + w, y + hh)));
        assert!(a.x >= left && a.y >= 0. && b.x <= vw && b.y <= vh, "{n} fits the view: {a:?} {b:?}");
    }
    let sizes: Vec<(u16, u16)> = all.iter().map(|n| grid(&mut h, n)).collect();
    assert!(sizes.iter().all(|s| *s == sizes[0]), "the same cell each: {sizes:?}");

    // Steps 6–7: one grows past its neighbours; ⌘L O opens the row up.
    h.update(|v, _| {
        let i = v.node_index(v.nodes.iter().find(|n| v.term_name(n).as_deref() == Some("a")).unwrap().id).unwrap();
        let s = v.session_of(i).unwrap();
        v.terminals[s].resize(150, 30);
        v.nodes[i].size = v.grid_node_size(i, 150, 30);
    });
    h.keys("cmd-l o");
    h.settle();
    assert_eq!(grid(&mut h, "a"), (150, 30));
    assert_apart(&mut h, &all);

    // What would be saved: every one resized and moved; nothing typed.
    for n in all {
        let u = h.unsaved(n);
        assert!(u.contains(&"grid") && u.contains(&"pos"), "{n}: {u:?}");
        assert_eq!(h.sent(n), b"", "{n} was sent nothing");
    }
}

/// The `arrange` scene: the workers tidied, then lined up in a column
/// next to their orchestrator, minimized.
#[gpui::test]
fn the_arrange_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, team());
    h.fit_all();
    let orch_at = h.rect("orch");

    // Steps 1–3: the workers picked, ⌘L G: a tidy grid, apart; the rest stay.
    pick(&mut h, &WORKERS);
    assert_eq!(sorted(h.selected()), names(&WORKERS));
    h.keys("cmd-l g");
    h.settle();
    assert_apart(&mut h, &WORKERS);
    assert_eq!(h.rect("orch"), orch_at, "not picked, not moved");
    for w in WORKERS {
        assert_eq!(h.move_target(w).as_deref(), Some("home"));
    }

    // Steps 4–5: nothing picked, the orchestrator focused, its workers
    // minimized, ⌘L V: they line up in a column beside it.
    h.update(|v, _| v.clear_selection());
    h.fit_all();
    h.click("orch");
    h.keys("cmd-shift-m");
    h.keys("cmd-l v");
    h.settle();
    let rects: Vec<Rect> = WORKERS.iter().map(|w| h.rect(w)).collect();
    assert!(rects.iter().all(|r| r.0 == rects[0].0), "one column: {rects:?}");
    assert!(rects[0].0 >= orch_at.0 + orch_at.2, "right of the orchestrator: {rects:?} {orch_at:?}");
    assert_apart(&mut h, &WORKERS);
    for w in WORKERS {
        assert!(minimized(&mut h, w));
        assert!(h.unsaved(w).contains(&"min"), "{w}: {:?}", h.unsaved(w));
    }
    assert!(h.unsaved("orch").contains(&"min-workers"));
}

/// The `windows` scene: the keys overlay, an orchestrator minimizing its
/// workers, maximized, then restored and minimized itself.
#[gpui::test]
fn the_windows_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, team());
    h.fit_all();
    // Step 0: ⌘/ shows the keys.
    h.keys("cmd-/");
    assert!(h.read(|v| v.show_help));
    h.keys("cmd-/");

    // Steps 1–2: ⌘⇧M on the orchestrator: its workers minimize (its own
    // terminal and the other one don't).
    h.click("orch");
    h.keys("cmd-shift-m");
    assert!(WORKERS.iter().all(|w| minimized(&mut h, w)));
    assert!(!minimized(&mut h, "orch") && !minimized(&mut h, "solo"));
    // With the lock every orchestrator starts with (not in its documents yet).
    assert_eq!(h.unsaved("orch"), vec!["min-workers", "lock-workers"]);

    // Step 3: ⌘↩ fills the window with it.
    h.keys("cmd-enter");
    assert_eq!(h.maximized().as_deref(), Some("orch"));
    assert_eq!(h.focused().as_deref(), Some("orch"));
    assert!(h.unsaved("orch").iter().all(|f| *f != "grid"), "a maximized grid isn't saved");

    // Step 4: ⌘↩ again puts it back, ⌘M minimizes it.
    h.keys("cmd-enter");
    assert_eq!(h.maximized(), None);
    h.keys("cmd-m");
    assert!(minimized(&mut h, "orch"));
    assert_eq!(h.unsaved("orch"), vec!["min", "min-workers", "lock-workers"]);
    assert_eq!(h.sent("orch"), b"", "none of it was typed");
}

/// The `keys` scene: the keys overlay, then the palette, filtered.
#[gpui::test]
fn the_keys_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, team());
    h.fit_all();
    h.keys("cmd-/");
    assert!(h.read(|v| v.show_help), "step 0: the keys");
    h.keys("cmd-/ cmd-k");
    assert!(h.read(|v| !v.show_help && v.palette.is_some()), "step 1: the palette");
    let every = h.read(|v| v.palette.as_ref().map(|p| p.titles().len())).unwrap_or_default();
    h.type_text("c");
    let shown = h.read(|v| v.palette.as_ref().map(|p| p.titles()).unwrap_or_default());
    assert!(!shown.is_empty() && shown.len() < every, "step 2: filtered to {} of {every}", shown.len());
    assert!(shown.iter().all(|t| t.to_lowercase().contains('c')), "{shown:?}");
}

/// The `tools` scene: ⌘K making a workspace, a lasso around the workers,
/// and the orchestrator moved with its workers locked to it.
#[gpui::test]
fn the_tools_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, team());
    h.fit_all();

    // Steps 1–4: ⌘K, "ws": Create workspace is among the rows (the scene
    // took the first row, which is now Open browser: the rows keep the
    // palette's own order); down to it, Enter asks its name, Enter makes
    // it (not sent: no core).
    h.keys("cmd-k");
    h.type_text("ws");
    let rows = h.read(|v| v.palette.as_ref().map(|p| p.titles()).unwrap_or_default());
    let k = rows.iter().position(|t| *t == "Create workspace (background area)").expect("Create workspace matches \"ws\"");
    for _ in 0..k {
        h.keys("down");
    }
    h.keys("enter");
    h.type_text("auth epic");
    assert_eq!(h.read(|v| v.palette.as_ref().and_then(|p| p.ask_line().map(|(q, t)| (q, t.to_string())))), Some(("Workspace name", "auth epic".to_string())));
    h.keys("enter");
    assert!(h.read(|v| v.palette.is_none()));
    let made: Vec<String> = h.new_workspaces().into_iter().map(|w| w.0).collect();
    assert_eq!(made, vec!["auth epic".to_string()]);

    // Step 5: a ⌥-drag around the workers, from the empty canvas: the
    // lasso picks exactly them.
    let rects: Vec<Rect> = WORKERS.iter().map(|w| h.rect(w)).collect();
    let (x0, y0) = rects.iter().fold((f32::MAX, f32::MAX), |(x, y), r| (x.min(r.0), y.min(r.1)));
    let (x1, y1) = rects.iter().fold((f32::MIN, f32::MIN), |(x, y), r| (x.max(r.0 + r.2), y.max(r.1 + r.3)));
    let orch = h.rect("orch");
    let top = y0.max(orch.1 + orch.3) + 20.;
    let left = x0.max(orch.0 + orch.2) - 60.;
    let lasso = [(left, top), (x1 + 10., top), (x1 + 10., y1 + 10.), (x0 - 10., y1 + 10.), (x0 - 10., top + 400.), (left, top + 10.)];
    assert!(!lasso.iter().any(|&(x, y)| ["orch", "solo"].iter().any(|n| overlap(h.rect(n), (x - 1., y - 1., 2., 2.)))), "the lasso starts on empty canvas");
    h.drag_world(&lasso, Modifiers::alt());
    assert_eq!(sorted(h.selected()), names(&WORKERS));

    // Step 6: the orchestrator dragged by its header: its workers (locked
    // to it, as orchestrators are until told otherwise) come along.
    h.update(|v, _| v.clear_selection());
    let before: Vec<Rect> = ["orch", "w1", "w2", "w3", "solo"].iter().map(|n| h.rect(n)).collect();
    let (ox, oy) = (orch.0 + orch.2 * 0.3, orch.1 + 14.);
    h.drag_world(&[(ox, oy), (ox - 50., oy + 80.), (ox - 100., oy + 160.)], Modifiers::default());
    let after: Vec<Rect> = ["orch", "w1", "w2", "w3", "solo"].iter().map(|n| h.rect(n)).collect();
    let moved = (after[0].0 - before[0].0, after[0].1 - before[0].1);
    assert!(moved.0 < -50. && moved.1 > 100., "the orchestrator moved: {moved:?}");
    for k in 1..4 {
        assert_eq!((after[k].0 - before[k].0, after[k].1 - before[k].1), moved, "{} came along", WORKERS[k - 1]);
        assert!(h.unsaved(WORKERS[k - 1]).contains(&"pos"));
    }
    assert_eq!(after[4], before[4], "the other terminal stayed");
    assert!(h.unsaved("orch").contains(&"pos"));
}

/// The `wand` scene: a stroke of the wand over two headers picks those
/// two; the selection bar's menu; Group; a workspace growing around a
/// terminal dropped past its edge; a sidebar row's menu.
#[gpui::test]
fn the_wand_scene(cx: &mut TestAppContext) {
    // Steps 0–1: three terminals; `c` in a workspace of its own (the
    // scene's "group 1", which only a core can make).
    let scene = Scene::new()
        .workspace("box", (300., 900., 1000., 700.), None)
        .terminal(term("a").at(0., 0.).grid(80, 24))
        .terminal(term("b").at(900., 40.).grid(80, 24))
        .terminal(term("c").at(360., 980.).grid(60, 18).inside("box"));
    let mut h = Harness::new(cx, scene);
    h.fit_all();
    h.click("a");

    // Step 2: a left-drag from the empty canvas along `a`'s and `b`'s
    // headers: the wand picks the two it touched, and the focus goes.
    let (a, b) = (h.rect("a"), h.rect("b"));
    let (from, to) = ((a.0 - 60., a.1 + 14.), (b.0 + 120., b.1 + 14.));
    let trail: Vec<(f32, f32)> = (0..=12).map(|k| k as f32 / 12.).map(|t| (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)).collect();
    h.drag_world(&trail, Modifiers::default());
    assert_eq!(sorted(h.selected()), names(&["a", "b"]));
    assert_eq!(h.focused(), None);
    assert!(h.read(|v| v.drag.is_none()), "step 3: the drag is over, the selection bar shows");

    // Step 4: the selection bar's menu.
    let at = h.read(|v| v.selection_bounds()).expect("a selection").0;
    h.update(|v, _| v.toggle_selection_menu(gpui::point(at.x + 200., at.y - 10.)));
    assert!(h.read(|v| v.node_menu.is_some()));

    // Step 5: Group: a workspace around the two (not sent: no core), the
    // selection cleared.
    h.update(|v, cx| {
        v.node_menu = None;
        v.group_selection(cx);
    });
    assert_eq!(h.new_workspaces(), vec![("group 1".to_string(), names(&["a", "b"]))]);
    assert!(h.selected().is_empty());

    // Step 6: `c` dragged past its workspace's right and bottom edges: the
    // workspace grows to hold it, and `c` stays in it.
    let (bx0, by0, bw0, bh0) = h.read(|v| (v.regions[0].pos.x, v.regions[0].pos.y, v.regions[0].size.width, v.regions[0].size.height));
    let c = h.rect("c");
    let (cx0, cy0) = (c.0 + c.2 * 0.3, c.1 + 14.);
    h.drag_world(&[(cx0, cy0), (cx0 + 280., cy0 + 180.), (cx0 + 560., cy0 + 360.)], Modifiers::default());
    let c = h.rect("c");
    let (bx, by, bw, bh) = h.read(|v| (v.regions[0].pos.x, v.regions[0].pos.y, v.regions[0].size.width, v.regions[0].size.height));
    assert!(c.0 + c.2 > bx0 + bw0 && c.1 + c.3 > by0 + bh0, "dropped past both edges: {c:?}");
    assert_eq!((bx, by), (bx0, by0), "grown, not moved");
    assert!(bx + bw >= c.0 + c.2 && by + bh >= c.1 + c.3, "the workspace holds it: {:?} {c:?}", (bx, by, bw, bh));
    assert_eq!(h.move_target("c").as_deref(), Some("box"));
    // The grown frame is written, the members staying where they are on the canvas.
    let regions: Vec<_> = h
        .unsent()
        .into_iter()
        .filter_map(|u| match u {
            Unsent::Region { key, keep_members, rect } => Some((key, keep_members, rect)),
            _ => None,
        })
        .collect();
    let want = (bx as f64, by as f64, bw as f64, bh as f64);
    assert!(regions.last().is_some_and(|(k, keep, r)| *k == region_key("box") && *keep && *r == want), "the grown rect is written as a frame: {regions:?} for {want:?}");

    // Step 7: a sidebar row's menu, on that terminal.
    let id = h.id("a");
    h.update(|v, _| v.toggle_node_menu_at(id, gpui::point(crate::canvas::panels::SIDEBAR_W + 4., 330.)));
    assert_eq!(h.read(|v| v.node_menu.as_ref().map(|m| m.node)), Some(id));
    assert_eq!(h.sent("a"), b"", "none of it was typed");
}

/// The `agents` scene: the orchestrator and its workers, drawn as one
/// team: the workers are its, and locked to it.
#[gpui::test]
fn the_agents_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, team());
    h.fit_all();
    assert_eq!(h.shown().len(), 5);
    let orch = h.id("orch");
    let (workers, followers) = h.read(|v| {
        let i = v.node_index(orch).unwrap();
        let name = |k: usize| v.term_name(&v.nodes[k]).unwrap_or_default();
        let followers: Vec<String> = v.followers(i).into_iter().filter_map(|id| v.node_index(id)).map(name).collect();
        (v.workers_of(i).into_iter().map(name).collect::<Vec<_>>(), followers)
    });
    assert_eq!(sorted(workers), names(&WORKERS));
    assert_eq!(sorted(followers), names(&WORKERS));
}

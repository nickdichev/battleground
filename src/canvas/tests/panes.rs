//! The window split in two (`splits.rs`): two canvases side by side or
//! stacked, the keyboard in one, the divider, a machine canvas in one.
//!
//! These are the `panes` family of screenshot scenes (`splits`, `splits2`),
//! ported (item 5.7 of docs/plan.md): one test each. What the scene printed
//! (`splits_report`) is `panes` here, asserted step by step; what it made
//! through the core is the `Scene` a test starts from, or the documents a
//! step changes (`Harness::documents`), as the core's answer would.
//! `splits` step 11 (⌘T, then ⌘] before the new terminal is attached) needs
//! a spawn and stays a scene.

use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};
use crate::canvas::splits::Dir;
use crate::canvas::writes::Unsent;

/// What one split has of its own, as `splits_report` printed it.
#[derive(Debug, PartialEq)]
struct Pane {
    project: String,
    sidebar: bool,
    workspaces: usize,
    /// The machine canvas open over it, if any.
    machine: bool,
}

/// The window's splits: the direction and the first split's share, the
/// first and the second pane, and whether the keyboard is in the second.
struct Split {
    dir: Dir,
    ratio: f32,
    first: Pane,
    second: Pane,
    keyboard_second: bool,
}

fn pane(v: &mut crate::canvas::CanvasView) -> Pane {
    Pane { project: v.project_name(v.project.as_ref()), sidebar: v.show_sidebar, workspaces: v.regions.len(), machine: v.board.open.is_some() }
}

/// The first pane, when the window is not split.
fn whole(h: &mut Harness) -> Pane {
    h.update(|v, _| {
        assert!(v.split.is_none(), "the window is split");
        pane(v)
    })
}

/// The split, when the window has one.
fn split(h: &mut Harness) -> Split {
    h.update(|v, _| {
        let (dir, ratio, keyboard_second) = v.split.as_ref().map(|s| (s.dir, s.ratio, s.keyboard_second)).expect("the window is split");
        let first = v.on_pane(false, pane).expect("a first pane");
        let second = v.on_pane(true, pane).expect("a second pane");
        Split { dir, ratio, first, second, keyboard_second }
    })
}

/// Alpha (a terminal, a workspace `api`) and the Inbox (a shell), as the
/// scene made them through the core; open on alpha.
fn alpha() -> Scene {
    Scene::new()
        .project("alpha")
        .workspace("api", (400., 300., 600., 400.), Some("alpha"))
        .terminal(term("in-alpha").at(-200., -100.).inside("alpha"))
        .terminal(term("shell").at(0., 0.))
        .show("alpha")
}

/// The `view` fields written with this name, in order.
fn views(h: &mut Harness, key: &str) -> Vec<serde_json::Value> {
    h.unsent()
        .into_iter()
        .filter_map(|u| match u {
            Unsent::View { key: k, value } if k == key => Some(value),
            _ => None,
        })
        .collect()
}

/// The `splits` scene, step by step.
#[gpui::test]
fn the_splits_scene(cx: &mut TestAppContext) {
    // Steps 0–1: alpha with a terminal and a workspace, on screen.
    let mut h = Harness::new(cx, alpha());
    assert_eq!(whole(&mut h), Pane { project: "alpha".into(), sidebar: true, workspaces: 1, machine: false });
    assert_eq!(h.shown(), ["in-alpha"]);

    // Step 2: ⌘D splits side by side; the new split has the keyboard and
    // shows alpha too; ⌘1 puts the Inbox in it.
    h.keys("cmd-d");
    let s = split(&mut h);
    assert_eq!((s.dir, s.ratio, s.keyboard_second), (Dir::Row, 0.5, true), "the new split has the keyboard");
    h.keys("cmd-1");
    let s = split(&mut h);
    assert_eq!(s.first.project, "alpha", "the first split stays on alpha");
    assert_eq!(s.second.project, "Inbox");
    assert_eq!(s.first.workspaces, 1);
    let written = views(&mut h, "split");
    assert_eq!(written.last().map(|v| (v["dir"].as_str(), v["second"].as_bool())), Some((Some("row"), Some(true))), "the split is written, the keyboard in the second");
    assert_eq!(h.canvas_name(), "Inbox", "the canvas on screen is the keyboard's split's");
    assert_eq!(h.shown(), ["shell"]);

    // Step 3: a click on the first split's empty canvas (right of its
    // sidebar, above its minimap) moves the keyboard there.
    h.click_window(WINDOW_W * 0.25 + 40., 300.);
    let s = split(&mut h);
    assert!(!s.keyboard_second, "the click took the keyboard to the first split");
    assert_eq!(h.canvas_name(), "alpha");

    // Step 4: the divider dragged from the middle to 62 %.
    h.drag_window((WINDOW_W / 2., 400.), (WINDOW_W * 0.62, 400.));
    let s = split(&mut h);
    assert!((s.ratio - 0.62).abs() < 0.01, "the divider is at {}", s.ratio);
    assert!(!s.keyboard_second, "dragging the divider doesn't move the keyboard");
    assert_eq!(views(&mut h, "split").last().and_then(|v| v["ratio"].as_f64()).map(|r| (r * 100.).round()), Some(62.), "the ratio is written");

    // Step 5: ⌘⇧D turns the split to stacked, the divider where it was.
    h.keys("cmd-shift-d");
    let s = split(&mut h);
    assert_eq!(s.dir, Dir::Column);
    assert!((s.ratio - 0.62).abs() < 0.01);

    // Step 6: the keyboard's split's sidebar hidden (⌘\): the other one keeps its own.
    h.keys("cmd-\\");
    let s = split(&mut h);
    assert!(!s.first.sidebar && s.second.sidebar, "first {:?} second {:?}", s.first, s.second);
    assert_eq!(views(&mut h, "split").last().map(|v| v["sidebar"].as_bool()), Some(Some(true)), "the second split's panels are written in `split`: unchanged");
    assert_eq!(views(&mut h, "sidebar").last(), Some(&serde_json::json!(false)), "the first split's own sidebar write: hidden");

    // Step 7: the report of the stacked split.
    assert_eq!((s.first.project.as_str(), s.second.project.as_str()), ("alpha", "Inbox"));

    // Step 8: ⌘⇧W closes the keyboard's (first) split: the second fills the window.
    h.keys("cmd-shift-w");
    assert_eq!(whole(&mut h), Pane { project: "Inbox".into(), sidebar: true, workspaces: 0, machine: false });
    assert_eq!(views(&mut h, "split").last(), Some(&serde_json::Value::Null), "no split is written");
    // … and made again: the new split shows the Inbox too.
    h.keys("cmd-d");
    h.keys("cmd-1");
    let s = split(&mut h);
    assert_eq!((s.first.project.as_str(), s.second.project.as_str(), s.keyboard_second), ("Inbox", "Inbox", true));

    // Step 9: the machine canvas opens in the split with the keyboard only.
    h.update(|v, _| v.open_machine(battleground_hcclient::Machine::Local));
    let s = split(&mut h);
    assert!(s.second.machine && !s.first.machine);

    // Step 10: it closes; a new project "empty" is made in the second
    // split (the write; the core's answer is the project in the documents),
    // and shows there.
    h.update(|v, _| {
        v.close_machine();
    });
    assert!(!split(&mut h).second.machine);
    let before = h.unsent().len();
    h.update(|v, cx| v.create_project("empty".into(), cx));
    assert_eq!(h.unsent()[before..], [Unsent::Project { name: "empty".into() }]);
    h.add_project("empty");
    h.update(|v, cx| {
        let k = v.find_project("empty").ok().flatten();
        v.on_pane(true, |v| v.switch_project(k, cx));
    });
    let s = split(&mut h);
    assert_eq!((s.first.project.as_str(), s.second.project.as_str(), s.keyboard_second), ("Inbox", "empty", true));
    assert_eq!(s.second.workspaces, 0);

    // Step 11, the part no spawn is needed for: ⌘[ and ⌘] move the keyboard
    // between the splits.
    h.keys("cmd-[");
    assert!(!split(&mut h).keyboard_second);
    assert_eq!(h.canvas_name(), "Inbox");
    h.keys("cmd-]");
    assert!(split(&mut h).keyboard_second);
    assert_eq!(h.canvas_name(), "empty");

    // The next start (`splits2`): what was written is what comes back.
    let view = h.written_view();
    let scene = alpha().project("empty").view(view);
    let mut h = Harness::new(cx, scene);
    let s = split(&mut h);
    assert_eq!((s.dir, s.keyboard_second), (Dir::Row, true));
    assert_eq!((s.first.project.as_str(), s.second.project.as_str()), ("Inbox", "empty"));
    assert_eq!(h.canvas_name(), "empty");
}

const WINDOW_W: f32 = crate::canvas::harness::WINDOW.0;

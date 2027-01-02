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

/// `swap_pane` moves each per-pane field to the other split, each to the
/// right place. `swap_pane` itself will not compile when `PaneState` has a
/// field it does not name; this checks that the pairs are right, for all 18
/// fields. `maximized`, `minimap_xf` and `glides` have no equality, so they
/// are built through `toggle_maximize`, `render_minimap` and `glide_nodes`
/// and compared by `Maximized::node`, `is_some()` and `len()`.
#[gpui::test]
fn swap_pane_exchanges_every_pane_field(cx: &mut TestAppContext) {
    use std::time::{Duration, Instant};

    use battleground_hcclient::Machine;
    use gpui::{point, size};

    use crate::camera::{Camera, CameraFlight};
    use crate::canvas::splits::PaneState;

    /// Every per-pane field that can be compared, as plain values.
    #[derive(Debug, PartialEq)]
    struct Fields {
        camera: Camera,
        flight: bool,
        project: Option<battleground_state::RegionKey>,
        project_set_at: Instant,
        sidebar: bool,
        minimap: bool,
        last_viewport: (f32, f32),
        regions: usize,
        selected: Vec<usize>,
        selected_regions: Vec<usize>,
        view_saved: (Camera, Instant),
        camera_pending: bool,
        pane_origin: (f32, f32),
        hud: Option<((f32, f32), (f32, f32))>,
        board: Option<Machine>,
        maximized: Option<usize>,
        minimap_xf: bool,
        glides: usize,
    }
    let cam = |x: f32| Camera { pos: point(x, x + 1.), zoom: 1. + x / 100. };
    let t0 = Instant::now();

    // The view's own fields.
    fn own(v: &crate::canvas::CanvasView) -> Fields {
        Fields {
            camera: v.camera,
            flight: v.flight.is_some(),
            project: v.project.clone(),
            project_set_at: v.project_set_at,
            sidebar: v.show_sidebar,
            minimap: v.show_minimap,
            last_viewport: v.last_viewport,
            regions: v.regions.len(),
            selected: v.selected.clone(),
            selected_regions: v.selected_regions.clone(),
            view_saved: v.view_saved,
            camera_pending: v.camera_pending,
            pane_origin: (v.pane_origin.x, v.pane_origin.y),
            hud: v.fleet.hud_rect.map(|(p, s)| ((p.x, p.y), (s.width, s.height))),
            board: v.board.open.clone(),
            maximized: v.maximized.as_ref().map(|m| m.node),
            minimap_xf: v.minimap_xf.is_some(),
            glides: v.glides.len(),
        }
    }
    // The other split's, read straight from `Split::other` (not through `swap_pane`).
    fn other(v: &crate::canvas::CanvasView) -> Fields {
        let o: &PaneState = &v.split.as_ref().expect("split").other;
        Fields {
            camera: o.camera,
            flight: o.flight.is_some(),
            project: o.project.clone(),
            project_set_at: o.project_set_at,
            sidebar: o.show_sidebar,
            minimap: o.show_minimap,
            last_viewport: o.last_viewport,
            regions: o.regions.len(),
            selected: o.selected.clone(),
            selected_regions: o.selected_regions.clone(),
            view_saved: o.view_saved,
            camera_pending: o.camera_pending,
            pane_origin: (o.pane_origin.x, o.pane_origin.y),
            hud: o.hud_rect.map(|(p, s)| ((p.x, p.y), (s.width, s.height))),
            board: o.board_open.clone(),
            maximized: o.maximized.as_ref().map(|m| m.node),
            minimap_xf: o.minimap_xf.is_some(),
            glides: o.glides.len(),
        }
    }

    let mut h = Harness::new(cx, alpha());
    h.keys("cmd-d");
    let (a, b, a2, b2) = h.update(|v, cx| {
        // Real values for the three fields with no equality: a minimap
        // transform, a glide and a maximized node in the view; none in the other.
        v.show_minimap = true;
        assert!(v.render_minimap(cx).is_some());
        let id = v.nodes[0].id;
        v.glide_nodes(&[(id, point(500., 500.))]);
        v.toggle_maximize(id);
        {
            let o = &mut v.split.as_mut().expect("split").other;
            o.maximized = None;
            o.minimap_xf = None;
            o.glides.clear();
        }
        // Distinct values in the view's own fields (1) and the other's (2).
        v.camera = cam(1.);
        v.flight = Some(CameraFlight::new(cam(1.), cam(2.)));
        v.project_set_at = t0;
        v.show_sidebar = true;
        v.show_minimap = false;
        v.last_viewport = (1., 2.);
        v.selected = vec![1];
        v.selected_regions = vec![11];
        v.view_saved = (cam(3.), t0);
        v.camera_pending = true;
        v.pane_origin = point(1., 1.);
        v.fleet.hud_rect = Some((point(1., 1.), size(1., 1.)));
        v.board.open = Some(Machine::Local);
        let o = &mut v.split.as_mut().expect("split").other;
        o.camera = cam(5.);
        o.flight = None;
        o.project = None; // the Inbox; the view is on alpha
        o.project_set_at = t0 + Duration::from_secs(5);
        o.show_sidebar = false;
        o.show_minimap = true;
        o.last_viewport = (5., 6.);
        o.regions.clear();
        o.selected = vec![5, 6];
        o.selected_regions = vec![15];
        o.view_saved = (cam(7.), t0 + Duration::from_secs(5));
        o.camera_pending = false;
        o.pane_origin = point(5., 5.);
        o.hud_rect = Some((point(5., 5.), size(5., 5.)));
        o.board_open = Some(Machine::Named("box".into()));
        let (a, b) = (own(v), other(v));
        v.swap_pane();
        (a, b, own(v), other(v))
    });
    assert_ne!(a.project, b.project, "the panes start on different projects");
    // Every other field was given two different values above; the swaps below
    // are mutation-checked one field at a time (each removed line fails this test).
    assert_ne!(a, b, "the two panes hold different values");
    assert_eq!(a2, b, "the view's own fields are now the other split's");
    assert_eq!(b2, a, "the other split now holds the view's old fields");
}

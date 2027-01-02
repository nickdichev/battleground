//! The canvas as the documents say, and changes to them: from another
//! computer (they are read again), and from the user with no core (kept,
//! unsaved).

use gpui::TestAppContext;

use battleground_state::canvas::NodeWhat;

use crate::canvas::harness::{Harness, Scene, term};
use crate::canvas::sync::STILL_READING;

#[gpui::test]
fn a_move_made_on_another_computer_moves_the_node_here(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("a").at(0., 0.)));
    assert_eq!(h.rect("a").0, 0.);
    h.documents(|c| {
        for n in c.regions.iter_mut().flat_map(|r| r.nodes.iter_mut()) {
            n.pos = Some((300., 40.));
        }
    });
    let (x, y, _, _) = h.rect("a");
    assert_eq!((x, y), (300., 40.));
}

#[gpui::test]
fn a_terminal_added_elsewhere_is_attached_and_the_focus_stays(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("a").at(0., 0.)).terminal(term("b").at(900., 0.)));
    h.fit_all();
    h.click("a");
    // `b`'s entry gone, then back: a new node, attached again (offline).
    let mut saved = None;
    h.documents(|c| {
        for r in &mut c.regions {
            if let Some(k) = r.nodes.iter().position(|n| matches!(&n.what, NodeWhat::Terminal(t) if t.id == "t-b")) {
                saved = Some(r.nodes.remove(k));
            }
        }
    });
    assert_eq!(h.shown(), vec!["a".to_string()]);
    h.documents(|c| c.regions[0].nodes.extend(saved.take()));
    assert_eq!(h.shown().len(), 2);
    assert!(h.read(|v| v.nodes.iter().all(|n| matches!(n.kind, crate::canvas::NodeKind::Terminal { .. }))), "attached, not a placeholder");
    assert_eq!(h.focused().as_deref(), Some("a"));
}

#[gpui::test]
fn with_no_core_a_change_is_kept_unsaved_and_the_status_says_so(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("a").at(0., 0.).grid(80, 24)));
    h.fit_all();
    h.click("a");
    assert!(h.unsaved("a").is_empty());
    h.keys("cmd-m");
    assert_eq!(h.unsaved("a"), vec!["min"]);
    assert_eq!(h.status(), STILL_READING);
}

#[gpui::test]
fn a_workspace_in_a_project_is_on_that_project_s_canvas(cx: &mut TestAppContext) {
    let scene = Scene::new()
        .project("alpha")
        .workspace("build", (0., 0., 1000., 700.), Some("alpha"))
        .workspace("loose", (0., 0., 500., 500.), None)
        .terminal(term("in-build").at(40., 60.).inside("build"))
        .show("alpha");
    let mut h = Harness::new(cx, scene);
    assert_eq!(h.read(|v| v.regions.iter().map(|r| r.label.clone()).collect::<Vec<_>>()), vec!["build".to_string()]);
    assert_eq!(h.shown(), vec!["in-build".to_string()]);
    h.keys("cmd-1");
    assert_eq!(h.read(|v| v.regions.iter().map(|r| r.label.clone()).collect::<Vec<_>>()), vec!["loose".to_string()]);
    assert!(h.shown().is_empty());
}

#[gpui::test]
fn a_terminal_saved_minimized_opens_minimized_and_takes_no_typing(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("a").at(0., 0.).minimized()).terminal(term("b").at(900., 0.)));
    let id = h.id("a");
    assert!(h.read(|v| v.nodes.iter().any(|n| n.id == id && n.minimized)));
    h.update(|v, _| v.set_focused_node(Some(id)));
    h.keys("enter");
    assert_eq!(h.sent("a"), b"");
}

/// `unsaved` asks what `save_layout` asks (`layout_write`): the workers'
/// flags too, not only the fields it used to copy.
#[gpui::test]
fn unsaved_is_what_save_layout_would_write_workers_flags_included(cx: &mut TestAppContext) {
    let scene = Scene::new().terminal(term("orch").at(0., 0.).grid(80, 24).role("orchestrator")).terminal(term("w1").at(900., 0.).grid(80, 24).role("worker").child_of("orch"));
    let mut h = Harness::new(cx, scene);
    // An orchestrator carries its workers until told otherwise: a flag the
    // documents don't have yet, written with its first layout.
    assert_eq!(h.unsaved("orch"), vec!["lock-workers"]);
    let orch = h.id("orch");
    h.update(|v, _| v.toggle_minimize_workers(orch));
    assert_eq!(h.unsaved("orch"), vec!["min-workers", "lock-workers"]);
    assert_eq!(h.unsaved("w1"), vec!["min"]);
    h.update(|v, _| v.toggle_lock_workers(orch));
    assert_eq!(h.unsaved("orch"), vec!["min-workers"]);
}

#[gpui::test]
fn a_move_is_written_into_the_workspace_under_the_node(cx: &mut TestAppContext) {
    let scene = Scene::new().workspace("api", (2000., 0., 1400., 1000.), None).terminal(term("a").at(0., 0.).grid(80, 24));
    let mut h = Harness::new(cx, scene);
    assert_eq!(h.move_target("a"), None, "not moved");
    let a = h.id("a");
    h.update(|v, _| {
        let i = v.node_index(a).unwrap();
        v.nodes[i].pos = gpui::point(2100., 100.);
    });
    assert_eq!(h.unsaved("a"), vec!["pos"]);
    assert_eq!(h.move_target("a").as_deref(), Some("api"));
    h.update(|v, _| {
        let i = v.node_index(a).unwrap();
        v.nodes[i].pos = gpui::point(-900., 0.);
    });
    assert_eq!(h.move_target("a").as_deref(), Some("home"));
}

#[gpui::test]
fn a_workspace_made_with_no_core_is_kept_as_not_sent(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("a").at(0., 0.)).terminal(term("far").at(5000., 0.)));
    h.update(|v, _| v.camera = crate::camera::Camera { pos: gpui::point(-300., -300.), zoom: 1. });
    h.update(|v, cx| v.create_workspace("api".into(), cx));
    assert_eq!(h.new_workspaces(), vec![("api".to_string(), vec!["a".to_string()])]);
    assert_eq!(h.status(), "Not connected to herdr-core yet");
    assert!(h.read(|v| v.regions.is_empty()), "nothing made here until the documents say so");
}

/// Glides are timed by the wall clock: `settle` lands them, and each node
/// is left to save where it landed.
#[gpui::test]
fn settle_lands_an_arrangement(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("a").at(0., 0.)).terminal(term("b").at(3000., 900.)));
    let ids = [h.id("a"), h.id("b")];
    h.update(|v, _| {
        v.selected = ids.to_vec();
        v.apply_arrangement(crate::canvas::arrange::Arrangement::Row);
    });
    assert!(h.read(|v| !v.glides.is_empty()));
    h.settle();
    assert!(h.read(|v| v.glides.is_empty()));
    let (a, b) = (h.rect("a"), h.rect("b"));
    assert_eq!(a.1, b.1, "in one row");
    assert!(b.0 > a.0 + a.2, "side by side: {a:?} {b:?}");
    assert!(h.unsaved("b").contains(&"pos"));
}

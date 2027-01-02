//! Moving the focus without the mouse (`nav.rs`): ⌥h/j/k/l, and ⌘1–⌘9
//! bringing back the focus on each canvas.
//!
//! `the_nav_scene` is the `nav` screenshot scene ported to the harness:
//! the worked example for porting the others (item 5.7 of docs/plan.md).
//! Each scene step becomes a step here that asserts what the scene only
//! printed (which node had the focus, and where).

use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};

/// A project `alpha` holding a 2 × 2 grid of terminals, as the `nav`
/// scene makes it: default-sized terminals 900 apart across, 650 down.
fn grid() -> Scene {
    Scene::new()
        .project("alpha")
        .terminal(term("top-left").at(0., 0.).inside("alpha"))
        .terminal(term("top-right").at(900., 0.).inside("alpha"))
        .terminal(term("bottom-left").at(0., 650.).inside("alpha"))
        .terminal(term("bottom-right").at(900., 650.).inside("alpha"))
        .show("alpha")
}

/// The `nav` scene (its arms are gone from `src/canvas/scenes/`), step by step.
#[gpui::test]
fn the_nav_scene(cx: &mut TestAppContext) {
    // Steps 0–1: the project and its grid (the scene makes them through
    // the core; here they are the documents the harness starts from).
    let mut h = Harness::new(cx, grid());
    assert_eq!(h.canvas_name(), "alpha");
    assert_eq!(h.shown().len(), 4);

    // Step 2: everything in view, the top-left terminal focused.
    h.fit_all();
    h.click("top-left");
    assert_eq!(h.focused().as_deref(), Some("top-left"));

    // Steps 3–7: around the grid, then into the top edge.
    for (key, to) in [("alt-l", "top-right"), ("alt-j", "bottom-right"), ("alt-h", "bottom-left"), ("alt-k", "top-left")] {
        h.keys(key);
        assert_eq!(h.focused().as_deref(), Some(to), "after {key}");
    }
    h.keys("alt-k");
    assert_eq!(h.focused().as_deref(), Some("top-left"), "nothing above: the focus stays");
    assert_eq!(h.status(), "No node above");

    // Step 8: over to the right column, then away to the Inbox (⌘1).
    h.keys("alt-l");
    h.keys("cmd-1");
    assert_eq!(h.canvas_name(), "Inbox");
    assert_eq!(h.focused(), None, "nothing on the Inbox to focus");

    // Step 9: back to alpha (⌘2): its focus comes back with it.
    h.keys("cmd-2");
    assert_eq!(h.canvas_name(), "alpha");
    assert_eq!(h.focused().as_deref(), Some("top-right"));

    // Step 10: maximized (⌘↩), ⌥j moves the full-window view to the
    // terminal below and the focus with it.
    h.keys("cmd-enter");
    assert_eq!(h.maximized().as_deref(), Some("top-right"));
    h.keys("alt-j");
    assert_eq!(h.maximized().as_deref(), Some("bottom-right"));
    assert_eq!(h.focused().as_deref(), Some("bottom-right"));

    // Step 11: back to the canvas.
    h.keys("cmd-enter");
    assert_eq!(h.maximized(), None);
    assert_eq!(h.focused().as_deref(), Some("bottom-right"));
}

#[gpui::test]
fn alt_and_the_arrows_move_as_h_j_k_l_do(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, grid());
    h.fit_all();
    h.click("top-left");
    for (key, to) in [("alt-right", "top-right"), ("alt-down", "bottom-right"), ("alt-left", "bottom-left"), ("alt-up", "top-left")] {
        h.keys(key);
        assert_eq!(h.focused().as_deref(), Some(to), "after {key}");
    }
}

#[gpui::test]
fn a_terminal_on_another_canvas_takes_no_focus_and_no_typing(cx: &mut TestAppContext) {
    // Opened on the Inbox: alpha's terminals are attached but not shown.
    let scene = Scene::new().project("alpha").terminal(term("away").at(0., 0.).inside("alpha"));
    let mut h = Harness::new(cx, scene);
    assert_eq!(h.canvas_name(), "Inbox");
    assert_eq!(h.focused(), None);
    h.keys("alt-l");
    assert_eq!(h.focused(), None, "⌥L finds nothing on this canvas");
    h.type_text("x");
    assert_eq!(h.sent("away"), b"");
    // On its canvas, the frontmost terminal takes the keyboard at once.
    h.keys("cmd-2");
    assert_eq!(h.focused().as_deref(), Some("away"));
    h.type_text("x");
    assert_eq!(h.sent("away"), b"x");
}

#[gpui::test]
fn with_nothing_focused_a_direction_focuses_the_frontmost_terminal_on_screen(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, grid());
    h.fit_all();
    h.update(|v, _| v.set_focused_node(None));
    assert_eq!(h.focused(), None);
    h.keys("alt-j");
    // The last in drawing order: the last attached, as nothing was raised.
    assert_eq!(h.focused().as_deref(), Some("bottom-right"));
}

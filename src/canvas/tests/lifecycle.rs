//! The connection to herdr-core, as far as the headless harness reaches
//! (the `failed` scene). The rest of the lifecycle (the write engine, quit,
//! slow and lost machines, a restart) needs a core: phase 6. With no
//! `State` in the harness, `Failed` is seen through what it does to the view
//! itself: the status and the canvas drawn again from the last read, dimmed
//! (its 3 s retry timer is never run: the test clock does not move, so no
//! test here may reach a real core).

use battleground_state::{Access, Change};
use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};

/// The `failed` scene: the connection fails (`Change::Failed`, as the
/// state tells it): the canvas stays, dimmed, and typing says why keys
/// aren't sent.
#[gpui::test]
fn the_failed_scene(cx: &mut TestAppContext) {
    let scene = Scene::new().workspace("w", (0., 0., 900., 600.), None).terminal(term("a").inside("w").at(40., 60.)).terminal(term("b").at(1000., 0.));
    let mut h = Harness::new(cx, scene);
    h.fit_all();
    h.click("a");
    let before = (h.rect("a"), h.rect("b"), h.shown());
    assert!(h.read(|v| !v.regions.is_empty() && v.regions.iter().all(|r| matches!(r.access, Access::Write))), "before: every region is open");

    // The state says the connection failed.
    h.update(|v, cx| v.on_changes(vec![Change::Failed { why: "scripted failure".into() }], cx));
    assert_eq!(h.status(), "herdr-core: scripted failure; connecting again");

    // The canvas stays, as it was last read, every region dimmed.
    assert_eq!((h.rect("a"), h.rect("b"), h.shown()), before, "the canvas stays");
    let (n, dimmed) = h.read(|v| (v.regions.len(), v.regions.iter().filter(|r| matches!(r.access, Access::Dimmed(_))).count()));
    assert!(n > 0 && dimmed == n, "every region is dimmed: {dimmed} of {n}");
    assert_eq!(h.focused().as_deref(), Some("a"), "the focus stays");

    // Typing says why the keys aren't going anywhere; nothing reaches the program.
    h.type_text("echo while-down");
    // (The harness never had a `State` or an attached terminal, so this line is
    // what it would say before the failure too; the scene printed it the same.)
    assert_eq!(h.status(), "a isn't attached yet (reconnecting): keys not sent");
}

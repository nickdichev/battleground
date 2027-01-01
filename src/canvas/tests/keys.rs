//! Where keys go: the focused terminal, the canvas, an overlay.

use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};

fn side_by_side() -> Scene {
    Scene::new().terminal(term("left").at(0., 0.).grid(80, 24)).terminal(term("right").at(900., 0.).grid(80, 24))
}

#[gpui::test]
fn a_click_focuses_a_terminal_and_typing_goes_to_it_only(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.fit_all();
    h.click("right");
    assert_eq!(h.focused().as_deref(), Some("right"));
    h.type_text("ls");
    assert_eq!(h.sent("right"), b"ls");
    assert_eq!(h.sent("left"), b"");
    h.click("left");
    h.type_text("pwd");
    assert_eq!(h.sent("left"), b"pwd");
    assert_eq!(h.sent("right"), b"");
}

#[gpui::test]
fn keys_a_terminal_encodes_reach_its_program(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.click("left");
    h.keys("enter ctrl-c escape");
    assert_eq!(h.sent("left"), b"\r\x03\x1b");
}

#[gpui::test]
fn alt_and_a_direction_moves_the_focus_and_types_nothing(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.click("left");
    h.keys("alt-l");
    assert_eq!(h.focused().as_deref(), Some("right"));
    assert_eq!(h.sent("left"), b"");
    assert_eq!(h.sent("right"), b"");
}

#[gpui::test]
fn the_palette_takes_the_keys_while_it_is_open(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.click("left");
    h.keys("cmd-k");
    assert!(h.read(|v| v.palette.is_some()), "⌘K opens the palette");
    h.type_text("zz");
    h.keys("alt-l");
    assert_eq!(h.sent("left"), b"", "typed into the palette, not the terminal");
    assert_eq!(h.focused().as_deref(), Some("left"), "⌥L in the palette isn't navigation");
    h.keys("escape");
    assert!(h.read(|v| v.palette.is_none()), "Esc closes it");
    h.type_text("a");
    assert_eq!(h.sent("left"), b"a", "then typing goes to the terminal again");
}

#[gpui::test]
fn a_minimized_terminal_takes_no_typing(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.click("left");
    h.keys("cmd-m");
    assert!(h.read(|v| v.nodes.iter().any(|n| n.minimized)), "⌘M minimizes the focused terminal");
    // Text (through the input handler a drawn body registers) and a key
    // the terminal encodes itself (through `typing_terminal`).
    h.type_text("rm");
    h.keys("enter");
    assert_eq!(h.sent("left"), b"");
    assert_eq!(h.sent("right"), b"");
}

#[gpui::test]
fn help_opens_with_cmd_slash_and_closes_with_escape_without_typing(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.click("left");
    h.keys("cmd-/");
    assert!(h.read(|v| v.show_help));
    h.keys("escape");
    assert!(!h.read(|v| v.show_help));
    assert_eq!(h.sent("left"), b"", "the Esc closed the overlay; the terminal didn't get it");
}

#[gpui::test]
fn the_keyboard_is_on_the_canvas_from_the_start(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    assert!(h.has_focus());
}

#[gpui::test]
fn cmd_shift_m_minimizes_an_orchestrator_s_workers(cx: &mut TestAppContext) {
    let scene = Scene::new()
        .terminal(term("orch").at(0., 0.).role("orchestrator"))
        .terminal(term("w1").at(900., 0.).role("worker").child_of("orch"))
        .terminal(term("w2").at(900., 650.).role("worker").child_of("orch"))
        .terminal(term("other").at(0., 650.));
    let mut h = Harness::new(cx, scene);
    h.fit_all();
    h.click("orch");
    h.keys("cmd-shift-m");
    let minimized = |h: &mut Harness, name: &str| {
        let id = h.id(name);
        h.read(|v| v.nodes.iter().any(|n| n.id == id && n.minimized))
    };
    assert!(minimized(&mut h, "w1") && minimized(&mut h, "w2"));
    assert!(!minimized(&mut h, "orch") && !minimized(&mut h, "other"));
}

#[gpui::test]
fn an_offline_terminal_answers_its_program_s_queries(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    // The program moves the cursor, then asks where it is (DSR 6).
    h.feed("left", b"\x1b[3;5H\x1b[6n");
    assert_eq!(h.sent("left"), b"\x1b[3;5R");
}

#[gpui::test]
fn shift_click_picks_terminals_without_typing_into_them(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, side_by_side());
    h.fit_all();
    h.click_header("left", gpui::Modifiers::shift());
    h.click_header("right", gpui::Modifiers::shift());
    let mut picked = h.selected();
    picked.sort();
    assert_eq!(picked, vec!["left".to_string(), "right".to_string()]);
    // Esc drops the pick when no terminal takes the keys.
    h.update(|v, _| v.set_focused_node(None));
    h.keys("escape");
    assert!(h.selected().is_empty());
}

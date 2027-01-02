//! What goes in and out of a terminal, as data: links in its text (the
//! `links` scene). The clipboard, `bgr offer` and the browser stay scenes:
//! they check the real thing end to end.

use gpui::{Modifiers, TestAppContext};

use crate::canvas::harness::{Harness, Scene, term};

/// The world point of the middle of grid cell (`row`, `col`) of the named terminal.
fn cell_at(h: &mut Harness, name: &str, row: u16, col: u16) -> (f32, f32) {
    let id = h.id(name);
    h.read(|v| {
        let i = v.node_index(id).expect("a node");
        let (cw, ch) = v.cell_of(i);
        let pad = crate::terminal::padding() * v.text_scale(i);
        let n = &v.nodes[i];
        (n.pos.x + pad + (col as f32 + 0.5) * cw, n.pos.y + crate::canvas::HEADER_H + pad + (row as f32 + 0.5) * ch)
    })
}

fn hover(h: &mut Harness) -> Option<String> {
    h.read(|v| v.link_hover.as_ref().map(|l| l.link.uri.clone()))
}

/// The `links` scene: a line with links on it, ⌘ held over one: it is
/// marked and the status says where a click opens it; a click opens it
/// only with ⌘, and only web and mail links open.
#[gpui::test]
fn the_links_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("sh").at(0., 0.)));
    h.update(|v, _| v.show_minimap = false);
    h.fit_all();
    h.click("sh");
    h.feed(
        "sh",
        b"\x1b[H\x1b[2J\x1b[2;1Hsee \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ for more\r\n\
          and \x1b]8;;file:///etc/passwd\x1b\\a file\x1b]8;;\x1b\\ too\r\n",
    );
    let (docs, plain, file) = (cell_at(&mut h, "sh", 1, 6), cell_at(&mut h, "sh", 1, 0), cell_at(&mut h, "sh", 2, 5));
    let cmd = Modifiers::command();

    // Step 1: ⌘ over the link marks it, and the status says where a click goes.
    h.hover_world(docs.0, docs.1, cmd);
    assert_eq!(hover(&mut h).as_deref(), Some("https://example.com/docs"), "step 1: the link under ⌘");
    assert_eq!(h.status(), "https://example.com/docs  ·  ⌘-click: your browser, ⌘⇧-click: a browser node");

    // Not over the link, or without ⌘: nothing is marked.
    h.hover_world(plain.0, plain.1, cmd);
    assert_eq!(hover(&mut h), None, "⌘ over plain text");
    h.hover_world(docs.0, docs.1, Modifiers::default());
    assert_eq!(hover(&mut h), None, "the link without ⌘");

    // A click on it without ⌘ is the terminal's, and opens nothing.
    h.click_world(docs.0, docs.1, Modifiers::default());
    assert_eq!(h.cx.opened_url(), None, "no ⌘, no opening");

    // ⌘-click opens it in the browser, and the terminal never sees the click.
    h.hover_world(docs.0, docs.1, cmd);
    let _ = h.sent("sh");
    h.click_world(docs.0, docs.1, cmd);
    assert_eq!(h.cx.opened_url().as_deref(), Some("https://example.com/docs"));
    assert_eq!(h.status(), "Opened https://example.com/docs in your browser");
    assert_eq!(hover(&mut h), None, "the mark goes with the click");
    assert_eq!(h.sent("sh"), b"", "the click was the link's");

    // A `file:` link is marked but never opened: the status says why.
    h.hover_world(file.0, file.1, cmd);
    assert_eq!(hover(&mut h).as_deref(), Some("file:///etc/passwd"));
    assert_eq!(h.status(), "file:///etc/passwd  ·  Not opening file: links: only http, https and mailto ones");
    h.click_world(file.0, file.1, cmd);
    assert_eq!(h.cx.opened_url().as_deref(), Some("https://example.com/docs"), "still only the first link was opened");
    assert_eq!(h.status(), "Not opening file: links: only http, https and mailto ones");
}

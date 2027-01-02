//! Cards and the node menu: creating, sizing, arranging, archiving, typing
//! into and restyling cards, and renaming, moving and closing a terminal
//! from its menu.
//!
//! These are the `nodes` family of screenshot scenes (`cards`, `cards2`,
//! `cardtext`, `cardtext2`, `flat`, `nodemenu`) and the card step of
//! `tools`, ported (item 5.7 of docs/plan.md): one test per scene, each
//! step asserting what the scene only drew or printed. What the scene made
//! through the core is the `Scene` a test starts from. A write the view
//! makes is not sent (no `State`): `take_unsent` reads it, and
//! `confirm_cards` applies a card write to the cards document the way the
//! core would, so the view reads it back.

use battleground_state::{CardChange, CardRef};
use gpui::{Modifiers, TestAppContext, point};

use crate::canvas::cardedit::Editing;
use crate::canvas::harness::{Harness, Scene, blocked, card, term, todo};
use crate::canvas::writes::Unsent;

type Rect = (f32, f32, f32, f32);

fn overlap(a: Rect, b: Rect) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

/// The palette row `title`, run: ⌘K, the query, down to the row, Enter.
fn palette(h: &mut Harness, query: &str, title: &str) {
    h.keys("cmd-k");
    h.type_text(query);
    let rows = h.read(|v| v.palette.as_ref().map(|p| p.titles()).unwrap_or_default());
    let k = rows.iter().position(|t| *t == title).unwrap_or_else(|| panic!("no row {title:?} among {rows:?}"));
    for _ in 0..k {
        h.keys("down");
    }
    h.keys("enter");
}

/// What a card write does, in words (a new item's token left out).
fn says(w: &[(CardRef, Option<CardChange>)]) -> Vec<String> {
    w.iter()
        .map(|(c, ch)| match ch {
            Some(CardChange::AddItem { text, .. }) => format!("{}: add {text}", c.n),
            Some(CardChange::EditItem { text, new: Some(new), .. }) => format!("{}: {text} -> {new}", c.n),
            Some(CardChange::EditItem { text, new: None, .. }) => format!("{}: take out {text}", c.n),
            Some(other) => format!("{}: {other:?}", c.n),
            None => format!("{}: delete", c.n),
        })
        .collect()
}

/// A card's text, as the view has it.
fn body(h: &mut Harness, name: &str) -> String {
    let id = h.id(name);
    h.read(|v| match &v.nodes[v.node_index(id).expect("a node")].kind {
        crate::canvas::NodeKind::Card { body, .. } => body.clone(),
        _ => panic!("{name:?} is not a card"),
    })
}

/// A card's drawn text size (points; `None`: the configured one).
fn font(h: &mut Harness, name: &str) -> Option<f32> {
    let id = h.id(name);
    h.read(|v| v.nodes[v.node_index(id).expect("a node")].font)
}

/// The world point under the middle of the view.
fn center(h: &mut Harness) -> (f32, f32) {
    h.read(|v| {
        let (w, hh) = v.last_viewport;
        let c = v.camera.screen_to_world(point(w / 2., hh / 2.));
        (c.x, c.y)
    })
}

/// Pan so the world point `(x, y)` is in the middle of the view.
fn center_on(h: &mut Harness, x: f32, y: f32) {
    let (cx, cy) = center(h);
    h.update(|v, _| v.camera.pos = point(v.camera.pos.x + x - cx, v.camera.pos.y + y - cy));
}

/// Every node and workspace that is shown lies in the canvas part of the
/// window.
fn assert_all_visible(h: &mut Harness) {
    let (vw, vh, left, cam) = h.read(|v| (v.last_viewport.0, v.last_viewport.1, v.sidebar_width(), v.camera));
    let rects: Vec<(String, Rect)> = h.read(|v| {
        let nodes = v.nodes.iter().filter(|n| v.shown(n)).map(|n| (n.title.clone(), (n.pos.x, n.pos.y, n.shown_size().width, n.shown_size().height)));
        let regions = v.regions.iter().filter(|r| !r.key.is_home()).map(|r| (r.label.clone(), (r.pos.x, r.pos.y, r.size.width, r.size.height)));
        nodes.chain(regions).collect()
    });
    assert!(!rects.is_empty());
    for (name, (x, y, w, hh)) in rects {
        let (a, b) = (cam.world_to_screen(point(x, y)), cam.world_to_screen(point(x + w, y + hh)));
        assert!(a.x >= left - 1. && a.y >= -1. && b.x <= vw + 1. && b.y <= vh + 1., "{name} is on screen: {a:?} {b:?}");
    }
}

/// The `cards` scene: two workspaces made somewhere off to the right, a
/// card resized by its grip, cards and workspaces picked together and set
/// in a row, and a card archived.
#[gpui::test]
fn the_cards_scene(cx: &mut TestAppContext) {
    // What the core had made before: two workspaces, the reviewer in
    // "billing", and two cards on the canvas.
    let scene = Scene::new()
        .workspace("auth", (1600., 0., 700., 450.), None)
        .workspace("billing", (2900., 600., 700., 450.), None)
        .terminal(term("rev").inside("billing").at(2960., 690.).grid(60, 18))
        .card(card("remember the retry budget").at(-500., 200.))
        .card(todo("[ ] schema\n[ ] handlers").at(-500., -300.));
    let mut h = Harness::new(cx, scene);

    // Step 0: a workspace made with the view somewhere else is made around
    // the middle of the view, whatever it is over (nothing here), and the
    // reviewer is in "billing".
    for (name, at) in [("auth", (1600., 0.)), ("billing", (2900., 600.))] {
        let c = h.update(|v, cx| {
            v.camera.pos = point(at.0, at.1);
            let (w, hh) = v.last_viewport;
            let c = v.camera.screen_to_world(point(w / 2., hh / 2.));
            v.create_workspace(name.into(), cx);
            c
        });
        // A workspace already there may be grown to hold what is in it: its frame is written too (`Region`).
        let (made, others): (Vec<_>, Vec<_>) = h.take_unsent().into_iter().partition(|u| matches!(u, Unsent::Workspace { .. }));
        assert!(others.iter().all(|u| matches!(u, Unsent::Region { .. })), "nothing but a frame write besides the workspace: {others:?}");
        let [Unsent::Workspace { name: n, rect, members }] = &made[..] else { panic!("one workspace write: {made:?}") };
        assert_eq!(n, name);
        assert!((rect.0 + rect.2 / 2. - c.x as f64).abs() < 1. && (rect.1 + rect.3 / 2. - c.y as f64).abs() < 1., "centered on the view: {rect:?} {c:?}");
        assert!(members.is_empty(), "nothing inside it: {members:?}");
    }
    let in_billing = h.read(|v| {
        let b = v.regions.iter().find(|r| r.label == "billing").expect("billing");
        let rev = &v.nodes[v.nodes.iter().position(|n| v.term_name(n).as_deref() == Some("rev")).expect("rev")];
        rev.pos.x >= b.pos.x && rev.pos.y >= b.pos.y && rev.pos.x + rev.size.width <= b.pos.x + b.size.width + 400.
    });
    assert!(in_billing, "rev is in billing");
    h.fit_all();
    assert_all_visible(&mut h);

    // Step 1: the note's grip dragged: it is that size, and saving it
    // writes the size (and nothing else). Then both cards and both
    // workspaces are picked.
    let note = "remember the retry budget";
    let (x, y, w, hh) = h.rect(note);
    assert!(h.unsaved(note).is_empty());
    h.drag_world(&[(x + w - 4., y + hh - 4.), (x + 380., y + 220.)], Modifiers::default());
    assert_eq!(h.unsaved(note), vec!["size"]);
    // The write carries the size it was dragged to; the documents take it
    // and the card keeps it (its height is not put back to the default).
    let wrote = h.confirm_cards();
    let [(_, Some(CardChange::Size { w: sw, h: sh }))] = &wrote[..] else { panic!("one size write: {wrote:?}") };
    assert!((sw - 380.).abs() < 2. && (sh - 220.).abs() < 2., "dragged to 380 x 220: {sw} x {sh}");
    let (_, _, w2, h2) = h.rect(note);
    assert!((w2 - 380.).abs() < 2. && (h2 - 220.).abs() < 2., "resized: {w2} x {h2}");
    assert!(h.unsaved(note).is_empty(), "nothing left to save");
    h.update(|v, _| {
        v.selected = v.nodes.iter().filter(|n| n.card.is_some()).map(|n| n.id).collect();
        v.selected_regions = v.regions.iter().enumerate().filter(|(_, r)| r.editable()).map(|(k, _)| k).collect();
    });
    assert_eq!(h.read(|v| v.selection_count()), 4, "two cards and two workspaces");

    // Steps 2–3: arranged in a row: the same top, left to right, apart,
    // and the reviewer still where it was in its workspace.
    let items = |h: &mut Harness| -> Vec<Rect> {
        let mut r: Vec<Rect> = h.read(|v| {
            let cards = v.nodes.iter().filter(|n| n.card.is_some()).map(|n| (n.pos.x, n.pos.y, n.shown_size().width, n.shown_size().height));
            let regions = v.regions.iter().filter(|r| r.editable()).map(|r| (r.pos.x, r.pos.y, r.size.width, r.size.height));
            cards.chain(regions).collect()
        });
        r.sort_by(|a, b| a.0.total_cmp(&b.0));
        r
    };
    let offset = |h: &mut Harness| {
        h.read(|v| {
            v.nodes
                .iter()
                .find(|n| v.term_name(n).as_deref() == Some("rev"))
                .zip(v.regions.iter().find(|r| r.label == "billing"))
                .map(|(n, r)| (n.pos.x - r.pos.x, n.pos.y - r.pos.y))
        })
    };
    let (before, rev_before) = (items(&mut h), offset(&mut h));
    assert!(before.windows(2).any(|p| (p[0].1 - p[1].1).abs() > 50.), "they start at different heights");
    h.update(|v, _| v.apply_arrangement(crate::canvas::arrange::Arrangement::Row));
    h.settle();
    let row = items(&mut h);
    assert_eq!(row.len(), 4);
    let top = before.iter().map(|r| r.1).fold(f32::MAX, f32::min);
    for r in &row {
        assert!((r.1 - top).abs() < 1., "in one row, at the top of where they were: {r:?}");
    }
    for p in row.windows(2) {
        assert!(!overlap(p[0], p[1]) && p[1].0 >= p[0].0 + p[0].2 + 16., "apart, left to right: {p:?}");
    }
    assert_eq!(offset(&mut h), rev_before, "rev rode its workspace");
    assert!(h.unsaved(note).contains(&"pos"), "the card's new place is to be saved");
    h.fit_all();
    assert_all_visible(&mut h);

    // Step 4: nothing picked, the note focused, ⌘K "Archive": the card is
    // archived (the write says so) and leaves the canvas once the
    // documents say so; the todo stays.
    h.update(|v, _| v.clear_selection());
    h.take_unsent();
    h.click(note);
    palette(&mut h, "archive", "Archive selected or focused cards");
    assert_eq!(says(&h.confirm_cards()), vec!["1: Archived(true)".to_string()]);
    let left: Vec<u64> = h.read(|v| v.nodes.iter().filter_map(|n| n.card.as_ref().map(|c| c.n)).collect());
    assert_eq!(left, vec![2], "only the todo is left");
}

/// The node chrome together: a workspace made around two terminals, one
/// focused, cards set in a column right of them, and a close-up.
#[gpui::test]
fn the_flat_scene(cx: &mut TestAppContext) {
    let scene = Scene::new()
        .terminal(term("one").at(0., 0.).grid(80, 24))
        .terminal(term("two").at(0., 470.).grid(80, 24))
        .card(card("check the retry budget").at(1500., -400.))
        .card(todo("[x] schema\n[ ] handlers\n[ ] docs").at(1500., 900.));
    let mut h = Harness::new(cx, scene);
    h.update(|v, _| v.show_minimap = false);

    // Step 0: a workspace made with the terminals in the middle of the
    // view is made around both of them (not the cards, far away).
    let (one, two) = (h.rect("one"), h.rect("two"));
    center_on(&mut h, one.0 + one.2 / 2., (one.1 + one.3 / 2. + two.1 + two.3 / 2.) / 2.);
    h.update(|v, cx| v.create_workspace("api".into(), cx));
    assert_eq!(h.new_workspaces(), vec![("api".to_string(), vec!["one".to_string(), "two".to_string()])]);
    let made = h.take_unsent();
    assert!(matches!(&made[..], [Unsent::Workspace { members, .. }] if members.len() == 2), "{made:?}");

    // Step 1: one focused; the cards set in a column right of the
    // terminals, 150 apart, by their headers.
    h.fit_all();
    let right = [one, two].iter().map(|r| r.0 + r.2).fold(f32::MIN, f32::max);
    let top = one.1.min(two.1);
    for (k, name) in ["check the retry budget", "[x] schema"].iter().enumerate() {
        let (x, y, w, _) = h.rect(name);
        let (want_x, want_y) = (right + 40., top + k as f32 * 150.);
        h.drag_world(&[(x + w * 0.3, y + 14.), (x + w * 0.3 + (want_x - x), y + 14. + (want_y - y))], Modifiers::default());
        let (nx, ny, _, _) = h.rect(name);
        assert!((nx - want_x).abs() < 2. && (ny - want_y).abs() < 2., "{name} is in the column: ({nx}, {ny}) for ({want_x}, {want_y})");
        assert!(h.unsaved(name).contains(&"pos"));
    }
    // (Moving a card focused it; the terminal is focused again.)
    h.click("one");
    assert_eq!(h.focused().as_deref(), Some("one"));
    h.fit_all();
    assert_all_visible(&mut h);

    // Step 2: the close-up: at full size, the focused terminal on screen.
    h.update(|v, _| {
        let n = &v.nodes[v.nodes.iter().position(|n| v.term_name(n).as_deref() == Some("one")).expect("one")];
        v.camera = crate::canvas::Camera { pos: point(n.pos.x - 330., n.pos.y - 60.), zoom: 1.0 };
    });
    let (vw, vh, left, cam) = h.read(|v| (v.last_viewport.0, v.last_viewport.1, v.sidebar_width(), v.camera));
    let (x, y, w, hh) = h.rect("one");
    let (a, b) = (cam.world_to_screen(point(x, y)), cam.world_to_screen(point(x + w, y + hh)));
    assert_eq!(cam.zoom, 1.0);
    assert!(a.x >= left && a.y >= 0. && b.x <= vw && b.y <= vh, "the terminal fits the view at full size: {a:?} {b:?}");
    assert_eq!(h.focused().as_deref(), Some("one"));
}

/// The node menu: rename a terminal, move it into a workspace, and close
/// it: ⌘W on a running program asks (its menu opens with Close armed), a
/// held ⌘W doesn't close, ⌘W again closes; a plain shell at its prompt
/// closes at once.
#[gpui::test]
fn the_nodemenu_scene(cx: &mut TestAppContext) {
    let scene = Scene::new().workspace("Inbox", (1400., 0., 700., 500.), None).terminal(term("first").at(0., 0.).running("less")).terminal(term("shell").at(0., 700.).at_prompt());
    let mut h = Harness::new(cx, scene);
    h.fit_all();

    // Step 1: a workspace made with the view elsewhere: one write, around
    // nothing.
    h.update(|v, cx| {
        v.camera.pos = point(1400., 0.);
        v.create_workspace("Inbox".into(), cx);
    });
    let made = h.take_unsent();
    assert!(matches!(&made[..], [Unsent::Workspace { name, members, .. }] if name == "Inbox" && members.is_empty()), "{made:?}");
    h.fit_all();

    // Step 2: the menu on the focused terminal: Rename, Text size, Refit, Close,
    // the cursor on the first.
    h.click("first");
    h.update(|v, _| {
        let id = v.focused_node.expect("first is focused");
        v.toggle_node_menu(id);
    });
    let (rows, cursor) = h.read(|v| v.menu_titles()).expect("the menu is open");
    let labels: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(labels, vec!["Rename…", "Text size", "Refit (redraw at its size)", "Close"]);
    assert_eq!(cursor, 0);

    // Steps 3–4: Enter asks for a name, with the one it has; cleared and
    // typed over; Enter sets it (the write says so), and the menu is gone.
    h.keys("enter");
    assert_eq!(h.read(|v| v.rename_text()), Some("first".to_string()));
    h.keys("cmd-backspace");
    // A padded name, too long: it is written trimmed and cut at 64 characters.
    let typed = format!("  {}  ", "a".repeat(70));
    h.type_text(&typed);
    assert_eq!(h.read(|v| v.rename_text()), Some(typed.clone()), "the line holds what was typed");
    h.keys("enter");
    assert!(h.read(|v| v.node_menu.is_none()));
    let unsent = h.take_unsent();
    let api = "a".repeat(64);
    assert!(matches!(&unsent[..], [Unsent::RenameTerminal { addr, name }] if addr.id == "t-first" && *name == api), "{unsent:?}");
    // The core's answer is the record's new labels: the canvas names it.
    h.update(|v, _| {
        let a = v.records.keys().find(|a| a.id == "t-first").cloned().expect("a record");
        v.records.get_mut(&a).expect("a record").labels.insert("bg.name".into(), api.clone());
    });
    h.id(&api);

    // Steps 5–6: ⌘K "Move focused node to workspace": the workspaces, and
    // "No workspace" ticked (it is in none); up, Enter: moved into Inbox.
    palette(&mut h, "move focused", "Move focused node to workspace");
    let (rows, cursor) = h.read(|v| v.menu_titles()).expect("the move menu is open");
    assert_eq!(rows, vec![("Inbox".to_string(), String::new()), ("No workspace".to_string(), "✓".to_string())]);
    assert_eq!(cursor, 1, "on the ticked row");
    h.keys("up enter");
    let unsent = h.take_unsent();
    assert!(matches!(&unsent[..], [Unsent::MoveToWorkspace { node, target }] if node.key().ends_with("t-first") && target.id == "r-Inbox"), "{unsent:?}");
    assert!(h.status().contains("Still reading"), "not sent: {}", h.status());

    // Moving it into where it already is (it is in no workspace: "No workspace", which the
    // ticked row is) writes nothing and says so. Without the shim's `already_in_region` guard it would record a move.
    palette(&mut h, "move focused", "Move focused node to workspace");
    h.keys("enter");
    assert!(h.take_unsent().is_empty(), "already there: nothing recorded");

    // Step 8: ⌘W on the running program: it asks, with Close armed.
    h.click(&api);
    h.update(|v, cx| v.close_key(false, cx));
    let (rows, cursor) = h.read(|v| v.menu_titles()).expect("the menu opened");
    assert_eq!(rows[cursor].0, "Click again to close");
    assert!(h.status().starts_with("Closing ends the program running in this terminal"), "{}", h.status());
    assert!(h.take_unsent().is_empty(), "nothing closed yet");

    // Step 9: a held ⌘W (a key repeat) never confirms; a second one does.
    let w = gpui::Keystroke { key: "w".into(), key_char: Some("w".into()), modifiers: gpui::Modifiers { platform: true, ..Default::default() } };
    h.update(|v, cx| v.handle_menu_key(&w, true, cx));
    assert!(h.read(|v| v.node_menu.is_some()), "still asking");
    assert!(h.take_unsent().is_empty(), "a held ⌘W closed nothing");
    h.keys("cmd-w");
    assert!(h.read(|v| v.node_menu.is_none()));
    let unsent = h.take_unsent();
    assert!(matches!(&unsent[..], [Unsent::Close(a)] if a.id == "t-first"), "{unsent:?}");
    assert!(h.status().contains("Closed"), "{}", h.status());

    // Steps 10–11: a plain shell at its prompt: ⌘W closes it at once, no menu.
    h.click("shell");
    h.update(|v, cx| v.close_key(false, cx));
    assert!(h.read(|v| v.node_menu.is_none()), "no question");
    let unsent = h.take_unsent();
    assert!(matches!(&unsent[..], [Unsent::Close(a)] if a.id == "t-shell"), "{unsent:?}");
}

/// Cards typed into where they are: a todo's items added, changed and
/// taken out; a blocked card's text; a lasso that only brushes panes.
#[gpui::test]
fn the_cards2_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().terminal(term("t").at(-650., -150.).grid(80, 24)));
    h.fit_all();

    // Step 1: ⌘K "Create todo card", Enter for no items: the write is a
    // blue card with no text, not pinned.
    palette(&mut h, "todo", "Create todo card");
    assert_eq!(h.read(|v| v.palette.as_ref().and_then(|p| p.ask_line().map(|(q, _)| q))), Some("Items, separated by ;"));
    h.keys("enter");
    let unsent = h.take_unsent();
    assert_eq!(unsent, vec![Unsent::NewCard { color: "blue".into(), text: String::new(), pinned_to: None, then: Some(Editing::NewItem) }]);
    // The core makes it, and the view starts typing into it, in the mode
    // the app chose (recorded with the write).
    let then = match &unsent[..] {
        [Unsent::NewCard { then: Some(e), .. }] => *e,
        _ => panic!("the todo opens in a mode: {unsent:?}"),
    };
    let c = h.made_card(todo("").at(-200., 300.));
    h.update(|v, cx| {
        v.edit_when_made(c.clone(), then);
        v.start_pending_edit(cx);
    });
    let id = h.read(|v| v.nodes.iter().find(|n| n.card.as_ref() == Some(&c)).expect("the card").id);
    assert_eq!(h.read(|v| v.card_edit.as_ref().map(|e| (e.node, e.what))), Some((id, Editing::NewItem)));

    // Step 2: three items typed, Enter after each (each opens the next),
    // and "ship i" not finished.
    for item in ["write the handler", "tests", "docs"] {
        h.type_text(item);
        h.keys("enter");
    }
    h.type_text("ship i");
    assert_eq!(h.read(|v| v.card_edit.as_ref().map(|e| e.text.clone())), Some("ship i".to_string()));
    // The core takes them: three items, in the order typed.
    assert_eq!(says(&h.confirm_cards()), vec!["1: add write the handler", "1: add tests", "1: add docs"]);
    assert_eq!(body(&mut h, "[ ] write"), "[ ] write the handler\n[ ] tests\n[ ] docs");

    // Step 3: Esc leaves the unfinished item, writing nothing.
    h.keys("escape");
    assert!(h.read(|v| v.card_edit.is_none()));
    assert!(h.status().starts_with("Done adding items"), "{}", h.status());
    assert!(h.take_unsent().is_empty());

    // Step 3 (cont.): item 1's words changed ("tests" becomes "unit tests"):
    // typing begins with what it says now.
    h.update(|v, cx| v.edit_card(id, Editing::Item(1), cx));
    assert_eq!(h.read(|v| v.card_edit.as_ref().map(|e| e.text.clone())), Some("tests".to_string()));
    for _ in 0..5 {
        h.keys("backspace");
    }
    h.type_text("unit tests");
    assert_eq!(h.read(|v| v.card_edit.as_ref().map(|e| e.text.clone())), Some("unit tests".to_string()));

    // Step 4: Enter saves it; item 2 taken out (gone at once, and written).
    h.keys("enter");
    h.update(|v, cx| v.remove_todo_item(id, 2, cx));
    assert_eq!(body(&mut h, "[ ] write"), "[ ] write the handler\n[ ] tests", "item 2 is gone from the card at once");
    assert_eq!(says(&h.confirm_cards()), vec!["1: tests -> unit tests", "1: take out docs"]);
    assert_eq!(body(&mut h, "[ ] write"), "[ ] write the handler\n[ ] unit tests");

    // Step 5: blocked by ⌘K (⌘B needs the core): a red card pinned to the
    // focused terminal, with the stand-in text; the core makes it and the
    // view starts typing into it with nothing typed.
    h.click("t");
    palette(&mut h, "blocked", "Create blocked card on focused node");
    h.keys("enter");
    let unsent = h.take_unsent();
    let [Unsent::NewCard { color, text, pinned_to: Some(a), then }] = &unsent[..] else { panic!("one pinned red card: {unsent:?}") };
    assert_eq!((color.as_str(), text.as_str(), a.id.as_str()), ("red", crate::canvas::hosts::BLOCKED_STAND_IN, "t-t"));
    assert_eq!(*then, Some(Editing::Body), "a blocked card opens on its text");
    let then = then.expect("a mode");
    let red = h.made_card(blocked(crate::canvas::hosts::BLOCKED_STAND_IN).pinned_to("t", 424., -76.));
    h.update(|v, cx| {
        v.edit_when_made(red.clone(), then);
        v.start_pending_edit(cx);
    });
    assert_eq!(h.read(|v| v.card_edit.as_ref().map(|e| (e.what, e.text.clone()))), Some((Editing::Body, String::new())));

    // Steps 6–7: its reason typed; Enter saves it (shown at once, written).
    h.type_text("waiting on the schema PR");
    assert_eq!(h.read(|v| v.card_edit.as_ref().map(|e| e.text.clone())), Some("waiting on the schema PR".to_string()));
    h.keys("enter");
    assert_eq!(body(&mut h, "waiting on"), "waiting on the schema PR");
    assert_eq!(says(&h.confirm_cards()), vec![format!("{}: Text(\"waiting on the schema PR\")", red.n)]);
    let title = h.read(|v| v.nodes.iter().find(|n| n.card.as_ref() == Some(&red)).map(|n| n.title.clone()));
    assert_eq!(title.as_deref(), Some("Blocked"));

    // Steps 8–9: a lasso stroke across the middle of the unpinned nodes,
    // never closed: it picks each one it crosses, not the pinned card.
    h.update(|v, _| {
        v.show_minimap = false;
        v.clear_selection();
    });
    h.fit_all();
    let spans: Vec<(f32, f32, f32)> =
        h.read(|v| v.nodes.iter().filter(|n| n.pin.is_none()).map(|n| (n.pos.x, n.pos.x + n.shown_size().width, n.pos.y + n.shown_size().height / 2.)).collect());
    assert_eq!(spans.len(), 2, "the terminal and the todo");
    let (x0, x1) = spans.iter().fold((f32::MAX, f32::MIN), |(a, b), &(l, r, _)| (a.min(l), b.max(r)));
    let ymid = spans.iter().map(|s| s.2).sum::<f32>() / spans.len() as f32;
    let mut stroke: Vec<(f32, f32)> = (0..=30).map(|k| k as f32 / 30.).map(|t| (x0 - 40. + (x1 - x0 + 80.) * t, ymid + (t * 9.).sin() * 120.)).collect();
    // The stroke also goes through the middle of the pinned card, so the
    // lasso has it as a candidate and must leave it out.
    let pinned =
        h.read(|v| v.nodes.iter().find(|n| n.pin.is_some()).map(|n| (n.pos.x + n.shown_size().width / 2., n.pos.y + n.shown_size().height / 2.))).expect("the pinned card");
    stroke.insert(15, pinned);
    h.drag_world(&stroke, Modifiers::alt());
    assert!(h.read(|v| v.drag.is_none()), "the stroke is over");
    let picked = h.read(|v| v.nodes.iter().filter(|n| v.selected.contains(&n.id)).map(|n| (v.term_name(n), n.pin.is_some())).collect::<Vec<_>>());
    assert_eq!(picked.len(), 2, "{picked:?}");
    assert!(picked.iter().any(|p| p.0.as_deref() == Some("t")) && picked.iter().all(|p| !p.1), "the terminal and the todo, not the pinned card: {picked:?}");
}

/// Text size on cards: a note, a todo and a blocked card pinned to a
/// terminal, at the default size, smaller (⌘−), larger (⌘=, and the todo by
/// its menu), then one size each; and the documents read again.
#[gpui::test]
fn the_cardtext_scene(cx: &mut TestAppContext) {
    const NOTE: &str = "Ask about the rollout window";
    const TODO: &str = "[ ] wire the index";
    const RED: &str = "waiting on the schema PR";
    let scene = Scene::new()
        .terminal(term("t").at(-700., -100.).grid(80, 24))
        .card(card("Ask about the rollout window before Friday, and who signs off").at(-4., -100.))
        .card(todo("[ ] wire the index\n[x] name rules\n[ ] tests for the new path").at(236., -100.))
        .card(blocked("waiting on the schema PR from the billing team").pinned_to("t", 424., -76.));
    let mut h = Harness::new(cx, scene);
    h.update(|v, _| {
        v.show_sidebar = false;
        v.show_minimap = false;
    });
    h.fit_all();
    let all = [NOTE, TODO, RED];
    let base = crate::terminal::base_font_size();
    let height = |h: &mut Harness, n: &str| h.rect(n).3;
    // Each write lands before the next key, as it does with the core (what
    // a save writes is what differs from the documents).
    let press = |h: &mut Harness, keys: &str| {
        h.keys(keys);
        h.confirm_cards()
    };

    // Steps 0–2: all three at the configured size, nothing to save.
    let tall: Vec<f32> = all.iter().map(|n| height(&mut h, n)).collect();
    for n in all {
        assert_eq!(font(&mut h, n), None, "{n}");
        assert!(h.unsaved(n).is_empty(), "{n}");
    }

    // Step 3: ⌘− three times on each: smaller, each step written, none
    // taller than before.
    for n in all {
        h.click_header(n, Modifiers::default());
        let mut wrote = Vec::new();
        for _ in 0..3 {
            h.keys("cmd--");
            assert_eq!(h.unsaved(n), vec!["font"], "{n}: each step is to be saved");
            wrote.extend(says(&h.confirm_cards()));
        }
        assert_eq!(font(&mut h, n), Some(10.), "{n} three steps down from {base}");
        assert_eq!(wrote.len(), 3, "{wrote:?}");
    }
    for (n, was) in all.iter().zip(&tall) {
        assert!(height(&mut h, n) <= *was + 0.5, "{n} is no taller: {} for {was}", height(&mut h, n));
        assert!(h.unsaved(n).is_empty());
    }

    // Step 4: the note and the blocked card back to the configured size
    // and seven steps up: 24 pt. The todo by its menu: ⋯, Text size, then
    // Bigger ten times from 10 pt, to 24 pt too.
    for n in [NOTE, RED] {
        h.click_header(n, Modifiers::default());
        press(&mut h, "cmd-0");
        assert_eq!(font(&mut h, n), None, "{n} is back to the configured size");
        for _ in 0..7 {
            press(&mut h, "cmd-=");
        }
        assert_eq!(font(&mut h, n), Some(24.), "{n}");
    }
    h.click_header(TODO, Modifiers::default());
    let todo_id = h.id(TODO);
    h.update(|v, _| v.toggle_node_menu(todo_id));
    let (rows, _) = h.read(|v| v.menu_titles()).expect("the todo's menu");
    let k = rows.iter().position(|r| r.0 == "Text size").expect("a Text size row");
    for _ in 0..k {
        h.keys("down");
    }
    h.keys("right");
    let (rows, _) = h.read(|v| v.menu_titles()).expect("the text size steps");
    assert_eq!(rows.iter().map(|r| r.0.as_str()).take(2).collect::<Vec<_>>(), vec!["Bigger", "Smaller"]);
    for _ in 0..10 {
        press(&mut h, "enter");
    }
    assert!(h.read(|v| v.node_menu.is_some()), "the menu stays open to step again");
    assert_eq!(font(&mut h, TODO), Some(24.));
    for (n, was) in all.iter().zip(&tall) {
        assert!(height(&mut h, n) > *was, "{n} grew to show its text");
    }

    // Step 5: Esc leaves the steps, Esc again the menu; all three stay large.
    h.keys("escape");
    assert!(h.read(|v| v.node_menu.is_some()));
    h.keys("escape");
    assert!(h.read(|v| v.node_menu.is_none()));
    for n in all {
        assert_eq!(font(&mut h, n), Some(24.), "{n}");
    }

    // Step 6: one each: the note small, the todo back to the configured
    // size, the blocked card large.
    h.click_header(NOTE, Modifiers::default());
    press(&mut h, "cmd-0");
    for _ in 0..3 {
        press(&mut h, "cmd--");
    }
    h.click_header(TODO, Modifiers::default());
    press(&mut h, "cmd-0");
    assert_eq!((font(&mut h, NOTE), font(&mut h, TODO), font(&mut h, RED)), (Some(10.), None, Some(24.)));

    // Step 7 (and `cardtext2`, the next start): the writes go to the
    // documents and the view reads them again: what the documents say is
    // what is drawn, and no card was given a size it only grew to.
    h.confirm_cards();
    assert_eq!((font(&mut h, NOTE), font(&mut h, TODO), font(&mut h, RED)), (Some(10.), None, Some(24.)), "read again");
    type Doc = (u64, Option<f64>, Option<f64>, Option<f64>);
    let docs: Vec<Doc> = h.read(|v| {
        let cards = v.card_data.get(&battleground_hcclient::Machine::Local).cloned().unwrap_or_default();
        cards.iter().map(|c| (c.card.n, c.data.font, c.data.w, c.data.h)).collect()
    });
    assert_eq!(docs, vec![(1, Some(10.), None, None), (2, None, None, None), (3, Some(24.), None, None)]);
    for n in all {
        assert!(h.unsaved(n).is_empty(), "{n} has nothing left to save");
    }
}

/// The card step of `tools`: a card minimized and shown again (⌘M).
#[gpui::test]
fn the_tools_card_step(cx: &mut TestAppContext) {
    let note = "a note to fold";
    let mut h = Harness::new(cx, Scene::new().terminal(term("t").at(0., 0.)).card(card(note).at(800., 0.)));
    h.fit_all();
    let open = h.rect(note);
    h.click_header(note, Modifiers::default());
    h.keys("cmd-m");
    let folded = h.rect(note);
    assert!(folded.3 < open.3 && folded.2 == open.2, "only its header shows: {open:?} {folded:?}");
    assert_eq!(h.unsaved(note), vec!["min"]);
    assert_eq!(says(&h.confirm_cards()), vec!["1: Min(true)"]);
    assert_eq!(h.rect(note), folded, "the documents agree: it stays folded");
    h.keys("cmd-m");
    assert_eq!(h.rect(note), open);
    assert_eq!(says(&h.confirm_cards()), vec!["1: Min(false)"]);
    assert!(h.unsaved(note).is_empty());
}

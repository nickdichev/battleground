//! The canvas model's tests: unit tests of each operation and of the view,
//! then property tests (`proptest`) of the four promises: every node in at
//! most one region, applying twice equals once, what a newer client wrote
//! survives, and three copies with any delivery converge to one canvas.

use super::*;
use crate::canvas::{RegionSrc, build};
use crate::keys::{Cores, test_machine};
use battleground_hcclient::{Link, Machine};
use loro::{ExportMode, VersionVector};
use proptest::prelude::*;
use serde_json::{Value, json};

const L: &str = "11111111111111111111111111111111";
const B: &str = "22222222222222222222222222222222";

fn doc(peer: u64) -> LoroDoc {
    let d = LoroDoc::new();
    d.set_peer_id(peer).expect("a fresh document takes a peer id");
    d
}

fn cores() -> Cores {
    Cores::new(L, [test_machine("box", B)])
}

fn term(addr: Addr) -> TerminalInfo {
    TerminalInfo {
        addr,
        name: None,
        labels: BTreeMap::from([("bg".to_string(), "1".to_string())]),
        argv: vec![],
        cwd: String::new(),
        state: "live".into(),
        cols: 80,
        rows: 24,
        pid: Some(1),
        title: String::new(),
        status: None,
        status_ms: None,
        foreground: None,
        exit_code: None,
        signal: None,
        reason: None,
        keep: false,
        created_ms: 0,
        finished_ms: None,
        parent: None,
        die_with_parent: false,
        turn: 0,
        reported: false,
        raw: Value::Null,
    }
}

fn terms() -> Vec<TerminalInfo> {
    vec![term(Addr::local("t1")), term(Addr::local("t2")), term(Addr::on(Machine::named("box"), "t3"))]
}

fn view(d: &LoroDoc) -> Canvas {
    let ts = terms();
    let snap = Snapshot { cores: cores(), regions: vec![], terminals: ts.iter().collect(), cards: BTreeMap::new() };
    canvas(&read(d), &snap)
}

fn t(core: &str, id: &str) -> NodeRef {
    NodeRef::terminal(core, id)
}

fn project(name: &str) -> NewRegion {
    NewRegion { name: name.into(), meta: canvas::project_meta(), ..NewRegion::default() }
}

fn workspace(name: &str, project: Option<&str>, rect: (f64, f64, f64, f64)) -> NewRegion {
    let meta = project.map(|p| BTreeMap::from([(META_PROJECT.to_string(), p.to_string())])).unwrap_or_default();
    NewRegion { name: name.into(), rect, meta, ..NewRegion::default() }
}

fn key(id: &str) -> RegionKey {
    RegionKey::new(Machine::Local, id)
}

/// Where a node shows: its region's id (`home` for the Inbox) and spot.
fn at(c: &Canvas, n: &NodeRef) -> Option<(String, Option<(f64, f64)>)> {
    let v = c.node(n)?;
    Some((v.region.as_ref().map_or("unplaced".into(), |r| r.id.clone()), v.pos))
}

// ----- unit tests -----

#[test]
fn a_project_and_its_workspace_as_todays_canvas() {
    let d = doc(1);
    let mut p = project("alpha");
    p.by = Some("t9".into());
    p.color = Some("#aabbcc".into());
    p.meta.insert("note".into(), "x".into());
    assert_eq!(create_region(&d, "pppppppp", "op1", &p, L, 10), Ok(Created::Ours));
    assert_eq!(create_region(&d, "aaaaaaaa", "op2", &workspace("in alpha", Some("pppppppp"), (100.0, 50.0, 400.0, 300.0)), B, 20), Ok(Created::Ours));
    assert_eq!(create_region(&d, "bbbbbbbb", "op3", &workspace("loose", None, (0.0, 0.0, 10.0, 10.0)), "9".repeat(32).as_str(), 5), Ok(Created::Ours));
    let c = view(&d);
    // Home first, then by creation; every one shown, whatever core made it.
    assert_eq!(c.regions.iter().map(|r| r.key.id.as_str()).collect::<Vec<_>>(), ["home", "bbbbbbbb", "pppppppp", "aaaaaaaa"]);
    let alpha = c.region(&key("pppppppp")).expect("the project");
    assert!(alpha.is_project());
    // Its frame is what it was made with (only listed: its nodes are absolute).
    assert_eq!((alpha.name.as_str(), alpha.color.as_deref(), alpha.rect, alpha.ms), ("alpha", Some("#aabbcc"), Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }, 10));
    assert_eq!(alpha.meta, BTreeMap::from([("kind".to_string(), "project".to_string()), ("note".to_string(), "x".to_string())]));
    assert_eq!(alpha.created_by.as_deref(), Some("t9"));
    // A workspace made on box: this computer's key (it is in every copy), writable.
    let w = c.region(&key("aaaaaaaa")).expect("the workspace");
    assert_eq!((w.rect, w.access.clone()), (Rect { x: 100.0, y: 50.0, w: 400.0, h: 300.0 }, Access::Write));
    assert_eq!(c.project_of(&key("aaaaaaaa")), Some(key("pppppppp")));
    // Made on a core that is no machine here: shown too, the same.
    assert_eq!(c.region(&key("bbbbbbbb")).map(|r| r.access.clone()), Some(Access::Write));
}

#[test]
fn create_is_idempotent_and_refuses_taken_ids_and_names() {
    let d = doc(1);
    let p = project("alpha");
    assert_eq!(create_region(&d, "pppppppp", "op1", &p, L, 1), Ok(Created::Ours));
    let vv = d.oplog_vv();
    assert_eq!(create_region(&d, "pppppppp", "op1", &p, L, 2), Ok(Created::Ours), "a retry of our own");
    assert_eq!(d.oplog_vv(), vv, "and nothing written");
    assert_eq!(create_region(&d, "pppppppp", "other", &project("beta"), L, 2), Ok(Created::Taken));
    assert_eq!(create_region(&d, "qqqqqqqq", "op2", &workspace("alpha", None, (0.0, 0.0, 1.0, 1.0)), L, 2), Err(Error::NameTaken));
    assert_eq!(delete_region(&d, "pppppppp", 3), Ok(()));
    assert_eq!(create_region(&d, "pppppppp", "op1", &p, L, 4), Ok(Created::Ours), "our own, deleted since: a retry makes no second region");
    assert_eq!(create_region(&d, "pppppppp", "other", &p, L, 4), Ok(Created::Taken), "deleted, and not ours");
    assert_eq!(create_region(&d, "qqqqqqqq", "op2", &project("alpha"), L, 5), Ok(Created::Ours), "a deleted one's name is free");
    for (id, new) in [("home", project("x")), ("BAD", project("x")), ("rrrrrrrr", project("")), ("rrrrrrrr", NewRegion { color: Some("red".into()), ..project("x") })] {
        assert!(matches!(create_region(&d, id, "op", &new, L, 6), Err(Error::Invalid(_))), "{id} {new:?}");
    }
    let nan = workspace("nan", None, (f64::NAN, 0.0, 1.0, 1.0));
    assert!(matches!(create_region(&d, "rrrrrrrr", "op", &nan, L, 6), Err(Error::Invalid(_))));
    d.commit();
    assert!(!read(&d).regions.contains_key("rrrrrrrr"), "a refused create writes nothing");
}

#[test]
fn region_changes() {
    let d = doc(1);
    create_region(&d, "pppppppp", "o", &project("alpha"), L, 1).unwrap();
    // A project's frame is listed, not used to place: the import copies it.
    set(&d.get_map(PROJECTS), "pppppppp/rect", rect_value(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 })).unwrap();
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", Some("pppppppp"), (100.0, 100.0, 500.0, 500.0)), L, 2).unwrap();
    create_region(&d, "bbbbbbbb", "o", &workspace("other", None, (0.0, 0.0, 5.0, 5.0)), L, 3).unwrap();
    let n = t(L, "t1");
    place(&d, &n, Some("aaaaaaaa"), Some((150.0, 160.0)), None, 5).unwrap();
    assert_eq!(update_region(&d, "aaaaaaaa", &RegionChange::Name("other".into())), Err(Error::NameTaken));
    update_region(&d, "aaaaaaaa", &RegionChange::Name("renamed".into())).unwrap();
    assert!(matches!(update_region(&d, "aaaaaaaa", &RegionChange::Color("blue".into())), Err(Error::Invalid(_))));
    update_region(&d, "aaaaaaaa", &RegionChange::Color("#010203".into())).unwrap();
    // Rect: members come along.
    update_region(&d, "aaaaaaaa", &RegionChange::Rect { x: 200.0, y: 100.0, w: 500.0, h: 500.0 }).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("aaaaaaaa".into(), Some((250.0, 160.0)))));
    // Frame: members stay where they are, by one write (the rect keeps the
    // origin); again is nothing.
    let before = read(&d).place;
    update_region(&d, "aaaaaaaa", &RegionChange::Frame { x: 0.0, y: 0.0, w: 900.0, h: 900.0 }).unwrap();
    assert_eq!(read(&d).place, before);
    assert_eq!(read(&d).regions["aaaaaaaa"].origin, Some((200.0, 100.0)));
    assert_eq!(at(&view(&d), &n), Some(("aaaaaaaa".into(), Some((250.0, 160.0)))));
    let vv = d.oplog_vv();
    update_region(&d, "aaaaaaaa", &RegionChange::Frame { x: 0.0, y: 0.0, w: 900.0, h: 900.0 }).unwrap();
    assert_eq!(d.oplog_vv(), vv);
    // Meta: `project` is the workspace's project; `kind` can't change.
    update_region(&d, "aaaaaaaa", &RegionChange::Meta("note".into(), Some("n".into()))).unwrap();
    update_region(&d, "aaaaaaaa", &RegionChange::Meta(META_PROJECT.into(), None)).unwrap();
    let c = view(&d);
    let w = c.region(&key("aaaaaaaa")).unwrap();
    assert_eq!((w.name.as_str(), w.color.as_deref()), ("renamed", Some("#010203")));
    assert_eq!(w.meta, BTreeMap::from([("note".to_string(), "n".to_string())]));
    assert_eq!(c.project_of(&key("aaaaaaaa")), None);
    update_region(&d, "aaaaaaaa", &RegionChange::Meta(META_PROJECT.into(), Some("alpha".into()))).unwrap();
    assert_eq!(view(&d).project_of(&key("aaaaaaaa")), Some(key("pppppppp")), "by name, as today");
    assert!(matches!(update_region(&d, "aaaaaaaa", &RegionChange::Meta(META_KIND.into(), Some("project".into()))), Err(Error::Invalid(_))));
    assert!(matches!(update_region(&d, "pppppppp", &RegionChange::Rect { x: 1.0, y: 1.0, w: 1.0, h: 1.0 }), Err(Error::Invalid(_))));
    assert!(matches!(update_region(&d, "home", &RegionChange::Color("#000000".into())), Err(Error::Invalid(_))));
    assert!(matches!(update_region(&d, "zzzzzzzz", &RegionChange::Name("z".into())), Err(Error::NotFound { .. })));
    delete_region(&d, "bbbbbbbb", 9).unwrap();
    assert_eq!(update_region(&d, "bbbbbbbb", &RegionChange::Name("z".into())), Err(Error::RegionDeleted));
}

#[test]
fn a_move_is_one_write_and_a_node_is_in_one_region() {
    let d = doc(1);
    create_region(&d, "pppppppp", "o", &project("alpha"), L, 1).unwrap();
    // A project's frame is listed, not used to place: the import copies it.
    set(&d.get_map(PROJECTS), "pppppppp/rect", rect_value(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 })).unwrap();
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", Some("pppppppp"), (100.0, 100.0, 500.0, 500.0)), L, 2).unwrap();
    let n = t(L, "t1");
    place(&d, &n, Some("aaaaaaaa"), Some((150.0, 160.0)), Some("claude · mac"), 10).unwrap();
    let c = view(&d);
    assert_eq!(at(&c, &n), Some(("aaaaaaaa".into(), Some((150.0, 160.0)))));
    let v = c.node(&n).unwrap();
    assert_eq!((v.placed, v.label.as_deref()), (10, Some("claude · mac")));
    assert_eq!(read(&d).place[&n.key()], Some(Place { r: Some("aaaaaaaa".into()), pos: Some((50.0, 60.0)), at: 10, home: None }), "relative to its region");
    // Again: nothing.
    let vv = d.oplog_vv();
    place(&d, &n, Some("aaaaaaaa"), Some((150.0, 160.0)), Some("claude · mac"), 10).unwrap();
    assert_eq!(d.oplog_vv(), vv);
    // Into the project (absolute), then the Inbox, then automatic.
    place(&d, &n, Some("pppppppp"), Some((7.0, 8.0)), None, 11).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("pppppppp".into(), Some((7.0, 8.0)))));
    place(&d, &n, None, Some((1.0, 2.0)), None, 12).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("home".into(), Some((1.0, 2.0)))));
    place(&d, &n, Some("aaaaaaaa"), None, None, 13).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("aaaaaaaa".into(), None)));
    let c = view(&d);
    assert_eq!(c.regions.iter().flat_map(|r| &r.nodes).chain(&c.unplaced).filter(|v| v.r == n).count(), 1);
    // A box terminal in the Inbox shows in box's home.
    let b = t(B, "t3");
    place(&d, &b, None, Some((3.0, 3.0)), None, 14).unwrap();
    assert_eq!(view(&d).node(&b).unwrap().region, Some(RegionKey::home(Machine::named("box"))));
    // Into a deleted or unknown region: refused, nothing written.
    delete_region(&d, "aaaaaaaa", 20).unwrap();
    assert_eq!(place(&d, &n, Some("aaaaaaaa"), None, None, 30), Err(Error::RegionDeleted));
    assert!(matches!(place(&d, &n, Some("zzzzzzzz"), None, None, 30), Err(Error::NotFound { .. })));
    assert!(matches!(place(&d, &n, None, Some((f64::NAN, 1.0)), None, 30), Err(Error::Invalid(_))));
    // An unknown kind: a placeholder at its spot, no label written.
    let u = NodeRef::parse("unit/9");
    place(&d, &u, Some("pppppppp"), Some((4.0, 5.0)), Some("nope"), 31).unwrap();
    let v = view(&d).node(&u).cloned().unwrap();
    assert_eq!((v.what, v.pos, v.label), (NodeWhat::Placeholder(Why::UnknownKind), Some((4.0, 5.0)), None));
}

#[test]
fn child_placement_is_automatic_and_only_when_absent() {
    let d = doc(1);
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", None, (100.0, 100.0, 500.0, 500.0)), L, 2).unwrap();
    let n = t(L, "t2");
    place_if_absent(&d, &n, Some("aaaaaaaa"), Some("child · mac")).unwrap();
    let v = view(&d).node(&n).cloned().unwrap();
    assert_eq!((v.region, v.pos, v.placed, v.label.as_deref()), (Some(key("aaaaaaaa")), None, 0, Some("child · mac")));
    let vv = d.oplog_vv();
    place_if_absent(&d, &n, None, Some("other")).unwrap();
    assert_eq!(d.oplog_vv(), vv, "it has a place already");
    assert_eq!(place_if_absent(&d, &t(L, "t1"), Some("zzzzzzzz"), None), Err(Error::NotFound { what: "region zzzzzzzz".into() }));
}

/// (S5) A workspace grown around its members (`Frame`) keeps them by
/// moving its corner, not its origin; a move of the box (`Rect`) after it
/// takes them along; each is one write of the `rect`.
#[test]
fn frame_then_move_keeps_then_carries_the_members() {
    let d = doc(1);
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", None, (100.0, 100.0, 500.0, 500.0)), L, 1).unwrap();
    let n = t(L, "t1");
    place(&d, &n, Some("aaaaaaaa"), Some((150.0, 160.0)), None, 2).unwrap();
    update_region(&d, "aaaaaaaa", &RegionChange::Frame { x: 50.0, y: 60.0, w: 600.0, h: 600.0 }).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("aaaaaaaa".into(), Some((150.0, 160.0)))));
    let w = view(&d).region(&key("aaaaaaaa")).unwrap().rect;
    assert_eq!((w.x, w.y), (50.0, 60.0), "the frame is listed where it is");
    update_region(&d, "aaaaaaaa", &RegionChange::Rect { x: 150.0, y: 60.0, w: 600.0, h: 600.0 }).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("aaaaaaaa".into(), Some((250.0, 160.0)))));
    let vv = d.oplog_vv();
    update_region(&d, "aaaaaaaa", &RegionChange::Rect { x: 150.0, y: 60.0, w: 600.0, h: 600.0 }).unwrap();
    assert_eq!(d.oplog_vv(), vv, "again: nothing");
    // Back to its corner: the origin goes from the value.
    update_region(&d, "aaaaaaaa", &RegionChange::Frame { x: 200.0, y: 100.0, w: 600.0, h: 600.0 }).unwrap();
    assert_eq!(read(&d).regions["aaaaaaaa"].origin, None);
    assert_eq!(at(&view(&d), &n), Some(("aaaaaaaa".into(), Some((250.0, 160.0)))));
}

/// (S5) A node in a deleted workspace reads as the Inbox at its spot: a
/// layout change leaves its placement alone, a new spot makes it an Inbox
/// one; taking it out of "home" (where it shows) unplaces it, out of the
/// deleted workspace does nothing.
#[test]
fn a_node_in_a_deleted_workspace_is_in_the_inbox() {
    let d = doc(1);
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", None, (100.0, 100.0, 500.0, 500.0)), L, 1).unwrap();
    let n = t(L, "t1");
    place(&d, &n, Some("aaaaaaaa"), Some((150.0, 160.0)), None, 2).unwrap();
    delete_region(&d, "aaaaaaaa", 3).unwrap();
    let before = read(&d).place[&n.key()].clone();
    set_layout(&d, &n, &[LayoutChange::Size { cols: 90, rows: 30 }], None, 4).unwrap();
    assert_eq!(read(&d).place[&n.key()], before, "a size alone: its placement stays");
    assert_eq!(at(&view(&d), &n), Some(("home".into(), Some((150.0, 160.0)))));
    unplace_from(&d, &n, Some("aaaaaaaa")).unwrap();
    assert!(view(&d).node(&n).is_some_and(|v| v.region.is_some()), "not shown there: nothing");
    set_layout(&d, &n, &[LayoutChange::Pos { x: 7.0, y: 8.0 }], None, 5).unwrap();
    assert_eq!(read(&d).place[&n.key()], Some(Place { r: None, pos: Some((7.0, 8.0)), at: 2, home: None }));
    unplace_from(&d, &n, None).unwrap();
    assert!(!read(&d).place.contains_key(&n.key()), "shown in the Inbox: taken out");
}

#[test]
fn delete_sends_members_to_the_inbox_where_they_are() {
    let d = doc(1);
    create_region(&d, "pppppppp", "o", &project("alpha"), L, 1).unwrap();
    // A project's frame is listed, not used to place: the import copies it.
    set(&d.get_map(PROJECTS), "pppppppp/rect", rect_value(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 })).unwrap();
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", Some("pppppppp"), (100.0, 100.0, 500.0, 500.0)), L, 2).unwrap();
    let (n1, n2, n3) = (t(L, "t1"), t(L, "t2"), t(B, "t3"));
    place(&d, &n1, Some("aaaaaaaa"), Some((150.0, 160.0)), None, 10).unwrap();
    place(&d, &n2, Some("aaaaaaaa"), None, None, 50).unwrap();
    place(&d, &n3, Some("pppppppp"), Some((9.0, 9.0)), None, 10).unwrap();
    delete_region(&d, "aaaaaaaa", 40).unwrap();
    let c = view(&d);
    assert!(c.region(&key("aaaaaaaa")).is_none());
    assert_eq!(at(&c, &n1), Some(("home".into(), Some((150.0, 160.0)))));
    // One write: the members' placements are as they were, read as the Inbox.
    assert_eq!((c.node(&n1).unwrap().placed, c.node(&n2).unwrap().placed), (10, 50));
    assert_eq!(read(&d).place[&n1.key()].as_ref().and_then(|p| p.r.as_deref()), Some("aaaaaaaa"));
    assert_eq!(at(&c, &n2), Some(("home".into(), None)));
    let vv = d.oplog_vv();
    delete_region(&d, "aaaaaaaa", 41).unwrap();
    assert_eq!(d.oplog_vv(), vv, "deleted already: nothing");
    // A project: its nodes to the Inbox; its workspaces stay, on the Inbox.
    create_region(&d, "bbbbbbbb", "o", &workspace("ws2", Some("pppppppp"), (0.0, 0.0, 5.0, 5.0)), L, 42).unwrap();
    delete_region(&d, "pppppppp", 43).unwrap();
    let c = view(&d);
    assert_eq!(at(&c, &n3), Some(("home".into(), Some((9.0, 9.0)))));
    assert_eq!(c.node(&n3).unwrap().region, Some(RegionKey::home(Machine::named("box"))));
    assert!(c.region(&key("bbbbbbbb")).is_some());
    assert_eq!(c.project_of(&key("bbbbbbbb")), None);
    assert!(matches!(delete_region(&d, "home", 1), Err(Error::Invalid(_))));
    assert_eq!(delete_region(&d, "zzzzzzzz", 1), Ok(()), "never made: nothing, as today");
}

#[test]
fn layout_fields_and_pins() {
    let d = doc(1);
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", None, (100.0, 100.0, 500.0, 500.0)), L, 2).unwrap();
    let n = t(L, "t1");
    place(&d, &n, Some("aaaaaaaa"), Some((150.0, 160.0)), None, 10).unwrap();
    let ch = [
        LayoutChange::Pos { x: 300.0, y: 310.0 },
        LayoutChange::Size { cols: 5000, rows: 30 },
        LayoutChange::Min(true),
        LayoutChange::MinWorkers(false),
        LayoutChange::LockWorkers(true),
        LayoutChange::Font(Some(100.0)),
    ];
    set_layout(&d, &n, &ch, None, 1).unwrap();
    let vv = d.oplog_vv();
    set_layout(&d, &n, &ch, None, 1).unwrap();
    assert_eq!(d.oplog_vv(), vv, "again: nothing");
    let v = view(&d).node(&n).cloned().unwrap();
    assert_eq!((v.region, v.pos, v.placed), (Some(key("aaaaaaaa")), Some((300.0, 310.0)), 10), "a nudge keeps the region and the stamp");
    assert_eq!(v.layout, Layout { cols: Some(1000), rows: Some(30), min: Some(true), min_workers: Some(false), lock_workers: Some(true), font: Some(72.0), ..Layout::default() });
    set_layout(&d, &n, &[LayoutChange::Font(None)], None, 1).unwrap();
    assert_eq!(view(&d).node(&n).unwrap().layout.font, None);

    // A widget, unplaced: an automatic Inbox entry, with its label.
    let w = NodeRef::source("portal", "widget/1");
    let ch = [
        LayoutChange::Extent { w: 900.4, h: f64::NAN },
        LayoutChange::Filter(Some("  agent  ".into())),
        LayoutChange::ItemAt { path: "agent/a".into(), at: Some((5.0, 6.0)) },
        LayoutChange::ItemAt { path: "agent//bad".into(), at: Some((5.0, 6.0)) },
        LayoutChange::ItemAt { path: "agent/b".into(), at: Some((1.0, 1.0)) },
        LayoutChange::ItemAt { path: "agent/b".into(), at: None },
    ];
    set_layout(&d, &w, &ch, Some("widget · portal"), 77).unwrap();
    let vv = d.oplog_vv();
    set_layout(&d, &w, &ch, Some("widget · portal"), 77).unwrap();
    assert_eq!(d.oplog_vv(), vv, "again: nothing");
    let v = view(&d).node(&w).cloned().unwrap();
    assert_eq!((v.region, v.pos, v.placed, v.label.as_deref()), (Some(RegionKey::home(Machine::Local)), None, 0, Some("widget · portal")));
    assert_eq!((v.layout.w, v.layout.h, v.layout.filter.as_deref()), (Some(900.0), Some(1.0), Some("agent")));
    assert_eq!(v.layout.items, BTreeMap::from([("agent/a".to_string(), ItemPin { x: 5.0, y: 6.0, at: 77 })]));
    // Past the limit the oldest go, never one pinned in this call.
    let many: Vec<LayoutChange> = (0..doc::MAX_ITEMS).map(|i| LayoutChange::ItemAt { path: format!("old/{i:03}"), at: Some((0.0, 0.0)) }).collect();
    set_layout(&d, &w, &many, None, 1).unwrap();
    set_layout(&d, &w, &[LayoutChange::ItemAt { path: "new/1".into(), at: Some((0.0, 0.0)) }], None, 2).unwrap();
    let items = view(&d).node(&w).unwrap().layout.items.clone();
    assert_eq!(items.len(), doc::MAX_ITEMS);
    // agent/a went first (not pinned in that call, though newer), then old/000.
    assert!(items.contains_key("new/1") && !items.contains_key("agent/a") && !items.contains_key("old/000") && items.contains_key("old/001"));
    set_layout(&d, &w, &[LayoutChange::ItemsCleared, LayoutChange::ItemAt { path: "x/1".into(), at: Some((1.0, 1.0)) }], None, 3).unwrap();
    let vv = d.oplog_vv();
    set_layout(&d, &w, &[LayoutChange::ItemsCleared, LayoutChange::ItemAt { path: "x/1".into(), at: Some((1.0, 1.0)) }], None, 3).unwrap();
    assert_eq!(d.oplog_vv(), vv, "a clear and a pin again: nothing");
    assert_eq!(view(&d).node(&w).unwrap().layout.items.keys().collect::<Vec<_>>(), ["x/1"]);

    // A nudge of a node in a deleted workspace: to the Inbox, where it was dropped.
    delete_region(&d, "aaaaaaaa", 90).unwrap();
    let m = t(L, "t2");
    d.get_map(PLACE).insert(&m.key(), LoroValue::Map(LoroMapValue::from(vec![("r".to_string(), "aaaaaaaa".into()), ("at".to_string(), LoroValue::I64(1))]))).unwrap();
    d.commit();
    set_layout(&d, &m, &[LayoutChange::Pos { x: 3.0, y: 4.0 }], None, 1).unwrap();
    assert_eq!(at(&view(&d), &m), Some(("home".into(), Some((3.0, 4.0)))));
}

#[test]
fn unplace_and_forget() {
    let d = doc(1);
    let w = NodeRef::source("portal", "widget/1");
    let n = t(L, "t1");
    place(&d, &n, None, Some((1.0, 1.0)), Some("x"), 5).unwrap();
    unplace(&d, &n).unwrap();
    assert_eq!(at(&view(&d), &n), Some(("unplaced".into(), None)));
    let vv = d.oplog_vv();
    unplace(&d, &n).unwrap();
    assert_eq!(d.oplog_vv(), vv);
    set_layout(&d, &w, &[LayoutChange::Min(true), LayoutChange::ItemAt { path: "a/b".into(), at: Some((1.0, 1.0)) }], Some("w"), 1).unwrap();
    d.get_map(LAYOUT).insert(&format!("future/{}", w.key()), 1).unwrap();
    forget(&d, &w).unwrap();
    let m = read(&d);
    assert!(!m.place.contains_key(&w.key()));
    assert_eq!(m.fields.get(&w.key()), Some(&Fields::default()));
    assert!(d.get_map(PINS).is_empty());
    assert_eq!(get(&d.get_map(LAYOUT), &format!("future/{}", w.key())), Some(LoroValue::I64(1)), "a key this client doesn't know stays");
    let vv = d.oplog_vv();
    forget(&d, &w).unwrap();
    assert_eq!(d.oplog_vv(), vv);
}

/// What another copy may hold: every kind of wrong value, a container
/// where a value belongs, a deeply nested value. Skipped, never a panic.
#[test]
fn hostile_values_are_skipped() {
    let d = doc(1);
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", None, (0.0, 0.0, 10.0, 10.0)), L, 2).unwrap();
    let mut deep = LoroValue::I64(1);
    for _ in 0..100_000 {
        deep = LoroValue::Map(LoroMapValue::from(vec![("x".to_string(), deep)]));
    }
    let place_map = d.get_map(PLACE);
    let m = |kv: Vec<(&str, LoroValue)>| LoroValue::Map(LoroMapValue::from(kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<Vec<_>>()));
    place_map.insert(&t(L, "t1").key(), deep).unwrap();
    place_map.insert(&t(L, "t2").key(), m(vec![("r", LoroValue::I64(3))])).unwrap();
    place_map.insert(&t(B, "t3").key(), m(vec![("x", 1.0.into())])).unwrap();
    place_map.insert("t/x/t4", m(vec![("x", f64::INFINITY.into()), ("y", 1.0.into())])).unwrap();
    place_map.insert("t/x/t5", m(vec![("at", LoroValue::I64(-1))])).unwrap();
    place_map.insert("t/x/t6", m(vec![("r", "home".into())])).unwrap();
    place_map.insert("t/x/t7", LoroValue::I64(5)).unwrap();
    place_map.insert_container("t/x/t8", loro::LoroMap::new()).unwrap();
    let regions = d.get_map(REGIONS);
    regions.insert("aaaaaaaa/name", LoroValue::I64(7)).unwrap();
    regions.insert("aaaaaaaa/color", "javascript:").unwrap();
    regions.insert("aaaaaaaa/rect", m(vec![("x", f64::NAN.into())])).unwrap();
    regions.insert("aaaaaaaa/meta/k", LoroValue::Bool(true)).unwrap();
    regions.insert("NOTANID/name", "x").unwrap();
    regions.insert("bbbbbbbb/name", "no created: not made").unwrap();
    regions.insert_container("aaaaaaaa/project", loro::LoroMap::new()).unwrap();
    let layout = d.get_map(LAYOUT);
    layout.insert(&format!("label/{}", t(L, "t1").key()), "x".repeat(500)).unwrap();
    layout.insert(&format!("cols/{}", t(L, "t1").key()), "wide").unwrap();
    layout.insert(&format!("font/{}", t(L, "t1").key()), f64::NAN).unwrap();
    layout.insert("nofield", 1).unwrap();
    let pins = d.get_map(PINS);
    pins.insert("not json", 1).unwrap();
    pins.insert(&pin_key("s/p/widget/1", "a//b"), m(vec![("x", 1.0.into()), ("y", 1.0.into()), ("at", LoroValue::I64(1))])).unwrap();
    pins.insert(&pin_key("s/p/widget/1", "a/b"), m(vec![("x", 1.0.into())])).unwrap();
    d.commit();
    let model = read(&d);
    let a = &model.regions["aaaaaaaa"];
    assert_eq!((a.name.as_str(), a.color.as_deref(), a.rect, a.project.as_deref()), ("", None, None, None));
    assert!(a.meta.is_empty() && a.live());
    assert!(!model.regions["bbbbbbbb"].live() && !model.regions.contains_key("NOTANID"));
    assert!(model.place.values().all(Option::is_none), "{:?}", model.place);
    let f = &model.fields[&t(L, "t1").key()];
    assert_eq!((f.label.as_ref().map(|l| l.chars().count()), f.layout.cols, f.layout.font), (Some(doc::MAX_LABEL), None, None));
    assert!(model.fields.get("s/p/widget/1").is_none_or(|f| f.layout.items.is_empty()));
    let c = view(&d);
    assert_eq!(c.region(&key("aaaaaaaa")).unwrap().rect, DEFAULT_RECT);
    assert_eq!(c.unplaced.len(), 3, "every terminal unplaced: no usable place");
    // Every operation still works on this copy.
    place(&d, &t(L, "t1"), Some("aaaaaaaa"), Some((1.0, 1.0)), None, 9).unwrap();
    set_layout(&d, &NodeRef::source("p", "widget/1"), &[LayoutChange::ItemsCleared], None, 1).unwrap();
    forget(&d, &t(L, "t2")).unwrap();
    assert_eq!(at(&view(&d), &t(L, "t1")), Some(("aaaaaaaa".into(), Some((1.0, 1.0)))));
}

/// The same scene written as today's region documents and as the canvas
/// document gives the same `Canvas`, references to deleted and unknown
/// projects and regions included.
#[test]
fn the_same_canvas_as_todays_documents() {
    let cores = cores();
    let (n1, n2, n3, n4) = (t(L, "t1"), t(L, "t2"), t(B, "t3"), t(L, "t4"));
    let ts = [term(Addr::local("t1")), term(Addr::local("t2")), term(Addr::on(Machine::named("box"), "t3")), term(Addr::local("t4"))];
    // Today's documents.
    let region = |name: &str, meta: Value, rect: Value, nodes: Value| json!({"bg": "region", "v": 1, "name": name, "rect": rect, "meta": meta, "nodes": nodes});
    let r = |x: f64, y: f64| json!({"x": x, "y": y, "w": 500, "h": 400});
    let srcs = [
        RegionSrc {
            key: key("pppppppp"),
            version: 1,
            ms: 1,
            value: region("alpha", json!({"kind": "project"}), json!({"x": 0, "y": 0, "w": 1, "h": 1}), json!({n3.key(): {"x": 9, "y": 8, "placed": 4, "label": "three"}})),
        },
        RegionSrc {
            key: key("aaaaaaaa"),
            version: 1,
            ms: 2,
            value: region("in alpha", json!({"project": "pppppppp"}), r(100.0, 100.0), json!({n1.key(): {"x": 5, "y": 6, "placed": 7, "cols": 90, "label": "one"}})),
        },
        RegionSrc { key: key("bbbbbbbb"), version: 1, ms: 3, value: region("by name", json!({"project": "alpha"}), r(0.0, 0.0), json!({})) },
        RegionSrc { key: key("cccccccc"), version: 1, ms: 4, value: region("dangling", json!({"project": "gone1234"}), r(0.0, 0.0), json!({})) },
        // Deleted: t4 went to `home` at its spot, as `bgr region delete` does.
        RegionSrc { key: key("dddddddd"), version: 2, ms: 5, value: Value::Null },
        RegionSrc {
            key: RegionKey::home(Machine::Local),
            version: 1,
            ms: 0,
            value: json!({"bg": "region", "v": 1, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}, "nodes": {n2.key(): {"x": 1, "y": 2, "placed": 3}, n4.key(): {"x": 1, "y": 1, "placed": 8}}}),
        },
    ];
    let old = build(&Snapshot { cores: cores.clone(), regions: srcs.iter().collect(), terminals: ts.iter().collect(), cards: BTreeMap::new() });

    // The canvas document.
    let d = doc(1);
    create_region(&d, "pppppppp", "o", &project("alpha"), L, 1).unwrap();
    // A project's frame is listed, not used to place: the import copies it.
    set(&d.get_map(PROJECTS), "pppppppp/rect", rect_value(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 })).unwrap();
    create_region(&d, "aaaaaaaa", "o", &workspace("in alpha", Some("pppppppp"), (100.0, 100.0, 500.0, 400.0)), L, 2).unwrap();
    create_region(&d, "bbbbbbbb", "o", &workspace("by name", Some("alpha"), (0.0, 0.0, 500.0, 400.0)), L, 3).unwrap();
    create_region(&d, "cccccccc", "o", &workspace("dangling", Some("gone1234"), (0.0, 0.0, 500.0, 400.0)), L, 4).unwrap();
    create_region(&d, "dddddddd", "o", &workspace("deleted", None, (0.0, 0.0, 500.0, 400.0)), L, 5).unwrap();
    place(&d, &n3, Some("pppppppp"), Some((9.0, 8.0)), Some("three"), 4).unwrap();
    place(&d, &n1, Some("aaaaaaaa"), Some((105.0, 106.0)), Some("one"), 7).unwrap();
    set_layout(&d, &n1, &[LayoutChange::Size { cols: 90, rows: 24 }], None, 0).unwrap();
    d.get_map(LAYOUT).delete(&format!("rows/{}", n1.key())).unwrap();
    place(&d, &n2, None, Some((1.0, 2.0)), None, 3).unwrap();
    // A move into a workspace that another copy deleted meanwhile.
    let other = doc(2);
    other.import(&d.export(ExportMode::Snapshot).unwrap()).unwrap();
    delete_region(&other, "dddddddd", 6).unwrap();
    place(&d, &n4, Some("dddddddd"), Some((1.0, 1.0)), None, 8).unwrap();
    d.import(&other.export(ExportMode::updates(&d.oplog_vv())).unwrap()).unwrap();
    let new = canvas(&read(&d), &Snapshot { cores, regions: vec![], terminals: ts.iter().collect(), cards: BTreeMap::new() });

    assert_eq!(new, old);
    assert_eq!(new.project_of(&key("bbbbbbbb")), Some(key("pppppppp")), "by name");
    assert_eq!(new.project_of(&key("cccccccc")), None, "a project that isn't there: the Inbox");
    assert_eq!(at(&new, &n4), Some(("home".into(), Some((1.0, 1.0)))), "placed in a deleted workspace: in the Inbox at its spot");
}

// ----- property tests -----

const IDS: [&str; 4] = ["aaaaaaaa", "bbbbbbbb", "pppppppp", "qqqqqqqq"];
const NAMES: [&str; 3] = ["one", "two", "alpha"];

fn nodes() -> [NodeRef; 6] {
    [t(L, "t1"), t(L, "t2"), t(B, "t3"), NodeRef::card(L, 1), NodeRef::source("portal", "widget/1"), NodeRef::parse("unit/9")]
}

/// One operation of the model, with small pools of ids, names and nodes
/// so that operations collide.
#[derive(Clone, Debug)]
enum Op {
    Create { id: usize, name: usize, project: bool, of: Option<usize>, x: i16 },
    Change { id: usize, c: RegionChange },
    Delete { id: usize, ms: u64 },
    Place { node: usize, into: Option<usize>, spot: Option<(i16, i16)>, at: u64 },
    PlaceIfAbsent { node: usize, into: Option<usize> },
    Layout { node: usize, changes: Vec<LayoutChange>, ms: u64 },
    Unplace { node: usize },
    Forget { node: usize },
}

fn region_change() -> impl Strategy<Value = RegionChange> {
    prop_oneof![
        (0..NAMES.len()).prop_map(|n| RegionChange::Name(NAMES[n].into())),
        (0u8..4).prop_map(|c| RegionChange::Color(format!("#0000{c:02x}"))),
        (-50i16..50, -50i16..50).prop_map(|(x, y)| RegionChange::Rect { x: x.into(), y: y.into(), w: 300.0, h: 200.0 }),
        (-50i16..50, -50i16..50).prop_map(|(x, y)| RegionChange::Frame { x: x.into(), y: y.into(), w: 300.0, h: 200.0 }),
        (prop::bool::ANY, proptest::option::of(0..IDS.len())).prop_map(|(p, v)| RegionChange::Meta(if p { META_PROJECT.into() } else { "note".into() }, v.map(|i| IDS[i].into()))),
    ]
}

fn layout_change() -> impl Strategy<Value = LayoutChange> {
    prop_oneof![
        (-100i16..100, -100i16..100).prop_map(|(x, y)| LayoutChange::Pos { x: x.into(), y: y.into() }),
        (0u16..200, 0u16..100).prop_map(|(cols, rows)| LayoutChange::Size { cols, rows }),
        prop::bool::ANY.prop_map(LayoutChange::Min),
        prop::bool::ANY.prop_map(LayoutChange::LockWorkers),
        proptest::option::of(0u8..100).prop_map(|f| LayoutChange::Font(f.map(f64::from))),
        proptest::option::of(0u8..3).prop_map(|f| LayoutChange::Filter(f.map(|f| format!("f{f}")))),
        (0u8..3, proptest::option::of((-9i16..9, -9i16..9))).prop_map(|(p, at)| LayoutChange::ItemAt { path: format!("agent/{p}"), at: at.map(|(x, y)| (x.into(), y.into())) }),
        Just(LayoutChange::ItemsCleared),
    ]
}

fn op() -> impl Strategy<Value = Op> {
    let id = 0..IDS.len();
    let node = 0..6usize;
    prop_oneof![
        3 => (id.clone(), 0..NAMES.len(), prop::bool::ANY, proptest::option::of(id.clone()), -50i16..50).prop_map(|(id, name, project, of, x)| Op::Create { id, name, project, of, x }),
        2 => (id.clone(), region_change()).prop_map(|(id, c)| Op::Change { id, c }),
        1 => (id.clone(), 1u64..100).prop_map(|(id, ms)| Op::Delete { id, ms }),
        5 => (node.clone(), proptest::option::of(id.clone()), proptest::option::of((-100i16..100, -100i16..100)), 1u64..100).prop_map(|(node, into, spot, at)| Op::Place { node, into, spot, at }),
        1 => (node.clone(), proptest::option::of(id.clone())).prop_map(|(node, into)| Op::PlaceIfAbsent { node, into }),
        3 => (node.clone(), prop::collection::vec(layout_change(), 1..4), 1u64..100).prop_map(|(node, changes, ms)| Op::Layout { node, changes, ms }),
        1 => node.clone().prop_map(|node| Op::Unplace { node }),
        1 => node.prop_map(|node| Op::Forget { node }),
    ]
}

fn apply(d: &LoroDoc, op: &Op) -> Result<(), Error> {
    let ns = nodes();
    match op {
        Op::Create { id, name, project: p, of, x } => {
            let mut new = if *p { project(NAMES[*name]) } else { workspace(NAMES[*name], of.map(|i| IDS[i]), (f64::from(*x), 0.0, 300.0, 200.0)) };
            new.by = Some("t1".into());
            // The same id and name from any copy is the same token (a retry).
            let token = format!("{id}-{name}");
            create_region(d, IDS[*id], &token, &new, L, 7).map(|_| ())
        }
        Op::Change { id, c } => update_region(d, IDS[*id], c),
        Op::Delete { id, ms } => delete_region(d, IDS[*id], *ms),
        Op::Place { node, into, spot, at } => place(d, &ns[*node], into.map(|i| IDS[i]), spot.map(|(x, y)| (x.into(), y.into())), Some("label"), *at),
        Op::PlaceIfAbsent { node, into } => place_if_absent(d, &ns[*node], into.map(|i| IDS[i]), Some("child")),
        Op::Layout { node, changes, ms } => set_layout(d, &ns[*node], changes, Some("auto"), *ms),
        Op::Unplace { node } => unplace(d, &ns[*node]),
        Op::Forget { node } => forget(d, &ns[*node]),
    }
}

/// Applies an operation, checking that a refused one wrote nothing.
fn apply_checked(d: &LoroDoc, op: &Op) -> Result<(), TestCaseError> {
    let vv = d.oplog_vv();
    if apply(d, op).is_err() {
        d.commit();
        prop_assert_eq!(d.oplog_vv(), vv, "a refused {:?} wrote something", op);
    }
    Ok(())
}

/// Each node at most once, in a region or unplaced.
fn once_each(c: &Canvas) -> Result<(), TestCaseError> {
    let mut seen = BTreeSet::new();
    for n in c.regions.iter().flat_map(|r| &r.nodes).chain(&c.unplaced) {
        prop_assert!(seen.insert(n.r.clone()), "{} shown twice", n.r);
    }
    Ok(())
}

fn config() -> ProptestConfig {
    let cases = std::env::var("SYNCMODEL_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(256);
    ProptestConfig { cases, ..ProptestConfig::default() }
}

/// Delivery between three copies: an edit on one; a message holding what
/// a copy has since one of its past versions (it may need what the
/// receiver lacks, and wait); a whole snapshot (what the relay sends); a
/// queued message delivered in any order, kept to be delivered again or
/// not.
#[derive(Clone, Debug)]
enum Action {
    Edit(usize, Op),
    Delta { from: usize, to: usize, back: usize },
    Snapshot { from: usize, to: usize },
    Deliver { pick: usize, keep: bool },
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        6 => (0..3usize, op()).prop_map(|(p, o)| Action::Edit(p, o)),
        2 => (0..3usize, 0..3usize, 0..6usize).prop_map(|(from, to, back)| Action::Delta { from, to, back }),
        1 => (0..3usize, 0..3usize).prop_map(|(from, to)| Action::Snapshot { from, to }),
        4 => (any::<usize>(), any::<bool>()).prop_map(|(pick, keep)| Action::Deliver { pick, keep }),
    ]
}

/// Keys and fields a newer client wrote, put into a fresh copy.
fn newer_client_wrote(d: &LoroDoc) {
    let m = |kv: Vec<(&str, LoroValue)>| LoroValue::Map(LoroMapValue::from(kv.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<Vec<_>>()));
    for id in IDS {
        d.get_map(PROJECTS).insert(&format!("{id}/future"), "p").unwrap();
        d.get_map(REGIONS).insert(&format!("{id}/future"), "r").unwrap();
    }
    for n in nodes() {
        d.get_map(LAYOUT).insert(&format!("future/{}", n.key()), 1).unwrap();
        d.get_map(PLACE).insert(&n.key(), m(vec![("future", "z".into()), ("at", LoroValue::I64(1))])).unwrap();
    }
    d.get_map(PINS).insert(&pin_key(&nodes()[4].key(), "agent/0"), m(vec![("x", 1.0.into()), ("y", 1.0.into()), ("at", LoroValue::I64(1)), ("future", "z".into())])).unwrap();
    d.get_map("future").insert("k", "v").unwrap();
    d.commit();
}

proptest! {
    #![proptest_config(config())]

    /// Every node in at most one region: one `place` value per node, so the
    /// canvas shows each once whatever the operations.
    #[test]
    fn every_node_in_at_most_one_region(ops in prop::collection::vec(op(), 1..80)) {
        let d = doc(1);
        for o in &ops {
            apply_checked(&d, o)?;
            once_each(&view(&d))?;
        }
    }

    /// Applying an operation twice equals applying it once: the second
    /// records nothing (the same version), so the document is the same.
    #[test]
    fn applying_twice_equals_once(ops in prop::collection::vec(op(), 1..60)) {
        let (once, twice) = (doc(1), doc(1));
        for o in &ops {
            apply_checked(&once, o)?;
            apply_checked(&twice, o)?;
            let vv = twice.oplog_vv();
            let _ = apply(&twice, o);
            twice.commit();
            prop_assert_eq!(twice.oplog_vv(), vv, "the second {:?} wrote something", o);
        }
        prop_assert_eq!(read(&once), read(&twice));
        prop_assert_eq!(view(&once), view(&twice));
    }

    /// Keys and fields a newer client wrote survive every operation; a
    /// `place` value's own fields survive all but `unplace` and `forget`
    /// (which remove the whole value), a pin's all but removing that pin.
    #[test]
    fn what_a_newer_client_wrote_survives(ops in prop::collection::vec(op(), 1..60)) {
        let d = doc(1);
        newer_client_wrote(&d);
        let mut dropped: BTreeSet<usize> = BTreeSet::new();
        let mut pin_gone = false;
        for o in &ops {
            apply_checked(&d, o)?;
            match o {
                Op::Unplace { node } | Op::Forget { node } => {
                    dropped.insert(*node);
                    pin_gone |= *node == 4;
                }
                Op::Layout { node: 4, changes, .. } => {
                    pin_gone |= changes.iter().any(|c| matches!(c, LayoutChange::ItemsCleared | LayoutChange::ItemAt { at: None, .. }));
                }
                _ => {}
            }
        }
        for id in IDS {
            prop_assert_eq!(get(&d.get_map(PROJECTS), &format!("{id}/future")), Some(LoroValue::from("p")));
            prop_assert_eq!(get(&d.get_map(REGIONS), &format!("{id}/future")), Some(LoroValue::from("r")));
        }
        for (i, n) in nodes().iter().enumerate() {
            prop_assert_eq!(get(&d.get_map(LAYOUT), &format!("future/{}", n.key())), Some(LoroValue::I64(1)));
            if !dropped.contains(&i) {
                let p = get(&d.get_map(PLACE), &n.key());
                prop_assert_eq!(p.as_ref().and_then(as_map).and_then(|m| m.get("future").cloned()), Some(LoroValue::from("z")), "{}", n);
            }
        }
        if !pin_gone {
            let p = get(&d.get_map(PINS), &pin_key(&nodes()[4].key(), "agent/0"));
            prop_assert_eq!(p.as_ref().and_then(as_map).and_then(|m| m.get("future").cloned()), Some(LoroValue::from("z")));
        }
        prop_assert_eq!(get(&d.get_map("future"), "k"), Some(LoroValue::from("v")));
    }

    /// Three copies, each editing with its own peer id, with messages
    /// delivered late, out of order, more than once or never, all show the
    /// same canvas once every copy has caught up; and delivering everything
    /// again changes nothing.
    #[test]
    fn three_copies_converge(actions in prop::collection::vec(action(), 1..150)) {
        let first = doc(101);
        newer_client_wrote(&first);
        create_region(&first, "pppppppp", "setup", &project("alpha"), L, 1).unwrap();
        create_region(&first, "aaaaaaaa", "setup", &workspace("ws", Some("pppppppp"), (10.0, 10.0, 300.0, 200.0)), L, 2).unwrap();
        let base = first.export(ExportMode::Snapshot).unwrap();
        let copies = [first, doc(202), doc(303)];
        copies[1].import(&base).unwrap();
        copies[2].import(&base).unwrap();
        let mut history: Vec<Vec<VersionVector>> = copies.iter().map(|c| vec![c.oplog_vv()]).collect();
        let mut queue: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut delivered: Vec<(usize, Vec<u8>)> = Vec::new();
        for a in &actions {
            match a {
                Action::Edit(p, o) => {
                    apply_checked(&copies[*p], o)?;
                    history[*p].push(copies[*p].oplog_vv());
                }
                Action::Delta { from, to, back } => {
                    let h = &history[*from];
                    let since = &h[h.len().saturating_sub(back + 1)];
                    queue.push((*to, copies[*from].export(ExportMode::updates(since)).unwrap()));
                }
                Action::Snapshot { from, to } => queue.push((*to, copies[*from].export(ExportMode::Snapshot).unwrap())),
                Action::Deliver { pick, keep } => {
                    if queue.is_empty() {
                        continue;
                    }
                    let i = pick % queue.len();
                    let (to, bytes) = if *keep { queue[i].clone() } else { queue.swap_remove(i) };
                    copies[to].import(&bytes).unwrap();
                    once_each(&view(&copies[to]))?;
                    delivered.push((to, bytes));
                }
            }
        }
        // The rest, then every pair catches up the way the relay does.
        while let Some((to, bytes)) = queue.pop() {
            copies[to].import(&bytes).unwrap();
        }
        for _ in 0..2 {
            for a in 0..3 {
                for b in 0..3 {
                    if a != b {
                        let d = copies[a].export(ExportMode::updates(&copies[b].oplog_vv())).unwrap();
                        copies[b].import(&d).unwrap();
                    }
                }
            }
        }
        let c0 = view(&copies[0]);
        once_each(&c0)?;
        for c in &copies {
            prop_assert_eq!(c.oplog_vv(), copies[0].oplog_vv());
            prop_assert_eq!(&view(c), &c0);
        }
        for (to, bytes) in delivered.iter().rev() {
            copies[*to].import(bytes).unwrap();
        }
        for c in &copies {
            prop_assert_eq!(&view(c), &c0, "a duplicate changed a copy");
        }
        // A reload of a saved copy is the same canvas.
        let reloaded = doc(404);
        reloaded.import(&copies[1].export(ExportMode::Snapshot).unwrap()).unwrap();
        prop_assert_eq!(&view(&reloaded), &c0);
    }
}

/// A region made on an unreachable machine stays writable (it is in this
/// copy: decision 2 of the plan); that machine's Inbox is dimmed.
#[test]
fn a_region_made_on_an_unreachable_machine_stays_writable() {
    let d = doc(1);
    create_region(&d, "aaaaaaaa", "o", &workspace("ws", None, (0.0, 0.0, 5.0, 5.0)), B, 1).unwrap();
    let mut down = test_machine("box", B);
    down.link = Link::Unreachable { since_ms: None, why: None };
    place(&d, &t(B, "t3"), None, None, None, 2).unwrap();
    let c = canvas(&read(&d), &Snapshot { cores: Cores::new(L, [down]), ..Snapshot::default() });
    assert_eq!(c.region(&key("aaaaaaaa")).unwrap().access, Access::Write);
    assert_eq!(c.region(&RegionKey::home(Machine::named("box"))).unwrap().access, Access::Dimmed(Why::Unreachable { silent: false }));
}

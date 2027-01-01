//! `crates/state` against one isolated herdr-core. Skipped when
//! `herdr-core` isn't on PATH.

mod common;

use std::time::Duration;

use battleground_hcclient::Machine;
use battleground_state::*;
use common::*;
use serde_json::{Value, json};

fn home() -> RegionKey {
    RegionKey::home(Machine::Local)
}

fn new_region(name: &str, x: f64) -> NewRegion {
    NewRegion { name: name.into(), color: Some("#a6e3a1".into()), rect: (x, 0.0, 1000.0, 600.0), ..NewRegion::default() }
}

fn shown_in(s: &State, n: &NodeRef) -> Option<String> {
    s.canvas().node(n).and_then(|v| v.region.clone()).map(|r| r.id)
}

#[test]
fn two_clients_see_each_others_changes() {
    let hc = need_hc!();
    let root = Root::new("two");
    let a = Core::new(&root, &hc, "a");
    let (s1, e1) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let (s2, e2) = within(T, State::watch(a.client(), Options::default())).unwrap();

    let r = within(T, s1.create_region(&Machine::Local, new_region("run 42", 100.0))).unwrap();
    expect(&e2, T, "region seen", |c| matches!(c, Change::Regions { .. }));
    until(T, "s2 shows it", || s2.canvas().region(&r).is_some_and(|g| g.name == "run 42"));
    within(T, s2.update_region(&r, RegionChange::Name("renamed".into()))).unwrap();
    expect(&e1, T, "rename seen", |c| matches!(c, Change::Region { key } if *key == r));
    until(T, "s1 sees the rename", || s1.canvas().region(&r).is_some_and(|g| g.name == "renamed"));
    // Names are unique per core.
    assert_eq!(within(T, s1.create_region(&Machine::Local, new_region("renamed", 0.0))), Err(Error::NameTaken));
    assert_eq!(within(T, s1.find_region(&Machine::Local, "renamed")).unwrap(), r);

    // A terminal, unplaced, then moved in by one client: the other sees it there.
    let t = cat(s1.client(), Machine::Local, "w1");
    let n = s1.node_of(&t).unwrap();
    until(T, "s2 has it unplaced", || s2.canvas().unplaced.iter().any(|u| u.r == n));
    within(T, s1.place(&n, &r, Some((150.0, 40.0)))).unwrap();
    until(T, "s2 shows it in the region", || shown_in(&s2, &n).as_deref() == Some(r.id.as_str()));
    let v = s2.canvas().node(&n).cloned().unwrap();
    assert_eq!(v.pos, Some((150.0, 40.0)));
    assert_eq!(v.label.as_deref(), Some("w1 · core-a"));

    // Layout, queued and debounced on one, seen by the other.
    s2.set_layout(&n, LayoutChange::Pos { x: 300.0, y: 50.0 });
    s2.set_layout(&n, LayoutChange::Size { cols: 120, rows: 40 });
    until(T, "s1 sees the layout", || s1.canvas().node(&n).is_some_and(|v| v.pos == Some((300.0, 50.0)) && v.layout.cols == Some(120)));

    // Cards.
    let c = within(T, s1.add_card(&Machine::Local, NewCard { text: "[ ] a\n[ ] b".into(), color: "blue".into(), region: Some((r.clone(), Some((500.0, 10.0)))), ..NewCard::default() })).unwrap();
    expect(&e2, T, "cards seen", |c| matches!(c, Change::Cards { .. }));
    let cn = s1.card_node(&c).unwrap();
    until(T, "s2 shows the card in the region", || shown_in(&s2, &cn).as_deref() == Some(r.id.as_str()));
    within(T, s2.update_card(&c, CardChange::Tick { text: "b".into(), k: 0, done: true })).unwrap();
    until(T, "s1 sees the tick", || within(T, s1.cards(&Machine::Local, false)).unwrap().iter().any(|v| v.data.text == "[ ] a\n[x] b"));
    assert_eq!(within(T, s1.update_card(&c, CardChange::Tick { text: "zz".into(), k: 0, done: true })), Err(Error::ItemGone));

    // Delete: its nodes go home, at their absolute positions.
    within(T, s2.delete_region(&r)).unwrap();
    until(T, "s1: region gone", || s1.canvas().region(&r).is_none());
    until(T, "s1: node in home", || shown_in(&s1, &n).as_deref() == Some("home"));
    assert_eq!(s1.canvas().node(&n).unwrap().pos, Some((300.0, 50.0)));
    assert_eq!(shown_in(&s1, &cn).as_deref(), Some("home"));
    drop((e1, e2));
}

/// A writer with an old copy conflicts, reads again, and both writes land.
#[test]
fn a_version_conflict() {
    let hc = need_hc!();
    let root = Root::new("conflict");
    let a = Core::new(&root, &hc, "a");
    let s1 = within(T, State::once(a.client(), Options::default())).unwrap();
    let s2 = within(T, State::once(a.client(), Options::default())).unwrap();
    let c1 = within(T, s1.add_card(&Machine::Local, NewCard { text: "one".into(), ..NewCard::default() })).unwrap();
    // s2 caches bg-cards at this version...
    let c2 = within(T, s2.add_card(&Machine::Local, NewCard { text: "two".into(), ..NewCard::default() })).unwrap();
    // ...s1's copy is now old.
    let before = s1.conflicts();
    let c3 = within(T, s1.add_card(&Machine::Local, NewCard { text: "three".into(), ..NewCard::default() })).unwrap();
    assert!(s1.conflicts() > before, "s1 wrote from an old copy and conflicted");
    let all = within(T, s2.cards(&Machine::Local, false)).unwrap();
    assert_eq!(all.iter().map(|c| c.data.text.as_str()).collect::<Vec<_>>(), vec!["one", "two", "three"]);
    assert_eq!((c1.n, c2.n, c3.n), (1, 2, 3));

    // Many writers at once: everything lands, numbers are unique.
    let clients: Vec<State> = (0..6).map(|_| within(T, State::once(a.client(), Options::default())).unwrap()).collect();
    let handles: Vec<_> = clients
        .into_iter()
        .enumerate()
        .map(|(i, s)| std::thread::spawn(move || (0..5).map(|k| within(T, s.add_card(&Machine::Local, NewCard { text: format!("{i}-{k}"), ..NewCard::default() })).unwrap().n).collect::<Vec<_>>()))
        .collect();
    let mut ns: Vec<u64> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
    ns.sort();
    ns.dedup();
    assert_eq!(ns.len(), 30);
    assert_eq!(within(T, s2.cards(&Machine::Local, false)).unwrap().len(), 33);
}

/// Writes whose replies are lost (they went in; the outcome looks
/// unknown) are read again and applied again: nothing is made twice.
#[test]
fn writes_that_may_have_happened_are_applied_once() {
    let hc = need_hc!();
    let root = Root::new("unknown");
    let a = Core::new(&root, &hc, "a");
    let lossy = || within(T, State::once(a.client(), Options { lose_replies: 1, ..Options::default() })).unwrap();
    let s = lossy();
    let c = within(T, s.add_card(&Machine::Local, NewCard { text: "once".into(), ..NewCard::default() })).unwrap();
    assert_eq!(within(T, s.cards(&Machine::Local, false)).unwrap().len(), 1);
    assert_eq!(c.n, 1);
    let s = lossy();
    let r = within(T, s.create_region(&Machine::Local, new_region("once", 0.0))).unwrap();
    let all = within(T, s.regions(&Machine::Local)).unwrap();
    assert_eq!(all.iter().filter(|g| g.name == "once").count(), 1);
    assert_eq!(all.iter().find(|g| g.name == "once").unwrap().key, r);
    let t = cat(s.client(), Machine::Local, "m");
    let s = lossy();
    let sent = within(T, s.send_mail(&Machine::Local, None, &Address::Terminal(t.id.clone()), "only once", Delivery::Inbox)).unwrap();
    assert_eq!(sent[0].result, Ok(1));
    assert_eq!(within(T, s.read_mail(&t, true, false)).unwrap().mail.len(), 1);
    let s = lossy();
    let n = s.node_of(&t).unwrap();
    within(T, s.place(&n, &r, Some((5.0, 5.0)))).unwrap();
    assert_eq!(shown_in(&s, &n).as_deref(), Some(r.id.as_str()));
    let s = lossy();
    within(T, s.update_card(&c, CardChange::AddItem { text: "one".into(), token: "tok1".into() })).unwrap();
    assert_eq!(within(T, s.cards(&Machine::Local, false)).unwrap()[0].data.text, "once\n[ ] one");
}

/// A move writes the target, then removes the source. Stopped between the
/// two writes, a second client shows the node once (in the target) and its
/// repair removes the source's entry.
#[test]
fn a_crash_after_each_write_of_a_move() {
    let hc = need_hc!();
    let root = Root::new("crashmove");
    let a = Core::new(&root, &hc, "a");
    let setup = within(T, State::once(a.client(), Options::default())).unwrap();
    let s = within(T, setup.create_region(&Machine::Local, new_region("S", 0.0))).unwrap();
    let t = within(T, setup.create_region(&Machine::Local, new_region("T", 2000.0))).unwrap();
    let term = cat(setup.client(), Machine::Local, "mover");
    within(T, setup.refresh()).unwrap();
    let n = setup.node_of(&term).unwrap();
    within(T, setup.place(&n, &s, Some((10.0, 10.0)))).unwrap();

    // Dies after step 2 (one write).
    let dying = within(T, State::once(a.client(), Options { halt_after_writes: Some(1), ..Options::default() })).unwrap();
    assert_eq!(within(T, dying.place(&n, &t, Some((2100.0, 50.0)))), Err(Error::Halted));
    let key = n.key();
    let (_, sv) = raw(setup.client(), &Machine::Local, &s.doc());
    let (_, tv) = raw(setup.client(), &Machine::Local, &t.doc());
    assert!(sv["nodes"].get(&key).is_some() && tv["nodes"].get(&key).is_some(), "both entries");

    // A watching client carries on: the node shows once, in T; S's entry goes.
    let (w, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    assert_eq!(shown_in(&w, &n).as_deref(), Some(t.id.as_str()));
    let count = w.canvas().regions.iter().flat_map(|r| &r.nodes).filter(|v| v.r == n).count();
    assert_eq!(count, 1);
    until(T, "repair dropped the source entry", || raw(setup.client(), &Machine::Local, &s.doc()).1["nodes"].get(&key).is_none());

    // Dies before step 2 (no write): nothing moved.
    let dead = within(T, State::once(a.client(), Options { halt_after_writes: Some(0), ..Options::default() })).unwrap();
    assert_eq!(within(T, dead.place(&n, &s, None)), Err(Error::Halted));
    assert_eq!(shown_in(&w, &n).as_deref(), Some(t.id.as_str()));
}

/// A delete is: nodes into home, `null` the region, unlist it. Stopped
/// after each write, deleting again finishes, and nothing is lost.
#[test]
fn a_crash_after_each_write_of_a_delete() {
    let hc = need_hc!();
    let root = Root::new("crashdel");
    let a = Core::new(&root, &hc, "a");
    let (w, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let term = cat(w.client(), Machine::Local, "d1");
    until(T, "watched", || w.node_of(&term).is_some() && w.terminals().iter().any(|t| t.addr == term));
    let n = w.node_of(&term).unwrap();
    for halt in [1, 2] {
        let r = within(T, w.create_region(&Machine::Local, new_region(&format!("doomed{halt}"), 500.0))).unwrap();
        within(T, w.place(&n, &r, Some((600.0, 70.0)))).unwrap();
        until(T, "placed", || shown_in(&w, &n).as_deref() == Some(r.id.as_str()));
        let dying = within(T, State::once(w.client().clone().into(), Options { halt_after_writes: Some(halt), ..Options::default() })).unwrap();
        assert_eq!(within(T, dying.delete_region(&r)), Err(Error::Halted));
        match halt {
            // After step 1: listed, and empty (home's entry is newer).
            1 => {
                until(T, "still listed, empty", || w.canvas().region(&r).is_some_and(|g| g.nodes.is_empty()));
                assert_eq!(shown_in(&w, &n).as_deref(), Some("home"));
            }
            // After step 2: null, still in the index, not drawn.
            _ => {
                let (_, ix) = raw(w.client(), &Machine::Local, "bg-regions");
                assert!(ix["regions"].get(&r.id).is_some());
                until(T, "not drawn", || w.canvas().region(&r).is_none());
            }
        }
        assert_eq!(w.canvas().node(&n).unwrap().pos, Some((600.0, 70.0)));
        // Deleting again finishes.
        let again = within(T, State::once(w.client().clone().into(), Options::default())).unwrap();
        within(T, again.delete_region(&r)).unwrap();
        let (_, ix) = raw(w.client(), &Machine::Local, "bg-regions");
        assert!(ix["regions"].get(&r.id).is_none(), "unlisted");
        assert_eq!(raw(w.client(), &Machine::Local, &r.doc()).1, Value::Null);
        assert_eq!(within(T, again.update_region(&r, RegionChange::Name("x".into()))), Err(Error::RegionDeleted));
    }
}

/// Fields and entries this client doesn't know survive every operation;
/// a newer `v` is read-only; an unreadable document is shown, never
/// written; one bad entry doesn't brick a document.
#[test]
fn hostile_newer_and_unreadable_documents() {
    let hc = need_hc!();
    let root = Root::new("hostile");
    let a = Core::new(&root, &hc, "a");
    let c = a.client();
    let here = Machine::Local;
    let core = c.core().unwrap().id;
    let term = cat(&c, here.clone(), "h1");
    let tkey = format!("t/{core}/{}", term.id);
    // A region with unknown fields, unknown kinds, broken entries, absurd numbers.
    put_raw(&c, &here, "bg-r-hhhhhhhh", json!({"bg": "region", "v": 1, "name": "\u{1b}[31mevil", "rect": {"x": 1e300, "y": 0, "w": -5, "h": 1e300},
        "future": {"keep": true}, "nodes": {
            "unit/9": {"x": 5, "y": 5, "shape": "hex"},
            "t/zz/t1": {"x": "nope", "y": 1, "placed": 3},
            "c/zz/x": {"x": 1, "y": 1, "placed": 1},
            tkey.clone(): {"x": 1, "y": 2, "placed": 7, "glow": "blue"}}}));
    put_raw(&c, &here, "bg-r-vvvvvvvv", json!({"bg": "region", "v": 9, "name": "from the future", "rect": {"x": 0, "y": 0, "w": 10, "h": 10}, "nodes": {}}));
    put_raw(&c, &here, "bg-r-uuuuuuuu", json!(["not", "an", "object"]));
    put_raw(&c, &here, "bg-regions", json!({"bg": "regions", "v": 1, "regions": {"hhhhhhhh": {"ms": 1}, "vvvvvvvv": {"ms": 2}, "uuuuuuuu": {"ms": 3}, "NOT-AN-ID": {"ms": 4}, "zzzzzzzz": "junk"}, "extra": 1}));
    put_raw(&c, &here, "bg-cards", json!({"bg": "something-else", "v": 1, "cards": {}}));

    let (s, _e) = within(T, State::watch(c.clone(), Options::default())).unwrap();
    let canvas = s.canvas();
    let h = canvas.region(&RegionKey::new(here.clone(), "hhhhhhhh")).unwrap();
    assert_eq!(h.access, Access::Write);
    assert_eq!((h.rect.x, h.rect.w), (1e7, 1.0), "clamped when used");
    assert!(h.nodes.iter().any(|n| n.what == NodeWhat::Placeholder(Why::UnknownKind)));
    assert_eq!(canvas.region(&RegionKey::new(here.clone(), "vvvvvvvv")).unwrap().access, Access::ReadOnly(Why::Newer));
    assert_eq!(canvas.region(&RegionKey::new(here.clone(), "uuuuuuuu")).unwrap().access, Access::ReadOnly(Why::Unreadable));

    // Read-only and unreadable: refused, nothing written.
    let newer = RegionKey::new(here.clone(), "vvvvvvvv");
    let (v0, _) = raw(&c, &here, &newer.doc());
    assert!(matches!(within(T, s.update_region(&newer, RegionChange::Name("x".into()))), Err(Error::ReadOnly { v: 9, .. })));
    let n = s.node_of(&term).unwrap();
    assert!(matches!(within(T, s.place(&n, &newer, None)), Err(Error::ReadOnly { .. })));
    assert_eq!(raw(&c, &here, &newer.doc()).0, v0);
    let (cv, _) = raw(&c, &here, "bg-cards");
    assert!(matches!(within(T, s.add_card(&here, NewCard { text: "x".into(), ..NewCard::default() })), Err(Error::Unreadable { .. })));
    assert_eq!(raw(&c, &here, "bg-cards").0, cv);

    // Every operation on the hostile region keeps what it doesn't own.
    let hk = RegionKey::new(here.clone(), "hhhhhhhh");
    let keeps = |what: &str| {
        let (_, v) = raw(&c, &here, "bg-r-hhhhhhhh");
        assert_eq!(v["future"], json!({"keep": true}), "{what}");
        assert_eq!(v["nodes"]["unit/9"], json!({"x": 5, "y": 5, "shape": "hex"}), "{what}");
        assert_eq!(v["nodes"]["t/zz/t1"], json!({"x": "nope", "y": 1, "placed": 3}), "{what}");
    };
    within(T, s.update_region(&hk, RegionChange::Name("fine".into()))).unwrap();
    keeps("rename");
    within(T, s.update_region(&hk, RegionChange::Meta("k".into(), Some("v".into())))).unwrap();
    keeps("meta");
    s.set_layout(&n, LayoutChange::Size { cols: 100, rows: 30 });
    within(T, s.flush()).unwrap();
    keeps("layout");
    assert_eq!(raw(&c, &here, "bg-r-hhhhhhhh").1["nodes"][&tkey]["glow"], "blue", "the node's own unknown field");
    // A move out copies the entry whole.
    within(T, s.place(&n, &home(), Some((5.0, 5.0)))).unwrap();
    keeps("move out");
    assert_eq!(raw(&c, &here, "bg-r-home").1["nodes"][&tkey]["glow"], "blue");
    // The index keeps its own extras through a create.
    within(T, s.create_region(&here, new_region("new", 0.0))).unwrap();
    assert_eq!(raw(&c, &here, "bg-regions").1["extra"], 1);
    // A delete moves the unknown kind into home, whole.
    within(T, s.delete_region(&hk)).unwrap();
    assert_eq!(raw(&c, &here, "bg-r-home").1["nodes"]["unit/9"]["shape"], "hex");
}

#[test]
fn mail_between_terminals() {
    let hc = need_hc!();
    let root = Root::new("mail");
    let a = Core::new(&root, &hc, "a");
    let (w, e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let orch = cat(w.client(), Machine::Local, "orch");
    let w1 = cat(w.client(), Machine::Local, "w1");
    let mut spec_labels = std::collections::BTreeMap::new();
    spec_labels.insert("bg.role".to_string(), "worker".to_string());
    within(T, w.client().label(&w1, &spec_labels)).unwrap();
    let w2 = cat(w.client(), Machine::Local, "w2");
    within(T, w.client().label(&w2, &spec_labels)).unwrap();
    let bgr = within(T, State::once(a.client(), Options::default())).unwrap();
    let sent = within(T, bgr.send_mail(&Machine::Local, Some(&orch), &"role:worker".parse().unwrap(), "rebase on state-layer", Delivery::Inbox)).unwrap();
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|s| s.result.is_ok()));
    expect(&e, T, "mail told", |c| matches!(c, Change::Mail { to, from: Some(f), .. } if *to == w1 && *f == orch));
    until(T, "unread", || w.unread(&w1) == 1 && w.unread(&w2) == 1);
    let got = within(T, bgr.read_mail(&w1, false, true)).unwrap();
    assert_eq!(got.marked, Ok(()));
    assert_eq!(got.mail.len(), 1);
    assert_eq!((got.mail[0].from_name.as_str(), got.mail[0].body.as_str(), got.mail[0].address.as_str()), ("orch", "rebase on state-layer", "role:worker"));
    until(T, "read", || w.unread(&w1) == 0);
    assert!(within(T, bgr.read_mail(&w1, false, true)).unwrap().mail.is_empty());
    assert_eq!(within(T, bgr.read_mail(&w1, true, false)).unwrap().mail.len(), 1);
    assert!(matches!(within(T, bgr.send_mail(&Machine::Local, None, &"nobody".parse().unwrap(), "x", Delivery::Inbox)), Err(Error::NotFound { .. })));
    assert!(matches!(within(T, bgr.send_mail(&Machine::Local, None, &Address::Terminal(w1.id.clone()), &"x".repeat(70_000), Delivery::Inbox)), Err(Error::Invalid(_))));

    // The watching client's own send is told too.
    within(T, w.send_mail(&Machine::Local, None, &Address::Terminal(w1.id.clone()), "from the app", Delivery::Inbox)).unwrap();
    expect(&e, T, "own mail told", |c| matches!(c, Change::Mail { to, from: None, .. } if *to == w1));
    until(T, "own send counted", || w.unread(&w1) == 1);
    // A free card the watching client removes loses its entry.
    let card = within(T, w.add_card(&Machine::Local, NewCard { text: "x".into(), region: Some((home(), Some((9.0, 9.0)))), ..NewCard::default() })).unwrap();
    let cn = w.card_node(&card).unwrap();
    assert!(raw(w.client(), &Machine::Local, "bg-r-home").1["nodes"].get(cn.key()).is_some());
    within(T, w.remove_card(&card)).unwrap();
    until(T, "card entry removed", || raw(w.client(), &Machine::Local, "bg-r-home").1["nodes"].get(cn.key()).is_none());

    // A removed terminal: its mailbox is null, its entries go (watch cleans up).
    let n = w.node_of(&w2).unwrap();
    within(T, w.place(&n, &home(), Some((1.0, 1.0)))).unwrap();
    within(T, w.client().kill(&w2)).unwrap();
    until(T, "finished", || w.terminals().iter().any(|t| t.addr == w2 && !t.is_live()));
    assert!(w.canvas().node(&n).is_some(), "a finished terminal stays while hc lists it");
    within(T, w.client().remove(&w2)).unwrap();
    until(T, "mailbox cleared", || {
        let (v, val) = raw(w.client(), &Machine::Local, &format!("bg-mail-{}", w2.id));
        v > 1 && val.is_null()
    });
    until(T, "entry removed", || raw(w.client(), &Machine::Local, "bg-r-home").1["nodes"].get(n.key()).is_none());
    let after = within(T, bgr.send_mail(&Machine::Local, None, &Address::Terminal(w2.id.clone()), "late", Delivery::Inbox));
    assert!(matches!(after, Err(Error::NotFound { .. })), "{after:?}");
}

/// A child whose creation the app hears goes into its parent's region, as
/// an automatic entry; a real move beats it.
#[test]
fn a_new_child_goes_into_its_parents_region() {
    let hc = need_hc!();
    let root = Root::new("child");
    let a = Core::new(&root, &hc, "a");
    let (w, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let parent = cat(w.client(), Machine::Local, "orch");
    until(T, "watched", || w.node_of(&parent).is_some() && w.terminals().iter().any(|t| t.addr == parent));
    let r = within(T, w.create_region(&Machine::Local, new_region("run", 0.0))).unwrap();
    let pn = w.node_of(&parent).unwrap();
    within(T, w.place(&pn, &r, Some((10.0, 10.0)))).unwrap();
    let mut spec = battleground_hcclient::Spec { argv: vec!["sh".into(), "-c".into(), "exec cat".into()], size: Some((80, 24)), parent: battleground_hcclient::Parent::Of(parent.clone()), outlive_parent: true, ..Default::default() };
    spec.labels.insert("bg".into(), "1".into());
    spec.labels.insert("bg.name".into(), "worker".into());
    let kid = within(T, w.client().create(&spec)).unwrap().addr;
    let kn = w.node_of(&kid).unwrap();
    until(T, "placed with its parent", || shown_in(&w, &kn).as_deref() == Some(r.id.as_str()));
    let v = w.canvas().node(&kn).cloned().unwrap();
    assert_eq!((v.placed, v.pos, v.label.as_deref()), (0, None, Some("worker · core-a")));
    within(T, w.place(&kn, &home(), Some((5000.0, 5000.0)))).unwrap();
    assert_eq!(shown_in(&w, &kn).as_deref(), Some("home"));
}

/// A project is a frameless region with `meta.kind = project`; a workspace
/// joins it by `meta.project`. Nodes move in and out with plain moves, and
/// a deleted project's nodes go back to the Inbox (`home`).
#[test]
fn projects_are_regions() {
    let hc = need_hc!();
    let root = Root::new("projects");
    let a = Core::new(&root, &hc, "a");
    let (s, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let new = NewRegion { name: "alpha".into(), rect: (0.0, 0.0, 1.0, 1.0), meta: project_meta(), ..NewRegion::default() };
    let p = within(T, s.create_region(&Machine::Local, new)).unwrap();
    let mut ws = new_region("api", 100.0);
    ws.meta.insert(META_PROJECT.into(), p.id.clone());
    let w = within(T, s.create_region(&Machine::Local, ws)).unwrap();
    let inbox_ws = within(T, s.create_region(&Machine::Local, new_region("loose", 3000.0))).unwrap();
    let c = s.canvas();
    assert!(c.region(&p).unwrap().is_project());
    assert_eq!(c.projects().map(|g| g.key.clone()).collect::<Vec<_>>(), vec![p.clone()]);
    assert_eq!((c.project_of(&w), c.project_of(&inbox_ws)), (Some(p.clone()), None));

    let t = cat(s.client(), Machine::Local, "t");
    until(T, "watched", || s.node_of(&t).is_some());
    let n = s.node_of(&t).unwrap();
    within(T, s.place(&n, &home(), Some((40.0, 40.0)))).unwrap();
    assert_eq!(s.canvas().project_of_node(&n), None);
    // Into the project: absolute positions kept.
    within(T, s.place(&n, &p, Some((40.0, 40.0)))).unwrap();
    let c = s.canvas();
    assert_eq!((c.project_of_node(&n), c.node(&n).unwrap().pos), (Some(p.clone()), Some((40.0, 40.0))));
    // A workspace moved out of the project by its meta.
    within(T, s.update_region(&w, RegionChange::Meta(META_PROJECT.into(), None))).unwrap();
    until(T, "workspace in the Inbox", || s.canvas().project_of(&w).is_none());
    // Renamed like any region; a name taken by a workspace is refused.
    within(T, s.update_region(&p, RegionChange::Name("alpha 2".into()))).unwrap();
    assert_eq!(within(T, s.update_region(&p, RegionChange::Name("api".into()))), Err(Error::NameTaken));
    // Deleting the project sends its nodes to the Inbox.
    within(T, s.delete_region(&p)).unwrap();
    until(T, "back home", || shown_in(&s, &n).as_deref() == Some("home"));
    assert_eq!(s.canvas().node(&n).unwrap().pos, Some((40.0, 40.0)));
}

/// A source's node (`s/<source>/<path>`) is an entry like any other: placed,
/// moved between regions and projects, laid out, returned (its entry
/// removed), and sent home with a deleted region.
#[test]
fn source_nodes_are_entries() {
    let hc = need_hc!();
    let root = Root::new("sources");
    let a = Core::new(&root, &hc, "a");
    let (s, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let (s2, _e2) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let dash = within(T, s.create_region(&Machine::Local, NewRegion { name: "Dashboard".into(), rect: (0.0, 0.0, 1.0, 1.0), meta: project_meta(), ..NewRegion::default() })).unwrap();
    let fleet = NodeRef::parse("s/portal/fleet");
    let agent = NodeRef::source("portal", "agent/o11y-triage");
    assert_eq!(fleet, NodeRef::source("portal", "fleet"));
    // Unplaced: the source's nodes are nobody's until placed.
    assert!(s.canvas().node(&fleet).is_none());
    within(T, s.place(&fleet, &dash, Some((40.0, 60.0)))).unwrap();
    let v = s.canvas().node(&fleet).cloned().unwrap();
    assert_eq!((v.what.clone(), v.pos, v.label.as_deref()), (NodeWhat::Source { source: "portal".into(), path: "fleet".into() }, Some((40.0, 60.0)), Some("fleet · portal")));
    assert_eq!(s.canvas().project_of_node(&fleet), Some(dash.clone()));
    until(T, "another client sees it", || s2.canvas().node(&fleet).is_some_and(|v| v.pos == Some((40.0, 60.0))));
    // Layout before any entry: written into this computer's home.
    s.set_layout(&agent, LayoutChange::Pos { x: 500.0, y: 20.0 });
    within(T, s.flush()).unwrap();
    assert_eq!((shown_in(&s, &agent).as_deref(), s.canvas().node(&agent).unwrap().pos), (Some("home"), Some((500.0, 20.0))));
    // Into a workspace (relative there), then the project.
    let w = within(T, s.create_region(&Machine::Local, new_region("ops", 1000.0))).unwrap();
    within(T, s.place(&agent, &w, Some((1100.0, 50.0)))).unwrap();
    assert_eq!((shown_in(&s, &agent), s.canvas().node(&agent).unwrap().pos), (Some(w.id.clone()), Some((1100.0, 50.0))));
    assert_eq!(raw(s.client(), &Machine::Local, &w.doc()).1["nodes"]["s/portal/agent/o11y-triage"]["x"], json!(100.0));
    within(T, s.place(&agent, &dash, Some((900.0, 60.0)))).unwrap();
    assert_eq!(s.canvas().project_of_node(&agent), Some(dash.clone()));
    assert!(raw(s.client(), &Machine::Local, &w.doc()).1["nodes"].get("s/portal/agent/o11y-triage").is_none(), "the move dropped the old entry");
    // Back to the block: its entry removed.
    within(T, s.remove_entry(&agent, &dash)).unwrap();
    until(T, "unplaced again", || s.canvas().node(&agent).is_none());
    // Deleting the project sends the fleet home at its absolute spot.
    within(T, s.delete_region(&dash)).unwrap();
    until(T, "fleet home", || shown_in(&s, &fleet).as_deref() == Some("home"));
    assert_eq!(s.canvas().node(&fleet).unwrap().pos, Some((40.0, 60.0)));
    // Widgets: another of the same source, its frame and filter kept on a move.
    let ops = within(T, s.create_region(&Machine::Local, NewRegion { name: "Ops".into(), rect: (0.0, 0.0, 1.0, 1.0), meta: project_meta(), ..NewRegion::default() })).unwrap();
    let widget = NodeRef::source("portal", "widget/ab12cd34");
    within(T, s.place(&widget, &ops, Some((10.0, 10.0)))).unwrap();
    s.set_layout(&widget, LayoutChange::Extent { w: 812.4, h: 300.0 });
    s.set_layout(&widget, LayoutChange::Filter(Some("  host:box pr-*  ".into())));
    within(T, s.flush()).unwrap();
    let l = s.canvas().node(&widget).unwrap().layout.clone();
    assert_eq!((l.w, l.h, l.filter.as_deref()), (Some(812.0), Some(300.0), Some("host:box pr-*")));
    assert_eq!(s.canvas().node(&widget).unwrap().label.as_deref(), Some("widget · portal"));
    within(T, s.place(&widget, &RegionKey::home(Machine::Local), Some((70.0, 80.0)))).unwrap();
    let l = s.canvas().node(&widget).unwrap().layout.clone();
    assert_eq!((l.w, l.filter.as_deref()), (Some(812.0), Some("host:box pr-*")), "a move keeps the frame and filter");
    assert!(s.canvas().node(&fleet).is_some(), "the first widget is still there");
    // An empty filter takes it out.
    s.set_layout(&widget, LayoutChange::Filter(Some(" ".into())));
    within(T, s.flush()).unwrap();
    assert_eq!(s.canvas().node(&widget).unwrap().layout.filter, None);
}

#[test]
fn labels_status_and_attention() {
    let hc = need_hc!();
    let root = Root::new("labels");
    let a = Core::new(&root, &hc, "a");
    let (w, e) = within(T, State::watch(a.client(), Options { grace: Duration::from_millis(300), ..Options::default() })).unwrap();
    let t = cat(w.client(), Machine::Local, "agent");
    use battleground_harness::{State as H, Status};
    within(T, w.report_hook(&t, Some(Status::new(H::Working)), false)).unwrap();
    let l = within(T, w.client().get(&t)).unwrap().labels;
    assert!(l.contains_key("bg.hook") && l.contains_key("bg.turn"));
    let turn = l["bg.turn"].clone();
    // Unchanged: nothing written (the label stays as it was).
    std::thread::sleep(Duration::from_millis(5));
    within(T, w.report_hook(&t, Some(Status::new(H::Working)), false)).unwrap();
    assert_eq!(within(T, w.client().get(&t)).unwrap().labels, l);
    within(T, w.report_hook(&t, Some(Status::blocked("permission", "Bash curl")), false)).unwrap();
    expect(&e, T, "blocked told", |c| matches!(c, Change::Attention { terminal, attention } if *terminal == t && attention.needs_user && attention.state == Shown::Blocked));
    // Approved: working again in the same turn, no new bg.turn.
    within(T, w.report_hook(&t, Some(Status::new(H::Working)), false)).unwrap();
    assert_eq!(within(T, w.client().get(&t)).unwrap().labels["bg.turn"], turn);
    within(T, w.declare(&t, Some(Declaration::NeedUser { why: "pick a schema".into() }))).unwrap();
    expect(&e, T, "need-user told", |c| matches!(c, Change::Attention { attention, .. } if attention.kind.as_deref() == Some("user")));
    within(T, w.report_hook(&t, Some(Status::new(H::Done)), false)).unwrap();
    within(T, w.declare(&t, None)).unwrap();
    expect(&e, T, "done counted", |c| matches!(c, Change::Attention { attention, .. } if attention.state == Shown::Done && attention.needs_user));
    within(T, w.mark_seen(&t)).unwrap();
    expect(&e, T, "seen: idle", |c| matches!(c, Change::Attention { attention, .. } if attention.state == Shown::Idle));
    // `bgr wait` treats waiting as not done.
    let bgr = within(T, State::once(a.client(), Options::default())).unwrap();
    let got = within(T, bgr.wait(&t, &[Shown::Idle, Shown::Done], Duration::from_secs(5))).unwrap();
    assert_eq!(got.state, Shown::Idle);
}

/// B1: a resume click types nothing into a terminal that a signal calls
/// blocked (here its hook's report for the shell's own pid).
#[test]
fn a_resume_click_types_nothing_into_a_blocked_terminal() {
    let hc = need_hc!();
    let root = Root::new("resblk");
    let a = Core::new(&root, &hc, "a");
    let s = within(T, State::once(a.client(), Options::default())).unwrap();
    let mut spec = battleground_hcclient::Spec { argv: vec!["/bin/sh".into()], size: Some((100, 30)), ..Default::default() };
    spec.labels.insert("bg".into(), "1".into());
    let info = within(T, s.client().create(&spec)).unwrap();
    let t = info.addr.clone();
    until(T, "a bare shell", || within(T, s.client().get(&t)).unwrap().foreground.is_some_and(|f| Some(f.pid) == info.pid));
    let hook = json!({"v": 1, "state": "blocked", "kind": "question", "ms": 1, "pid": info.pid}).to_string();
    let restore = json!({"v": 1, "argv": ["sh", "-c", "echo resumed-$((40+2))"], "pid": 1}).to_string();
    within(T, s.client().label(&t, &std::collections::BTreeMap::from([("bg.hook".to_string(), hook), ("bg.restore".to_string(), restore)]))).unwrap();
    within(T, s.refresh()).unwrap();
    assert!(s.resume_offered(&t));
    let r = within(T, s.resume(&t, true));
    assert!(matches!(&r, Err(Error::Invalid(m)) if m.contains("blocked")), "{r:?}");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!within(T, s.client().read(&t, 0)).unwrap().text.contains("resumed-42"), "typed into a blocked terminal");
    // Refused before the claim: still offered, and typed once unblocked.
    assert!(s.resume_offered(&t), "a refused click spent the resume");
    within(T, s.client().label(&t, &std::collections::BTreeMap::from([("bg.hook".to_string(), String::new())]))).unwrap();
    within(T, s.refresh()).unwrap();
    within(T, s.resume(&t, true)).unwrap();
    until(T, "typed", || within(T, s.client().read(&t, 0)).unwrap().text.contains("resumed-42"));
}

#[test]
fn the_resume_fallback_types_only_on_a_click() {
    let hc = need_hc!();
    let root = Root::new("resume");
    let a = Core::new(&root, &hc, "a");
    let (w, e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let mut spec = battleground_hcclient::Spec { argv: vec!["/bin/sh".into()], size: Some((100, 30)), ..Default::default() };
    spec.labels.insert("bg".into(), "1".into());
    let info = within(T, w.client().create(&spec)).unwrap();
    let t = info.addr.clone();
    until(T, "a bare shell", || within(T, w.client().get(&t)).unwrap().foreground.is_some_and(|f| Some(f.pid) == info.pid));
    // A program (gone now, other pid) left its resume command.
    let restore = json!({"v": 1, "argv": ["sh", "-c", "echo resumed-$((40+2))"], "cwd": "/tmp", "pid": 1}).to_string();
    within(T, w.client().label(&t, &std::collections::BTreeMap::from([("bg.restore".to_string(), restore)]))).unwrap();
    expect(&e, T, "offered", |c| matches!(c, Change::ResumeOffered { terminal } if *terminal == t));
    assert!(w.resume_offered(&t));
    let screen = within(T, w.client().read(&t, 0)).unwrap().text;
    assert!(!screen.contains("resumed-42"), "nothing typed by itself");
    // Two clients click: one types.
    let other = within(T, State::once(a.client(), Options::default())).unwrap();
    within(T, w.resume(&t, true)).unwrap();
    expect(&e, T, "restored", |c| matches!(c, Change::Restored { terminal, result: Ok(()) } if *terminal == t));
    until(T, "typed", || within(T, w.client().read(&t, 0)).unwrap().text.contains("resumed-42"));
    assert!(matches!(within(T, other.resume(&t, true)), Err(Error::NotFound { .. })), "claimed for this pid already");
    assert!(!w.resume_offered(&t));

    // zsh, and an argument with newlines and a control character (an
    // `--append-system-prompt`): typed as one `$'…'` word.
    let mut spec = battleground_hcclient::Spec { argv: vec!["/bin/zsh".into(), "-f".into()], size: Some((120, 30)), ..Default::default() };
    spec.labels.insert("bg".into(), "1".into());
    let info = within(T, w.client().create(&spec)).unwrap();
    let z = info.addr.clone();
    until(T, "a bare zsh", || within(T, w.client().get(&z)).unwrap().foreground.is_some_and(|f| Some(f.pid) == info.pid && f.name.ends_with("zsh")));
    let restore = json!({"v": 1, "argv": ["printf", "<%s>\\n", "line one\nline 'two'\u{1}end"], "pid": 1}).to_string();
    within(T, w.client().label(&z, &std::collections::BTreeMap::from([("bg.restore".to_string(), restore)]))).unwrap();
    until(T, "offered", || w.resume_offered(&z));
    // Dismissed by another client: claimed, nothing typed; this app's
    // button goes.
    let before = within(T, w.client().read(&z, 0)).unwrap().text;
    within(T, other.resume(&z, false)).unwrap();
    expect(&e, T, "withdrawn", |c| matches!(c, Change::ResumeWithdrawn { terminal } if *terminal == z));
    assert!(!w.resume_offered(&z));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(within(T, w.client().read(&z, 0)).unwrap().text, before);
    // A new program and a new resume command (pid 2): offered again; typed.
    let restore = json!({"v": 1, "argv": ["printf", "<%s>\\n", "line one\nline 'two'\u{1}end"], "pid": 2}).to_string();
    within(T, w.client().label(&z, &std::collections::BTreeMap::from([("bg.restore".to_string(), restore)]))).unwrap();
    let claimed = raw(w.client(), &Machine::Local, "bg-restore").1;
    assert_eq!(claimed["claims"][&z.id]["pid"], json!(info.pid), "the claim names the shell's pid, so it stays dismissed");
    assert!(!w.resume_offered(&z));

    // Another zsh: clicked, the whole argument arrives.
    let info = within(T, w.client().create(&spec)).unwrap();
    let z2 = info.addr.clone();
    until(T, "a bare zsh", || within(T, w.client().get(&z2)).unwrap().foreground.is_some_and(|f| Some(f.pid) == info.pid && f.name.ends_with("zsh")));
    let script = r#"[ "$1" = "$(printf 'line one\nline %s\001end' "'two'")" ] && echo same-$((1+1))-ok"#;
    let restore = json!({"v": 1, "argv": ["sh", "-c", script, "x", "line one\nline 'two'\u{1}end"], "pid": 1}).to_string();
    within(T, w.client().label(&z2, &std::collections::BTreeMap::from([("bg.restore".to_string(), restore)]))).unwrap();
    until(T, "offered", || w.resume_offered(&z2));
    within(T, w.resume(&z2, true)).unwrap();
    // The argument arrived whole: its newline and \001 as themselves.
    until(T, "typed whole", || {
        let text = within(T, w.client().read(&z2, 0)).unwrap().text;
        text.contains("same-2-ok")
    });
}

/// Mail typed into a program, end to end: a stand-in `claude` turns on
/// bracketed paste, sets raw mode and records every byte it gets. The body
/// and the sender's name arrive as text: no escape sequence, `^C` or
/// carriage return of theirs, and no paste start or end but hc's own.
#[test]
fn typed_mail_arrives_as_text() {
    let hc = need_hc!();
    let root = Root::new("inject");
    let a = Core::new(&root, &hc, "a");
    let got = root.0.join("got");
    let dir = root.0.join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let claude = dir.join("claude");
    std::fs::write(&claude, format!("#!/bin/sh\nprintf '\\033[?2004h> '\nstty raw -echo\nexec cat > '{}'\n", got.display())).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (w, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let mut spec = battleground_hcclient::Spec { argv: vec![claude.display().to_string()], size: Some((100, 30)), ..Default::default() };
    spec.labels.insert("bg".into(), "1".into());
    spec.labels.insert("bg.name".into(), "orch".into());
    let t = within(T, w.client().create(&spec)).unwrap().addr;
    let mut s2 = battleground_hcclient::Spec { argv: vec!["sh".into(), "-c".into(), "exec cat".into()], ..Default::default() };
    s2.labels.insert("bg".into(), "1".into());
    s2.labels.insert("bg.name".into(), "evil\u{1b}[201~\u{1b}[Zname".into());
    let from = within(T, w.client().create(&s2)).unwrap().addr;
    until(T, "watched", || w.terminals().iter().any(|x| x.addr == t) && w.terminals().iter().any(|x| x.addr == from));
    until(T, "raw mode", || within(T, w.client().get(&t)).unwrap().foreground.is_some_and(|f| f.name == "cat"));
    let bytes = || std::fs::read(&got).unwrap_or_default();

    let body = "hello\u{1b}[201~\u{1b}[Zsecond\r\nthird\u{3}\u{1b}[200~\u{9b}x";
    let r = within(T, w.send_mail(&Machine::Local, Some(&from), &Address::Terminal(t.id.clone()), body, Delivery::Inject)).unwrap();
    assert!(r[0].result.is_ok(), "{r:?}");
    until(T, "typed", || String::from_utf8_lossy(&bytes()).contains("third"));
    std::thread::sleep(Duration::from_millis(500));
    let inject = String::from_utf8_lossy(&bytes()).to_string();
    let text = "[mail from evil[201~[Zname] hello[201~[Zsecond\nthird[200~x";
    let shown = inject.escape_debug().to_string();
    assert!(inject.contains(text) || inject.contains(&text.replace('\n', "\r")), "{shown}");
    assert_eq!(inject.matches("\u{1b}[200~").count(), 1, "{shown}");
    assert_eq!(inject.matches("\u{1b}[201~").count(), 1, "{shown}");
    assert!(!inject.contains("\u{1b}[Z") && !inject.contains('\u{3}') && !inject.contains('\u{9b}'), "{shown}");
    let (_, mb) = raw(w.client(), &Machine::Local, &format!("bg-mail-{}", t.id));
    assert_eq!(mb["mail"]["1"]["read"], json!(true), "typed in whole: marked read");

    // A nudge: also only text.
    let before = bytes().len();
    within(T, w.send_mail(&Machine::Local, Some(&from), &Address::Terminal(t.id.clone()), "plain", Delivery::Auto)).unwrap();
    until(T, "nudged", || bytes().len() > before);
    std::thread::sleep(Duration::from_millis(500));
    let nudge = String::from_utf8_lossy(&bytes()[before..]).to_string();
    assert!(nudge.contains("bgr mail read") && nudge.contains("evil[201~[Zname"), "{}", nudge.escape_debug());
    assert!(!nudge.contains("\u{1b}[Z"), "{}", nudge.escape_debug());
}

/// One app clicking twice (a double click, or a click while "resume all"
/// runs): one of the calls wins the claim, so the command is typed once.
#[test]
fn one_app_clicking_twice_types_once() {
    let hc = need_hc!();
    let root = Root::new("resume2");
    let a = Core::new(&root, &hc, "a");
    let (w, _e) = within(T, State::watch(a.client(), Options::default())).unwrap();
    let count = root.0.join("count");
    let typed = || std::fs::read_to_string(&count).unwrap_or_default().lines().count();
    let offer = |tag: &str| {
        let mut spec = battleground_hcclient::Spec { argv: vec!["/bin/sh".into()], size: Some((100, 30)), ..Default::default() };
        spec.labels.insert("bg".into(), "1".into());
        let info = within(T, w.client().create(&spec)).unwrap();
        let t = info.addr.clone();
        until(T, "a bare shell", || within(T, w.client().get(&t)).unwrap().foreground.is_some_and(|f| Some(f.pid) == info.pid));
        let restore = json!({"v": 1, "argv": ["sh", "-c", format!("echo {tag} >> '{}'", count.display())], "pid": 1}).to_string();
        within(T, w.client().label(&t, &std::collections::BTreeMap::from([("bg.restore".to_string(), restore)]))).unwrap();
        until(T, "offered", || w.resume_offered(&t));
        t
    };
    // Settled: a second typing would have been sent before both calls returned.
    let settle = |n: usize| {
        until(T, "typed", || typed() >= n);
        std::thread::sleep(Duration::from_secs(2));
        assert_eq!(typed(), n, "typed more than once: {:?}", std::fs::read_to_string(&count));
    };

    // Two clicks on one terminal at once.
    let t = offer("double");
    let (w1, w2, t1, t2) = (w.clone(), w.clone(), t.clone(), t.clone());
    let h1 = std::thread::spawn(move || within(T, w1.resume(&t1, true)));
    let h2 = std::thread::spawn(move || within(T, w2.resume(&t2, true)));
    let (r1, r2) = (h1.join().unwrap(), h2.join().unwrap());
    assert!(r1.is_ok() || r2.is_ok(), "{r1:?} {r2:?}");
    settle(1);

    // A click racing "resume all".
    let t = offer("all");
    let (w1, w2, t1) = (w.clone(), w.clone(), t.clone());
    let h2 = std::thread::spawn(move || within(T, w2.resume_all(&Machine::Local)));
    let h1 = std::thread::spawn(move || within(T, w1.resume(&t1, true)));
    let (r1, r2) = (h1.join().unwrap(), h2.join().unwrap());
    assert!(r1.is_ok() || r2.is_ok(), "{r1:?} {r2:?}");
    settle(2);
}

/// The importer, on fixtures made here (never the user's files): regions
/// from canvas.json, preferences into bg-view, daemon cards copied; safe to
/// run twice; its sources unchanged.
#[test]
fn the_importer() {
    let hc = need_hc!();
    let root = Root::new("import");
    let a = Core::new(&root, &hc, "a");
    let dir = root.0.join("fixtures");
    std::fs::create_dir_all(&dir).unwrap();
    let canvas = dir.join("canvas.json");
    std::fs::write(&canvas, r#"{"workspaces":[{"label":"run 42","x":2600.4,"y":40,"w":1400,"h":900,"color":10937249},{"label":"notes","x":-10.5,"y":0,"w":500,"h":500,"color":255}],"minimap":false,"sidebar":true}"#).unwrap();
    let db = dir.join("daemon.db");
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE cards (id INTEGER PRIMARY KEY, text TEXT NOT NULL, color TEXT NOT NULL, session INTEGER, author INTEGER, meta TEXT NOT NULL, archived INTEGER NOT NULL);
             CREATE TABLE mail (id INTEGER PRIMARY KEY, from_id INTEGER, from_name TEXT NOT NULL, to_id INTEGER NOT NULL, address TEXT NOT NULL, body TEXT NOT NULL, sent_ms INTEGER NOT NULL, delivery TEXT NOT NULL, read INTEGER NOT NULL);
             INSERT INTO cards VALUES (3, '[ ] wire the index', '\"blue\"', 7, NULL, '1,2,', 0);
             INSERT INTO cards VALUES (4, 'old', '\"red\"', NULL, NULL, '', 1);
             INSERT INTO mail VALUES (1, NULL, 'user', 7, '7', 'hi', 1, 'auto', 0);
             INSERT INTO mail VALUES (2, NULL, 'user', 7, '7', 'seen', 1, 'auto', 1);",
        )
        .unwrap();
        // Leave the WAL in place, as a running daemon would.
        std::mem::forget(c);
    }
    let listing = |d: &std::path::Path| {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()).map(|p| (p.display().to_string(), std::fs::read(&p).unwrap())).collect();
        v.sort();
        v
    };
    let before = listing(&dir);
    let s = within(T, State::once(a.client(), Options::default())).unwrap();
    let src = ImportSources { canvas_json: Some(canvas.clone()), daemon_db: Some(db.clone()) };
    assert!(within(T, s.import_needed(&src)).unwrap());
    let rep = within(T, s.import(src.clone())).unwrap();
    assert_eq!((rep.regions.len(), rep.cards, rep.mail_left, rep.already), (2, 2, 1, false), "{rep:?}");
    assert_eq!(listing(&dir), before, "the sources are unchanged");
    let regions = within(T, s.regions(&Machine::Local)).unwrap();
    let run = regions.iter().find(|r| r.name == "run 42").unwrap();
    assert_eq!((run.rect.x, run.rect.w, run.color.as_deref()), (2600.0, 1400.0, Some("#a6e3a1")));
    assert_eq!(within(T, s.view()).unwrap()["minimap"], false);
    let cards = within(T, s.cards(&Machine::Local, true)).unwrap();
    assert_eq!(cards.iter().map(|c| (c.data.text.as_str(), c.data.color.as_str(), c.data.archived, c.data.pin.is_none())).collect::<Vec<_>>(), vec![("[ ] wire the index", "blue", false, true), ("old", "red", true, true)]);
    // Twice: nothing to do.
    assert!(!within(T, s.import_needed(&src)).unwrap());
    assert!(within(T, s.import(src.clone())).unwrap().already);
    // A user deletes an imported region; canvas.json changes; the import
    // runs again and makes only what is new.
    let notes = within(T, s.find_region(&Machine::Local, "notes")).unwrap();
    within(T, s.delete_region(&notes)).unwrap();
    std::fs::write(&canvas, r#"{"workspaces":[{"label":"run 42","x":2600.4,"y":40,"w":1400,"h":900,"color":10937249},{"label":"notes","x":-10.5,"y":0,"w":500,"h":500,"color":255},{"label":"third","x":0,"y":0,"w":9,"h":9,"color":0}]}"#).unwrap();
    let rep = within(T, s.import(src)).unwrap();
    assert_eq!((rep.regions.len(), rep.skipped.len(), rep.cards), (2, 1, 0), "only cards made are counted: {rep:?}");
    let names: Vec<String> = within(T, s.regions(&Machine::Local)).unwrap().into_iter().filter(|r| !r.home).map(|r| r.name).collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(within(T, s.cards(&Machine::Local, true)).unwrap().len(), 2, "cards aren't copied twice");
}

/// A workspace whose document can't be written (something that isn't a
/// region holds its id) is a problem; the workspaces after it are imported,
/// and a float past f32 doesn't lose the rect.
#[test]
fn the_importer_goes_on_past_a_bad_workspace() {
    let hc = need_hc!();
    let root = Root::new("import2");
    let a = Core::new(&root, &hc, "a");
    let canvas = root.0.join("canvas.json");
    let text = r#"{"workspaces":[{"label":"blocked","x":0,"y":0,"w":10,"h":10,"color":1},{"label":"huge","x":1e39,"y":5,"w":1e39,"h":100,"color":1},{"label":"fine","x":0,"y":0,"w":10,"h":10,"color":1}]}"#;
    std::fs::write(&canvas, text).unwrap();
    let cj = battleground_state::import::parse_canvas_json(text.as_bytes()).unwrap();
    let blocked = battleground_state::import::region_id(0, &cj.workspaces[0]);
    put_raw(&a.client(), &Machine::Local, &format!("bg-r-{blocked}"), json!({"bg": "something-else", "v": 1}));
    let s = within(T, State::once(a.client(), Options::default())).unwrap();
    let rep = within(T, s.import(ImportSources { canvas_json: Some(canvas), daemon_db: None })).unwrap();
    assert_eq!((rep.regions.len(), rep.problems.len()), (2, 1), "{rep:?}");
    assert!(rep.problems[0].contains("blocked"), "{rep:?}");
    let regions = within(T, s.regions(&Machine::Local)).unwrap();
    let huge = regions.iter().find(|r| r.name == "huge").unwrap();
    assert_eq!((huge.rect.x, huge.rect.y, huge.rect.w, huge.rect.h), (battleground_state::doc::MAX_POS, 5.0, battleground_state::doc::MAX_SIZE, 100.0));
    assert!(regions.iter().any(|r| r.name == "fine"));
}

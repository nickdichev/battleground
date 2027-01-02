//! The import (docs/plans/sync-engine.md, S4 and S5) against isolated
//! herdr-cores: region documents an older client wrote are read through
//! `bg-sync` (their import applied in memory) without any write; a write
//! carries the import into the copy; the app (a watch client with the
//! relay) freezes them at `"v": 2` and imports them once, and a machine
//! away at first is imported when it is back. Skipped when `herdr-core`
//! isn't on PATH.

mod common;

use std::time::Duration;

use battleground_hcclient::{Client, Machine};
use battleground_state::doc::{self, Envelope, Kind};
use battleground_state::*;
use common::*;
use serde_json::{Value, json};

const L: Machine = Machine::Local;

fn relay() -> Options {
    Options { relay: true, ..Options::default() }
}

fn once(c: &std::sync::Arc<Client>) -> State {
    within(T, State::once(c.clone(), Options::default())).unwrap()
}

/// What an older client (before S5) leaves on a core: project `alpha`
/// with workspace `build` in it, holding `node` at (50, 60) inside it.
fn old_documents(c: &Client, m: &Machine, pid: &str, wid: &str, node: &NodeRef) {
    put_raw(c, m, "bg-regions", json!({"bg": "regions", "v": 1, "regions": {pid: {"ms": 1}, wid: {"ms": 2}}}));
    put_raw(c, m, &format!("bg-r-{pid}"), json!({"bg": "region", "v": 1, "name": format!("alpha {pid}"), "meta": {"kind": "project"}, "nodes": {}, "created": {"ms": 1}}));
    put_raw(
        c,
        m,
        &format!("bg-r-{wid}"),
        json!({"bg": "region", "v": 1, "name": format!("build {wid}"), "meta": {"project": pid}, "rect": {"x": 100, "y": 100, "w": 500, "h": 400},
            "nodes": {node.key(): {"x": 50, "y": 60, "placed": 5}}, "created": {"ms": 2}}),
    );
    put_raw(c, m, "bg-r-home", json!({"bg": "region", "v": 1, "color": "#112233", "nodes": {}}));
}

fn v_of(c: &Client, m: &Machine, name: &str) -> Value {
    raw(c, m, name).1["v"].clone()
}

fn shown_in(s: &State, n: &NodeRef) -> Option<(String, Option<(f64, f64)>)> {
    let c = s.canvas();
    let v = c.node(n)?;
    Some((v.region.as_ref()?.id.clone(), v.pos))
}

/// Reading shows an older client's documents through `bg-sync` and writes
/// nothing; a write carries them into the copy (unfrozen); the app freezes
/// them (an older client's write is then refused) and imports them once.
#[test]
fn old_documents_are_read_carried_then_frozen_and_imported_once() {
    let hc = need_hc!();
    let root = Root::new("import");
    let a = Core::new(&root, &hc, "a");
    let c = a.client();
    let t1 = cat(&c, L, "w1");
    let t2 = cat(&c, L, "w2");
    let bgr = once(&c);
    let (n1, n2) = (bgr.node_of(&t1).unwrap(), bgr.node_of(&t2).unwrap());
    old_documents(&c, &L, "pppppppp", "wwwwwwww", &n1);

    // Read: shown, nothing written.
    let bgr = once(&c);
    within(T, bgr.load_all());
    assert_eq!(shown_in(&bgr, &n1), Some(("wwwwwwww".into(), Some((150.0, 160.0)))));
    let w = within(T, bgr.find_region(&L, "build wwwwwwww")).unwrap();
    assert_eq!(w, RegionKey::new(L, "wwwwwwww"));
    assert_eq!(bgr.canvas().project_of(&w), Some(RegionKey::new(L, "pppppppp")));
    assert_eq!(raw(&c, &L, "bg-sync").0, 0, "a read writes nothing");

    // A write: the import goes in with it; nothing is frozen.
    within(T, bgr.place(&n2, &w, Some((110.0, 120.0)))).unwrap();
    let m = syncmodel::read(&within(T, bgr.sync_doc(&L)).unwrap());
    assert!(m.regions["wwwwwwww"].live() && m.projects["pppppppp"].live());
    assert_eq!(m.place[&n1.key()].as_ref().and_then(|p| p.r.as_deref()), Some("wwwwwwww"));
    assert_eq!(m.place[&n2.key()].as_ref().map(|p| p.pos), Some(Some((10.0, 20.0))));
    assert_eq!(v_of(&c, &L, "bg-regions"), 1);

    // The app: frozen, then imported; the canvas is the same.
    let (app, _e) = within(T, State::watch(c.clone(), relay())).unwrap();
    until(T, "frozen", || ["bg-regions", "bg-r-home", "bg-r-pppppppp", "bg-r-wwwwwwww"].iter().all(|d| v_of(&c, &L, d) == doc::FROZEN));
    until(T, "the app reads it", || {
        shown_in(&app, &n1) == Some(("wwwwwwww".into(), Some((150.0, 160.0)))) && shown_in(&app, &n2) == Some(("wwwwwwww".into(), Some((110.0, 120.0))))
    });
    // An older client checks the envelope before it writes: read-only now.
    assert_eq!(doc::envelope(Kind::Region, &raw(&c, &L, "bg-r-wwwwwwww").1), Envelope::Newer(doc::FROZEN));
    // What it has kept: the content, under `"v": 2`.
    assert_eq!(raw(&c, &L, "bg-r-wwwwwwww").1["nodes"][n1.key()]["x"], 50);
    let imported = || syncmodel::read(&within(T, app.sync_doc(&L)).unwrap()).imported;
    until(T, "recorded", || imported().get(&app.core_id()).is_some_and(|i| i.docs.get("bg-regions") == Some(&raw(&c, &L, "bg-regions").0)));
    // Once: the app's writes and moves since aren't undone.
    within(T, app.place(&n1, &RegionKey::home(L), Some((1.0, 2.0)))).unwrap();
    let v = raw(&c, &L, "bg-sync").0;
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(shown_in(&app, &n1), Some(("home".into(), Some((1.0, 2.0)))));
    assert_eq!(raw(&c, &L, "bg-sync").0, v, "no import again");
    let bgr = once(&c);
    within(T, bgr.load_all());
    assert_eq!(shown_in(&bgr, &n1), Some(("home".into(), Some((1.0, 2.0)))));
    assert!(app.relay_problems().is_empty(), "{:?}", app.relay_problems());
}

/// b is away when the app starts: a's documents are imported; b's are
/// frozen and imported once it is back, and the relay carries them to b,
/// where `bgr` reads them from its own copy.
#[test]
fn a_machine_away_at_first_is_imported_when_back() {
    let hc = need_hc!();
    let p = pair("importback", &hc);
    let (ca, cb) = (p.a.client(), p.b.client());
    p.add_b(&ca);
    let tb = cat(&cb, L, "wb");
    let nb = once(&cb).node_of(&tb).unwrap();
    old_documents(&cb, &L, "qqqqqqqq", "bbbbbbbb", &nb);
    let ta = cat(&ca, L, "wa");
    let na = once(&ca).node_of(&ta).unwrap();
    old_documents(&ca, &L, "pppppppp", "aaaaaaaa", &na);

    p.b.cut();
    until(T, "b down", || ca.machine("b").is_none_or(|m| !m.usable()));
    let (app, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    until(T, "a's imported", || shown_in(&app, &na).is_some_and(|(r, _)| r == "aaaaaaaa") && v_of(&ca, &L, "bg-regions") == doc::FROZEN);
    assert!(app.canvas().region(&RegionKey::new(L, "bbbbbbbb")).is_none(), "b wasn't read");

    p.b.up();
    until(Duration::from_secs(40), "b's frozen and imported once back", || {
        v_of(&cb, &L, "bg-regions") == doc::FROZEN && app.canvas().region(&RegionKey::new(L, "bbbbbbbb")).is_some() && shown_in(&app, &nb).is_some_and(|(r, _)| r == "bbbbbbbb")
    });
    assert_eq!(v_of(&cb, &L, "bg-r-bbbbbbbb"), doc::FROZEN);
    // The relay carries it to b; b's bgr reads it from its own copy, a's regions too.
    until(Duration::from_secs(40), "b reads the relayed copy", || {
        let s = once(&cb);
        within(T, s.load_all());
        let m = within(T, s.sync_doc(&L)).map(|d| syncmodel::read(&d)).ok();
        m.is_some_and(|m| m.regions.get("bbbbbbbb").is_some_and(|a| a.live()) && m.regions.get("aaaaaaaa").is_some_and(|a| a.live()))
            && shown_in(&s, &nb).is_some_and(|(r, _)| r == "bbbbbbbb")
            && s.canvas().region(&RegionKey::new(L, "aaaaaaaa")).is_some()
    });
}

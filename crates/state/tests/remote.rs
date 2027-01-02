//! `crates/state` across two isolated herdr-cores on this machine, `a`
//! (the app's) and `b`, joined with `hc machine add --via`. Since S5 the
//! canvas is one document (`bg-sync`) that every client writes in its own
//! core's copy and the app relays. Skipped when `herdr-core` isn't on PATH.

mod common;

use std::time::Duration;

use battleground_hcclient::{Addr, Link, Machine};
use battleground_state::*;
use common::*;
use serde_json::json;

const L: Machine = Machine::Local;

fn b() -> Machine {
    Machine::named("b")
}

fn region(name: &str, x: f64) -> NewRegion {
    NewRegion { name: name.into(), rect: (x, 0.0, 1000.0, 600.0), ..NewRegion::default() }
}

fn shown_in(s: &State, n: &NodeRef) -> Option<RegionKey> {
    s.canvas().node(n).and_then(|v| v.region.clone())
}

fn relay() -> Options {
    Options { relay: true, ..Options::default() }
}

/// Workspaces hold nodes from both machines, each shown once, wherever the
/// workspace was made. On b (which didn't add a) the relayed copy shows the
/// same workspaces, a's terminal as a placeholder with its label; b's move
/// of its own terminal is one write, and the app shows it there.
#[test]
fn regions_holding_nodes_from_several_machines() {
    let hc = need_hc!();
    let p = pair("mix", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    let ta = cat(&ca, L, "ta");
    let tb = cat(&ca, b(), "tb");
    until(T, "both watched", || w.terminals().iter().filter(|t| t.addr == ta || t.addr == tb).count() == 2);
    let (na, nb) = (w.node_of(&ta).unwrap(), w.node_of(&tb).unwrap());
    assert_eq!(nb.core(), Some(p.b.id.as_str()));

    let ra = within(T, w.create_region(&L, region("laptop's", 0.0))).unwrap();
    // Made "on b": every workspace is in every copy, this computer's key.
    let rb = within(T, w.create_region(&b(), region("box's", 2000.0))).unwrap();
    assert_eq!(rb.machine, L);
    within(T, w.place(&na, &rb, Some((2100.0, 10.0)))).unwrap();
    within(T, w.place(&nb, &ra, Some((100.0, 10.0)))).unwrap();
    assert_eq!(shown_in(&w, &na), Some(rb.clone()));
    assert_eq!(shown_in(&w, &nb), Some(ra.clone()));
    assert_eq!(w.canvas().node(&na).unwrap().label.as_deref(), Some("ta · core-a"));

    // `bgr` on b reads the relayed copy in its own core.
    let cb = p.b.client();
    until(Duration::from_secs(30), "b has the copy", || {
        let s = within(T, State::once(cb.clone(), Options::default())).unwrap();
        within(T, s.load_all());
        s.canvas().region(&rb).is_some()
    });
    let on_b = within(T, State::once(cb.clone(), Options::default())).unwrap();
    let regions = within(T, on_b.regions(&L)).unwrap();
    let there = regions.iter().find(|r| r.key == rb).unwrap();
    let member = there.nodes.iter().find(|n| n.r == na).unwrap();
    assert_eq!((member.what.clone(), member.label.as_deref()), (NodeWhat::Placeholder(Why::MachineNotAdded), Some("ta · core-a")));
    let nb_there = on_b.node_of(&Addr::local(tb.id.clone())).unwrap();
    assert_eq!(nb_there, nb, "the same key from either core");
    assert_eq!(shown_in(&on_b, &nb), Some(ra.clone()), "b's terminal where a put it");

    // b moves its own terminal into a workspace it makes: one write, in b's copy.
    let rb2 = within(T, on_b.create_region(&L, region("box's second", 4000.0))).unwrap();
    within(T, on_b.place(&nb, &rb2, Some((4100.0, 10.0)))).unwrap();
    until(T, "a shows it there", || shown_in(&w, &nb) == Some(rb2.clone()));
    let count = w.canvas().regions.iter().flat_map(|r| &r.nodes).filter(|v| v.r == nb).count();
    assert_eq!(count, 1);
    assert!(w.relay_problems().is_empty(), "{:?}", w.relay_problems());
}

/// b goes down (decision 2 of the plan): the canvas stays writable, b's
/// terminals can be moved and its workspaces changed; only b's own
/// documents (cards, mail) are refused before anything is sent. b's Inbox
/// is dimmed. When b is back, nothing needs repair.
#[test]
fn an_unreachable_machine() {
    let hc = need_hc!();
    let p = pair("down", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    let ta = cat(&ca, L, "ta");
    let tb = cat(&ca, b(), "tb");
    until(T, "watched", || w.terminals().iter().filter(|t| t.addr == ta || t.addr == tb).count() == 2);
    let (na, nb) = (w.node_of(&ta).unwrap(), w.node_of(&tb).unwrap());
    let rb = within(T, w.create_region(&b(), region("there", 2000.0))).unwrap();
    within(T, w.place(&na, &rb, Some((2050.0, 10.0)))).unwrap();
    within(T, w.place(&nb, &RegionKey::home(b()), Some((30.0, 10.0)))).unwrap();

    p.b.cut();
    expect(&e, T, "b down", |c| matches!(c, Change::Machine { name, link: Some(l) } if name == "b" && !l.is_connected()));
    let g = w.canvas().region(&rb).cloned().unwrap();
    assert_eq!(g.access, Access::Write);
    let inbox = w.canvas().region(&RegionKey::home(b())).cloned().unwrap();
    assert!(matches!(inbox.access, Access::Dimmed(Why::Unreachable { .. })), "{:?}", inbox.access);
    within(T, w.update_region(&rb, RegionChange::Name("still there".into()))).unwrap();
    within(T, w.place(&nb, &rb, Some((2300.0, 10.0)))).unwrap();
    assert_eq!(shown_in(&w, &nb), Some(rb.clone()));
    assert!(matches!(within(T, w.add_card(&b(), NewCard { text: "x".into(), ..NewCard::default() })), Err(Error::DidNotHappen { .. })));

    p.b.up();
    expect(&e, Duration::from_secs(30), "b back", |c| matches!(c, Change::Machine { name, link: Some(Link::Connected) } if name == "b"));
    std::thread::sleep(Duration::from_millis(1500));
    let g = w.canvas().region(&rb).cloned().unwrap();
    assert_eq!((g.name.as_str(), g.nodes.len()), ("still there", 2));
    assert_eq!(shown_in(&w, &na), Some(rb.clone()));
}

/// `hc machine rm`: b's terminals and cards become placeholders where they
/// are placed, nothing is deleted; adding it again brings them back.
#[test]
fn a_machine_removed_and_added_again() {
    let hc = need_hc!();
    let p = pair("rm", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    let tb = cat(&ca, b(), "tb");
    until(T, "watched", || w.terminals().iter().any(|t| t.addr == tb));
    let nb = w.node_of(&tb).unwrap();
    let ra = within(T, w.create_region(&L, region("here", 0.0))).unwrap();
    within(T, w.place(&nb, &ra, Some((10.0, 10.0)))).unwrap();
    let card = within(T, w.add_card(&b(), NewCard { text: "on b".into(), region: Some((ra.clone(), Some((300.0, 10.0)))), ..NewCard::default() })).unwrap();
    let cn = w.card_node(&card).unwrap();

    within(T, ca.call_raw("machine.rm", json!({"machine": "b"}), &L)).unwrap();
    expect(&e, T, "b removed", |c| matches!(c, Change::Machine { name, link: None } if name == "b"));
    until(T, "a placeholder", || w.canvas().node(&nb).is_some_and(|v| v.what == NodeWhat::Placeholder(Why::MachineNotAdded)));
    let v = w.canvas().node(&nb).cloned().unwrap();
    assert_eq!((v.label.as_deref(), v.region), (Some("tb · core-b"), Some(ra.clone())));
    assert_eq!(w.canvas().node(&cn).map(|v| v.what.clone()), Some(NodeWhat::Placeholder(Why::MachineNotAdded)));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(placed_in(&ca, &ra, &nb) && placed_in(&ca, &ra, &cn), "nothing deleted");

    p.add_b(&ca);
    until(T, "back", || w.canvas().node(&nb).is_some_and(|v| v.what == NodeWhat::Terminal(tb.clone())));
    assert_eq!(w.canvas().node(&cn).map(|v| v.what.clone()), Some(NodeWhat::Card(card)));
}

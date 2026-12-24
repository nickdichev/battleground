//! `crates/state` across two isolated herdr-cores on this machine, `a`
//! (the app's) and `b`, joined with `hc machine add --via`. Skipped when
//! `herdr-core` isn't on PATH.

mod common;

use std::time::Duration;

use battleground_hcclient::{Link, Machine};
use battleground_state::*;
use common::*;
use serde_json::json;

fn b() -> Machine {
    Machine::named("b")
}

fn region(name: &str, x: f64) -> NewRegion {
    NewRegion { name: name.into(), rect: (x, 0.0, 1000.0, 600.0), ..NewRegion::default() }
}

fn shown_in(s: &State, n: &NodeRef) -> Option<RegionKey> {
    s.canvas().node(n).and_then(|v| v.region.clone())
}

fn has_entry(client: &battleground_hcclient::Client, r: &RegionKey, n: &NodeRef) -> bool {
    raw(client, &r.machine, &r.doc()).1["nodes"].get(n.key()).is_some()
}

/// Regions on either machine hold nodes from both; each node shows once;
/// near beats far, whatever the stamp; repair keeps far entries another
/// viewer may be showing.
#[test]
fn regions_holding_nodes_from_several_machines() {
    let hc = need_hc!();
    let p = pair("mix", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, _e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    let ta = cat(&ca, Machine::Local, "ta");
    let tb = cat(&ca, b(), "tb");
    until(T, "both watched", || w.terminals().iter().filter(|t| t.addr == ta || t.addr == tb).count() == 2);
    let (na, nb) = (w.node_of(&ta).unwrap(), w.node_of(&tb).unwrap());
    assert_eq!(nb.core(), Some(p.b.id.as_str()));

    let ra = within(T, w.create_region(&Machine::Local, region("laptop's", 0.0))).unwrap();
    let rb = within(T, w.create_region(&b(), region("box's", 2000.0))).unwrap();
    within(T, w.place(&na, &rb, Some((2100.0, 10.0)))).unwrap();
    within(T, w.place(&nb, &ra, Some((100.0, 10.0)))).unwrap();
    assert_eq!(shown_in(&w, &na), Some(rb.clone()));
    assert_eq!(shown_in(&w, &nb), Some(ra.clone()));
    let label = w.canvas().node(&na).unwrap().label.clone();
    assert_eq!(label.as_deref(), Some("ta · core-a"));

    // `bgr` on b (its own core; a isn't added there): b's region, with a's
    // terminal as a placeholder showing its label; tb is unplaced for it.
    let on_b = within(T, State::once(p.b.client(), Options::default())).unwrap();
    let rb_there = RegionKey::new(Machine::Local, rb.id.clone());
    let regions = within(T, on_b.regions(&Machine::Local)).unwrap();
    let there = regions.iter().find(|r| r.key == rb_there).unwrap();
    let member = there.nodes.iter().find(|n| n.r == na).unwrap();
    assert_eq!((member.what.clone(), member.label.as_deref()), (NodeWhat::Placeholder(Why::MachineNotAdded), Some("ta · core-a")));
    let nb_there = on_b.node_of(&battleground_hcclient::Addr::local(tb.id.clone())).unwrap();
    assert_eq!(nb_there, nb, "the same key from either core");
    assert!(on_b.canvas().unplaced.iter().any(|u| u.r == nb));

    // b moves its own terminal into its own region: near for everyone, and
    // newer, so it leaves a's region on a too; a's repair drops the old one.
    let rb2 = within(T, on_b.create_region(&Machine::Local, region("box's second", 4000.0))).unwrap();
    within(T, on_b.place(&nb, &rb2, Some((4100.0, 10.0)))).unwrap();
    let rb2_from_a = RegionKey::new(b(), rb2.id.clone());
    until(T, "a shows tb in b's region", || shown_in(&w, &nb) == Some(rb2_from_a.clone()));
    until(T, "a's repair dropped the old entry", || !has_entry(&ca, &ra, &nb));

    // a drags its terminal into its own region: near, wins.
    within(T, w.place(&na, &ra, Some((200.0, 10.0)))).unwrap();
    assert_eq!(shown_in(&w, &na), Some(ra.clone()));
    // b forges a far entry for a's terminal at 2^53: it can't take it away.
    let forged = json!({"x": 1, "y": 1, "placed": 1u64 << 53, "label": "forged"});
    let (v, mut doc) = raw(&ca, &b(), &rb2_from_a.doc());
    doc["nodes"][na.key()] = forged;
    within(T, ca.doc_set(&b(), &rb2_from_a.doc(), &doc, v)).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(shown_in(&w, &na), Some(ra.clone()), "near beats far");
    assert!(has_entry(&ca, &rb2_from_a, &na), "repair keeps a far entry on another core than the shown one");
    // For b (which can't read a's region) the far entry is where ta is.
    let b_view = within(T, on_b.regions(&Machine::Local)).unwrap();
    assert!(b_view.iter().any(|r| r.key.id == rb2.id && r.nodes.iter().any(|n| n.r == na)));
    drop(on_b);
}

/// b goes down: its regions are drawn from the last copy, dimmed; edits to
/// them are refused before anything is sent, except a drag out into a near
/// region. When b is back, repair finishes the interrupted move.
#[test]
fn an_unreachable_machine() {
    let hc = need_hc!();
    let p = pair("down", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    let ta = cat(&ca, Machine::Local, "ta");
    let tb = cat(&ca, b(), "tb");
    until(T, "watched", || w.terminals().iter().filter(|t| t.addr == ta || t.addr == tb).count() == 2);
    let (na, nb) = (w.node_of(&ta).unwrap(), w.node_of(&tb).unwrap());
    let ra = within(T, w.create_region(&Machine::Local, region("here", 0.0))).unwrap();
    let rb = within(T, w.create_region(&b(), region("there", 2000.0))).unwrap();
    within(T, w.place(&na, &rb, Some((2050.0, 10.0)))).unwrap();
    within(T, w.place(&nb, &rb, Some((2300.0, 10.0)))).unwrap();

    p.b.cut();
    expect(&e, T, "b down", |c| matches!(c, Change::Machine { name, link: Some(l) } if name == "b" && !l.is_connected()));
    let g = w.canvas().region(&rb).cloned().unwrap();
    assert!(matches!(g.access, Access::Dimmed(Why::Unreachable { .. })), "{:?}", g.access);
    assert_eq!(g.nodes.len(), 2, "drawn from the last copy");
    assert!(matches!(within(T, w.update_region(&rb, RegionChange::Name("x".into()))), Err(Error::DidNotHappen { .. })));
    assert!(matches!(within(T, w.place(&na, &rb, Some((2060.0, 10.0)))), Err(Error::DidNotHappen { .. })));
    assert!(matches!(within(T, w.add_card(&b(), NewCard { text: "x".into(), ..NewCard::default() })), Err(Error::DidNotHappen { .. })));
    // Drags out into a near region win at once.
    within(T, w.place(&na, &ra, Some((50.0, 10.0)))).unwrap();
    within(T, w.place(&nb, &ra, Some((60.0, 10.0)))).unwrap();
    assert_eq!(shown_in(&w, &na), Some(ra.clone()));
    assert_eq!(shown_in(&w, &nb), Some(ra.clone()));

    p.b.up();
    expect(&e, Duration::from_secs(30), "b back", |c| matches!(c, Change::Machine { name, link: Some(Link::Connected) } if name == "b"));
    // b's terminal: its old entry in b's region is near and older: repaired.
    until(T, "tb's old entry dropped", || !has_entry(&ca, &rb, &nb));
    // a's terminal: its entry in b's region is far, on another core than
    // the shown one: kept (a viewer that can't read a's region shows it).
    std::thread::sleep(Duration::from_millis(1500));
    assert!(has_entry(&ca, &rb, &na));
    assert_eq!(shown_in(&w, &na), Some(ra.clone()));
    let g = w.canvas().region(&rb).cloned().unwrap();
    assert_eq!(g.access, Access::Write);
    assert!(g.nodes.is_empty(), "nothing shown twice");
}

/// `hc machine rm`: b's regions leave the canvas, its terminals in local
/// regions become placeholders, nothing is deleted; adding it again
/// brings everything back.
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
    let ra = within(T, w.create_region(&Machine::Local, region("here", 0.0))).unwrap();
    let rb = within(T, w.create_region(&b(), region("there", 2000.0))).unwrap();
    within(T, w.place(&nb, &ra, Some((10.0, 10.0)))).unwrap();
    let card = within(T, w.add_card(&b(), NewCard { text: "on b".into(), region: Some((ra.clone(), Some((300.0, 10.0)))), ..NewCard::default() })).unwrap();
    let cn = w.card_node(&card).unwrap();

    within(T, ca.call_raw("machine.rm", json!({"machine": "b"}), &Machine::Local)).unwrap();
    expect(&e, T, "b removed", |c| matches!(c, Change::Machine { name, link: None } if name == "b"));
    until(T, "b's region gone", || w.canvas().region(&rb).is_none());
    let v = w.canvas().node(&nb).cloned().unwrap();
    assert_eq!((v.what, v.label.as_deref(), v.region), (NodeWhat::Placeholder(Why::MachineNotAdded), Some("tb · core-b"), Some(ra.clone())));
    assert_eq!(w.canvas().node(&cn).map(|v| v.what.clone()), Some(NodeWhat::Placeholder(Why::MachineNotAdded)));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(has_entry(&ca, &ra, &nb) && has_entry(&ca, &ra, &cn), "nothing deleted");

    p.add_b(&ca);
    until(T, "back", || w.canvas().node(&nb).is_some_and(|v| v.what == NodeWhat::Terminal(tb.clone())));
    until(T, "b's region back", || w.canvas().region(&rb).is_some());
    assert_eq!(w.canvas().node(&cn).map(|v| v.what.clone()), Some(NodeWhat::Card(card)));
}

/// A local node moved into a host's region (near to far), stopped after
/// the target's write: the move is undone (the near entry ranks first),
/// with a hidden entry left in the host's region, which repair keeps.
#[test]
fn a_crash_moving_a_local_node_into_a_hosts_region() {
    let hc = need_hc!();
    let p = pair("nearfar", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (w, _e) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    let ta = cat(&ca, Machine::Local, "ta");
    until(T, "watched", || w.terminals().iter().any(|t| t.addr == ta));
    let na = w.node_of(&ta).unwrap();
    let ra = within(T, w.create_region(&Machine::Local, region("here", 0.0))).unwrap();
    let rb = within(T, w.create_region(&b(), region("there", 2000.0))).unwrap();
    within(T, w.place(&na, &ra, Some((10.0, 10.0)))).unwrap();

    let dying = within(T, State::once(ca.clone(), Options { halt_after_writes: Some(1), ..Options::default() })).unwrap();
    assert_eq!(within(T, dying.place(&na, &rb, Some((2010.0, 10.0)))), Err(Error::Halted));
    assert!(has_entry(&ca, &rb, &na) && has_entry(&ca, &ra, &na));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(shown_in(&w, &na), Some(ra.clone()), "the move is undone");
    assert!(has_entry(&ca, &rb, &na), "the hidden far entry stays");
    assert!(has_entry(&ca, &ra, &na));
}

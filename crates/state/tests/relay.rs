//! The relay (docs/plans/sync-engine.md, S3) across two isolated
//! herdr-cores, `a` (the app's, with the relay) having added `b`. Skipped
//! when `herdr-core` isn't on PATH. The op is a trivial one (a key in a
//! root map), not the canvas model.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use battleground_hcclient::Machine;
use battleground_state::loro::{LoroDoc, LoroValue};
use battleground_state::syncstore::{self, NAME};
use battleground_state::*;
use common::*;
use serde_json::{Value, json};

const L: Machine = Machine::Local;

fn b() -> Machine {
    Machine::named("b")
}

fn relay() -> Options {
    Options { relay: true, ..Options::default() }
}

/// Set `k` to `v` in root map `t`, only when it doesn't hold it already.
fn set(d: &LoroDoc, k: &str, v: i64) -> Result<(), Error> {
    let m = d.get_map("t");
    if m.get(k).and_then(|x| x.into_value().ok()) != Some(LoroValue::I64(v)) {
        m.insert(k, v).map_err(|e| Error::Invalid(e.to_string()))?;
    }
    Ok(())
}

/// The keys of `s`'s own core's copy, read now.
fn keys(s: &State) -> BTreeMap<String, i64> {
    let d = within(T, s.sync_doc(&L)).unwrap();
    let mut out = BTreeMap::new();
    d.get_map("t").for_each(|k, v| {
        if let Ok(LoroValue::I64(i)) = v.into_value() {
            out.insert(k.to_string(), i);
        }
    });
    out
}

fn ops(s: &State) -> BTreeMap<u64, u64> {
    syncstore::ops(&within(T, s.sync_doc(&L)).unwrap())
}

fn want(kv: &[(&str, i64)]) -> BTreeMap<String, i64> {
    kv.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

fn once(c: &std::sync::Arc<battleground_hcclient::Client>) -> State {
    within(T, State::once(c.clone(), Options::default())).unwrap()
}

/// Both machines edit, together and then while apart; the relay merges
/// them, and b's edits made while its line was cut reach a when it comes
/// back (and a's reach b). A watch client without the relay copies
/// nothing. The relay makes no edits of its own.
#[test]
fn copies_edited_apart_merge_and_a_machine_that_comes_back() {
    let hc = need_hc!();
    let p = pair("relaymerge", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (sa, sb) = (once(&ca), once(&p.b.client()));
    let (pa, pb) = (syncstore::peer_of(&p.a.id).unwrap(), syncstore::peer_of(&p.b.id).unwrap());

    // No relay: nothing reaches b.
    let (plain, _e0) = within(T, State::watch(ca.clone(), Options::default())).unwrap();
    within(T, sa.sync_update(&L, |d| set(d, "a1", 1))).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(raw(&p.b.client(), &L, NAME).1.is_null(), "a watch client without the relay wrote b's copy");
    drop(plain);

    let (w, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    within(T, sb.sync_update(&L, |d| set(d, "b1", 2))).unwrap();
    let both = want(&[("a1", 1), ("b1", 2)]);
    until(T, "merged both ways", || keys(&sa) == both && keys(&sb) == both);
    assert_eq!(ops(&sa), BTreeMap::from([(pa, 1), (pb, 1)]), "no edits of the relay's own");
    assert_eq!(ops(&sb), ops(&sa));

    // Apart: b's line is cut; each edits its own copy.
    p.b.cut();
    until(T, "b down", || ca.machine("b").is_none_or(|m| !m.usable()));
    within(T, sa.sync_update(&L, |d| set(d, "a2", 3))).unwrap();
    within(T, sb.sync_update(&L, |d| set(d, "b2", 4))).unwrap();
    within(T, sb.sync_update(&L, |d| set(d, "a1", 10))).unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(keys(&sa), want(&[("a1", 1), ("a2", 3), ("b1", 2)]), "nothing crosses while apart");

    // Back: merged both ways, b's later write to a1 winning.
    p.b.up();
    let all = want(&[("a1", 10), ("a2", 3), ("b1", 2), ("b2", 4)]);
    until(Duration::from_secs(40), "merged after b came back", || keys(&sa) == all && keys(&sb) == all);
    assert_eq!(ops(&sa), BTreeMap::from([(pa, 2), (pb, 3)]));
    assert_eq!(ops(&sb), ops(&sa));
    assert!(w.relay_problems().is_empty(), "{:?}", w.relay_problems());
    let status = within(T, sa.sync_status());
    assert!(status.iter().all(|c| c.merge.is_none()), "{status:?}");
}

/// A write to a's copy lands while the relay holds a merge read from the
/// version before it: the relay's write loses the compare-and-swap, reads
/// again, imports again, and the racing write survives on both machines.
#[test]
fn a_write_racing_the_relay_survives() {
    let hc = need_hc!();
    let p = pair("relayrace", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (sa, sb) = (once(&ca), once(&p.b.client()));
    let hold = p.a.dir.join("hold");
    let at = hold.with_extension("at");
    let (w, _e) = within(T, State::watch(ca.clone(), Options { relay_hold: Some(hold.clone()), ..relay() })).unwrap();
    within(T, sa.sync_update(&L, |d| set(d, "base", 0))).unwrap();
    until(T, "base on b", || keys(&sb) == want(&[("base", 0)]));
    // Quiet: the rounds the echo of the relay's own write wakes are over.
    std::thread::sleep(Duration::from_millis(1000));

    let _ = std::fs::remove_file(&at);
    std::fs::write(&hold, "").unwrap();
    within(T, sb.sync_update(&L, |d| set(d, "from_b", 1))).unwrap();
    until(T, "the relay holding a merge for a", || at.exists());
    let before = w.conflicts();
    within(T, sa.sync_update(&L, |d| set(d, "race", 2))).unwrap();
    std::fs::remove_file(&hold).unwrap();

    let all = want(&[("base", 0), ("from_b", 1), ("race", 2)]);
    until(T, "both have everything", || keys(&sa) == all && keys(&sb) == all);
    assert!(w.conflicts() > before, "the relay's write at the old version conflicted");
    assert!(w.relay_problems().is_empty(), "{:?}", w.relay_problems());
}

/// Two cores whose ids give one peer id: the relay refuses both before
/// loading either, reports it (and so does `bgr sync status`), and writes
/// neither.
#[test]
fn a_peer_id_collision_is_refused() {
    let hc = need_hc!();
    let mut p = pair("relaypeer", &hc);
    // b's core id: a's with both halves XORed by the same value, so a
    // different id with the same peer id. b hasn't started yet.
    let hi = u64::from_str_radix(&p.a.id[..16], 16).unwrap() ^ 0x5a;
    let lo = u64::from_str_radix(&p.a.id[16..], 16).unwrap() ^ 0x5a;
    p.b.id = format!("{hi:016x}{lo:016x}");
    let state = p.b.dir.join("state/herdr-core").join(&p.b.session);
    std::fs::write(state.join("core.json"), json!({"id": p.b.id, "name": "core-b"}).to_string()).unwrap();
    assert_ne!(p.a.id, p.b.id);
    assert_eq!(syncstore::peer_of(&p.a.id), syncstore::peer_of(&p.b.id));

    let ca = p.a.client();
    p.add_b(&ca);
    let (sa, sb) = (once(&ca), once(&p.b.client()));
    assert_eq!(within(T, sb.sync_status())[0].core.as_deref(), Some(p.b.id.as_str()), "b runs with the id written");
    within(T, sa.sync_update(&L, |d| set(d, "x", 1))).unwrap();
    within(T, sb.sync_update(&L, |d| set(d, "x", 2))).unwrap();
    let (va, vb) = (raw(&ca, &L, NAME).0, raw(&p.b.client(), &L, NAME).0);

    let (w, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    until(T, "both reported", || w.relay_problems().len() == 2);
    for (m, e) in w.relay_problems() {
        assert!(matches!(&e, Error::Unmergeable { why, .. } if why.contains("peer id")), "{m}: {e:?}");
    }
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!((raw(&ca, &L, NAME).0, raw(&p.b.client(), &L, NAME).0), (va, vb), "neither written");
    assert_eq!((keys(&sa), keys(&sb)), (want(&[("x", 1)]), want(&[("x", 2)])));
    let status = within(T, sa.sync_status());
    assert_eq!(status.len(), 2);
    assert!(status.iter().all(|c| matches!(c.merge, Some(Error::Unmergeable { .. }))), "{status:?}");
}

/// Hostile bytes in b's copy: reported, never written over, and the relay
/// goes on: once b's copy is gone, it gets a's.
#[test]
fn hostile_bytes_on_b_do_not_stop_the_relay() {
    let hc = need_hc!();
    let p = pair("relayhostile", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let cb = p.b.client();
    let (sa, sb) = (once(&ca), once(&cb));
    let pb = syncstore::peer_of(&p.b.id).unwrap();
    use base64::Engine as _;
    let junk: Vec<u8> = (0..4096).map(|_| fastrand::u8(..)).collect();
    let hostile = json!({"bg": "sync", "v": 1, "lib": syncstore::LIB, "peer": syncstore::peer_hex(pb), "snap": base64::engine::general_purpose::STANDARD.encode(junk)});
    let vb = put_raw(&cb, &L, NAME, hostile.clone());

    let (w, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    within(T, sa.sync_update(&L, |d| set(d, "a", 1))).unwrap();
    until(T, "b reported", || matches!(w.relay_problems().get(&b()), Some(Error::Corrupt { .. })));
    within(T, sa.sync_update(&L, |d| set(d, "a2", 2))).unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    assert_eq!(raw(&cb, &L, NAME), (vb, hostile), "never written over");
    assert!(!w.relay_problems().contains_key(&L), "{:?}", w.relay_problems());
    let status = within(T, sa.sync_status());
    assert!(matches!(&status[1].read, Ok(i) if matches!(i.problem, Some(Error::Corrupt { .. }))), "{status:?}");

    // The owner clears b's copy: the relay, still running, fills it.
    put_raw(&cb, &L, NAME, Value::Null);
    let all = want(&[("a", 1), ("a2", 2)]);
    until(T, "b filled", || keys(&sb) == all);
    until(T, "problem cleared", || w.relay_problems().is_empty());
}

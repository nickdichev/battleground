//! The relay (docs/plans/sync-engine.md, S3) across two isolated
//! herdr-cores, `a` (the app's, with the relay) having added `b`. Skipped
//! when `herdr-core` isn't on PATH. The op is a trivial one (a key in a
//! root map), not the canvas model.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use battleground_hcclient::Machine;
use battleground_state::loro::{ExportMode, LoroDoc, LoroValue};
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

    // Back: merged both ways, b's later write to a1 winning. The relay
    // reads b's copy afresh when b comes back (`load_machine`), so its
    // writes are at the versions stored: none conflicts.
    let conflicts = w.conflicts();
    p.b.up();
    let all = want(&[("a1", 10), ("a2", 3), ("b1", 2), ("b2", 4)]);
    until(Duration::from_secs(40), "merged after b came back", || keys(&sa) == all && keys(&sb) == all);
    assert_eq!(ops(&sa), BTreeMap::from([(pa, 2), (pb, 3)]));
    assert_eq!(ops(&sb), ops(&sa));
    assert_eq!(w.conflicts(), conflicts, "a write at a version read before b went away");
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

// ----- the trim (S3b) -----

const DAY: u64 = 24 * 60 * 60 * 1000;

/// `d`, a copy of `peer`'s, stored as its core stores it.
fn stored(d: &LoroDoc, peer: u64) -> Value {
    use base64::Engine as _;
    let snap = d.export(ExportMode::Snapshot).unwrap();
    json!({"bg": "sync", "v": 1, "lib": syncstore::LIB, "peer": syncstore::peer_hex(peer), "snap": base64::engine::general_purpose::STANDARD.encode(snap)})
}

fn size(v: &Value) -> usize {
    serde_json::to_vec(v).unwrap().len()
}

/// `d` given history until it is stored at 920 KiB or more (under 1 MiB):
/// one key written over and over, so what it holds stays small.
fn bloat(d: &LoroDoc, peer: u64) -> Value {
    loop {
        for _ in 0..40 {
            let s: String = (0..1000).map(|_| fastrand::alphanumeric()).collect();
            d.get_map("t").insert("churn", s).unwrap();
            d.commit();
        }
        let v = stored(d, peer);
        if size(&v) >= 920 * 1024 {
            assert!(size(&v) < 1000 * 1024, "{}", size(&v));
            return v;
        }
    }
}

fn trimmed(s: &State) -> bool {
    within(T, s.sync_doc(&L)).unwrap().is_shallow()
}

fn churn(s: &State) -> Option<String> {
    within(T, s.sync_doc(&L)).unwrap().get_map("t").get("churn").and_then(|v| v.into_value().ok()).and_then(|v| v.into_string().ok()).map(|s| s.to_string())
}

/// b's copy nears herdr-core's 1 MiB (a long history of one key): the
/// relay trims the merge and writes it over both copies, which shrink and
/// keep what they hold and their ops per peer. A trimmed copy still takes
/// an edit, stays trimmed, and relays as before.
#[test]
fn a_copy_near_the_limit_is_trimmed_on_every_machine() {
    let hc = need_hc!();
    let p = pair("relaytrim", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let cb = p.b.client();
    let (sa, sb) = (once(&ca), once(&cb));
    let pb = syncstore::peer_of(&p.b.id).unwrap();
    let (w, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    within(T, sa.sync_update(&L, |d| set(d, "a", 1))).unwrap();
    until(T, "a's edit on b", || keys(&sb) == want(&[("a", 1)]));

    let d = within(T, sb.sync_doc(&L)).unwrap();
    let big = bloat(&d, pb);
    put_raw(&cb, &L, NAME, big);
    until(Duration::from_secs(60), "trimmed on both", || trimmed(&sa) && trimmed(&sb));
    let sizes = [size(&raw(&ca, &L, NAME).1), size(&raw(&cb, &L, NAME).1)];
    assert!(sizes.iter().all(|n| *n < 64 * 1024), "{sizes:?}");
    assert_eq!((keys(&sa), keys(&sb)), (want(&[("a", 1)]), want(&[("a", 1)])));
    assert_eq!(churn(&sa), churn(&sb));
    assert!(churn(&sa).is_some());
    assert_eq!(ops(&sa), syncstore::ops(&d), "no edits of the relay's own");
    assert_eq!(ops(&sb), ops(&sa));
    assert!(w.relay_problems().is_empty(), "{:?}", w.relay_problems());

    within(T, sb.sync_update(&L, |d| set(d, "b", 2))).unwrap();
    until(T, "b's edit on a", || keys(&sa) == want(&[("a", 1), ("b", 2)]));
    assert!(trimmed(&sa) && trimmed(&sb));
    assert!(w.relay_problems().is_empty(), "{:?}", w.relay_problems());
}

/// b is away. Under 7 days (on the relay's clock), nothing is trimmed;
/// past 7, the relay trims past b at a's next edit and records it. b, back,
/// is behind the trim: it gets the trimmed copy, and its edits made while
/// away are replayed where nobody else changed the key since (its own key,
/// a removal); its edit to a key a changed too is lost to a's. Both end
/// the same, trimmed, with nothing left to do.
#[test]
fn a_machine_away_a_week_is_trimmed_past_and_its_edits_replayed_when_back() {
    let hc = need_hc!();
    let p = pair("relayaway", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let (sa, sb) = (once(&ca), once(&p.b.client()));
    let t0 = 1_800_000_000_000;
    let clock = Arc::new(AtomicU64::new(t0));
    let (w, _e) = within(T, State::watch(ca.clone(), Options { relay_clock: Some(clock.clone()), ..relay() })).unwrap();
    within(T, sa.sync_update(&L, |d| ["shared", "mine", "gone"].into_iter().try_for_each(|k| set(d, k, 0)))).unwrap();
    let base = want(&[("shared", 0), ("mine", 0), ("gone", 0)]);
    until(T, "both have the base", || keys(&sa) == base && keys(&sb) == base);
    until(T, "the relay's record", || raw(&ca, &L, NAME).1["relay"]["synced"] == json!(t0));

    p.b.cut();
    until(T, "b down", || ca.machine("b").is_none_or(|m| !m.usable()));
    // Away under 7 days: no trim.
    clock.store(t0 + 6 * DAY, Ordering::SeqCst);
    within(T, sa.sync_update(&L, |d| set(d, "early", 1))).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!trimmed(&sa), "trimmed after 6 days");
    // b, away, edits: its own key, a key a edits too, a removal.
    within(T, sb.sync_update(&L, |d| set(d, "mine", 1))).unwrap();
    within(T, sb.sync_update(&L, |d| set(d, "shared", 1))).unwrap();
    within(T, sb.sync_update(&L, |d| d.get_map("t").delete("gone").map_err(|e| Error::Invalid(e.to_string())))).unwrap();
    // Past 7 days, a edits: the relay trims past b.
    clock.store(t0 + 8 * DAY, Ordering::SeqCst);
    within(T, sa.sync_update(&L, |d| set(d, "shared", 2))).unwrap();
    until(T, "a trimmed", || trimmed(&sa));
    until(T, "the trim recorded", || raw(&ca, &L, NAME).1["relay"]["trimmed"] == json!(t0 + 8 * DAY));
    assert_eq!(raw(&ca, &L, NAME).1["relay"]["synced"], json!(t0), "not every machine merged since");

    // b back.
    p.b.up();
    let all = want(&[("shared", 2), ("mine", 1), ("early", 1)]);
    until(Duration::from_secs(40), "b merged after the trim", || keys(&sa) == all && keys(&sb) == all);
    assert!(trimmed(&sa) && trimmed(&sb));
    assert_eq!(ops(&sa), ops(&sb));
    until(T, "nothing left to do", || w.relay_problems().is_empty());
    let status = within(T, sa.sync_status());
    assert!(status.iter().all(|c| !c.behind && c.merge.is_none() && c.read.is_ok()), "{status:?}");
    until(T, "synced recorded again", || raw(&ca, &L, NAME).1["relay"]["synced"] == json!(t0 + 8 * DAY));
}

/// A write to a's copy lands while the relay holds a trimmed merge read
/// from the version before it: the relay's write over a loses the
/// compare-and-swap, a's copy is read again, and the next round (a now
/// behind the trim) replays the racing write. It survives on both.
#[test]
fn a_write_racing_a_trim_survives() {
    let hc = need_hc!();
    let p = pair("relaytrimrace", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let cb = p.b.client();
    let (sa, sb) = (once(&ca), once(&cb));
    let pb = syncstore::peer_of(&p.b.id).unwrap();
    let hold = p.a.dir.join("hold");
    let at = hold.with_extension("at");
    let (w, _e) = within(T, State::watch(ca.clone(), Options { relay_hold: Some(hold.clone()), ..relay() })).unwrap();
    within(T, sa.sync_update(&L, |d| set(d, "base", 0))).unwrap();
    until(T, "base on b", || keys(&sb) == want(&[("base", 0)]));
    std::thread::sleep(Duration::from_millis(1000));

    let _ = std::fs::remove_file(&at);
    std::fs::write(&hold, "").unwrap();
    let big = bloat(&within(T, sb.sync_doc(&L)).unwrap(), pb);
    put_raw(&cb, &L, NAME, big);
    until(Duration::from_secs(60), "the relay holding a trimmed merge", || at.exists());
    let before = w.conflicts();
    within(T, sa.sync_update(&L, |d| set(d, "race", 1))).unwrap();
    std::fs::remove_file(&hold).unwrap();

    let all = want(&[("base", 0), ("race", 1)]);
    until(Duration::from_secs(60), "both trimmed, with the racing write", || keys(&sa) == all && keys(&sb) == all && trimmed(&sa) && trimmed(&sb));
    assert!(w.conflicts() > before, "the write over a at the old version conflicted");
    assert_eq!(ops(&sa), ops(&sb));
    until(T, "no problems", || w.relay_problems().is_empty());
}

/// Two relays cut off from each other, each trimming past the other (a's
/// app on a, and a relay on b's core that reaches only b): the two trims
/// are apart, and neither copy's history reaches their split. Back
/// together, the copy trimmed most recently (b's, later on its clock)
/// wins: a's relay writes it over a's copy, drops a's edits made apart and
/// notes it there, and `bgr sync status` shows the note. Both end the
/// same, with nothing left to do.
#[test]
fn two_trims_made_apart_converge_on_the_newer_one() {
    let hc = need_hc!();
    let p = pair("relayapart", &hc);
    let ca = p.a.client();
    p.add_b(&ca);
    let cb = p.b.client();
    let (sa, sb) = (once(&ca), once(&cb));
    let t0 = 1_800_000_000_000;
    let (clock_a, clock_b) = (Arc::new(AtomicU64::new(t0)), Arc::new(AtomicU64::new(t0)));
    let (w, _e) = within(T, State::watch(ca.clone(), Options { relay_clock: Some(clock_a.clone()), ..relay() })).unwrap();
    within(T, sa.sync_update(&L, |d| ["base", "x"].into_iter().try_for_each(|k| set(d, k, 0)))).unwrap();
    let base = want(&[("base", 0), ("x", 0)]);
    until(T, "both have the base", || keys(&sa) == base && keys(&sb) == base);
    until(T, "a's relay's record", || raw(&ca, &L, NAME).1["relay"]["synced"] == json!(t0));
    let (_wb, _eb) = within(T, State::watch(cb.clone(), Options { relay_clock: Some(clock_b.clone()), ..relay() })).unwrap();
    until(T, "b's relay's record", || raw(&cb, &L, NAME).1["relay"]["synced"] == json!(t0));

    p.b.cut();
    until(T, "b down", || ca.machine("b").is_none_or(|m| !m.usable()));
    // Apart, each past 7 days on its relay's clock, each edits and its
    // relay trims: a at day 8, b at day 9.
    clock_a.store(t0 + 8 * DAY, Ordering::SeqCst);
    within(T, sa.sync_update(&L, |d| set(d, "x", 1).and_then(|()| set(d, "only_a", 1)))).unwrap();
    until(T, "a trimmed", || trimmed(&sa) && raw(&ca, &L, NAME).1["trim"]["at"] == json!(t0 + 8 * DAY));
    clock_b.store(t0 + 9 * DAY, Ordering::SeqCst);
    within(T, sb.sync_update(&L, |d| set(d, "x", 2).and_then(|()| set(d, "only_b", 2)))).unwrap();
    until(T, "b trimmed", || trimmed(&sb) && raw(&cb, &L, NAME).1["trim"]["at"] == json!(t0 + 9 * DAY));
    let b_before = keys(&sb);

    // Back: b's trim is the newer; a's edits made apart are dropped.
    p.b.up();
    until(Duration::from_secs(40), "a written over with b's copy", || keys(&sa) == b_before && keys(&sb) == b_before);
    assert_eq!(b_before, want(&[("base", 0), ("x", 2), ("only_b", 2)]));
    assert!(trimmed(&sa) && trimmed(&sb));
    assert_eq!(ops(&sa), ops(&sb));
    let (va, vb) = (raw(&ca, &L, NAME).1, raw(&cb, &L, NAME).1);
    assert_eq!(va["dropped"], json!({"at": t0 + 8 * DAY, "ops": 2}));
    assert_eq!(va["trim"], vb["trim"], "b's stamp went with its snapshot");
    assert!(vb.get("dropped").is_none());
    until(T, "nothing left to do", || w.relay_problems().is_empty());
    let status = within(T, sa.sync_status());
    assert!(status.iter().all(|c| !c.behind && !c.apart && c.merge.is_none()), "{status:?}");
    assert!(matches!(&status[0].read, Ok(i) if i.dropped == Some(syncstore::Dropped { at: t0 + 8 * DAY, ops: 2 })), "{status:?}");
    // Quiet: nothing more is written to either copy.
    let versions = (raw(&ca, &L, NAME).0, raw(&cb, &L, NAME).0);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!((raw(&ca, &L, NAME).0, raw(&cb, &L, NAME).0), versions, "no ping-pong");
}

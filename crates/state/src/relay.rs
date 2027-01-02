//! The relay: keeps every machine's copy of `bg-sync` the same
//! (docs/plans/sync-engine.md, S3; docs/design/sync.md). Only the app runs
//! it ([`crate::Options::relay`], read only by [`crate::State::watch`]);
//! `bgr` never relays.
//!
//! The watch loop wakes the relay's thread (`bg-state-relay`) when it hears
//! a copy change on any machine, or a machine come back, and once at start.
//! A round, after [`QUIET`]:
//!
//! 1. **Read** every usable machine's copy (this one first) from the cache,
//!    which the watch loop keeps current (and reads afresh for a machine
//!    that comes back).
//! 2. **Merge** them ([`merge`], pure). Copies whose cores share a peer id
//!    are refused before any is loaded (docs/design/sync.md §5); the rest
//!    go through S2's guarded load ([`syncstore::load`]) and are imported,
//!    one by one, into one document. A copy the sync library refuses (ids
//!    it already holds for other changes, history the others lack) is left
//!    out and reported, never written over.
//! 3. *(S3b: the trim goes here, between the merge and the writes.)*
//! 4. **Write back** the merge to each copy that lacks something of it,
//!    through S2's compare-and-swap loop ([`Inner::update_sync_from`]), each
//!    at the version it read. A write that loses the race reads again and
//!    imports the merge into the fresh copy, so the racing write survives.
//!    The relay makes no edits of its own: it only imports.
//!
//! **An unknown outcome** (the line went while a write was out): the write
//! loop waits for the line, reads again and imports again, which changes
//! nothing if the first write went in (an import of changes already there
//! records nothing). If it stays unknown past the expiry, or a write fails
//! any other way, the relay logs it and runs the round again after
//! [`RETRY`]: it has no caller to tell, and a round re-reads everything.
//!
//! Problems are logged to stderr when they change and kept for
//! [`crate::State::relay_problems`]. Nothing is shown to the user; `bgr
//! sync status` runs the same [`merge`] itself.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use battleground_hcclient::{self as hc, Machine};
use loro::{ExportMode, LoroDoc};
use serde_json::Value;

use crate::Error;
use crate::doc::{self, Envelope, Kind};
use crate::engine::{Cached, Inner, sleep, within};
use crate::syncstore::{self, guarded, ops, peer_hex, short};

const TICK: Duration = Duration::from_millis(100);
/// A round starts this long after the first wake-up, so a burst of changes
/// is one round.
pub(crate) const QUIET: Duration = Duration::from_millis(200);
/// A round that couldn't read or write a copy runs again after this.
pub(crate) const RETRY: Duration = Duration::from_secs(5);

/// One machine's copy, for [`merge`].
pub(crate) struct Input<'a> {
    /// `bg-sync on <machine>`, for errors.
    pub what: String,
    /// The peer id its core edits with ([`syncstore::peer_of`]).
    pub peer: u64,
    /// The stored document (`null`: none yet).
    pub value: &'a Value,
}

/// What [`merge`] made of the copies.
pub(crate) struct Merged {
    /// Every change of the copies merged, as the sync library exports
    /// updates: what is imported into each copy that lacks something.
    /// Empty when no copy lacks anything.
    pub updates: Vec<u8>,
    /// Per input, in order: `Ok(true)` when it lacks something of the
    /// merge (it is written), `Ok(false)` when it has all of it, or why it
    /// is left out (never written).
    pub copies: Vec<Result<bool, Error>>,
}

/// Import `updates` into `into`: all of it, or an error and (Loro checks
/// ids and decodes before it applies anything) nothing. Changes that would
/// wait for history `into` lacks (a copy left behind a trim) are refused,
/// not kept waiting.
pub(crate) fn import(what: &str, into: &LoroDoc, updates: &[u8]) -> Result<(), Error> {
    let refuse = |why: String| Error::Unmergeable { doc: what.into(), why: short(&why) };
    guarded(what, "merging it", || {
        let s = into.import(updates).map_err(|e| refuse(e.to_string()))?;
        if s.pending.is_some() {
            return Err(refuse("it holds changes whose history the other copies lack".into()));
        }
        Ok(())
    })
}

/// Merge the copies, purely: no herdr-core. Nothing here panics on what a
/// copy holds (every load, export and import is guarded).
pub(crate) fn merge(inputs: &[Input]) -> Merged {
    let mut copies: Vec<Result<bool, Error>> = inputs.iter().map(|_| Ok(false)).collect();
    // Two cores with one peer id: both refused, before either is loaded.
    for (i, a) in inputs.iter().enumerate() {
        if let Some(b) = inputs.iter().enumerate().find(|(j, b)| *j != i && b.peer == a.peer).map(|(_, b)| b) {
            copies[i] = Err(Error::Unmergeable { doc: a.what.clone(), why: format!("its core's peer id {} is also the one of {}", peer_hex(a.peer), short(&b.what)) });
        }
    }
    // Each copy through the guarded load, then exported again by the
    // library (so what is imported below is bytes it wrote itself, from a
    // copy that decoded in full).
    let mut docs: Vec<Option<LoroDoc>> = inputs.iter().map(|_| None).collect();
    let mut blobs: Vec<Option<Vec<u8>>> = inputs.iter().map(|_| None).collect();
    for (i, c) in inputs.iter().enumerate() {
        if copies[i].is_err() {
            continue;
        }
        let loaded = match doc::envelope(Kind::Sync, c.value) {
            Envelope::Unreadable => Err(Error::Unreadable { doc: c.what.clone() }),
            // A newer schema is read-only here: not written, and not merged
            // into the others either (this client can't say what it holds).
            Envelope::Newer(v) => Err(Error::ReadOnly { doc: c.what.clone(), v }),
            Envelope::Ok | Envelope::Absent => syncstore::load(&c.what, c.value, c.peer),
        };
        let blob = loaded.and_then(|d| {
            let b =
                guarded(&c.what, "exporting it", || d.export(ExportMode::all_updates()).map_err(|e| Error::Corrupt { doc: c.what.clone(), why: short(&format!("export: {e}")) }))?;
            Ok((d, b))
        });
        match blob {
            Ok((d, b)) => {
                docs[i] = Some(d);
                blobs[i] = Some(b);
            }
            Err(e) => copies[i] = Err(e),
        }
    }
    // One document with every copy that imports; a copy refused is left
    // out, and the merge starts again without it (so nothing of it stays,
    // not even changes left waiting).
    let mut out: BTreeSet<usize> = BTreeSet::new();
    let merged = 'merge: loop {
        let m = LoroDoc::new();
        for (i, b) in blobs.iter().enumerate() {
            let Some(b) = b.as_deref().filter(|_| !out.contains(&i)) else { continue };
            if let Err(e) = import(&inputs[i].what, &m, b) {
                copies[i] = Err(e);
                out.insert(i);
                continue 'merge;
            }
        }
        break m;
    };
    let all = ops(&merged);
    let mut any = false;
    for (i, d) in docs.iter().enumerate() {
        if let (Some(d), Ok(lacks)) = (d, &mut copies[i]) {
            *lacks = ops(d) != all;
            any |= *lacks;
        }
    }
    // S3b: the trim replaces `merged` here, before anything is exported.
    let mut updates = Vec::new();
    if any {
        match guarded("the merged copy", "saving it", || {
            merged.export(ExportMode::all_updates()).map_err(|e| Error::Corrupt { doc: "the merged copy".into(), why: short(&e.to_string()) })
        }) {
            Ok(b) => updates = b,
            Err(e) => {
                for c in copies.iter_mut().filter(|c| matches!(c, Ok(true))) {
                    *c = Err(e.clone());
                }
            }
        }
    }
    Merged { updates, copies }
}

/// Start the relay's thread. It ends when every [`crate::State`] handle
/// is dropped.
pub(crate) fn start(inner: Arc<Inner>, wake: async_channel::Receiver<()>) -> Result<(), Error> {
    // A first round: the copies may differ already.
    inner.wake_relay();
    std::thread::Builder::new()
        .name("bg-state-relay".into())
        .spawn(move || {
            // A panic ends the relay, not the app (the panic log has it).
            // `AssertUnwindSafe`: the state's lock recovers from poisoning.
            if catch_unwind(AssertUnwindSafe(|| futures_lite::future::block_on(run(&inner, wake)))).is_err() {
                eprintln!("bg relay: stopped after a panic; bg-sync isn't relayed until Battleground restarts");
            }
        })
        .map_err(|e| Error::Client(hc::Error::Protocol(format!("thread: {e}"))))?;
    Ok(())
}

async fn run(inner: &Inner, wake: async_channel::Receiver<()>) {
    let mut due: Option<Instant> = None;
    let mut retry_at: Option<Instant> = None;
    let mut last: Option<Vec<(Machine, u64)>> = None;
    while !inner.closed.load(Ordering::SeqCst) {
        match within(TICK, wake.recv()).await {
            Some(Ok(())) => {
                due.get_or_insert(Instant::now() + QUIET);
            }
            // The sender is in `Inner`, which this thread holds: not reached.
            Some(Err(_)) => return,
            None => {}
        }
        let now = Instant::now();
        if retry_at.is_some_and(|r| now >= r) {
            retry_at = None;
            due.get_or_insert(now);
        }
        if due.is_some_and(|d| now >= d) {
            due = None;
            retry_at = round(inner, &mut last).await.then(|| Instant::now() + RETRY);
        }
    }
}

/// One round (see the module's notes). `last`: the copies' versions after
/// the last round that found nothing to do, so the same copies aren't
/// merged again. True when it should run again after [`RETRY`].
async fn round(inner: &Inner, last: &mut Option<Vec<(Machine, u64)>>) -> bool {
    let mut problems: BTreeMap<Machine, Error> = BTreeMap::new();
    let mut retry = false;
    let mut copies: Vec<(Machine, u64, Cached)> = Vec::new();
    for m in inner.usable_machines() {
        if inner.closed.load(Ordering::SeqCst) {
            return false;
        }
        let peer = match inner.sync_peer(&m) {
            Ok(p) => p,
            Err(e) => {
                problems.insert(m, e);
                continue;
            }
        };
        match inner.get(&m, syncstore::NAME).await {
            Ok(c) => copies.push((m, peer, c)),
            // A machine gone meanwhile wakes the relay when it is back.
            Err(e) if e.did_not_happen() => {}
            Err(e) => {
                problems.insert(m, e);
                retry = true;
            }
        }
    }
    let seen: Vec<(Machine, u64)> = copies.iter().map(|(m, _, c)| (m.clone(), c.version)).collect();
    if !retry && last.as_ref() == Some(&seen) {
        return false;
    }
    let inputs: Vec<Input> = copies.iter().map(|(m, peer, c)| Input { what: syncstore::what(m), peer: *peer, value: &c.value }).collect();
    let merged = merge(&inputs);
    let mut writes = Vec::new();
    for ((m, _, c), r) in copies.iter().zip(&merged.copies) {
        match r {
            Ok(true) => writes.push((m.clone(), c.clone())),
            Ok(false) => {}
            Err(e) => {
                problems.insert(m.clone(), e.clone());
            }
        }
    }
    if !writes.is_empty() {
        hold(inner).await;
        let updates = &merged.updates;
        let fs: Vec<_> = writes
            .iter()
            .map(|(m, c)| {
                let what = syncstore::what(m);
                Box::pin(async move { inner.update_sync_from(m, Some(c.clone()), |d| import(&what, d, updates)).await })
            })
            .collect();
        for ((m, _), r) in writes.iter().zip(crate::state::join_all(fs).await) {
            if let Err(e) = r {
                problems.insert(m.clone(), e);
                retry = true;
            }
        }
    }
    report(inner, problems);
    *last = (writes.is_empty() && !retry).then_some(seen);
    retry
}

/// Keep this round's problems; log each that is new or changed, and each
/// copy that merges again.
fn report(inner: &Inner, now: BTreeMap<Machine, Error>) {
    let before = std::mem::replace(&mut inner.lock().relay, now.clone());
    for (m, e) in &now {
        if before.get(m) != Some(e) {
            eprintln!("bg relay: {} ({})", crate::clean(&e.to_string()), crate::clean(&m.to_string()));
        }
    }
    for m in before.keys().filter(|m| !now.contains_key(*m)) {
        eprintln!("bg relay: {} merges again", crate::clean(&syncstore::what(m)));
    }
}

/// The test hook ([`crate::Options::relay_hold`]).
async fn hold(inner: &Inner) {
    let Some(p) = &inner.o.relay_hold else { return };
    let _ = std::fs::write(p.with_extension("at"), "");
    let end = Instant::now() + Duration::from_secs(60);
    while p.exists() && Instant::now() < end && !inner.closed.load(Ordering::SeqCst) {
        sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::Edit;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as B64;
    use loro::LoroValue;
    use serde_json::json;

    const A: u64 = 0xa;
    const B: u64 = 0xb;
    const C: u64 = 0xc;

    /// `k = v` in root map `t`, written as `peer` on top of `on`.
    fn set(on: &Value, peer: u64, k: &str, v: i64) -> Value {
        let r = syncstore::apply("t", on, peer, &mut |d: &LoroDoc| d.get_map("t").insert(k, v).map(|_| ()).map_err(|e| Error::Invalid(e.to_string()))).unwrap();
        match r {
            Edit::Write(v, ()) => v,
            Edit::Keep(()) => panic!("expected a write"),
        }
    }

    fn keys(d: &LoroDoc) -> BTreeMap<String, i64> {
        let mut out = BTreeMap::new();
        d.get_map("t").for_each(|k, v| {
            if let Ok(LoroValue::I64(i)) = v.into_value() {
                out.insert(k.to_string(), i);
            }
        });
        out
    }

    fn inputs<'a>(cs: &[(&str, u64, &'a Value)]) -> Vec<Input<'a>> {
        cs.iter().map(|(w, p, v)| Input { what: (*w).into(), peer: *p, value: v }).collect()
    }

    /// Write the merge into `v` as the relay does: load as `peer`, import.
    fn written(v: &Value, peer: u64, m: &Merged) -> Value {
        match syncstore::apply("t", v, peer, &mut |d: &LoroDoc| import("t", d, &m.updates)).unwrap() {
            Edit::Write(v, ()) => v,
            Edit::Keep(()) => v.clone(),
        }
    }

    #[test]
    fn copies_apart_merge_and_each_lacking_one_is_written() {
        let a = set(&set(&Value::Null, A, "a1", 1), A, "a2", 2);
        let b = set(&Value::Null, B, "b1", 3);
        let c = Value::Null;
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b), ("c", C, &c)]));
        assert_eq!(m.copies, vec![Ok(true), Ok(true), Ok(true)]);
        let want = BTreeMap::from([("a1".into(), 1), ("a2".into(), 2), ("b1".into(), 3)]);
        let (a2, b2, c2) = (written(&a, A, &m), written(&b, B, &m), written(&c, C, &m));
        for (v, p) in [(&a2, A), (&b2, B), (&c2, C)] {
            let d = syncstore::load("t", v, p).unwrap();
            assert_eq!(keys(&d), want);
            assert_eq!(ops(&d), BTreeMap::from([(A, 2), (B, 1)]), "no edits of the relay's own");
        }
        // Merged again: nothing lacks anything, nothing is written.
        let m = merge(&inputs(&[("a", A, &a2), ("b", B, &b2), ("c", C, &c2)]));
        assert_eq!(m.copies, vec![Ok(false), Ok(false), Ok(false)]);
        assert!(m.updates.is_empty());
        // Importing the merge twice changes nothing.
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b)]));
        let once = written(&a, A, &m);
        assert_eq!(written(&once, A, &m), once);
    }

    /// Two copies with one peer id are refused before either is loaded:
    /// hostile bytes in both say "peer id", not "can't be decoded".
    #[test]
    fn one_peer_id_on_two_cores_is_refused_before_loading() {
        let a = set(&Value::Null, A, "x", 1);
        let mut junk = a.clone();
        junk["snap"] = json!(B64.encode([0xffu8; 64]));
        let c = set(&Value::Null, C, "y", 2);
        let m = merge(&inputs(&[("a", A, &junk), ("b", A, &junk), ("c", C, &c)]));
        for r in &m.copies[..2] {
            assert!(matches!(r, Err(Error::Unmergeable { why, .. }) if why.contains("peer id")), "{r:?}");
        }
        assert_eq!(m.copies[2], Ok(false), "the third merges with nothing to take");
    }

    /// The same peer's ids used for different changes on two copies (a
    /// collision that escaped the check above, or a bug): the library
    /// refuses the second, which is left out; the rest still merge.
    #[test]
    fn a_copy_the_library_refuses_is_left_out() {
        let a = set(&Value::Null, A, "x", 1);
        let b = set(&Value::Null, A, "x", 2);
        let c = set(&Value::Null, C, "y", 3);
        // Peer ids as the relay sees them differ (b's core claims B), but
        // b's history holds A's ids for other changes.
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b), ("c", C, &c)]));
        assert_eq!(m.copies[0], Ok(true));
        assert!(matches!(&m.copies[1], Err(Error::Unmergeable { doc, .. }) if doc == "b"), "{:?}", m.copies[1]);
        assert_eq!(m.copies[2], Ok(true));
        let d = syncstore::load("t", &written(&c, C, &m), C).unwrap();
        assert_eq!(keys(&d), BTreeMap::from([("x".into(), 1), ("y".into(), 3)]), "nothing of b's");
    }

    /// A copy merged into an empty one by the relay, and the relay's
    /// merge refused by the copy written meanwhile: an error, nothing
    /// written.
    #[test]
    fn a_racing_copy_that_refuses_the_merge_is_not_written() {
        let a = set(&Value::Null, A, "x", 1);
        let b = set(&Value::Null, B, "y", 2);
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b)]));
        // b, re-read, now holds A's ids for another change.
        let b_now = set(&b, A, "z", 9);
        let r = syncstore::apply("t", &b_now, B, &mut |d: &LoroDoc| import("b", d, &m.updates));
        assert!(matches!(r, Err(Error::Unmergeable { .. })), "{:?}", r.as_ref().map(|_| ()));
    }

    /// Hostile and foreign copies are reported and left out; the good ones
    /// still merge. Nothing panics.
    #[test]
    fn hostile_copies_are_left_out() {
        let a = set(&Value::Null, A, "x", 1);
        let bytes = B64.decode(a["snap"].as_str().unwrap()).unwrap();
        let with = |snap: Value| {
            let mut v = a.clone();
            v["snap"] = snap;
            v
        };
        let mut bad = vec![with(json!("!!")), with(json!(B64.encode(&bytes[..bytes.len() / 2]))), json!({"bg": "view", "v": 1}), json!(7)];
        let mut newer = a.clone();
        newer["v"] = json!(2);
        bad.push(newer);
        let mut other = a.clone();
        other["lib"] = json!("loro 9.9.9");
        bad.push(other);
        for _ in 0..100 {
            let mut b = bytes.clone();
            let i = fastrand::usize(..b.len());
            b[i] ^= 1 << fastrand::u8(..8);
            bad.push(with(json!(B64.encode(&b))));
        }
        let c = set(&Value::Null, C, "y", 2);
        for v in &bad {
            let m = merge(&inputs(&[("c", C, &c), ("b", B, v)]));
            match &m.copies[1] {
                Err(Error::Corrupt { .. } | Error::Unreadable { .. } | Error::ReadOnly { .. } | Error::OtherLib { .. } | Error::Unmergeable { .. }) => {
                    assert_eq!(m.copies[0], Ok(false), "c alone: nothing to write")
                }
                // A flip the checksums miss and the library reads: merged.
                Ok(_) => {}
                other => panic!("{other:?}"),
            }
        }
    }
}

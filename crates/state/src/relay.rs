//! The relay: keeps every machine's copy of `bg-sync` the same
//! (docs/plans/sync-engine.md, S3; docs/design/sync.md). Only the app runs
//! it ([`crate::Options::relay`], read only by [`crate::State::watch`]);
//! `bgr` never relays, trims or replays.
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
//!    go through S2's guarded load ([`syncstore::load`]). The merge starts
//!    from the copy trimmed last (the most recent trim point; ties: this
//!    machine first, then the listing's order) and imports the others one
//!    by one. A copy the sync library refuses for any other reason (ids it
//!    already holds for other changes) is left out and reported, never
//!    written over; so when two copies conflict, the one imported later is
//!    the one left out.
//! 3. **Replay** each copy left behind a trim ([`crate::trim::replay`]):
//!    its edits since its last sync, to keys nobody else changed since, go
//!    into the merge as new edits; the rest are lost to the newer values.
//!    A copy *trimmed apart* from the merge (its own history doesn't reach
//!    its last sync: two trims made apart) can't be replayed: the copy
//!    with the most recent trim ([`Stamp`], read from the copies, so every
//!    relay picks the same one) wins. When that is the copy apart, the
//!    merge starts again from it; the loser is written over and its edits
//!    since its last sync are dropped ([`Fate::Drop`]).
//! 4. **Trim** the merge ([`crate::trim`]) when it would be stored at
//!    [`crate::trim::TRIM_AT`] or more, or when some machine's copy hasn't
//!    been merged for more than [`crate::trim::AWAY`] (the relay's record
//!    in this core's envelope says when all last were; the clock is
//!    [`crate::Options::relay_clock`] in tests).
//! 5. **Write back**, each copy at the version it read:
//!    - a copy that lacks something of the merge imports it, through S2's
//!      compare-and-swap loop ([`Inner::update_sync_from`]): a write that
//!      loses the race reads again and imports into the fresh copy, so the
//!      racing write survives;
//!    - a copy not trimmed as the merge is (trimmed this round or before),
//!      or behind the trim, is written over with the merge's snapshot
//!      ([`Fate::Replace`]), compare-and-swap at the version read, so the
//!      write can't drop anything the merge didn't see. One that loses the
//!      race is read again and the round runs again after [`QUIET`]: the
//!      racing write is merged (or, behind the trim now, replayed) then.
//!      The merge's trim's stamp goes with the snapshot (the `trim` field),
//!      and a copy whose edits are dropped gets a `dropped` note.
//!
//!    The relay makes no edits of its own but the replays.
//!
//! **What runs again, and when.** A write whose outcome stays unknown past
//! the expiry, or that keeps losing the race (`Busy`), or a read that fails
//! on the line, runs the round again after [`RETRY`]. A refusal that
//! would repeat (a merge over 1 MiB, a copy left out, a newer schema) is
//! reported and waits for the next wake: a change, or a machine back.
//!
//! Problems are logged to stderr when they change and kept for
//! [`crate::State::relay_problems`]. Nothing is shown to the user; `bgr
//! sync status` runs the same [`merge`] itself (without trimming).
//!
//! **Cost.** Each round decodes every copy and holds about three times each
//! in memory (the loaded copy, its export, the merge), plus a snapshot of
//! the merge to measure it; each write is a whole snapshot, and each
//! round that writes is followed by one that finds nothing to do.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use battleground_hcclient::{self as hc, Machine};
use loro::{ExportMode, LoroDoc, LoroError};
use serde_json::Value;

use crate::Error;
use crate::doc::{self, Envelope, Kind};
use crate::engine::{Cached, Inner, sleep, within};
use crate::ops::Edit;
use crate::syncstore::{self, Dropped, guarded, ops, peer_hex, short};
use crate::trim::{self, Record, Replayed, Stamp};

const TICK: Duration = Duration::from_millis(100);
/// A round starts this long after the first wake-up, so a burst of changes
/// is one round. A round whose write-over lost the race runs again after it.
pub(crate) const QUIET: Duration = Duration::from_millis(200);
/// A round that couldn't read or write a copy for a reason that may pass
/// (the line) runs again after this.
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

/// When [`merge`] trims.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rule {
    /// At this stored size or more ([`trim::TRIM_AT`]).
    pub at: usize,
    /// Whatever the size: a machine has been away too long.
    pub force: bool,
    /// A trim's [`Stamp`]: the relay's clock (ms) and its core's peer id.
    pub now: u64,
    pub by: u64,
}

impl Rule {
    /// Never trim (`bgr sync status`, the tests of the merge alone).
    pub const NEVER: Rule = Rule { at: usize::MAX, force: false, now: 0, by: 0 };
}

/// What the relay does with one copy.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fate {
    /// It holds the whole merge: not written.
    Has,
    /// It lacks something: the merge's changes are imported into it.
    Lacks,
    /// Written over with the merge's snapshot at the version read. Either
    /// the merge is trimmed and this copy isn't (or is trimmed elsewhere),
    /// everything it holds being in the merge; or it is `behind` the trim,
    /// and its edits were replayed into the merge first.
    Replace { behind: bool },
    /// Written over with the merge's snapshot at the version read, and
    /// this many of its ops (its edits since its last sync) dropped: it was
    /// trimmed apart from the merge (its history doesn't reach its last
    /// sync, so they can't be replayed), and the merge's trim is the more
    /// recent ([`Stamp`]).
    Drop(u64),
}

/// What [`merge`] made of the copies.
pub(crate) struct Merged {
    /// The merge's changes, as the sync library exports updates: what is
    /// imported into each copy that lacks something. Empty when none does.
    pub updates: Vec<u8>,
    /// The merge's snapshot (trimmed when it is): what is written over each
    /// copy to replace. Empty when none is.
    pub snapshot: Vec<u8>,
    /// Per input, in order: what is done with it, or why it is left out
    /// (never written).
    pub copies: Vec<Result<Fate, Error>>,
    /// Trimmed this round: the stored size before and after. `Err`: the
    /// trim failed (the merge goes on untrimmed).
    pub trimmed: Option<Result<(usize, usize), Error>>,
    /// Per copy behind the trim (its index), what its replay did.
    pub replayed: Vec<(usize, Replayed)>,
    /// The merge's trim (the least stamp when it isn't trimmed): written
    /// with the snapshot over each copy replaced.
    pub stamp: Stamp,
}

/// Why an import was refused: the copy is behind a trim (its changes
/// depend on history the other side dropped, or it would keep changes
/// waiting for history it lacks), or anything else.
enum Refusal {
    Behind(Error),
    Other(Error),
}

impl Refusal {
    fn error(self) -> Error {
        match self {
            Refusal::Behind(e) | Refusal::Other(e) => e,
        }
    }
}

fn try_import(what: &str, into: &LoroDoc, updates: &[u8]) -> Result<(), Refusal> {
    let refuse = |why: &str| Error::Unmergeable { doc: what.into(), why: short(why) };
    match guarded(what, "merging it", || Ok(into.import(updates))) {
        Err(e) => Err(Refusal::Other(e)),
        Ok(Err(LoroError::ImportUpdatesThatDependsOnOutdatedVersion)) => Err(Refusal::Behind(refuse("it is behind the trim of the other copies' history"))),
        Ok(Err(e)) => Err(Refusal::Other(refuse(&e.to_string()))),
        Ok(Ok(s)) if s.pending.is_some() => Err(Refusal::Behind(refuse("it holds changes whose history the other copies lack"))),
        Ok(Ok(_)) => Ok(()),
    }
}

/// Import `updates` into `into`: all of it, or an error and (Loro checks
/// ids and decodes before it applies anything) nothing. Changes that would
/// wait for history `into` lacks (a copy left behind a trim) are refused,
/// not kept waiting.
pub(crate) fn import(what: &str, into: &LoroDoc, updates: &[u8]) -> Result<(), Error> {
    try_import(what, into, updates).map_err(Refusal::error)
}

/// How far back `d` is trimmed: the ops its trim dropped (0: not trimmed).
fn trim_depth(d: &LoroDoc) -> u64 {
    d.shallow_since_vv().to_vv().values().map(|n| u64::try_from(*n).unwrap_or(0)).fold(0, u64::saturating_add)
}

/// Merge the copies, purely: no herdr-core. Nothing here panics on what a
/// copy holds (every load, export, import and replay is guarded). Trims
/// the merge as `rule` says.
pub(crate) fn merge(inputs: &[Input], rule: &Rule) -> Merged {
    let mut copies: Vec<Result<Fate, Error>> = inputs.iter().map(|_| Ok(Fate::Has)).collect();
    let mut out = Merged { updates: Vec::new(), snapshot: Vec::new(), copies: Vec::new(), trimmed: None, replayed: Vec::new(), stamp: Stamp::default() };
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
    // Each copy's trim ([`Stamp`]), for copies trimmed apart.
    let stamps: Vec<Stamp> = inputs.iter().zip(&docs).map(|(c, d)| d.as_ref().map(|d| Stamp::of(c.value, d)).unwrap_or_default()).collect();
    // The copy trimmed last first (it is the only one the others' changes
    // can go into), then the input's order.
    let mut by_depth: Vec<usize> = (0..inputs.len()).filter(|i| docs[*i].is_some()).collect();
    by_depth.sort_by_key(|i| std::cmp::Reverse(docs[*i].as_ref().map(trim_depth).unwrap_or(0)));
    let loaded = copies.clone();
    // A copy trimmed apart from the merge with the more recent trim: the
    // merge starts again from it. Each such start is from a greater stamp,
    // so this ends.
    let mut first: Option<usize> = None;
    let mut behind: BTreeSet<usize>;
    let mut apart: BTreeSet<usize>;
    let mut replayed: Vec<(usize, Replayed)>;
    let built = 'again: loop {
        copies = loaded.clone();
        behind = BTreeSet::new();
        apart = BTreeSet::new();
        replayed = Vec::new();
        let order: Vec<usize> = first.into_iter().chain(by_depth.iter().copied().filter(|i| Some(*i) != first)).collect();
        // One document with every copy that imports, starting from a copy
        // of the first (the base); a copy refused is left out (or, behind
        // the trim, kept for the replay), and the merge starts again
        // without it (so nothing of it stays, not even changes left
        // waiting).
        let merged = 'merge: loop {
            let mut m: Option<(usize, LoroDoc)> = None;
            for &i in &order {
                let (Some(d), Some(b), Ok(_)) = (&docs[i], &blobs[i], &copies[i]) else { continue };
                if behind.contains(&i) {
                    continue;
                }
                let Some((_, into)) = &m else {
                    match guarded(&inputs[i].what, "copying it", || Ok(d.fork())) {
                        Ok(f) => m = Some((i, f)),
                        Err(e) => {
                            copies[i] = Err(e);
                            continue 'merge;
                        }
                    }
                    continue;
                };
                match try_import(&inputs[i].what, into, b) {
                    Ok(()) => {}
                    Err(Refusal::Behind(_)) => {
                        behind.insert(i);
                        continue 'merge;
                    }
                    Err(Refusal::Other(e)) => {
                        copies[i] = Err(e);
                        continue 'merge;
                    }
                }
            }
            break m;
        };
        let Some((base, mut merged)) = merged else { break None };
        // A copy merged with nothing of its own outside the merge, but that
        // lacks the history the merge's changes start from, is behind too.
        for &i in &order {
            if let (Some(d), Ok(_)) = (&docs[i], &copies[i])
                && !trim::can_take(d, &merged)
            {
                behind.insert(i);
            }
        }
        // Replays, in the input's order: a later copy's edit to a key an
        // earlier one replayed is lost to it. Each on a copy of the merge,
        // kept only when it went through, so one that fails halfway leaves
        // nothing.
        for &i in &behind {
            let Some(d) = &docs[i] else { continue };
            if d.oplog_vv().is_empty() {
                continue;
            }
            let what = &inputs[i].what;
            match guarded(what, "replaying it", || Ok(merged.fork())).and_then(|trial| trim::replay(what, &trial, d).map(|r| (trial, r))) {
                Ok((trial, Some(r))) => {
                    replayed.push((i, r));
                    merged = trial;
                }
                // Trimmed apart: the most recent trim wins. The merge's is
                // its base's; a copy with a more recent one is the base of
                // a new merge, and this one is behind or apart from it.
                Ok((_, None)) => {
                    if stamps[i] > stamps[base] && first.is_none_or(|f| stamps[i] > stamps[f]) {
                        first = Some(i);
                        continue 'again;
                    }
                    apart.insert(i);
                }
                Err(e) => copies[i] = Err(e),
            }
        }
        break Some((base, merged));
    };
    out.replayed = replayed;
    let Some((base, mut merged)) = built else {
        out.copies = copies;
        return out;
    };
    out.stamp = Stamp::of(inputs[base].value, &merged);
    // The trim.
    let mut snap: Option<Result<Vec<u8>, Error>> = None;
    if rule.force || rule.at < usize::MAX {
        let s = trim::snapshot("the merged copy", &merged);
        let before = s.as_ref().map(|b| trim::stored(b.len())).unwrap_or(0);
        snap = Some(s);
        if rule.force || before >= rule.at {
            match trim::trimmed("the merged copy", &merged) {
                Ok(Some(t)) => {
                    // Kept only when it is smaller: at two heads whose
                    // common ancestor is far back, it drops next to nothing.
                    let s = trim::snapshot("the merged copy", &t);
                    let after = s.as_ref().map(|b| trim::stored(b.len())).unwrap_or(usize::MAX);
                    if after < before {
                        out.trimmed = Some(Ok((before, after)));
                        out.stamp = Stamp { at: rule.now, by: rule.by, root: trim::root_of(&t) };
                        snap = Some(s);
                        merged = t;
                    }
                }
                Ok(None) => {}
                Err(e) => out.trimmed = Some(Err(e)),
            }
        }
    }
    let all = ops(&merged);
    let root = merged.shallow_since_frontiers();
    for (i, d) in docs.iter().enumerate() {
        let (Some(d), Ok(fate)) = (d, &mut copies[i]) else { continue };
        *fate = if apart.contains(&i) {
            Fate::Drop(trim::lost_ops(d, &merged))
        } else if behind.contains(&i) {
            Fate::Replace { behind: !d.oplog_vv().is_empty() }
        } else if merged.is_shallow() && d.shallow_since_frontiers() != root {
            Fate::Replace { behind: false }
        } else if ops(d) != all {
            Fate::Lacks
        } else {
            Fate::Has
        };
    }
    let fail = |copies: &mut Vec<Result<Fate, Error>>, which: fn(&Fate) -> bool, e: Error| {
        for c in copies.iter_mut().filter(|c| c.as_ref().is_ok_and(which)) {
            *c = Err(e.clone());
        }
    };
    if copies.iter().any(|c| matches!(c, Ok(Fate::Lacks))) {
        match guarded("the merged copy", "saving it", || {
            merged.export(ExportMode::all_updates()).map_err(|e| Error::Corrupt { doc: "the merged copy".into(), why: short(&e.to_string()) })
        }) {
            Ok(b) => out.updates = b,
            Err(e) => fail(&mut copies, |f| *f == Fate::Lacks, e),
        }
    }
    if copies.iter().any(|c| matches!(c, Ok(Fate::Replace { .. } | Fate::Drop(_)))) {
        match snap.unwrap_or_else(|| trim::snapshot("the merged copy", &merged)) {
            Ok(b) => out.snapshot = b,
            Err(e) => fail(&mut copies, |f| matches!(f, Fate::Replace { .. } | Fate::Drop(_)), e),
        }
    }
    out.copies = copies;
    out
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
    let mut again_at: Option<Instant> = None;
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
        if again_at.is_some_and(|r| now >= r) {
            again_at = None;
            due.get_or_insert(now);
        }
        if due.is_some_and(|d| now >= d) {
            due = None;
            again_at = round(inner, &mut last).await.map(|d| Instant::now() + d);
        }
    }
}

/// The relay's clock, ms since 1970: the system's, or the test's
/// ([`crate::Options::relay_clock`]).
fn clock(inner: &Inner) -> u64 {
    inner.o.relay_clock.as_ref().map(|c| c.load(Ordering::SeqCst)).unwrap_or_else(crate::engine::now_ms)
}

/// A problem that may pass without any change to the copies (the line, a
/// write whose outcome is unknown, writers racing): worth a round again
/// after [`RETRY`]. Anything else would only repeat until something
/// changes, which wakes the relay anyway.
fn transient(e: &Error) -> bool {
    matches!(e, Error::MayNotHaveBeenSaved { .. } | Error::Busy) || (matches!(e, Error::Client(_)) && !e.did_not_happen())
}

fn sooner(a: Option<Duration>, b: Duration) -> Option<Duration> {
    Some(a.map_or(b, |a| a.min(b)))
}

/// One round (see the module's notes). `last`: the copies' versions after
/// the last round that found nothing to do, so the same copies aren't
/// merged again. `Some`: run again after that long.
async fn round(inner: &Inner, last: &mut Option<Vec<(Machine, u64)>>) -> Option<Duration> {
    // The old documents first, into this core's copy (S4, `import.rs`).
    crate::import::round(inner).await;
    let mut problems: BTreeMap<Machine, Error> = BTreeMap::new();
    let mut again: Option<Duration> = None;
    let mut copies: Vec<(Machine, u64, Cached)> = Vec::new();
    for m in inner.usable_machines() {
        if inner.closed.load(Ordering::SeqCst) {
            return None;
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
                if transient(&e) {
                    again = sooner(again, RETRY);
                }
                problems.insert(m, e);
            }
        }
    }
    let seen: Vec<(Machine, u64)> = copies.iter().map(|(m, _, c)| (m.clone(), c.version)).collect();
    if again.is_none() && last.as_ref() == Some(&seen) {
        return None;
    }
    let now = clock(inner);
    let local = copies.iter().find(|(m, ..)| m.is_local()).map(|(_, _, c)| c.clone());
    let record = local.as_ref().map(|c| Record::of(&c.value)).unwrap_or_default();
    let by = copies.iter().find(|(m, ..)| m.is_local()).map_or(0, |(_, p, _)| *p);
    let rule = Rule { at: trim::TRIM_AT, force: record.away_too_long(now), now, by };
    let inputs: Vec<Input> = copies.iter().map(|(m, peer, c)| Input { what: syncstore::what(m), peer: *peer, value: &c.value }).collect();
    let merged = merge(&inputs, &rule);
    let mut writes = Vec::new();
    for ((m, _, c), r) in copies.iter().zip(&merged.copies) {
        match r {
            Ok(Fate::Has) => {}
            Ok(f) => writes.push((m.clone(), c.clone(), *f)),
            Err(e) => {
                problems.insert(m.clone(), e.clone());
            }
        }
    }
    if let Some(Err(e)) = &merged.trimmed {
        eprintln!("bg relay: the trim failed: {}", crate::clean(&e.to_string()));
    }
    let mut written = BTreeSet::new();
    if !writes.is_empty() {
        hold(inner).await;
        let (updates, merged) = (&merged.updates, &merged);
        let fs: Vec<_> = writes
            .iter()
            .map(|(m, c, f)| {
                let what = syncstore::what(m);
                let f = *f;
                Box::pin(async move {
                    match f {
                        Fate::Replace { .. } | Fate::Drop(_) => replace(inner, m, c, merged, f, now).await,
                        _ => inner.update_sync_from(m, Some(c.clone()), |d| import(&what, d, updates)).await.map(|()| true),
                    }
                })
            })
            .collect();
        for ((m, _, _), r) in writes.iter().zip(crate::state::join_all(fs).await) {
            match r {
                Ok(true) => {
                    written.insert(m.clone());
                }
                // Lost the race: read again (the cache may not have heard
                // yet), and merge again soon.
                Ok(false) => {
                    let _ = inner.read(m, syncstore::NAME).await;
                    again = sooner(again, QUIET);
                }
                Err(e) => {
                    if transient(&e) {
                        again = sooner(again, RETRY);
                    }
                    problems.insert(m.clone(), e);
                }
            }
        }
    }
    let trimmed = matches!(merged.trimmed, Some(Ok(_))) && writes.iter().any(|(m, _, f)| matches!(f, Fate::Replace { .. } | Fate::Drop(_)) && written.contains(m));
    if trimmed && let Some(Ok((before, after))) = merged.trimmed {
        eprintln!("bg relay: trimmed bg-sync's history ({} KiB to {} KiB stored)", before.div_ceil(1024), after.div_ceil(1024));
    }
    for (i, r) in &merged.replayed {
        if let Some((m, ..)) = copies.get(*i).filter(|(m, ..)| written.contains(m)) {
            eprintln!("bg relay: {} was behind the trim: {} of its edits replayed, {} lost to newer ones", crate::clean(&syncstore::what(m)), r.kept, r.lost);
        }
    }
    for (m, _, f) in &writes {
        if let Fate::Drop(n) = f
            && written.contains(m)
        {
            eprintln!(
                "bg relay: {} was trimmed apart from the others: written over with the copy trimmed most recently, and its {n} op{} since its last sync dropped",
                crate::clean(&syncstore::what(m)),
                if *n == 1 { "" } else { "s" }
            );
        }
    }
    // The record: every machine merged (and written where it lacked
    // something) this round, and the trim.
    let known = 1 + inner.lock().cores.machines().count();
    let everyone = copies.len() == known && problems.is_empty() && again.is_none();
    let mut rec = record;
    if record.synced.is_none() || (everyone && record.synced.is_none_or(|s| now.saturating_sub(s) >= trim::SYNCED_EVERY)) {
        rec.synced = Some(now);
    }
    if trimmed {
        rec.trimmed = Some(now);
    }
    let remembered = rec != record && local.as_ref().is_some_and(|c| !c.value.is_null()) && !problems.contains_key(&Machine::Local);
    if remembered && let Err(e) = remember(inner, rec).await {
        if transient(&e) {
            again = sooner(again, RETRY);
        }
        problems.insert(Machine::Local, e);
    }
    let read: BTreeSet<Machine> = copies.into_iter().map(|(m, ..)| m).collect();
    report(inner, problems, &read);
    *last = (writes.is_empty() && !remembered && again.is_none()).then_some(seen);
    again
}

/// Write the merge's snapshot over `m`'s copy, at the version read (`c`):
/// `Ok(false)` when it lost the race (the copy changed since).
async fn replace(inner: &Inner, m: &Machine, c: &Cached, merged: &Merged, fate: Fate, now: u64) -> Result<bool, Error> {
    let v = written_over(&syncstore::what(m), &c.value, inner.sync_peer(m)?, merged, fate, now)?;
    inner.set_at(m, syncstore::NAME, &v, c.version).await
}

/// What the relay writes over copy `cur` of `peer`'s core: the merge's
/// snapshot and its trim's [`Stamp`], the copy's other fields kept; for
/// [`Fate::Drop`], a note of the edits dropped ([`Dropped`]).
pub(crate) fn written_over(what: &str, cur: &Value, peer: u64, merged: &Merged, fate: Fate, now: u64) -> Result<Value, Error> {
    syncstore::envelope_with(what, cur, peer, &merged.snapshot, |e| {
        merged.stamp.write(e);
        if let Fate::Drop(ops) = fate {
            Dropped { at: now, ops }.write(e);
        }
    })
}

/// Write the relay's record into this core's envelope (the snapshot, and
/// every other field, as they are).
async fn remember(inner: &Inner, rec: Record) -> Result<(), Error> {
    inner
        .update(&Machine::Local, syncstore::NAME, |cur| {
            if cur.value.is_null() {
                return Ok(Edit::Keep(()));
            }
            let mut e = doc::begin(Kind::Sync, cur.value);
            rec.write(&mut e);
            Ok(Edit::Write(Value::Object(e), ()))
        })
        .await
}

/// Keep this round's problems; log each that is new or changed, and each
/// copy read this round that merges again. A machine not read this round
/// (gone) loses its problem without a word.
fn report(inner: &Inner, now: BTreeMap<Machine, Error>, read: &BTreeSet<Machine>) {
    let before = std::mem::replace(&mut inner.lock().relay, now.clone());
    for (m, e) in &now {
        if before.get(m) != Some(e) {
            eprintln!("bg relay: {} ({})", crate::clean(&e.to_string()), crate::clean(&m.to_string()));
        }
    }
    for m in before.keys().filter(|m| !now.contains_key(*m) && read.contains(*m)) {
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
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b), ("c", C, &c)]), &Rule::NEVER);
        assert_eq!(m.copies, vec![Ok(Fate::Lacks), Ok(Fate::Lacks), Ok(Fate::Lacks)]);
        let want = BTreeMap::from([("a1".into(), 1), ("a2".into(), 2), ("b1".into(), 3)]);
        let (a2, b2, c2) = (written(&a, A, &m), written(&b, B, &m), written(&c, C, &m));
        for (v, p) in [(&a2, A), (&b2, B), (&c2, C)] {
            let d = syncstore::load("t", v, p).unwrap();
            assert_eq!(keys(&d), want);
            assert_eq!(ops(&d), BTreeMap::from([(A, 2), (B, 1)]), "no edits of the relay's own");
        }
        // Merged again: nothing lacks anything, nothing is written.
        let m = merge(&inputs(&[("a", A, &a2), ("b", B, &b2), ("c", C, &c2)]), &Rule::NEVER);
        assert_eq!(m.copies, vec![Ok(Fate::Has), Ok(Fate::Has), Ok(Fate::Has)]);
        assert!(m.updates.is_empty());
        // Importing the merge twice changes nothing.
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b)]), &Rule::NEVER);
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
        let m = merge(&inputs(&[("a", A, &junk), ("b", A, &junk), ("c", C, &c)]), &Rule::NEVER);
        for r in &m.copies[..2] {
            assert!(matches!(r, Err(Error::Unmergeable { why, .. }) if why.contains("peer id")), "{r:?}");
        }
        assert_eq!(m.copies[2], Ok(Fate::Has), "the third merges with nothing to take");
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
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b), ("c", C, &c)]), &Rule::NEVER);
        assert_eq!(m.copies[0], Ok(Fate::Lacks));
        assert!(matches!(&m.copies[1], Err(Error::Unmergeable { doc, .. }) if doc == "b"), "{:?}", m.copies[1]);
        assert_eq!(m.copies[2], Ok(Fate::Lacks));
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
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b)]), &Rule::NEVER);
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
            let m = merge(&inputs(&[("c", C, &c), ("b", B, v)]), &Rule::NEVER);
            match &m.copies[1] {
                Err(Error::Corrupt { .. } | Error::Unreadable { .. } | Error::ReadOnly { .. } | Error::OtherLib { .. } | Error::Unmergeable { .. }) => {
                    assert_eq!(m.copies[0], Ok(Fate::Has), "c alone: nothing to write")
                }
                // A flip the checksums miss and the library reads: merged.
                Ok(_) => {}
                other => panic!("{other:?}"),
            }
        }
    }

    /// What the relay writes to copy `v` of `peer` for `m`: the merge's
    /// snapshot over it, or its changes imported.
    fn after(v: &Value, peer: u64, m: &Merged, fate: &Result<Fate, Error>) -> Value {
        match fate {
            Ok(f @ (Fate::Replace { .. } | Fate::Drop(_))) => written_over("t", v, peer, m, *f, 0).unwrap(),
            Ok(Fate::Lacks) => written(v, peer, m),
            Ok(Fate::Has) => v.clone(),
            Err(e) => panic!("{e:?}"),
        }
    }

    /// `n` more edits of one key: history, not state.
    fn churn(on: &Value, peer: u64, n: i64) -> Value {
        syncstore::apply("t", on, peer, &mut |d: &LoroDoc| {
            for i in 0..n {
                d.get_map("t").insert("churn", i).map_err(|e| Error::Invalid(e.to_string()))?;
                d.commit();
            }
            Ok(())
        })
        .map(|e| match e {
            Edit::Write(v, ()) => v,
            Edit::Keep(()) => on.clone(),
        })
        .unwrap()
    }

    fn shallow(v: &Value, peer: u64) -> bool {
        syncstore::load("t", v, peer).unwrap().is_shallow()
    }

    /// Past the size, the merge is trimmed and every copy written over with
    /// it: smaller, the same content and ops per peer (no edit of the
    /// relay's own). Merged again: nothing to trim, nothing to write. A
    /// copy trimmed still takes an edit, and stays trimmed.
    #[test]
    fn a_merge_past_the_size_is_trimmed_and_every_copy_written_over() {
        // b has all of a, and one edit more: the merge has one head.
        let a = churn(&set(&Value::Null, A, "a", 1), A, 2000);
        let b = set(&a, B, "b", 2);
        let c = Value::Null;
        let untrimmed = merge(&inputs(&[("a", A, &a), ("b", B, &b), ("c", C, &c)]), &Rule::NEVER);
        assert!(untrimmed.trimmed.is_none());
        let rule = Rule { at: 1, force: false, ..Rule::NEVER };
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b), ("c", C, &c)]), &rule);
        let Some(Ok((before, after_))) = m.trimmed else { panic!("not trimmed: {:?}", m.trimmed) };
        assert!(after_ * 4 < before, "{after_} against {before}");
        assert_eq!(m.copies, vec![Ok(Fate::Replace { behind: false }); 3], "c, absent, isn't behind");
        assert!(m.updates.is_empty() && m.replayed.is_empty());
        let (a2, b2, c2) = (after(&a, A, &m, &m.copies[0]), after(&b, B, &m, &m.copies[1]), after(&c, C, &m, &m.copies[2]));
        let want = BTreeMap::from([("a".into(), 1), ("b".into(), 2), ("churn".into(), 1999)]);
        for (v, p) in [(&a2, A), (&b2, B), (&c2, C)] {
            let d = syncstore::load("t", v, p).unwrap();
            assert!(d.is_shallow());
            assert_eq!(keys(&d), want);
            assert_eq!(ops(&d), BTreeMap::from([(A, 2001), (B, 1)]), "no edits of the relay's own");
            assert!(doc::size_of(v) * 4 < doc::size_of(&a));
        }
        let m = merge(&inputs(&[("a", A, &a2), ("b", B, &b2), ("c", C, &c2)]), &rule);
        assert!(m.trimmed.is_none(), "nothing new to trim");
        assert_eq!(m.copies, vec![Ok(Fate::Has); 3]);
        // bgr edits a trimmed copy: it stays trimmed, and merges as usual.
        let b3 = set(&b2, B, "b", 3);
        assert!(shallow(&b3, B));
        let m = merge(&inputs(&[("a", A, &a2), ("b", B, &b3)]), &Rule::NEVER);
        assert_eq!(m.copies, vec![Ok(Fate::Lacks), Ok(Fate::Has)]);
        assert!(shallow(&written(&a2, A, &m), A));
    }

    /// Two copies with nothing in common but their history's start: the
    /// trim would be at their common ancestor and drop nothing, so it
    /// isn't made; they merge as usual.
    #[test]
    fn a_trim_that_drops_nothing_is_not_made() {
        let a = churn(&Value::Null, A, 500);
        let b = churn(&Value::Null, B, 500);
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &b)]), &Rule { at: 1, force: true, ..Rule::NEVER });
        assert!(m.trimmed.is_none());
        assert_eq!(m.copies, vec![Ok(Fate::Lacks); 2]);
    }

    /// A copy trimmed, and one left behind that trim which then comes
    /// back: whichever order they come in, the merge starts from the
    /// trimmed one, the one behind is written over with it, and its edits
    /// are replayed where nobody else changed the key since its last sync
    /// (the rest lost to the newer values). Merged again: nothing to do.
    #[test]
    fn a_copy_behind_the_trim_is_written_over_and_its_edits_replayed() {
        let base = set(&set(&set(&Value::Null, A, "shared", 0), A, "mine", 0), A, "gone", 0);
        let m = merge(&inputs(&[("a", A, &base), ("b", B, &Value::Null)]), &Rule::NEVER);
        let b = written(&Value::Null, B, &m);
        // b away: it edits a key nobody else does, one a also edits, and
        // removes one; a edits, and trims.
        let b = set(&set(&b, B, "mine", 1), B, "shared", 1);
        let b = syncstore::apply("t", &b, B, &mut |d: &LoroDoc| d.get_map("t").delete("gone").map_err(|e| Error::Invalid(e.to_string()))).unwrap();
        let Edit::Write(b, ()) = b else { panic!() };
        let a = set(&set(&base, A, "shared", 2), A, "new", 2);
        let m = merge(&inputs(&[("a", A, &a)]), &Rule { at: usize::MAX, force: true, ..Rule::NEVER });
        assert!(matches!(m.trimmed, Some(Ok(_))), "{:?}", m.trimmed.map(|t| t.map(|_| ())));
        let a = after(&a, A, &m, &m.copies[0]);
        assert!(shallow(&a, A));
        let want = BTreeMap::from([("mine".into(), 1), ("shared".into(), 2), ("new".into(), 2)]);
        for order in [[("a", A, &a), ("b", B, &b)], [("b", B, &b), ("a", A, &a)]] {
            let m = merge(&inputs(&order), &Rule::NEVER);
            let (ia, ib) = if order[0].0 == "a" { (0, 1) } else { (1, 0) };
            assert_eq!(m.copies[ib], Ok(Fate::Replace { behind: true }), "{:?}", m.copies);
            assert_eq!(m.copies[ia], Ok(Fate::Lacks), "the replay is new to a too");
            assert_eq!(m.replayed, vec![(ib, Replayed { kept: 2, lost: 1 })]);
            let (a2, b2) = (after(&a, A, &m, &m.copies[ia]), after(&b, B, &m, &m.copies[ib]));
            let (da, db) = (syncstore::load("t", &a2, A).unwrap(), syncstore::load("t", &b2, B).unwrap());
            assert_eq!(keys(&da), want);
            assert_eq!(keys(&db), want);
            assert_eq!(ops(&da), ops(&db));
            let again = merge(&inputs(&[("a", A, &a2), ("b", B, &b2)]), &Rule::NEVER);
            assert_eq!(again.copies, vec![Ok(Fate::Has); 2]);
            assert!(again.replayed.is_empty());
        }
    }

    /// A trimmed copy's changes imported into a copy behind its trim (the
    /// relay's write-back when that copy fell behind after it was read)
    /// would wait for history it lacks: refused, nothing written. The merge
    /// itself calls that copy behind and writes over it instead.
    #[test]
    fn an_import_that_would_leave_changes_waiting_is_refused() {
        let a = set(&Value::Null, A, "x", 0);
        let behind = a.clone();
        let a = set(&set(&a, A, "x", 1), A, "x", 2);
        let m = merge(&inputs(&[("a", A, &a)]), &Rule { at: usize::MAX, force: true, ..Rule::NEVER });
        let a = set(&after(&a, A, &m, &m.copies[0]), A, "y", 3);
        assert!(shallow(&a, A));
        let updates = syncstore::load("t", &a, A).unwrap().export(ExportMode::all_updates()).unwrap();
        let r = syncstore::apply("t", &behind, B, &mut |d: &LoroDoc| import("t", d, &updates));
        assert!(matches!(&r, Err(Error::Unmergeable { why, .. }) if why.contains("history the other copies lack")), "{:?}", r.as_ref().map(|_| ()));
        let m = merge(&inputs(&[("a", A, &a), ("b", B, &behind)]), &Rule::NEVER);
        assert_eq!(m.copies, vec![Ok(Fate::Has), Ok(Fate::Replace { behind: true })]);
    }

    /// Only what may pass without a change to the copies runs the round
    /// again after `RETRY`; a refusal waits for the next wake.
    #[test]
    fn only_transient_problems_are_retried() {
        let m = Machine::named("b");
        assert!(transient(&Error::MayNotHaveBeenSaved { what: "x".into() }));
        assert!(transient(&Error::Busy));
        assert!(transient(&Error::Client(hc::Error::Protocol("eof".into()))));
        for e in [
            Error::Refused("over 1 MiB".into()),
            Error::Unmergeable { doc: "x".into(), why: "y".into() },
            Error::Corrupt { doc: "x".into(), why: "y".into() },
            Error::ReadOnly { doc: "x".into(), v: 2 },
            Error::OtherLib { doc: "x".into(), lib: "y".into() },
            Error::Unreadable { doc: "x".into() },
            Error::DidNotHappen { machine: m, silent: false },
        ] {
            assert!(!transient(&e), "{e:?}");
        }
    }

    /// `v` (`peer`'s copy) trimmed alone by a relay on `peer`'s core at
    /// `now`, as it writes it.
    fn trim_alone(v: &Value, peer: u64, now: u64) -> Value {
        let m = merge(&inputs(&[("t", peer, v)]), &Rule { at: usize::MAX, force: true, now, by: peer });
        assert!(matches!(m.trimmed, Some(Ok(_))), "not trimmed");
        let out = after(v, peer, &m, &m.copies[0]);
        assert!(shallow(&out, peer));
        assert_eq!(out["trim"]["at"], json!(now));
        out
    }

    /// A base both copies hold; then apart, each edits (a key both edit,
    /// one of its own) and is trimmed alone (two relays cut off from each
    /// other, each trimming): `(a, b)`, trimmed at `ta` and `tb`.
    fn trimmed_apart(ta: u64, tb: u64) -> (Value, Value) {
        let base = churn(&set(&Value::Null, A, "base", 0), A, 200);
        let m = merge(&inputs(&[("a", A, &base), ("b", B, &Value::Null)]), &Rule::NEVER);
        let b = written(&Value::Null, B, &m);
        let a = set(&set(&base, A, "x", 1), A, "only_a", 1);
        let b = set(&set(&b, B, "x", 2), B, "only_b", 2);
        (trim_alone(&a, A, ta), trim_alone(&b, B, tb))
    }

    /// What the relay writes to each copy for `m`, in the inputs' order.
    fn after_all(cs: &[(&str, u64, &Value)], m: &Merged) -> Vec<Value> {
        cs.iter().zip(&m.copies).map(|((_, p, v), f)| after(v, *p, m, f)).collect()
    }

    /// The review's repro: two copies trimmed apart can't be merged either
    /// way, nor replayed (neither holds their split any more). The copy
    /// trimmed most recently wins, whichever is read first: the other is
    /// written over with it, its edits since its last sync dropped (and
    /// noted in its envelope). Merged again: nothing to do.
    #[test]
    fn two_copies_trimmed_apart_converge_on_the_newer_trim() {
        const T: u64 = 1_800_000_000_000;
        // (a's trim, b's trim, the winner): by time; at one time, by the
        // trimming core's peer id (B > A).
        for (ta, tb, a_wins) in [(T, T + 1, false), (T + 1, T, true), (T, T, false)] {
            let (a, b) = trimmed_apart(ta, tb);
            let (win, lose) = if a_wins { (("a", A, &a), ("b", B, &b)) } else { (("b", B, &b), ("a", A, &a)) };
            let want = if a_wins {
                BTreeMap::from([("base".into(), 0), ("churn".into(), 199), ("x".into(), 1), ("only_a".into(), 1)])
            } else {
                BTreeMap::from([("base".into(), 0), ("churn".into(), 199), ("x".into(), 2), ("only_b".into(), 2)])
            };
            for order in [[win, lose], [lose, win]] {
                let m = merge(&inputs(&order), &Rule::NEVER);
                let (iw, il) = if order[0].0 == win.0 { (0, 1) } else { (1, 0) };
                assert_eq!(m.copies[iw], Ok(Fate::Has), "{ta} {tb}: {:?}", m.copies);
                assert_eq!(m.copies[il], Ok(Fate::Drop(2)), "{ta} {tb}: {:?}", m.copies);
                assert!(m.replayed.is_empty());
                let out = after_all(&order, &m);
                let (dw, dl) = (syncstore::load("t", &out[iw], win.1).unwrap(), syncstore::load("t", &out[il], lose.1).unwrap());
                assert_eq!(keys(&dw), want);
                assert_eq!(keys(&dl), want);
                assert_eq!(ops(&dw), ops(&dl));
                assert_eq!(out[il]["dropped"], json!({"at": 0, "ops": 2}));
                assert_eq!(out[il]["trim"], out[iw]["trim"], "the winner's stamp goes with its snapshot");
                let cs: Vec<_> = order.iter().zip(&out).map(|((w, p, _), v)| (*w, *p, v)).collect();
                let again = merge(&inputs(&cs), &Rule::NEVER);
                assert_eq!(again.copies, vec![Ok(Fate::Has); 2]);
            }
        }
    }

    /// Two relays, one on each machine, each reading its own copy first:
    /// they pick the same winner and write the same thing, so once either
    /// has written, the other finds nothing to do (no ping-pong).
    #[test]
    fn two_relays_apply_the_rule_alike() {
        let (a, b) = trimmed_apart(5, 9);
        let on_a = [("a", A, &a), ("b", B, &b)];
        let on_b = [("b", B, &b), ("a", A, &a)];
        let (ma, mb) = (merge(&inputs(&on_a), &Rule::NEVER), merge(&inputs(&on_b), &Rule::NEVER));
        assert_eq!(ma.copies, vec![Ok(Fate::Drop(2)), Ok(Fate::Has)]);
        assert_eq!(mb.copies, vec![Ok(Fate::Has), Ok(Fate::Drop(2))]);
        assert_eq!(ma.stamp, mb.stamp);
        assert_eq!(ma.snapshot, mb.snapshot);
        // a's relay writes; then b's reads the result: nothing to do. And
        // the other way round.
        let a2 = after(&a, A, &ma, &ma.copies[0]);
        assert_eq!(merge(&inputs(&[("b", B, &b), ("a", A, &a2)]), &Rule::NEVER).copies, vec![Ok(Fate::Has); 2]);
        let a3 = after(&a, A, &mb, &mb.copies[1]);
        assert_eq!(merge(&inputs(&[("a", A, &a3), ("b", B, &b)]), &Rule::NEVER).copies, vec![Ok(Fate::Has); 2]);
        assert_eq!(a2, a3);
    }

    /// With copies trimmed apart, a third copy merely behind the winner's
    /// trim (not trimmed itself, last synced before the split) still gets
    /// its edits replayed; only the loser's are dropped.
    #[test]
    fn a_copy_merely_behind_still_replays_next_to_one_apart() {
        let base = churn(&set(&Value::Null, A, "base", 0), A, 200);
        let m = merge(&inputs(&[("a", A, &base), ("b", B, &Value::Null), ("c", C, &Value::Null)]), &Rule::NEVER);
        let (b, c) = (written(&Value::Null, B, &m), written(&Value::Null, C, &m));
        let a = trim_alone(&set(&base, A, "only_a", 1), A, 5);
        let b = trim_alone(&set(&b, B, "only_b", 2), B, 9);
        let c = set(&c, C, "only_c", 3);
        let cs = [("c", C, &c), ("a", A, &a), ("b", B, &b)];
        let m = merge(&inputs(&cs), &Rule::NEVER);
        assert_eq!(m.copies, vec![Ok(Fate::Replace { behind: true }), Ok(Fate::Drop(1)), Ok(Fate::Lacks)]);
        assert_eq!(m.replayed, vec![(0, Replayed { kept: 1, lost: 0 })]);
        let out = after_all(&cs, &m);
        let want = BTreeMap::from([("base".into(), 0), ("churn".into(), 199), ("only_b".into(), 2), ("only_c".into(), 3)]);
        for (v, p) in out.iter().zip([C, A, B]) {
            assert_eq!(keys(&syncstore::load("t", v, p).unwrap()), want);
        }
        assert!(out[0].get("dropped").is_none() && out[2].get("dropped").is_none());
    }
}

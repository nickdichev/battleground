//! The trim and the left-behind replay (docs/plans/sync-engine.md, S3b;
//! decision 6). Pure: no herdr-core. Only the relay ([`crate::relay`])
//! uses them; `bgr` never trims or replays.
//!
//! - **The trim.** Loro keeps every change ever made; the relay drops the
//!   history before the merge's latest version (a Loro *shallow snapshot*)
//!   when the stored copy nears herdr-core's 1 MiB ([`TRIM_AT`]), or when a
//!   machine's copy hasn't been merged for more than [`AWAY`]. Loro puts the
//!   trim point at one head itself: trimmed at a version with two heads
//!   (right after a merge), it keeps the history back to their common
//!   ancestor. Every copy is then written over with the trimmed one.
//! - **A copy left behind the trim** (its machine was away, or a write
//!   raced the trim) holds changes that depend on history the trimmed copy
//!   dropped, so Loro can't merge the two either way. The relay writes the
//!   trimmed copy over it and [`replay`]s its edits: each key of a root map
//!   it changed since the version the merge also has (its last sync) is set
//!   again, as a new edit, unless another machine changed that key since;
//!   then the newer value stays and its edit is lost.
//! - **Two copies trimmed apart** (two relays cut off from each other, or
//!   a trim that reached one copy and not another, then a second trim):
//!   neither holds the state at their split any more, so what the copy
//!   behind changed since can't be told ([`replay`] says `None`). The copy
//!   with the most recent trim ([`Stamp`]) wins: the other is written over
//!   with it, and its edits since its last sync are dropped.
//! - **The relay's record** ([`Record`]), in the `relay` field of this
//!   core's own `bg-sync` envelope: when every machine's copy was last
//!   merged, and when the relay last trimmed. That is what "away more than
//!   7 days" is decided on, across restarts of the app.

use loro::{ExportMode, LoroDoc, LoroValue, ValueOrContainer, VersionVector};
use serde_json::{Map, Value};

use crate::Error;
use crate::syncstore::{guarded, peer_hex, short};

/// The trim's size trigger: the merge as stored (envelope and base64), in
/// bytes. herdr-core refuses a document over 1 MiB.
pub(crate) const TRIM_AT: usize = 900 * 1024;

/// A machine whose copy hasn't been merged for this long is trimmed past.
pub(crate) const AWAY: u64 = 7 * 24 * 60 * 60 * 1000;

/// The record's `synced` is written again at most this often (so a round
/// that merges every machine doesn't write the envelope each time).
pub(crate) const SYNCED_EVERY: u64 = 60 * 60 * 1000;

/// The relay's record (the `relay` field of its own core's `bg-sync`
/// envelope: `{"synced": <ms>, "trimmed": <ms>}`). Kept by every client's
/// write, like every field it doesn't know.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Record {
    /// The last round in which every machine's copy was merged and written.
    pub synced: Option<u64>,
    /// The last trim.
    pub trimmed: Option<u64>,
}

impl Record {
    pub fn of(envelope: &Value) -> Record {
        let r = envelope.get("relay");
        let at = |k: &str| r.and_then(|r| r.get(k)).and_then(Value::as_u64);
        Record { synced: at("synced"), trimmed: at("trimmed") }
    }

    /// Set in `envelope` (its other fields, and the record's, kept).
    pub fn write(&self, envelope: &mut Map<String, Value>) {
        let r = crate::doc::obj(envelope, "relay");
        if let Some(s) = self.synced {
            r.insert("synced".into(), s.into());
        }
        if let Some(t) = self.trimmed {
            r.insert("trimmed".into(), t.into());
        }
    }

    /// Trim past the machines away: some copy hasn't been merged for more
    /// than [`AWAY`], and nothing was trimmed since the last full merge.
    /// Never before a first `synced` is recorded.
    pub fn away_too_long(&self, now: u64) -> bool {
        self.synced.is_some_and(|s| now.saturating_sub(s) > AWAY && self.trimmed.is_none_or(|t| t < s))
    }
}

/// Which trim a trimmed copy holds, and when it was made: the `trim` field
/// of its envelope (`{"at": <ms>, "by": "<peer>", "root": "<trim point>"}`),
/// written by the relay on every copy it writes over. `at` is the trimming
/// relay's clock, `by` its core's peer id. A field whose `root` isn't the
/// copy's trim point (left from an earlier trim), or that is missing or
/// junk, counts as `at` 0 and `by` 0.
///
/// **The most recent trim** is the greatest stamp, compared as (`at`,
/// `by`, `root`): read from the copies alone, so every relay, whichever
/// copy it reads first, picks the same one. A copy that isn't trimmed has
/// the least stamp (`root` empty).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Stamp {
    pub at: u64,
    pub by: u64,
    pub root: String,
}

/// `d`'s trim point as text (`"<counter>@<peer>"`, sorted, comma
/// separated); empty when `d` isn't trimmed.
pub(crate) fn root_of(d: &LoroDoc) -> String {
    if !d.is_shallow() {
        return String::new();
    }
    let mut ids: Vec<String> = d.shallow_since_frontiers().iter().map(|id| format!("{}@{}", id.counter, peer_hex(id.peer))).collect();
    ids.sort();
    ids.join(",")
}

impl Stamp {
    /// The stamp of `d`, as stored in its `envelope`.
    pub fn of(envelope: &Value, d: &LoroDoc) -> Stamp {
        let root = root_of(d);
        if root.is_empty() {
            return Stamp::default();
        }
        let t = envelope.get("trim").filter(|t| t.get("root").and_then(Value::as_str) == Some(root.as_str()));
        let at = t.and_then(|t| t.get("at")).and_then(Value::as_u64).unwrap_or(0);
        let by = t.and_then(|t| t.get("by")).and_then(Value::as_str).and_then(|s| u64::from_str_radix(s, 16).ok()).unwrap_or(0);
        Stamp { at, by, root }
    }

    /// Set in `envelope` (removed when not trimmed).
    pub fn write(&self, envelope: &mut Map<String, Value>) {
        if self.root.is_empty() {
            envelope.remove("trim");
            return;
        }
        envelope.insert("trim".into(), serde_json::json!({"at": self.at, "by": peer_hex(self.by), "root": self.root}));
    }
}

/// How many ops `d` holds that `merged` lacks: what is dropped when
/// `merged` is written over `d`.
pub(crate) fn lost_ops(d: &LoroDoc, merged: &LoroDoc) -> u64 {
    let all = merged.oplog_vv();
    d.oplog_vv().iter().map(|(p, n)| u64::try_from(n.saturating_sub(all.get(p).copied().unwrap_or(0))).unwrap_or(0)).fold(0, u64::saturating_add)
}

/// The stored size of a snapshot of `bytes` bytes: base64 plus the envelope
/// (about 150 bytes; 512 allowed).
pub(crate) fn stored(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4 + 512
}

/// `d`'s snapshot: a shallow one when `d` is trimmed.
pub(crate) fn snapshot(what: &str, d: &LoroDoc) -> Result<Vec<u8>, Error> {
    guarded(what, "saving it", || d.export(ExportMode::Snapshot).map_err(|e| Error::Corrupt { doc: what.into(), why: short(&format!("export: {e}")) }))
}

/// `d` trimmed at its latest version (one head: Loro moves a trim at two
/// heads back to their common ancestor). `None` when that drops nothing:
/// the trim point is where `d` is trimmed already.
pub(crate) fn trimmed(what: &str, d: &LoroDoc) -> Result<Option<LoroDoc>, Error> {
    guarded(what, "trimming it", || {
        let corrupt = |e: String| Error::Corrupt { doc: what.into(), why: short(&format!("trim: {e}")) };
        let f = d.oplog_frontiers();
        let b = d.export(ExportMode::shallow_snapshot(&f)).map_err(|e| corrupt(e.to_string()))?;
        let t = LoroDoc::from_snapshot(&b).map_err(|e| corrupt(e.to_string()))?;
        if d.is_shallow() && t.shallow_since_frontiers() == d.shallow_since_frontiers() {
            return Ok(None);
        }
        Ok(Some(t))
    })
}

/// True when `d` holds the history every change of `merged` since its trim
/// depends on, so it can take them (an import); false when it is behind
/// the trim (it would keep them waiting).
pub(crate) fn can_take(d: &LoroDoc, merged: &LoroDoc) -> bool {
    d.oplog_vv().includes_vv(&merged.shallow_since_vv().to_vv())
}

/// What a replay did: keys set again, and keys whose edit was lost to a
/// newer one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Replayed {
    pub kept: usize,
    pub lost: usize,
}

/// A key's value, for comparing: a plain value, or a container's deep
/// value (compared, never replayed: the canvas keeps plain values only).
#[derive(Clone, Debug, PartialEq)]
enum Slot {
    Plain(LoroValue),
    Container(LoroValue),
}

fn slot(v: Option<ValueOrContainer>) -> Option<Slot> {
    match v? {
        ValueOrContainer::Value(v) => Some(Slot::Plain(v)),
        c @ ValueOrContainer::Container(_) => Some(Slot::Container(c.get_deep_value())),
    }
}

/// The names of `d`'s root containers.
fn roots(d: &LoroDoc) -> Vec<String> {
    match d.get_deep_value() {
        LoroValue::Map(m) => m.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

fn keys(d: &LoroDoc, root: &str) -> Vec<String> {
    let mut out = Vec::new();
    d.get_map(root).for_each(|k, _| out.push(k.to_string()));
    out
}

/// Replay into `into` (the merge, trimmed) what `behind` (a copy left
/// behind its trim) changed since its last sync: the version of `behind`
/// that `into` has too (every change of `behind` that `into` counts as its
/// own, the trim having dropped them or not). For each key of each root
/// map that `behind` changed since (set, or removed): if `into` still holds
/// what `behind` held then, nobody else changed it, and it is set again as
/// a new edit (which wins over anything older); if `into` holds something
/// else, another machine changed it since, and `behind`'s edit is lost.
/// Root containers other than maps, and values that are containers, are
/// not replayed (the canvas has neither). The edits are made with a peer
/// id `into` has never seen, so they can't collide with an id `behind` used
/// for the changes it made while away.
///
/// `Ok(None)`, nothing done: `behind` is *apart* from `into`, its own
/// history not reaching back to that version (it was trimmed past it too,
/// apart from `into`'s trim), so what it changed can't be told. The relay
/// then keeps the copy with the most recent trim ([`Stamp`]).
pub(crate) fn replay(what: &str, into: &LoroDoc, behind: &LoroDoc) -> Result<Option<Replayed>, Error> {
    guarded(what, "replaying it", || {
        let all = into.oplog_vv();
        let mut common = VersionVector::new();
        for (p, n) in behind.oplog_vv().iter() {
            let m = all.get(p).copied().unwrap_or(0).min(*n);
            if m > 0 {
                common.insert(*p, m);
            }
        }
        // Its history starts at its trim point (that version, not the ops
        // before it, which `shallow_since_vv` counts): the last sync must
        // be at or after it.
        let reaches = common.includes_vv(&behind.shallow_since_vv().to_vv()) && behind.shallow_since_frontiers().iter().all(|id| common.includes_id(id));
        if behind.is_shallow() && !reaches {
            return Ok(None);
        }
        let then = behind
            .fork_at(&behind.vv_to_frontiers(&common))
            .map_err(|e| Error::Unmergeable { doc: what.into(), why: short(&format!("it is behind the trim and can't be read back to its last sync ({e})")) })?;
        let mut peer = fastrand::u64(..u64::MAX);
        while all.get(&peer).is_some() || behind.oplog_vv().get(&peer).is_some() {
            peer = fastrand::u64(..u64::MAX);
        }
        into.set_peer_id(peer).map_err(|e| Error::Corrupt { doc: what.into(), why: short(&format!("peer id: {e}")) })?;
        let mut out = Replayed::default();
        let mut names = roots(behind);
        names.extend(roots(&then));
        names.sort();
        names.dedup();
        for root in names {
            let (now_m, then_m, cur_m) = (behind.get_map(&*root), then.get_map(&*root), into.get_map(&*root));
            let mut ks = keys(behind, &root);
            ks.extend(keys(&then, &root));
            ks.sort();
            ks.dedup();
            for k in ks {
                let (now, was, cur) = (slot(now_m.get(&k)), slot(then_m.get(&k)), slot(cur_m.get(&k)));
                if now == was || cur == now {
                    continue;
                }
                if cur != was {
                    out.lost += 1;
                    continue;
                }
                let r = match now {
                    Some(Slot::Plain(v)) => cur_m.insert(&k, v),
                    None => cur_m.delete(&k),
                    Some(Slot::Container(_)) => {
                        out.lost += 1;
                        continue;
                    }
                };
                r.map_err(|e| Error::Corrupt { doc: what.into(), why: short(&format!("replay: {e}")) })?;
                out.kept += 1;
            }
        }
        into.commit();
        Ok(Some(out))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(peer: u64) -> LoroDoc {
        let d = LoroDoc::new();
        d.set_peer_id(peer).unwrap();
        d
    }

    fn set(d: &LoroDoc, k: &str, v: i64) {
        d.get_map("t").insert(k, v).unwrap();
        d.commit();
    }

    fn get(d: &LoroDoc, k: &str) -> Option<i64> {
        match d.get_map("t").get(k)? {
            ValueOrContainer::Value(LoroValue::I64(i)) => Some(i),
            _ => None,
        }
    }

    /// `d` as another peer's copy (its whole history).
    fn copy(d: &LoroDoc, peer: u64) -> LoroDoc {
        let c = LoroDoc::from_snapshot(&d.export(ExportMode::Snapshot).unwrap()).unwrap();
        c.set_peer_id(peer).unwrap();
        c
    }

    #[test]
    fn the_record_round_trips_and_keeps_other_fields() {
        let mut e = json!({"bg": "sync", "relay": {"mine": 1}}).as_object().unwrap().clone();
        Record { synced: Some(5), trimmed: None }.write(&mut e);
        let v = Value::Object(e.clone());
        assert_eq!(Record::of(&v), Record { synced: Some(5), trimmed: None });
        assert_eq!(v["relay"]["mine"], json!(1));
        Record { synced: None, trimmed: Some(9) }.write(&mut e);
        assert_eq!(Record::of(&Value::Object(e)), Record { synced: Some(5), trimmed: Some(9) });
        assert_eq!(Record::of(&Value::Null), Record::default());
        assert_eq!(Record::of(&json!({"relay": {"synced": "x"}})), Record::default());
    }

    #[test]
    fn away_too_long() {
        let r = |synced, trimmed| Record { synced, trimmed };
        assert!(!r(None, None).away_too_long(u64::MAX), "nothing recorded yet");
        assert!(!r(Some(10), None).away_too_long(10 + AWAY), "exactly 7 days");
        assert!(r(Some(10), None).away_too_long(11 + AWAY));
        assert!(r(Some(10), Some(5)).away_too_long(11 + AWAY), "trimmed before the last full merge");
        assert!(!r(Some(10), Some(10 + AWAY)).away_too_long(11 + AWAY), "already trimmed past it");
        assert!(!r(Some(10), None).away_too_long(0), "a clock gone back");
    }

    /// Trimmed at a one-headed version: smaller, history gone, the version
    /// vector (and so "ops per peer") the same; trimmed again with nothing
    /// new, nothing to do; a copy made before the trim can't take it.
    #[test]
    fn a_trim_drops_history_and_keeps_the_counts() {
        let a = doc(1);
        for i in 0..500 {
            set(&a, "x", i);
        }
        let behind = copy(&a, 2);
        set(&a, "y", 1);
        let t = trimmed("t", &a).unwrap().expect("something to drop");
        assert!(t.is_shallow());
        assert_eq!(t.oplog_vv(), a.oplog_vv());
        assert_eq!(t.get_deep_value(), a.get_deep_value());
        let (full, small) = (snapshot("t", &a).unwrap().len(), snapshot("t", &t).unwrap().len());
        assert!(small * 2 < full, "{small} against {full}");
        assert!(trimmed("t", &t).unwrap().is_none(), "nothing new since");
        assert!(can_take(&a, &t));
        // `behind` stops just before the trim point: it can still take the
        // trimmed copy's changes, which start at that point.
        assert!(can_take(&behind, &t));
        // Its own edit since depends on history the trim dropped.
        set(&behind, "z", 1);
        assert!(t.fork().import(&behind.export(ExportMode::all_updates()).unwrap()).is_err());
    }

    /// At two heads (right after a merge), Loro trims at their common
    /// ancestor: one head.
    #[test]
    fn a_trim_at_two_heads_is_at_one() {
        let a = doc(1);
        for i in 0..100 {
            set(&a, "x", i);
        }
        let b = copy(&a, 2);
        set(&a, "a", 1);
        set(&b, "b", 1);
        a.import(&b.export(ExportMode::all_updates()).unwrap()).unwrap();
        assert_eq!(a.oplog_frontiers().len(), 2);
        let t = trimmed("t", &a).unwrap().unwrap();
        assert_eq!(t.shallow_since_frontiers().len(), 1);
        // Both sides still merge into it.
        assert!(can_take(&b, &t) && can_take(&a, &t));
    }

    /// The left-behind copy's edits: kept where nobody else changed the key
    /// since its last sync (a set, a new key, a removal), lost where
    /// someone did; keys it didn't change are left alone, whatever they
    /// hold now.
    #[test]
    fn a_replay_keeps_edits_to_untouched_keys() {
        let a = doc(1);
        for k in ["same", "both", "gone", "theirs"] {
            set(&a, k, 0);
        }
        let b = copy(&a, 2);
        // Apart: b edits; a edits, then is trimmed.
        set(&b, "same", 1);
        set(&b, "both", 1);
        set(&b, "new", 1);
        b.get_map("t").delete("gone").unwrap();
        b.commit();
        set(&a, "both", 2);
        set(&a, "theirs", 2);
        let t = trimmed("t", &a).unwrap().unwrap();
        assert!(t.fork().import(&b.export(ExportMode::all_updates()).unwrap()).is_err(), "b is behind");
        let before = t.oplog_vv();
        let r = replay("b", &t, &b).unwrap().unwrap();
        assert_eq!(r, Replayed { kept: 3, lost: 1 });
        assert_eq!([get(&t, "same"), get(&t, "both"), get(&t, "new"), get(&t, "gone"), get(&t, "theirs")], [Some(1), Some(2), Some(1), None, Some(2)]);
        // New edits, by a peer neither copy had.
        let new: Vec<_> = t.oplog_vv().iter().filter(|(p, _)| before.get(p).is_none()).map(|(p, _)| *p).collect();
        assert_eq!(new.len(), 1);
        assert!(b.oplog_vv().get(&new[0]).is_none());
        // Replayed again: nothing set (it holds b's values now).
        assert_eq!(replay("b", &t, &b).unwrap().unwrap(), Replayed { kept: 0, lost: 1 }, "\"both\" still lost");
    }

    /// A copy behind the trim that changed nothing: nothing to replay.
    #[test]
    fn a_copy_behind_with_no_edits_replays_nothing() {
        let a = doc(1);
        set(&a, "x", 0);
        let b = copy(&a, 2);
        set(&a, "x", 1);
        set(&a, "x", 2);
        let t = trimmed("t", &a).unwrap().unwrap();
        assert!(!can_take(&b, &t));
        let before = t.oplog_vv();
        assert_eq!(replay("b", &t, &b).unwrap().unwrap(), Replayed::default());
        assert_eq!(t.oplog_vv(), before, "no edit made");
    }

    /// A stamp counts only for the trim point it names; junk, a missing
    /// field or one left from an earlier trim is the least stamp at that
    /// point. An untrimmed copy has the least stamp of all.
    #[test]
    fn a_stamp_is_read_only_for_its_own_trim_point() {
        let a = doc(1);
        for i in 0..50 {
            set(&a, "x", i);
        }
        assert_eq!(Stamp::of(&json!({"trim": {"at": 9, "by": "02", "root": ""}}), &a), Stamp::default());
        let t = trimmed("t", &a).unwrap().unwrap();
        let root = root_of(&t);
        assert_eq!(root, format!("49@{}", peer_hex(1)));
        let mut e = Map::new();
        let s = Stamp { at: 7, by: 2, root: root.clone() };
        s.write(&mut e);
        assert_eq!(Stamp::of(&Value::Object(e.clone()), &t), s);
        let zero = Stamp { at: 0, by: 0, root: root.clone() };
        assert_eq!(Stamp::of(&json!({"trim": {"at": 7, "by": "02", "root": "3@0000000000000001"}}), &t), zero, "another trim's");
        assert_eq!(Stamp::of(&json!({"trim": {"at": "x", "by": 2, "root": root}}), &t), zero, "junk");
        assert_eq!(Stamp::of(&json!({}), &t), zero);
        assert!(s > zero && zero > Stamp::default());
        Stamp::default().write(&mut e);
        assert!(e.get("trim").is_none(), "removed when not trimmed");
    }
}

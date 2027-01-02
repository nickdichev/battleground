//! `bg-sync`: the replicated canvas document's storage. One per core, a
//! Loro snapshot in a JSON envelope:
//!
//! ```json
//! {"bg": "sync", "v": 1, "lib": "loro 1.21.4", "peer": "<16 hex>", "snap": "<base64>"}
//! ```
//!
//! - **`lib`** names the library and its exact release. A document written
//!   by another one is refused ([`Error::OtherLib`]), never decoded: the
//!   bytes are a wire format, and an upgrade is a schema change (every
//!   machine first).
//! - **`v`** above this client's makes the document read-only
//!   ([`Error::ReadOnly`]); it is still decoded for reading when its `lib`
//!   is ours.
//! - **`peer`** is the Loro peer id every edit on this core is made with
//!   ([`peer_of`] its core id), as 16 hex digits: a string, because a JSON
//!   number above 2^53 loses digits in some readers. It is written for
//!   people and `bgr sync status`; the id used is always derived again.
//! - **`snap`** is `LoroDoc::export(ExportMode::Snapshot)`, base64.
//! - Fields this client doesn't know survive a write (the envelope is
//!   edited in place, like every document).
//!
//! Every client of one core edits with the same peer id. That is safe only
//! because every write is compare-and-swap on the document's version: a
//! writer that loses the race throws its bytes away and starts again from
//! a fresh read, so two different operations never carry the same id
//! (docs/design/sync.md §5).
//!
//! Bytes here may come from other machines (S3's relay copies them).
//! Decoding them gives a typed error ([`Error::Corrupt`]), never a panic:
//! each load, edit and save runs under `catch_unwind`, and a copy that
//! panicked is dropped (each write loads a fresh one anyway).

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use battleground_hcclient::Machine;
use loro::{ExportMode, LoroDoc};
use serde_json::Value;

use crate::Error;
use crate::doc::{self, Envelope, Kind};
use crate::ops::Edit;

/// The document's name, on every core.
pub const NAME: &str = "bg-sync";

/// The sync library and its exact release: what `lib` must say. Kept equal
/// to the pins in `crates/state/Cargo.toml` (a unit test checks).
pub const LIB: &str = "loro 1.21.4";

/// herdr-core refuses a document over 1 MiB; a write that would pass it is
/// refused here first, with a message that says so.
pub(crate) const MAX_DOC: usize = 1024 * 1024;

/// The Loro peer id for a core: its 128-bit id's two 64-bit halves XORed
/// (core ids are 32 random hex digits). Any other id (none is expected)
/// is hashed with 64-bit FNV-1a. Loro refuses `u64::MAX`, so that becomes
/// `u64::MAX - 1`. `None` for an empty id.
pub fn peer_of(core: &str) -> Option<u64> {
    if core.is_empty() {
        return None;
    }
    let p = match u128::from_str_radix(core, 16) {
        Ok(n) if core.len() == 32 => (n >> 64) as u64 ^ n as u64,
        _ => core.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)),
    };
    Some(if p == u64::MAX { p - 1 } else { p })
}

/// A peer id as the envelope and `bgr sync status` write it.
pub fn peer_hex(p: u64) -> String {
    format!("{p:016x}")
}

/// `doc` in errors: `bg-sync on box`.
pub(crate) fn what(on: &impl std::fmt::Display) -> String {
    format!("{NAME} on {on}")
}

/// The snapshot's bytes, after checking `lib`. `Ok(None)`: no snapshot yet
/// (the document is absent). Doesn't look at `v` or `bg`: the engine
/// checks those first.
pub(crate) fn snap_of(what: &str, v: &Value) -> Result<Option<Vec<u8>>, Error> {
    if v.is_null() {
        return Ok(None);
    }
    match v.get("lib") {
        Some(Value::String(l)) if l == LIB => {}
        Some(Value::String(l)) => return Err(Error::OtherLib { doc: what.into(), lib: short(l) }),
        Some(other) => return Err(Error::OtherLib { doc: what.into(), lib: short(&other.to_string()) }),
        None => return Err(Error::OtherLib { doc: what.into(), lib: "no library named".into() }),
    }
    let Some(s) = v.get("snap").and_then(Value::as_str) else {
        return Err(Error::Corrupt { doc: what.into(), why: "no snapshot".into() });
    };
    B64.decode(s).map(Some).map_err(|e| Error::Corrupt { doc: what.into(), why: format!("bad base64: {e}") })
}

/// Untrusted text in an error: cleaned and cut to 64 characters.
pub(crate) fn short(s: &str) -> String {
    crate::clean(s).chars().take(64).collect()
}

/// A panic's message, if it has one.
fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    let s = p.downcast_ref::<&str>().map(|s| (*s).to_string()).or_else(|| p.downcast_ref::<String>().cloned());
    short(&s.unwrap_or_else(|| "no message".into()))
}

/// `f` (the sync library loading or saving bytes), with a panic inside it
/// turned into [`Error::Corrupt`].
pub(crate) fn guarded<T>(what: &str, doing: &str, f: impl FnOnce() -> Result<T, Error>) -> Result<T, Error> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => Err(Error::Corrupt { doc: what.into(), why: format!("the sync library panicked {doing}: {}", panic_text(&*p)) }),
    }
}

/// The document as a `LoroDoc` that edits as `peer`: the snapshot loaded,
/// or an empty document when there is none. Checks `lib`, not `v` (a
/// reader may decode a newer `v`).
pub(crate) fn load(what: &str, v: &Value, peer: u64) -> Result<LoroDoc, Error> {
    let snap = snap_of(what, v)?;
    guarded(what, "loading it", || {
        let corrupt = |why: String| Error::Corrupt { doc: what.into(), why: short(&why) };
        let d = match &snap {
            Some(b) => LoroDoc::from_snapshot(b).map_err(|e| corrupt(e.to_string()))?,
            None => LoroDoc::new(),
        };
        // A snapshot holds every change it depends on; one that leaves some
        // waiting isn't one we wrote.
        if d.oplog_vv() != d.state_vv() {
            return Err(corrupt("it holds changes whose dependencies are missing".into()));
        }
        d.set_peer_id(peer).map_err(|e| corrupt(format!("peer id: {e}")))?;
        // Loro decodes a snapshot's containers lazily, the first time
        // something reads them, and panics on bytes it can't decode. Read
        // them all here, under the guard, so no caller's first read does.
        let _ = d.get_deep_value();
        Ok(d)
    })
}

/// Ops per peer: the document's version vector, as numbers.
pub fn ops(d: &LoroDoc) -> BTreeMap<u64, u64> {
    d.oplog_vv().iter().map(|(p, c)| (*p, u64::try_from(*c).unwrap_or(0))).collect()
}

/// One attempt of the load-apply-save loop, pure apart from the library:
/// load `cur` as `peer`, run `f`, and, if `f` made any change, a new
/// envelope holding the new snapshot (`cur`'s other fields kept).
/// [`Edit::Keep`] when `f` changed nothing: that is how an edit that
/// already went in (an unknown outcome, read again) is recognised, by
/// content (`f` is idempotent: it writes only keys that don't already hold
/// its values, and Loro records no change for a map value set to what it
/// already is).
pub(crate) fn apply<R>(what: &str, cur: &Value, peer: u64, f: &mut impl FnMut(&LoroDoc) -> Result<R, Error>) -> Result<Edit<R>, Error> {
    let d = load(what, cur, peer)?;
    let before = d.oplog_vv();
    // A panic here is the caller's closure (or the commit): a bug, not a
    // bad copy, so it isn't `Corrupt`. Nothing was sent.
    let r = match catch_unwind(AssertUnwindSafe(|| {
        let r = f(&d)?;
        d.commit();
        Ok::<R, Error>(r)
    })) {
        Ok(r) => r?,
        Err(p) => return Err(Error::Refused(format!("a panic while applying an edit to {what}: {}; nothing was written", panic_text(&*p)))),
    };
    if d.oplog_vv() == before {
        return Ok(Edit::Keep(r));
    }
    // A trimmed copy saves as a trimmed snapshot (Loro keeps the trim).
    let snap = guarded(what, "saving it", || d.export(ExportMode::Snapshot).map_err(|e| Error::Corrupt { doc: what.into(), why: short(&format!("export: {e}")) }))?;
    Ok(Edit::Write(envelope(what, cur, peer, &snap)?, r))
}

/// `cur`'s envelope (its other fields kept) holding `snap`, as written
/// by `peer`'s core. Refused past herdr-core's 1 MiB, before anything is
/// sent.
pub(crate) fn envelope(what: &str, cur: &Value, peer: u64, snap: &[u8]) -> Result<Value, Error> {
    envelope_with(what, cur, peer, snap, |_| {})
}

/// [`envelope`], with `more` setting other fields (the relay's `trim` and
/// `dropped`) before the size is checked.
pub(crate) fn envelope_with(what: &str, cur: &Value, peer: u64, snap: &[u8], more: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Result<Value, Error> {
    let mut m = doc::begin(Kind::Sync, cur);
    m.insert("lib".into(), LIB.into());
    m.insert("peer".into(), peer_hex(peer).into());
    m.insert("snap".into(), B64.encode(snap).into());
    more(&mut m);
    let out = Value::Object(m);
    let size = doc::size_of(&out);
    if size > MAX_DOC {
        return Err(Error::Refused(format!("{what} would be {} KiB, over herdr-core's 1 MiB limit; nothing was written", size / 1024)));
    }
    Ok(out)
}

/// The last time the app's relay wrote over a copy and dropped its edits
/// (it was trimmed apart from the others, and another copy's trim was the
/// more recent): the `dropped` field of that copy's envelope,
/// `{"at": <ms>, "ops": <n>}`, written with the copy that replaced it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The relay's clock, ms since 1970.
    pub at: u64,
    /// How many ops the copy held that the one written over it lacked.
    pub ops: u64,
}

impl Dropped {
    /// Read from an envelope; `None` when absent or junk.
    pub fn of(envelope: &Value) -> Option<Dropped> {
        let d = envelope.get("dropped")?;
        Some(Dropped { at: d.get("at")?.as_u64()?, ops: d.get("ops")?.as_u64()? })
    }

    pub(crate) fn write(&self, envelope: &mut serde_json::Map<String, Value>) {
        envelope.insert("dropped".into(), serde_json::json!({"at": self.at, "ops": self.ops}));
    }
}

/// What one core's `bg-sync` says, read without writing
/// (`bgr sync status`). Strings are cleaned.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// herdr-core's version of the document (0: never written).
    pub version: u64,
    /// `null`: never written, or deleted.
    pub absent: bool,
    pub v: Option<u64>,
    pub lib: Option<String>,
    pub peer: Option<String>,
    /// The snapshot's size, decoded (`None` when it isn't valid base64).
    pub bytes: Option<usize>,
    /// The `snap` string's length.
    pub base64: Option<usize>,
    /// Ops per peer, when the snapshot decoded.
    pub ops: Option<BTreeMap<u64, u64>>,
    /// Why it is read-only or wasn't decoded: [`Error::ReadOnly`],
    /// [`Error::OtherLib`], [`Error::Corrupt`], [`Error::Unreadable`].
    pub problem: Option<Error>,
    /// The last time the relay dropped this copy's edits ([`Dropped`]).
    pub dropped: Option<Dropped>,
}

impl Info {
    /// Read a stored `bg-sync` (at `version`) for status. Decodes with
    /// `peer` only to learn its version vector; nothing is written.
    pub fn of(what: &str, version: u64, v: &Value, peer: u64) -> Info {
        let o = v.as_object();
        let s = |k: &str| o.and_then(|o| o.get(k)).and_then(Value::as_str).map(short);
        let snap = o.and_then(|o| o.get("snap")).and_then(Value::as_str);
        let mut info = Info {
            version,
            absent: v.is_null(),
            v: o.and_then(|o| o.get("v")).and_then(Value::as_u64),
            lib: s("lib"),
            peer: s("peer"),
            bytes: snap.and_then(|s| B64.decode(s).ok()).map(|b| b.len()),
            base64: snap.map(str::len),
            ops: None,
            problem: None,
            dropped: Dropped::of(v),
        };
        let env = doc::envelope(Kind::Sync, v);
        if env == Envelope::Unreadable {
            info.problem = Some(Error::Unreadable { doc: what.into() });
            return info;
        }
        if let Envelope::Newer(n) = env {
            info.problem = Some(Error::ReadOnly { doc: what.into(), v: n });
        }
        match load(what, v, peer) {
            Ok(d) => info.ops = Some(ops(&d)),
            // A newer `v` that also fails to decode: say why it can't be read.
            Err(e) => info.problem = Some(e),
        }
        info
    }
}

/// One machine's copy, as [`crate::State::sync_status`] found it.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncCopy {
    pub machine: Machine,
    /// What its core calls itself (untrusted: clean before printing).
    pub host: String,
    /// Its core id, when known and unique here.
    pub core: Option<String>,
    /// The peer id edits on that core are made with ([`peer_of`]).
    pub peer: Option<u64>,
    /// The document, or why it couldn't be read (unreachable, not
    /// answering, core id unknown).
    pub read: Result<Info, Error>,
    /// Why the app's relay would leave this copy out of its merge, when
    /// `read` doesn't say it already: [`Error::Unmergeable`] (its core's
    /// peer id is another's too, or the sync library refuses its history).
    pub merge: Option<Error>,
    /// It is behind the trim of the other copies' history (its machine
    /// was away, or a write raced the trim): the relay writes the trimmed
    /// copy over it, after replaying its edits to keys nobody else changed
    /// since its last sync.
    pub behind: bool,
    /// It was trimmed apart from the others (two trims made apart), and
    /// another copy's trim is the more recent: the relay writes that copy
    /// over it, and its edits since its last sync are dropped.
    pub apart: bool,
}

/// For each copy's ops per peer (`None`: not decoded), what it lacks
/// compared with the others: per peer, how many ops the furthest other
/// copy has past it. Copies not decoded lack nothing here and count for
/// nothing.
pub fn lacks(copies: &[Option<&BTreeMap<u64, u64>>]) -> Vec<Option<BTreeMap<u64, u64>>> {
    let mut most: BTreeMap<u64, u64> = BTreeMap::new();
    for c in copies.iter().flatten() {
        for (p, n) in c.iter() {
            let e = most.entry(*p).or_default();
            *e = (*e).max(*n);
        }
    }
    copies
        .iter()
        .map(|c| {
            let c = (*c)?;
            Some(most.iter().filter_map(|(p, n)| n.checked_sub(c.get(p).copied().unwrap_or(0)).filter(|d| *d > 0).map(|d| (*p, d))).collect())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use loro::LoroValue;
    use serde_json::json;

    const CORE: &str = "0123456789abcdef0011223344556677";

    /// The trivial op these tests use: a key in a root map, written only
    /// when it doesn't already hold the value (idempotent).
    fn set(k: &'static str, v: i64) -> impl FnMut(&LoroDoc) -> Result<(), Error> {
        move |d| {
            let m = d.get_map("t");
            if m.get(k).and_then(|x| x.into_value().ok()) != Some(LoroValue::I64(v)) {
                m.insert(k, v).map_err(|e| Error::Invalid(e.to_string()))?;
            }
            Ok(())
        }
    }

    fn get(v: &Value, k: &str) -> Option<i64> {
        let d = load("t", v, 1).unwrap();
        d.get_map("t").get(k).and_then(|x| x.into_value().ok()).and_then(|v| match v {
            LoroValue::I64(i) => Some(i),
            _ => None,
        })
    }

    fn written<R>(e: Edit<R>) -> Value {
        match e {
            Edit::Write(v, _) => v,
            Edit::Keep(_) => panic!("expected a write"),
        }
    }

    #[test]
    fn peer_ids() {
        assert_eq!(peer_of(CORE), Some(0x0123_4567_89ab_cdef ^ 0x0011_2233_4455_6677));
        assert_eq!(peer_of(""), None);
        assert_eq!(peer_of("ffffffffffffffff0000000000000000"), Some(u64::MAX - 1));
        // Not 32 hex digits: hashed, stable.
        assert_eq!(peer_of("box"), peer_of("box"));
        assert_ne!(peer_of("box"), peer_of("boy"));
        assert_eq!(peer_hex(0xab), "00000000000000ab");
    }

    #[test]
    fn lib_matches_the_pin() {
        let toml = include_str!("../Cargo.toml");
        let (name, ver) = LIB.split_once(' ').unwrap();
        assert!(toml.contains(&format!("{name} = \"={ver}\"")), "LIB ({LIB}) must equal the pin in crates/state/Cargo.toml");
    }

    #[test]
    fn a_write_keeps_unknown_fields_and_an_edit_already_there_writes_nothing() {
        let peer = peer_of(CORE).unwrap();
        let v = written(apply("t", &Value::Null, peer, &mut set("a", 1)).unwrap());
        assert_eq!((v["bg"].as_str(), v["v"].as_u64(), v["lib"].as_str()), (Some("sync"), Some(1), Some(LIB)));
        assert_eq!(v["peer"], json!(peer_hex(peer)));
        assert_eq!(get(&v, "a"), Some(1));
        // Applied again to what it wrote: nothing to write (decided by content).
        assert!(matches!(apply("t", &v, peer, &mut set("a", 1)).unwrap(), Edit::Keep(())));
        // A newer client's field survives.
        let mut v2 = v.clone();
        v2["trim"] = json!({"at": 3});
        let v3 = written(apply("t", &v2, peer, &mut set("b", 2)).unwrap());
        assert_eq!(v3["trim"], json!({"at": 3}));
        assert_eq!((get(&v3, "a"), get(&v3, "b")), (Some(1), Some(2)));
        let ops = ops(&load("t", &v3, 9).unwrap());
        assert_eq!(ops.get(&peer), Some(&2), "two edits, one op each: {ops:?}");
    }

    #[test]
    fn hostile_snapshots_are_typed_errors() {
        let peer = peer_of(CORE).unwrap();
        let good = written(apply("t", &Value::Null, peer, &mut set("a", 1)).unwrap());
        let bytes = B64.decode(good["snap"].as_str().unwrap()).unwrap();
        let with = |snap: Value| {
            let mut v = good.clone();
            v["snap"] = snap;
            v
        };
        let mut cases = vec![
            ("bad base64", with(json!("!!not base64!!"))),
            ("not a string", with(json!(42))),
            ("empty", with(json!(""))),
            ("random", with(json!(B64.encode((0..4096).map(|_| fastrand::u8(..)).collect::<Vec<_>>())))),
        ];
        for cut in [1, 10, bytes.len() / 2, bytes.len() - 1] {
            cases.push(("truncated", with(json!(B64.encode(&bytes[..cut])))));
        }
        for _ in 0..200 {
            let mut b = bytes.clone();
            let i = fastrand::usize(..b.len());
            b[i] ^= 1 << fastrand::u8(..8);
            cases.push(("a bit flipped", with(json!(B64.encode(&b)))));
        }
        for (what, v) in cases {
            match apply("t", &v, peer, &mut set("b", 2)) {
                Err(Error::Corrupt { .. }) => {}
                // A flip Loro's checksums miss must still round-trip.
                Ok(Edit::Write(w, ())) => assert_eq!(get(&w, "b"), Some(2), "{what}"),
                other => panic!("{what}: {other:?}"),
            }
        }
    }

    /// xxh32, for fixing up a snapshot's checksum after a change (Loro's
    /// own is the one in `loro-internal`'s `encoding.rs`).
    fn xxh32(data: &[u8], seed: u32) -> u32 {
        const P: [u32; 5] = [2654435761, 2246822519, 3266489917, 668265263, 374761393];
        let rd = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let round = |a: u32, x: u32| a.wrapping_add(x.wrapping_mul(P[1])).rotate_left(13).wrapping_mul(P[0]);
        let mut rest = data;
        let mut h = if data.len() >= 16 {
            let mut v = [seed.wrapping_add(P[0]).wrapping_add(P[1]), seed.wrapping_add(P[1]), seed, seed.wrapping_sub(P[0])];
            while rest.len() >= 16 {
                for (i, x) in v.iter_mut().enumerate() {
                    *x = round(*x, rd(&rest[i * 4..]));
                }
                rest = &rest[16..];
            }
            v[0].rotate_left(1).wrapping_add(v[1].rotate_left(7)).wrapping_add(v[2].rotate_left(12)).wrapping_add(v[3].rotate_left(18))
        } else {
            seed.wrapping_add(P[4])
        };
        h = h.wrapping_add(data.len() as u32);
        while rest.len() >= 4 {
            h = h.wrapping_add(rd(rest).wrapping_mul(P[2])).rotate_left(17).wrapping_mul(P[3]);
            rest = &rest[4..];
        }
        for b in rest {
            h = h.wrapping_add(u32::from(*b).wrapping_mul(P[4])).rotate_left(11).wrapping_mul(P[0]);
        }
        h ^= h >> 15;
        h = h.wrapping_mul(P[1]);
        h ^= h >> 13;
        h = h.wrapping_mul(P[2]);
        h ^ (h >> 16)
    }

    /// The snapshot with byte `i` (of the whole) changed by `x`, and both
    /// checksums that would catch it made right again: the state
    /// section's one block (`data | xxh32`, the section being a table with
    /// a 5-byte header and its block meta offset in the last 4 bytes) and
    /// the snapshot's own (`[16..20]`, xxh32 of `[20..]`, seeded "LORO").
    /// `None` when `i` isn't inside that block's data.
    fn altered(bytes: &[u8], i: usize, x: u8) -> Option<Vec<u8>> {
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize;
        let oplog = u32_at(bytes, 22);
        let state_len_at = 22 + 4 + oplog;
        let (start, len) = (state_len_at + 4, u32_at(bytes, state_len_at));
        let sst = &bytes[start..start + len];
        let meta = u32_at(sst, len - 4);
        let (data_from, data_to) = (start + 5, start + meta - 4);
        if i < data_from || i >= data_to {
            return None;
        }
        let mut b = bytes.to_vec();
        b[i] ^= x;
        let sum = xxh32(&b[data_from..data_to], u32::from_le_bytes(*b"LORO"));
        b[data_to..data_to + 4].copy_from_slice(&sum.to_le_bytes());
        let sum = xxh32(&b[20..], u32::from_le_bytes(*b"LORO"));
        b[16..20].copy_from_slice(&sum.to_le_bytes());
        Some(b)
    }

    /// Bytes that pass both checksums but hold a container Loro can't
    /// decode (it decodes containers lazily, and `unwrap`s). Load, edit
    /// and status all say `Corrupt`; none panics.
    #[test]
    fn a_bad_container_behind_a_good_checksum_is_corrupt_not_a_panic() {
        let peer = peer_of(CORE).unwrap();
        let mut f = |d: &LoroDoc| -> Result<(), Error> {
            for k in ["a", "b", "c"] {
                d.get_map(k).insert("n", 1).map_err(|e| Error::Invalid(e.to_string()))?;
            }
            d.get_list("l").push("x").map_err(|e| Error::Invalid(e.to_string()))?;
            d.get_text("s").insert(0, "hello").map_err(|e| Error::Invalid(e.to_string()))?;
            Ok(())
        };
        let good = written(apply("t", &Value::Null, peer, &mut f).unwrap());
        let bytes = B64.decode(good["snap"].as_str().unwrap()).unwrap();
        let (mut tried, mut past_the_checksums) = (0, 0);
        for i in 22..bytes.len() {
            for x in [0xff_u8, 0x01, 0x80, 0x10] {
                let Some(b) = altered(&bytes, i, x) else { continue };
                tried += 1;
                let mut v = good.clone();
                v["snap"] = json!(B64.encode(b));
                let Err(e) = load("t", &v, peer) else { continue };
                assert!(matches!(e, Error::Corrupt { .. }), "{i}: {e:?}");
                if matches!(&e, Error::Corrupt { why, .. } if why.contains("panicked")) {
                    past_the_checksums += 1;
                    assert!(matches!(apply("t", &v, peer, &mut set("z", 1)), Err(Error::Corrupt { .. })));
                    assert!(matches!(Info::of("t", 1, &v, peer).problem, Some(Error::Corrupt { .. })));
                }
            }
        }
        assert!(tried > 100, "the state section wasn't found ({tried})");
        assert!(past_the_checksums > 0, "no change reached a lazy decoder: the test proves nothing");
    }

    /// A panic in the caller's own closure is not a bad copy.
    #[test]
    fn a_panic_in_the_callers_closure_is_not_corrupt() {
        let peer = peer_of(CORE).unwrap();
        let r = apply("t", &Value::Null, peer, &mut |_: &LoroDoc| -> Result<(), Error> { panic!("boom") });
        assert!(matches!(&r, Err(Error::Refused(m)) if m.contains("a panic while applying an edit") && m.contains("boom") && !m.contains("decode")), "{r:?}");
        assert!(r.unwrap_err().did_not_happen());
    }

    /// Past herdr-core's 1 MiB: refused before anything is sent, and said
    /// to be so.
    #[test]
    fn a_write_over_the_limit_is_refused_as_not_sent() {
        let peer = peer_of(CORE).unwrap();
        let big: String = (0..MAX_DOC + MAX_DOC / 10).map(|_| fastrand::alphanumeric()).collect();
        let r = apply("t", &Value::Null, peer, &mut |d: &LoroDoc| d.get_map("t").insert("s", big.as_str()).map(|_| ()).map_err(|e| Error::Invalid(e.to_string())));
        assert!(matches!(&r, Err(Error::Refused(m)) if m.contains("1 MiB") && m.contains("nothing was written")), "{:?}", r.as_ref().map(|_| ()));
        assert!(r.unwrap_err().did_not_happen());
    }

    #[test]
    fn another_library_is_refused_not_decoded() {
        let peer = peer_of(CORE).unwrap();
        let good = written(apply("t", &Value::Null, peer, &mut set("a", 1)).unwrap());
        for lib in [json!("loro 1.21.5"), json!("yrs 0.28.2"), json!(7), Value::Null] {
            let mut v = good.clone();
            if lib.is_null() {
                v.as_object_mut().unwrap().remove("lib");
            } else {
                v["lib"] = lib.clone();
            }
            assert!(matches!(apply("t", &v, peer, &mut set("b", 2)), Err(Error::OtherLib { .. })), "{lib}");
            assert!(matches!(Info::of("t", 3, &v, peer).problem, Some(Error::OtherLib { .. })));
        }
    }

    #[test]
    fn status_of_one_copy() {
        let peer = peer_of(CORE).unwrap();
        let v = written(apply("t", &Value::Null, peer, &mut set("a", 1)).unwrap());
        let i = Info::of("t", 4, &v, peer);
        assert_eq!((i.version, i.absent, i.v, i.lib.as_deref(), i.problem.as_ref()), (4, false, Some(1), Some(LIB), None));
        assert_eq!(i.base64, v["snap"].as_str().map(str::len));
        assert_eq!(i.ops, Some(BTreeMap::from([(peer, 1)])));
        // A newer `v`: read-only, still decoded.
        let mut newer = v.clone();
        newer["v"] = json!(2);
        let i = Info::of("t", 5, &newer, peer);
        assert_eq!(i.problem, Some(Error::ReadOnly { doc: "t".into(), v: 2 }));
        assert!(i.ops.is_some());
        let i = Info::of("t", 0, &Value::Null, peer);
        assert!(i.absent && i.problem.is_none() && i.ops == Some(BTreeMap::new()));
        assert!(matches!(Info::of("t", 1, &json!({"bg": "view", "v": 1}), peer).problem, Some(Error::Unreadable { .. })));
    }

    #[test]
    fn what_each_copy_lacks() {
        let a = BTreeMap::from([(1, 5), (2, 3)]);
        let b = BTreeMap::from([(1, 2), (3, 4)]);
        let l = lacks(&[Some(&a), None, Some(&b)]);
        assert_eq!(l[0], Some(BTreeMap::from([(3, 4)])));
        assert_eq!(l[1], None);
        assert_eq!(l[2], Some(BTreeMap::from([(1, 3), (2, 3)])));
        assert_eq!(lacks(&[Some(&a)]), vec![Some(BTreeMap::new())]);
    }
}

//! `bg-sync`'s load-apply-save loop against one isolated herdr-core
//! (docs/plans/sync-engine.md, S2). Skipped when `herdr-core` isn't on PATH.
//! The op is a trivial one (a key in a root map), not the canvas model.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use battleground_hcclient::Machine;
use battleground_state::loro::{LoroDoc, LoroValue};
use battleground_state::syncstore::{self, NAME};
use battleground_state::*;
use common::*;
use serde_json::{Value, json};

const L: Machine = Machine::Local;

/// Set `k` to `v` in root map `t`, only when it doesn't hold it already.
fn set(d: &LoroDoc, k: &str, v: i64) -> Result<(), Error> {
    let m = d.get_map("t");
    if m.get(k).and_then(|x| x.into_value().ok()) != Some(LoroValue::I64(v)) {
        m.insert(k, v).map_err(|e| Error::Invalid(e.to_string()))?;
    }
    Ok(())
}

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

fn once(a: &Core, o: Options) -> State {
    within(T, State::once(a.client(), o)).unwrap()
}

/// Two writers read the same version; the second to write loses the
/// compare-and-swap, starts again from a fresh read, and both land. Then
/// six at once. Every edit is one op under the core's one peer id, and a
/// lost attempt leaves nothing behind.
#[test]
fn racing_writers_all_land() {
    let hc = need_hc!();
    let root = Root::new("syncrace");
    let a = Core::new(&root, &hc, "a");
    let peer = syncstore::peer_of(&a.id).unwrap();
    let o = Options { conflict_budget: Duration::from_secs(60), ..Options::default() };
    let s1 = once(&a, o.clone());
    let s2 = once(&a, o.clone());
    within(T, s1.sync_update(&L, |d| set(d, "one", 1))).unwrap();
    within(T, s2.sync_update(&L, |d| set(d, "two", 2))).unwrap();
    // s1's cached copy is old now: its write conflicts, then lands.
    let before = s1.conflicts();
    within(T, s1.sync_update(&L, |d| set(d, "three", 3))).unwrap();
    assert!(s1.conflicts() > before, "s1 wrote from an old copy and conflicted");
    assert_eq!(keys(&s2), BTreeMap::from([("one".into(), 1), ("three".into(), 3), ("two".into(), 2)]));

    let handles: Vec<_> = (0..6)
        .map(|i| {
            let s = once(&a, o.clone());
            std::thread::spawn(move || {
                for k in 0..8 {
                    within(Duration::from_secs(90), s.sync_update(&L, |d| set(d, &format!("{i}-{k}"), i * 10 + k))).unwrap();
                }
                s.conflicts()
            })
        })
        .collect();
    let conflicts: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
    let all = keys(&s2);
    assert_eq!(all.len(), 3 + 48, "{all:?}");
    for i in 0..6 {
        for k in 0..8 {
            assert_eq!(all.get(&format!("{i}-{k}")), Some(&(i * 10 + k)));
        }
    }
    assert_eq!(ops(&s2), BTreeMap::from([(peer, 51)]), "one op per edit, one peer, nothing leaked ({conflicts} conflicts)");
    let (_, v) = raw(s2.client(), &L, NAME);
    assert_eq!((v["bg"].as_str(), v["v"].as_u64(), v["lib"].as_str(), v["peer"].as_str()), (Some("sync"), Some(1), Some(syncstore::LIB), Some(syncstore::peer_hex(peer).as_str())));
}

/// An unknown outcome is decided by content: the write that went in (its
/// reply lost) isn't made again; the write that never went in is made
/// again although the stored version vector already covers the op id it
/// used (another writer on the same core took that id).
#[test]
fn an_unknown_outcome_is_resolved_by_content() {
    let hc = need_hc!();
    let root = Root::new("syncunknown");
    let a = Core::new(&root, &hc, "a");
    let peer = syncstore::peer_of(&a.id).unwrap();
    let setup = once(&a, Options::default());
    within(T, setup.sync_update(&L, |d| set(d, "base", 0))).unwrap();

    // It went in; the reply was lost.
    let lossy = once(&a, Options { lose_replies: 1, ..Options::default() });
    let (v0, _) = raw(setup.client(), &L, NAME);
    let runs = AtomicUsize::new(0);
    within(
        T,
        lossy.sync_update(&L, |d| {
            runs.fetch_add(1, Ordering::SeqCst);
            set(d, "a", 1)
        }),
    )
    .unwrap();
    let (v1, _) = raw(setup.client(), &L, NAME);
    assert_eq!(runs.load(Ordering::SeqCst), 2, "applied again after the unknown outcome");
    assert_eq!(v1, v0 + 1, "written once");
    assert_eq!(ops(&setup), BTreeMap::from([(peer, 2)]));
    assert_eq!(keys(&setup).get("a"), Some(&1));

    // It never went in, and meanwhile another writer on this core made an
    // op under the very id this one used.
    let dropping = once(&a, Options { drop_writes: 1, ..Options::default() });
    let racer = once(&a, Options::default());
    let runs = AtomicUsize::new(0);
    let mut lost_vv = None;
    within(
        T,
        dropping.sync_update(&L, |d| {
            if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                let r = std::thread::scope(|sc| sc.spawn(|| within(T, racer.sync_update(&L, |d| set(d, "b", 2)))).join().unwrap());
                r.unwrap();
                set(d, "c", 3)?;
                d.commit();
                lost_vv = Some(syncstore::ops(d));
            } else {
                set(d, "c", 3)?;
            }
            Ok(())
        }),
    )
    .unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert_eq!(lost_vv, Some(BTreeMap::from([(peer, 3)])), "the dropped attempt's version vector…");
    assert_eq!(keys(&setup), BTreeMap::from([("a".into(), 1), ("b".into(), 2), ("base".into(), 0), ("c".into(), 3)]), "…was covered by the racer's, but c is there");
    assert_eq!(ops(&setup), BTreeMap::from([(peer, 4)]));
}

/// A `bg-sync` with a newer `"v"` is read-only: a write fails with
/// `ReadOnly` and nothing is sent; reading still works.
#[test]
fn a_newer_v_is_read_only() {
    let hc = need_hc!();
    let root = Root::new("syncnewer");
    let a = Core::new(&root, &hc, "a");
    let s = once(&a, Options::default());
    within(T, s.sync_update(&L, |d| set(d, "a", 1))).unwrap();
    let (_, mut v) = raw(s.client(), &L, NAME);
    v["v"] = json!(2);
    let version = put_raw(s.client(), &L, NAME, v.clone());

    let s = once(&a, Options::default());
    let r = within(T, s.sync_update(&L, |d| set(d, "b", 2)));
    assert_eq!(r, Err(Error::ReadOnly { doc: NAME.into(), v: 2 }));
    assert!(r.unwrap_err().did_not_happen());
    assert_eq!(raw(s.client(), &L, NAME), (version, v));
    assert_eq!(keys(&s), BTreeMap::from([("a".into(), 1)]), "still read");
    let st = within(T, s.sync_status());
    let info = st[0].read.as_ref().unwrap();
    assert!(matches!(info.problem, Some(Error::ReadOnly { v: 2, .. })), "{:?}", info.problem);
    assert!(info.ops.is_some());
}

/// Corrupt and hostile `snap` bytes, another library, a document not ours:
/// typed errors, nothing written, no panic.
#[test]
fn corrupt_and_hostile_documents_are_typed_errors() {
    let hc = need_hc!();
    let root = Root::new("synccorrupt");
    let a = Core::new(&root, &hc, "a");
    let s = once(&a, Options::default());
    within(T, s.sync_update(&L, |d| set(d, "a", 1))).unwrap();
    let (_, good) = raw(s.client(), &L, NAME);
    let snap = good["snap"].as_str().unwrap().to_string();
    let with = |k: &str, x: Value| {
        let mut v = good.clone();
        v[k] = x;
        v
    };
    type Want = fn(&Error) -> bool;
    let cases: Vec<(&str, Value, Want)> = vec![
        ("bad base64", with("snap", json!("@@@@")), |e| matches!(e, Error::Corrupt { .. })),
        ("truncated", with("snap", json!(&snap[..snap.len() / 2 / 4 * 4])), |e| matches!(e, Error::Corrupt { .. })),
        ("random bytes", with("snap", json!("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gISIjJCUmJygpKissLS4v")), |e| matches!(e, Error::Corrupt { .. })),
        ("no snapshot", with("snap", Value::Null), |e| matches!(e, Error::Corrupt { .. })),
        ("another release", with("lib", json!("loro 9.0.0")), |e| matches!(e, Error::OtherLib { .. })),
        ("another library", with("lib", json!("yrs 0.28.2\u{1b}[2J")), |e| matches!(e, Error::OtherLib { lib, .. } if !lib.contains('\u{1b}'))),
        ("another kind", with("bg", json!("view")), |e| matches!(e, Error::Unreadable { .. })),
        ("not an object", json!("hello"), |e| matches!(e, Error::Unreadable { .. })),
    ];
    for (what, v, want) in cases {
        let version = put_raw(s.client(), &L, NAME, v.clone());
        let s = once(&a, Options::default());
        let e = within(T, s.sync_update(&L, |d| set(d, "b", 2))).unwrap_err();
        assert!(want(&e), "{what}: {e:?}");
        assert!(e.did_not_happen(), "{what}: nothing was sent");
        assert_eq!(raw(s.client(), &L, NAME), (version, v), "{what}: left as it was");
        let r = within(T, s.sync_doc(&L));
        assert!(r.as_ref().is_err_and(want), "{what}: reading says why");
        let st = within(T, s.sync_status());
        assert!(st[0].read.as_ref().unwrap().problem.as_ref().is_some_and(want), "{what}: status says why");
    }
}

/// After an unknown outcome the first write may have landed, so a copy that
/// turns out unreadable on the read-again is "may not have been saved"
/// (exit 75), not "nothing was sent".
#[test]
fn a_bad_copy_after_an_unknown_outcome_may_not_have_been_saved() {
    let hc = need_hc!();
    let root = Root::new("syncunsure");
    let a = Core::new(&root, &hc, "a");
    let setup = once(&a, Options::default());
    within(T, setup.sync_update(&L, |d| set(d, "base", 0))).unwrap();
    let (_, good) = raw(setup.client(), &L, NAME);

    let dropping = once(&a, Options { drop_writes: 1, ..Options::default() });
    let runs = AtomicUsize::new(0);
    let r = within(
        T,
        dropping.sync_update(&L, |d| {
            if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                // While the first attempt is out, the document becomes another library's.
                let mut v = good.clone();
                v["lib"] = json!("yrs 0.28.2");
                put_raw(setup.client(), &L, NAME, v);
            }
            set(d, "a", 1)
        }),
    );
    assert!(matches!(r, Err(Error::MayNotHaveBeenSaved { .. })), "{r:?}");
    assert!(!r.unwrap_err().did_not_happen());
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the closure didn't run on the other library's bytes");
}

/// (S5, review item f) After an unknown outcome, the operation's own
/// refusal on the copy read again (here: a move into a workspace deleted
/// meanwhile) is "may not have been saved" too (exit 75): the move may
/// have gone in before the delete. On a first attempt the same refusal is
/// what it says, and nothing was sent (exit 1).
#[test]
fn an_operations_refusal_after_an_unknown_outcome_may_not_have_been_saved() {
    let hc = need_hc!();
    let root = Root::new("syncrefuse");
    let a = Core::new(&root, &hc, "a");
    let setup = once(&a, Options::default());
    let w = within(T, setup.create_region(&L, NewRegion { name: "w".into(), rect: (0.0, 0.0, 100.0, 100.0), ..NewRegion::default() })).unwrap();
    let n = NodeRef::source("portal", "fleet");
    let dropping = once(&a, Options { drop_writes: 1, ..Options::default() });
    let deleter = once(&a, Options::default());
    let runs = AtomicUsize::new(0);
    let r = within(
        T,
        dropping.sync_update(&L, |d| {
            if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                // While this move is out (its write dropped: the outcome looks unknown), the workspace goes.
                std::thread::scope(|sc| sc.spawn(|| within(T, deleter.delete_region(&w))).join().unwrap()).unwrap();
            }
            syncmodel::place(d, &n, Some(&w.id), None, None, 5)
        }),
    );
    assert_eq!(runs.load(Ordering::SeqCst), 2);
    assert!(matches!(r, Err(Error::MayNotHaveBeenSaved { .. })), "{r:?}");
    assert_eq!(within(T, setup.place(&n, &w, None)), Err(Error::RegionDeleted), "a first attempt's refusal is as it is");
}

//! Point 3: truncated, corrupted and hostile bytes. Each case loads a good stored copy, imports
//! the bad bytes, and records Ok, Err or a panic (caught). After Ok the document must still
//! save and reload to the same content; after a panic the stored copy must reload. Cases that
//! could abort the process (stack overflow, a huge allocation) run in a child process with a
//! memory limit. Run with `--nocapture` for the tables.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use sync_engine_spike::loro_impl::Loro;
use sync_engine_spike::workload::{Rng, golden};
use sync_engine_spike::yrs_impl::{YrsV1, YrsV2};
use sync_engine_spike::{Op, Replica};

#[derive(Default, Debug)]
struct Tally {
    ok: usize,
    err: usize,
    panics: usize,
    /// Accepted, but saving or reading the result then panicked.
    panic_after_ok: usize,
    /// Accepted, saved and reloaded without a panic, but to different content.
    bad_roundtrip: usize,
    /// The copy that took the panic could still be read afterwards.
    usable_after_panic: usize,
    slowest: Duration,
    messages: BTreeMap<String, usize>,
}

static LAST_PANIC: Mutex<String> = Mutex::new(String::new());

fn quiet_panics() {
    std::panic::set_hook(Box::new(|info| {
        let msg = info.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| info.payload().downcast_ref::<String>().cloned()).unwrap_or_default();
        let loc = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        *LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()) = format!("{} at {}", msg.chars().take(100).collect::<String>(), loc);
    }));
}

/// With `HOSTILE_KEEP=<dir>`, blobs that caused a panic are written there.
fn keep(lib: &str, bad: &[u8]) {
    if let Ok(dir) = std::env::var("HOSTILE_KEEP") {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(format!("{dir}/{lib}-{:016x}.bin", xxhash_rust::xxh32::xxh32(bad, 0)), bad);
    }
}

/// Import `bad` into a copy loaded from `good`; `fresh` loads `bad` alone instead.
fn case<R: Replica>(good: &[u8], bad: &[u8], fresh: bool, t: &mut Tally) {
    let start = Instant::now();
    let before = R::load(5, good).unwrap().view();
    let mut holder: Option<R> = None;
    let r = catch_unwind(AssertUnwindSafe(|| {
        if fresh {
            let r = R::load(5, bad)?;
            holder = Some(r);
            Ok(())
        } else {
            let mut r = R::load(5, good).unwrap();
            let res = r.import(bad);
            holder = Some(r);
            res
        }
    }));
    t.slowest = t.slowest.max(start.elapsed());
    match r {
        Ok(Ok(())) => {
            t.ok += 1;
            let r = holder.take().unwrap();
            let ok = catch_unwind(AssertUnwindSafe(|| {
                let v = r.view();
                let again = R::load(6, &r.save()).map(|x| x.view());
                again.as_ref() == Ok(&v)
            }));
            match ok {
                Ok(true) => {}
                Ok(false) => {
                    t.bad_roundtrip += 1;
                    keep(&format!("{}-roundtrip", R::LIB), bad);
                }
                Err(_) => {
                    t.panic_after_ok += 1;
                    let msg = LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    *t.messages.entry(format!("after Ok: {msg}")).or_default() += 1;
                    keep(R::LIB, bad);
                    // The stored copy is untouched and reloads.
                    assert_eq!(R::load(5, good).unwrap().view(), before);
                }
            }
        }
        Ok(Err(_)) => t.err += 1,
        Err(_) => {
            t.panics += 1;
            let msg = LAST_PANIC.lock().unwrap_or_else(|e| e.into_inner()).clone();
            *t.messages.entry(msg).or_default() += 1;
            keep(R::LIB, bad);
            // The copy that panicked: can it still be read?
            if let Some(r) = holder.take()
                && catch_unwind(AssertUnwindSafe(|| r.view())).is_ok()
            {
                t.usable_after_panic += 1;
            }
            // The stored copy is untouched (the write loop never saved), and reloads.
            assert_eq!(R::load(5, good).unwrap().view(), before);
        }
    }
}

/// Mutations of a valid blob. `fix` repairs the blob's checksum afterwards (Loro only).
fn mutants(valid: &[u8], seed: u64, n: usize, fix: fn(&mut [u8])) -> Vec<Vec<u8>> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::new();
    for i in 0..n {
        let mut b = valid.to_vec();
        match i % 6 {
            // A few random bytes changed.
            0 | 1 => {
                for _ in 0..1 + rng.below(4) {
                    let j = rng.below(b.len());
                    b[j] = rng.next_u64() as u8;
                }
            }
            // A single bit flipped.
            2 => {
                let j = rng.below(b.len());
                b[j] ^= 1 << rng.below(8);
            }
            // A run of 0xff (huge varints and lengths).
            3 => {
                let j = rng.below(b.len());
                for k in j..(j + 1 + rng.below(12)).min(b.len()) {
                    b[k] = 0xff;
                }
            }
            // Bytes inserted or removed in the middle.
            4 => {
                let j = rng.below(b.len());
                let extra: Vec<u8> = (0..1 + rng.below(8)).map(|_| rng.next_u64() as u8).collect();
                b.splice(j..j, extra);
            }
            _ => {
                let j = rng.below(b.len());
                let k = (j + 1 + rng.below(16)).min(b.len());
                b.drain(j..k);
            }
        }
        fix(&mut b);
        out.push(b);
    }
    out
}

fn truncations(valid: &[u8]) -> Vec<Vec<u8>> {
    let n = valid.len();
    let step = (n / 3000).max(1);
    (0..n).filter(|i| *i < 512 || i % step == 0 || *i > n - 512).map(|i| valid[..i].to_vec()).collect()
}

fn random_blobs(seed: u64, n: usize, prefix: &[u8]) -> Vec<Vec<u8>> {
    let mut rng = Rng::new(seed);
    (0..n)
        .map(|_| {
            let len = rng.below(600);
            let mut b = prefix.to_vec();
            b.extend((0..len).map(|_| rng.next_u64() as u8));
            b
        })
        .collect()
}

fn no_fix(_: &mut [u8]) {}

/// Loro blobs: `loro`, 16 bytes of checksum (xxh32 of the body in the last 4), the body.
fn loro_fix(b: &mut [u8]) {
    if b.len() > 22 && &b[..4] == b"loro" {
        let sum = xxhash_rust::xxh32::xxh32(&b[20..], u32::from_le_bytes(*b"LORO"));
        b[16..20].copy_from_slice(&sum.to_le_bytes());
    }
}

fn delta_of<R: Replica>(good: &[u8]) -> Vec<u8> {
    let mut r = R::load(77, good).unwrap();
    let v = r.version();
    let mut g = sync_engine_spike::workload::Gen::new(3).fork(4);
    g.projects.push("p".into());
    for _ in 0..40 {
        r.apply(&g.next_op());
    }
    r.apply(&Op::RenameProject { id: "p".into(), name: "x".into() });
    r.delta_since(&v).unwrap()
}

fn fuzz<R: Replica>(fix: fn(&mut [u8]), label: &str) -> Tally {
    quiet_panics();
    let good = golden::<R>();
    let delta = delta_of::<R>(&good);
    let n: usize = std::env::var("HOSTILE_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(6000);
    let mut t = Tally::default();
    let mut count = 0;
    let sets: Vec<(Vec<Vec<u8>>, bool)> = vec![
        (truncations(&good), true),
        (truncations(&delta), false),
        (mutants(&good, 1, n, fix), true),
        (mutants(&good, 2, n / 2, fix), false),
        (mutants(&delta, 3, n, fix), false),
        (random_blobs(4, n / 2, &[]), false),
        (random_blobs(5, n / 2, if R::LIB == "loro" { b"loro" } else { &[] }), true),
    ];
    for (set, fresh) in sets {
        for bad in set {
            count += 1;
            // Imports into a copy, and loads alone, so both paths see every blob.
            case::<R>(&good, &bad, false, &mut t);
            if fresh {
                case::<R>(&good, &bad, true, &mut t);
            }
        }
    }
    let _ = std::panic::take_hook();
    println!(
        "{label:22} {count:>6} blobs ({} B snapshot, {} B delta): ok {} | err {} | panics in import {} (copy still readable after {}) | panics after an Ok {} | bad round trips {} | slowest {:?}",
        good.len(),
        delta.len(),
        t.ok,
        t.err,
        t.panics,
        t.usable_after_panic,
        t.panic_after_ok,
        t.bad_roundtrip,
        t.slowest
    );
    for (m, c) in &t.messages {
        println!("    {c:>5} x {m}");
    }
    t
}

#[test]
fn yrs_v1_hostile() {
    // Reports only. Found (yrs 0.28.2, v1): about 3 in 26,000 mutated blobs are accepted with
    // pending data, after which the next save panics or the reloaded copy lacks a key. The
    // blobs are kept in fixtures/hostile/ (replay: `cargo run --release --example yrsbad`).
    // Every panic here is contained and the stored copy reloads (asserted in `case`).
    fuzz::<YrsV1>(no_fix, "yrs-v1");
}

#[test]
fn yrs_v2_hostile() {
    // Reports only, as for v1 (v2 showed none of those in the runs recorded in sync.md).
    fuzz::<YrsV2>(no_fix, "yrs-v2");
}

#[test]
fn loro_hostile_checksum_kept() {
    // Mutated bytes with the old checksum: what a damaged file looks like.
    let t = fuzz::<Loro>(no_fix, "loro (checksum kept)");
    assert_eq!((t.panics, t.panic_after_ok, t.bad_roundtrip), (0, 0, 0));
}

#[test]
fn loro_hostile_checksum_fixed() {
    // Mutated bytes with a valid checksum: what a hostile peer sends.
    let t = fuzz::<Loro>(loro_fix, "loro (checksum fixed)");
    assert_eq!((t.panics, t.panic_after_ok, t.bad_roundtrip), (0, 0, 0));
}

// ----- hand-made hostile updates, each in a child process with a memory limit -----

fn varint(out: &mut Vec<u8>, mut n: u64) {
    loop {
        let b = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn string(out: &mut Vec<u8>, s: &str) {
    varint(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

/// A Yjs v1 update with one client and one map item under root `place`, key `k`, with the
/// given item content (`info` is the content's ref number) and an empty delete set.
fn yrs_item(client: u64, clock: u64, content_ref: u8, content: &[u8]) -> Vec<u8> {
    let mut b = Vec::new();
    varint(&mut b, 1); // clients
    varint(&mut b, 1); // structs
    varint(&mut b, client);
    varint(&mut b, clock);
    b.push(content_ref | 0x20); // HAS_PARENT_SUB, no origins
    varint(&mut b, 1); // parent is a root name
    string(&mut b, "place");
    string(&mut b, "k");
    b.extend_from_slice(content);
    varint(&mut b, 0); // delete set: no clients
    b
}

fn yrs_case(name: &str) -> Vec<u8> {
    match name {
        // An Any array nested 200,000 deep (recursive decoding).
        "yrs_deep_nesting" => {
            let mut c = Vec::new();
            varint(&mut c, 1);
            for _ in 0..200_000 {
                c.push(117);
                varint(&mut c, 1);
            }
            c.push(126);
            yrs_item(7, 0, 8, &c)
        }
        // An Any array claiming 2^40 elements.
        "yrs_huge_array" => {
            let mut c = Vec::new();
            varint(&mut c, 1);
            c.push(117);
            varint(&mut c, 1 << 40);
            yrs_item(7, 0, 8, &c)
        }
        // A string claiming 2^40 bytes.
        "yrs_huge_string" => {
            let mut c = Vec::new();
            varint(&mut c, 1 << 40);
            yrs_item(7, 0, 4, &c)
        }
        // Any content claiming 2^32 values.
        "yrs_huge_any_count" => {
            let mut c = Vec::new();
            varint(&mut c, 1 << 32);
            c.push(126);
            yrs_item(7, 0, 8, &c)
        }
        // An item whose clock range passes u32::MAX.
        "yrs_clock_overflow" => {
            let mut c = Vec::new();
            varint(&mut c, 3);
            c.extend([126; 3]);
            yrs_item(7, u64::from(u32::MAX) - 1, 8, &c)
        }
        // A delete set range passing u32::MAX.
        "yrs_delete_overflow" => {
            let mut b = Vec::new();
            varint(&mut b, 0);
            varint(&mut b, 1);
            varint(&mut b, 1); // client
            varint(&mut b, 1); // ranges
            varint(&mut b, u64::from(u32::MAX) - 1);
            varint(&mut b, 100);
            b
        }
        // 2^40 clients announced.
        "yrs_many_clients" => {
            let mut b = Vec::new();
            varint(&mut b, 1 << 40);
            b
        }
        // A client id above 53 bits.
        "yrs_big_client" => yrs_item(1 << 60, 0, 8, &[1, 126]),
        // A deleted-content item of length 2^31 (a GC range) right at the start.
        "yrs_huge_gc" => {
            let mut b = Vec::new();
            varint(&mut b, 1);
            varint(&mut b, 1);
            varint(&mut b, 9);
            varint(&mut b, 0);
            b.push(0); // GC
            varint(&mut b, 1 << 31);
            varint(&mut b, 0);
            b
        }
        other => panic!("unknown case {other}"),
    }
}

const CHILD_CASES: [&str; 12] = [
    "yrs_deep_nesting",
    "yrs_deep_nesting_big_stack",
    "yrs_v2_deep_nesting",
    "loro_deep_nesting",
    "yrs_huge_array",
    "yrs_huge_string",
    "yrs_huge_any_count",
    "yrs_clock_overflow",
    "yrs_delete_overflow",
    "yrs_many_clients",
    "yrs_big_client",
    "yrs_huge_gc",
];

/// Run `f` on a thread with a 1 GiB stack (reserved, not used, until needed).
fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(1 << 30).spawn(f).unwrap().join().unwrap()
}

/// A v2 update holding one value nested `depth` deep, made through the API.
fn deep_yrs_v2(depth: usize) -> Vec<u8> {
    use yrs::{Any, Doc, Map, ReadTxn, StateVector, Transact};
    let mut v = Any::Null;
    for _ in 0..depth {
        v = Any::Array(vec![v].into());
    }
    let doc = Doc::new();
    let m = doc.get_or_insert_map("place");
    let mut txn = doc.transact_mut();
    m.insert(&mut txn, "k", v);
    drop(txn);
    doc.transact().encode_state_as_update_v2(&StateVector::default())
}

/// A Loro update holding one list value nested `depth` deep, made through the API.
fn deep_loro(depth: usize) -> Vec<u8> {
    use loro::{ExportMode, LoroDoc, LoroValue};
    let mut v = LoroValue::Null;
    for _ in 0..depth {
        v = LoroValue::from(vec![v]);
    }
    let doc = LoroDoc::new();
    doc.get_map("place").insert("k", v).unwrap();
    doc.commit();
    doc.export(ExportMode::all_updates()).unwrap()
}

/// The child: runs the case named by `HOSTILE_CHILD` and prints its outcome.
#[test]
#[ignore = "run by hostile_cases_in_a_child_process"]
fn hostile_child() {
    let Ok(name) = std::env::var("HOSTILE_CHILD") else { return };
    quiet_panics();
    let mut t = Tally::default();
    match name.as_str() {
        "yrs_v2_deep_nesting" => {
            let good = golden::<YrsV2>();
            let bad = big_stack(|| deep_yrs_v2(200_000));
            case::<YrsV2>(&good, &bad, false, &mut t);
        }
        "loro_deep_nesting" => {
            let good = golden::<Loro>();
            let bad = big_stack(|| deep_loro(200_000));
            case::<Loro>(&good, &bad, false, &mut t);
            case::<Loro>(&good, &bad, true, &mut t);
        }
        "yrs_deep_nesting_big_stack" => {
            // The same bytes as `yrs_deep_nesting`, decoded on a thread with a 1 GiB stack.
            let good = golden::<YrsV1>();
            let bad = yrs_case("yrs_deep_nesting");
            t = big_stack(move || {
                let mut t = Tally::default();
                case::<YrsV1>(&good, &bad, false, &mut t);
                case::<YrsV1>(&good, &bad, true, &mut t);
                t
            });
        }
        _ => {
            let good = golden::<YrsV1>();
            let bad = yrs_case(&name);
            case::<YrsV1>(&good, &bad, false, &mut t);
            case::<YrsV1>(&good, &bad, true, &mut t);
        }
    }
    let _ = std::panic::take_hook();
    println!(
        "CHILD ok={} err={} panics={} panic_after_ok={} bad_roundtrip={} msg={:?}",
        t.ok,
        t.err,
        t.panics,
        t.panic_after_ok,
        t.bad_roundtrip,
        t.messages.keys().collect::<Vec<_>>()
    );
}

#[test]
fn hostile_cases_in_a_child_process() {
    let exe = std::env::current_exe().unwrap();
    let mut aborted = vec![];
    for name in CHILD_CASES {
        let start = Instant::now();
        // 2 GiB of address space: a huge allocation fails instead of taking the machine.
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg("ulimit -v 2097152; exec \"$0\" --exact hostile_child --ignored --nocapture --test-threads 1")
            .arg(&exe)
            .env("HOSTILE_CHILD", name)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout.lines().find_map(|l| l.find("CHILD").map(|i| &l[i..])).unwrap_or("(no result: the process died)");
        println!("{name:22} exit {:?} in {:?}: {line}", out.status.code(), start.elapsed());
        if !out.status.success() {
            aborted.push(name);
        }
    }
    println!("aborted: {aborted:?}");
    // Found by this spike (yrs 0.28.2): both Yrs encodings decode nested values recursively,
    // so a deep enough value overflows the stack and aborts the process; a 1 GiB decode
    // thread contains it. Loro takes the same depth. If this changes, update docs/design/sync.md.
    assert_eq!(aborted, ["yrs_deep_nesting", "yrs_v2_deep_nesting"]);
}

/// The Yrs v1 blobs the fuzz kept (fixtures/hostile/): each is accepted with pending data,
/// and then the copy cannot be saved, or loses a key when saved and reloaded. No error is
/// returned at any step. If a Yrs release fixes this, this test fails: update sync.md.
#[test]
fn yrs_v1_accepts_blobs_that_break_the_next_save() {
    quiet_panics();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/hostile");
    let good = golden::<YrsV1>();
    // (file, import into the good copy instead of loading alone)
    let cases = [("yrs-v1-save-panics.bin", true), ("yrs-v1-loses-a-key-1.bin", true), ("yrs-v1-loses-a-key-2.bin", false)];
    for (file, into_good) in cases {
        let bad = std::fs::read(dir.join(file)).unwrap();
        let r = if into_good {
            let mut r = YrsV1::load(5, &good).unwrap();
            r.import(&bad).unwrap();
            r
        } else {
            YrsV1::load(5, &bad).unwrap()
        };
        assert!(r.has_pending(), "{file}");
        let before = r.view();
        let outcome = catch_unwind(AssertUnwindSafe(|| YrsV1::load(6, &r.save()).unwrap().view()));
        match (file.contains("panics"), outcome) {
            (true, Err(_)) => println!("{file}: accepted, then save panicked"),
            (false, Ok(after)) if after != before => println!("{file}: accepted, saved and reloaded without an error, a key lost"),
            (_, other) => panic!("{file}: behavior changed: {:?}", other.map(|v| v == before)),
        }
    }
    let _ = std::panic::take_hook();
}

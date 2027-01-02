//! Point 2: 100,000 realistic edits while one copy is offline throughout, then merged. Prints
//! tables (run with `--nocapture --test-threads 1`) and checks what was found.
//!
//! Two workloads: `uniform` picks the terminal of each edit at random (the worst case for
//! both libraries), `hot` favors recent terminals and edits one terminal in bursts.

use base64::Engine;
use loro::{ExportMode, Frontiers, LoroDoc};
use std::borrow::Cow;
use std::time::Instant;
use sync_engine_spike::loro_impl::Loro;
use sync_engine_spike::workload::Gen;
use sync_engine_spike::yrs_impl::{YrsV1, YrsV2};
use sync_engine_spike::{Replica, b64_len};

const BUDGET: usize = 512 * 1024;
const EDITS: usize = 100_000;

fn kib(n: usize) -> String {
    format!("{:.0} KiB", n as f64 / 1024.0)
}

struct Run<R: Replica> {
    a: R,
    b: R,
    c: R,
    base: Vec<u8>,
    /// Edits after which A's snapshot first passed the budget, if it did.
    over_at: Option<usize>,
    gen_a: Gen,
}

/// 1,000 terminals in 100 workspaces of 8 projects. A (the Mac) and B (a box) edit and sync
/// every 50 edits; C (another box) stays offline throughout and makes 5% of the edits.
fn run<R: Replica>(hot: bool, print: bool) -> Run<R> {
    let mut g = Gen::new(42);
    let setup = g.setup(8, 100, 1000);
    let mut a = R::new(1);
    for op in &setup {
        a.apply(op);
    }
    let base = a.save();
    let mut b = R::load(2, &base).unwrap();
    let mut c = R::load(3, &base).unwrap();
    let (mut ga, mut gb, mut gc) = (g.fork(10), g.fork(20), g.fork(30));
    for x in [&mut ga, &mut gb, &mut gc] {
        x.hot = hot;
    }
    let t = Instant::now();
    let mut over_at = None;
    for i in 0..EDITS {
        match i % 20 {
            0 => c.apply(&gc.next_op()),
            1..=12 => a.apply(&ga.next_op()),
            _ => b.apply(&gb.next_op()),
        }
        if i % 50 == 49 {
            let d = a.delta_since(&b.version()).unwrap();
            b.import(&d).unwrap();
            let d = b.delta_since(&a.version()).unwrap();
            a.import(&d).unwrap();
        }
        if over_at.is_none() && i % 1000 == 999 && b64_len(&a.save()) > BUDGET {
            over_at = Some(i + 1);
        }
        if print && (i + 1) % 25_000 == 0 {
            let s = a.save();
            println!("{:8} {:7} after {:>6} edits: A = {:>9} raw, {:>9} base64", R::LIB, mode(hot), i + 1, kib(s.len()), kib(b64_len(&s)));
        }
    }
    if print {
        println!("{:8} {:7} {} edits in {:?}", R::LIB, mode(hot), EDITS, t.elapsed());
    }
    Run { a, b, c, base, over_at, gen_a: ga }
}

fn mode(hot: bool) -> &'static str {
    if hot { "hot" } else { "uniform" }
}

/// Merge C back in and report. Returns the merged snapshot's base64 size.
fn merge_report<R: Replica>(hot: bool) -> usize {
    let Run { mut a, mut b, mut c, base, over_at, .. } = run::<R>(hot, true);
    let c_before = c.save().len();
    let sa = a.save();
    let sc = c.save();
    a.import(&sc).unwrap();
    c.import(&sa).unwrap();
    assert_eq!(a.view(), c.view(), "{}: C did not converge", R::LIB);
    let d = a.delta_since(&b.version()).unwrap();
    b.import(&d).unwrap();
    assert_eq!(a.view(), b.view());
    let merged = a.save();
    let t = Instant::now();
    let loaded = R::load(7, &merged).unwrap();
    let load = t.elapsed();
    let t = Instant::now();
    let again = loaded.save();
    let save = t.elapsed();
    assert_eq!(again.len(), merged.len());
    let b64 = base64::engine::general_purpose::STANDARD.encode(&merged).len();
    assert_eq!(b64, b64_len(&merged));
    println!(
        "{:8} {:7} setup {} | C offline {} | merged {} raw, {} base64 | load {:?}, save {:?} | passed 512 KiB after {}",
        R::LIB,
        mode(hot),
        kib(base.len()),
        kib(c_before),
        kib(merged.len()),
        kib(b64),
        load,
        save,
        over_at.map(|n| format!("{n} edits")).unwrap_or_else(|| "never".into())
    );
    b64
}

/// Measured: 100,000 uniform edits do not fit in Yrs (about 14 B per overwritten value stays
/// behind), v1 or v2. With locality the v2 encoding is smaller, but still over.
#[test]
fn yrs_100k() {
    for hot in [false, true] {
        let v2 = merge_report::<YrsV2>(hot);
        let v1 = merge_report::<YrsV1>(hot);
        assert!(v2 < v1, "v2 is the smaller encoding");
        assert!(v2 > BUDGET, "yrs grows without a trim: {v2} B of base64 after 100,000 edits");
    }
}

/// A frontier with one head: Loro's shallow snapshot trims only to a single point; at a
/// frontier with two concurrent heads it keeps history back to their common ancestor.
fn single_head(r: &mut Loro, g: &mut Gen) -> Frontiers {
    r.apply(&g.next_op());
    let f = r.doc().oplog_frontiers();
    assert_eq!(f.len(), 1);
    f
}

fn shallow(doc: &LoroDoc, at: &Frontiers) -> Vec<u8> {
    doc.export(ExportMode::ShallowSnapshot(Cow::Borrowed(at))).unwrap()
}

#[test]
fn loro_100k_and_trim() {
    for hot in [false, true] {
        let full = merge_report::<Loro>(hot);
        assert!(full > BUDGET, "loro keeps all history: {full} B");

        let Run { mut a, b, c, base, mut gen_a, .. } = run::<Loro>(hot, false);
        // A trimmed at a two-headed frontier (right after a merge) keeps everything.
        let two = a.doc().oplog_frontiers();
        let at_two = shallow(a.doc(), &two);
        // Trimmed after one more local edit: history back to that point only.
        let f = single_head(&mut a, &mut gen_a);
        let trimmed = shallow(a.doc(), &f);
        // The only version every copy has is the setup, as C was offline throughout.
        let common = LoroDoc::from_snapshot(&base).unwrap().oplog_frontiers();
        let at_common = shallow(a.doc(), &common);
        println!(
            "loro     {:7} trimmed: at a two-headed version {} base64; at a one-headed latest {} base64; at the setup (all copies have it) {} base64",
            mode(hot),
            kib(b64_len(&at_two)),
            kib(b64_len(&trimmed)),
            kib(b64_len(&at_common))
        );
        assert!(b64_len(&trimmed) < BUDGET);
        assert!(b64_len(&at_common) > BUDGET);

        // The copy left behind, after A trimmed past it.
        let t = LoroDoc::from_snapshot(&trimmed).unwrap();
        let c_snap = c.save();
        let c_into_t = t.import(&c_snap);
        let cdoc = LoroDoc::from_snapshot(&c_snap).unwrap();
        let t_into_c = cdoc.import(&trimmed);
        println!("loro     {:7} C's snapshot into trimmed A: {:?}", mode(hot), c_into_t.as_ref().map(|_| "ok"));
        println!("loro     {:7} trimmed A into C: {:?}", mode(hot), t_into_c.as_ref().map(|_| "ok"));
        assert!(c_into_t.is_err() && t_into_c.is_err(), "a copy left behind a trim cannot merge");
        // B, which had caught up to the trim point, keeps merging with the trimmed copy both ways.
        let mut b = b;
        let d = a.delta_since(&b.version()).unwrap();
        b.import(&d).unwrap();
        let bn = b.doc().export(ExportMode::all_updates()).unwrap();
        t.import(&bn).unwrap();
        assert_eq!(t.get_deep_value(), b.doc().get_deep_value());
        let back = LoroDoc::from_snapshot(&b.save()).unwrap();
        back.import(&trimmed).unwrap();
        println!("loro     {:7} B (caught up) merges with trimmed A both ways", mode(hot));
    }
}

/// The size tests apply edits to one document in memory; the real write loop loads the stored
/// snapshot, makes one edit and saves. Both give the same document; this also times a cycle.
fn load_edit_save<R: Replica>() {
    let mut g = Gen::new(5);
    let setup = g.setup(8, 100, 1000);
    let mut mem = R::new(1);
    for op in &setup {
        mem.apply(op);
    }
    let mut snap = mem.save();
    let mut g2 = g.fork(9);
    let ops: Vec<_> = (0..5_000).map(|_| g2.next_op()).collect();
    let t = Instant::now();
    for op in &ops {
        let mut r = R::load(1, &snap).unwrap();
        r.apply(op);
        snap = r.save();
    }
    let per = t.elapsed() / ops.len() as u32;
    for op in &ops {
        mem.apply(op);
    }
    let in_mem = mem.save();
    let stored = R::load(1, &snap).unwrap();
    assert_eq!(stored.view(), mem.view());
    assert_eq!(stored.clocks(), mem.clocks());
    println!("{:8} 5,000 load-edit-save cycles: {} (the same edits in memory: {}), {:?} per cycle", R::LIB, kib(snap.len()), kib(in_mem.len()), per);
}

#[test]
fn load_edit_save_yrs() {
    load_edit_save::<YrsV2>();
}

#[test]
fn load_edit_save_loro() {
    load_edit_save::<Loro>();
}

/// Yrs has no trim. Its only compaction is a new document holding the live values (new ids).
/// A copy left behind on the old document must not be merged into it: this measures what
/// happens if it is (the envelope would have to refuse it).
#[test]
fn yrs_epoch_reset_against_a_copy_left_behind() {
    let Run { a, c, .. } = run::<YrsV2>(false, false);
    let live = a.view();
    let mut epoch = YrsV2::new(9);
    for root in sync_engine_spike::Root::ALL {
        for (k, v) in live[root.name()].as_object().unwrap() {
            epoch.apply(&sync_engine_spike::Op::Put(root, k.clone(), json_val(v)));
        }
    }
    let compact = epoch.save();
    let mut merged = YrsV2::load(9, &compact).unwrap();
    merged.import(&c.save()).unwrap();
    let (m, cv) = (merged.view(), c.view());
    let mut stale = 0;
    let mut resurrected = 0;
    for root in sync_engine_spike::Root::ALL {
        let (mo, lo) = (m[root.name()].as_object().unwrap(), live[root.name()].as_object().unwrap());
        for (k, v) in mo {
            match lo.get(k) {
                None => resurrected += 1,
                Some(l) if l != v && cv[root.name()].get(k) == Some(v) => stale += 1,
                _ => {}
            }
        }
    }
    println!(
        "yrs-v2   epoch reset: live-only document {} base64 (from {}); merging the left-behind copy into it: {stale} keys took C's stale value, {resurrected} forgotten keys came back",
        kib(b64_len(&compact)),
        kib(b64_len(&a.save()))
    );
    assert!(stale + resurrected > 0, "merging across an epoch is silently wrong");
}

fn json_val(v: &serde_json::Value) -> sync_engine_spike::Val {
    use sync_engine_spike::Val;
    match v {
        serde_json::Value::String(s) => Val::Str(s.clone()),
        serde_json::Value::Bool(b) => Val::Bool(*b),
        serde_json::Value::Number(n) => Val::Int(n.as_i64().unwrap_or(0)),
        serde_json::Value::Array(a) => Val::Rect([0, 1, 2, 3].map(|i| a.get(i).and_then(|x| x.as_i64()).unwrap_or(0))),
        o => Val::Place { r: o.get("r").and_then(|r| r.as_str()).map(String::from), x: o["x"].as_i64().unwrap_or(0), y: o["y"].as_i64().unwrap_or(0) },
    }
}

/// Loro through the real write loop (load, one edit, save) for all 100,000 edits: its
/// documents grow faster this way than with edits in memory (see `load_edit_save_loro`).
/// Slow (minutes): `cargo test --release --test size -- --ignored --nocapture`.
#[test]
#[ignore = "takes minutes; run by hand for the numbers in docs/design/sync.md"]
fn loro_100k_through_the_write_loop() {
    fn edit(snap: &mut Vec<u8>, peer: u64, op: &sync_engine_spike::Op) {
        let mut r = Loro::load(peer, snap).unwrap();
        r.apply(op);
        *snap = r.save();
    }
    let mut g = Gen::new(42);
    let setup = g.setup(8, 100, 1000);
    let mut a = Loro::new(1);
    for op in &setup {
        a.apply(op);
    }
    let base = a.save();
    let (mut sa, mut sb, mut sc) = (base.clone(), base.clone(), base.clone());
    let (mut ga, mut gb, mut gc) = (g.fork(10), g.fork(20), g.fork(30));
    let t = Instant::now();
    let mut over_at = None;
    for i in 0..EDITS {
        match i % 20 {
            0 => edit(&mut sc, 3, &gc.next_op()),
            1..=12 => edit(&mut sa, 1, &ga.next_op()),
            _ => edit(&mut sb, 2, &gb.next_op()),
        }
        if i % 50 == 49 {
            // The relay: load both, merge, save both.
            let mut x = Loro::load(1, &sa).unwrap();
            x.import(&sb).unwrap();
            sa = x.save();
            sb = sa.clone();
        }
        if over_at.is_none() && b64_len(&sa) > BUDGET {
            over_at = Some(i + 1);
        }
        if (i + 1) % 25_000 == 0 {
            println!("loro     write loop after {:>6} edits: A = {:>9} base64 ({:?})", i + 1, kib(b64_len(&sa)), t.elapsed());
        }
    }
    let mut x = Loro::load(1, &sa).unwrap();
    x.import(&sc).unwrap();
    let merged = x.save();
    let mut gx = g.fork(11);
    let f = single_head(&mut x, &mut gx);
    let trimmed = shallow(x.doc(), &f);
    println!(
        "loro     write loop: merged with C {} base64; trimmed at latest {} base64; passed 512 KiB after {}",
        kib(b64_len(&merged)),
        kib(b64_len(&trimmed)),
        over_at.map(|n| format!("{n} edits")).unwrap_or_else(|| "never".into())
    );
}

/// What a terminal that came and went leaves behind for ever: 10,000 terminals each placed
/// (one `place` key, two layout keys) and then forgotten.
fn churn<R: Replica>(n: usize) -> R {
    use sync_engine_spike::{Op, Val};
    let mut rng = sync_engine_spike::workload::Rng::new(1);
    let core = rng.hex(32);
    let mut r = R::new(1);
    for i in 0..n {
        let node = format!("t/{core}/t{i:x}");
        r.apply(&Op::Place { node: node.clone(), r: Some("abcd1234".into()), x: 1, y: 2 });
        r.apply(&Op::SetLayout { node: node.clone(), field: 0, value: Val::Int(80) });
        r.apply(&Op::SetLayout { node: node.clone(), field: 1, value: Val::Int(24) });
        r.apply(&Op::Forget { node });
    }
    r
}

#[test]
fn dead_terminals() {
    let n = 10_000;
    let y = churn::<YrsV2>(n);
    let ys = b64_len(&y.save());
    assert!(y.view()["place"].as_object().unwrap().is_empty());
    let mut l = churn::<Loro>(n);
    let mut g = Gen::new(1);
    g.projects.push("p".into());
    let f = single_head(&mut l, &mut g);
    let (full, trimmed) = (b64_len(&l.save()), b64_len(&shallow(l.doc(), &f)));
    println!("yrs-v2   {n} terminals placed and forgotten: {} base64 ({} B each), no trim", kib(ys), ys / n);
    println!("loro     {n} terminals placed and forgotten: {} base64 untrimmed, {} trimmed ({} B each)", kib(full), kib(trimmed), trimmed / n);
    assert!(ys / n > 150 && trimmed / n < 60);
}

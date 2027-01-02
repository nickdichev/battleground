//! N live terminals against one isolated core, with time and memory budgets
//! (plan item 5.10).
//!
//! One run drives what the app and `bgr` do with a busy canvas: start N
//! terminals, list them (`bgr list`'s `State::once` and `refresh`), label
//! each, see every label arrive on the event stream (the app's
//! `State::watch`), place every node in one region (N writes to one
//! document) and read the canvas back, then attach to all of them and take a
//! burst of output from each at once. Every step has a wall-time budget, and
//! at the end the core's and this process's resident memory have one.
//!
//! The sizes: 10 runs by default (a few seconds); 50, a busy canvas (the
//! owner's canvases hold dozens of agents, and `BG_STRESS` uses 24), and
//! 200, four times that, are `#[ignore]`d as slow (module `slow`). Run them with
//! `cargo test -p battleground-state --test scale -- --ignored --nocapture`
//! (200 needs 200 free ptys: macOS allows 511 in all, `kern.tty.ptmx_max`).
//!
//! The time budgets are about seven times what this Mac measured at 200
//! terminals (numbers in `docs/testing.md`), with a floor of half a second
//! to two seconds per step for the small run: a machine at load 20 passes. Only
//! start, place and the burst at 200 are tight enough to fail when a step gets
//! ten times slower, and label at 200 only while it takes over 1.05 s; the
//! other steps, and every step at 10 and 50, catch a hang or a blow-up, not a
//! 10x slope (`docs/testing.md` has the
//! numbers). Memory does not swell with load: its budgets are about twice the
//! measured. `BG_TEST_BUDGET` multiplies all of them (`testkit::budget`).

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use battleground_hcclient::{Client, Machine, Output, Spec, Terminal};
use battleground_state::{NewRegion, Options, State};
use battleground_testkit::{Traces, budget, budget_kib, rss_kib};
use common::{Core, CoreExt, Root, need_hc, within};
use futures_lite::future::block_on;

/// One size at a time: the pty count and this process's memory are shared.
static SERIAL: Mutex<()> = Mutex::new(());

/// Lines of output each terminal prints when typed into, then a marker.
const BURST_LINES: usize = 400;
const MARK: &[u8] = b"BURST-END";

/// A time budget: `base` plus `per` terminal, times `BG_TEST_BUDGET`.
fn limit(base_ms: u64, per_ms: u64, n: usize) -> Duration {
    budget(Duration::from_millis(base_ms + per_ms * n as u64))
}

/// Run `step`, say how long it took, and fail if that is over `max`.
fn timed<R>(what: &str, max: Duration, step: impl FnOnce() -> R) -> R {
    let started = Instant::now();
    let r = step();
    let took = started.elapsed();
    eprintln!("scale: {what}: {took:.2?} (budget {max:.2?})");
    assert!(took <= max, "{what} took {took:.2?}, over its budget of {max:.2?}");
    r
}

/// Free ptys, when the system says how many it allows (macOS).
fn free_ptys() -> Option<usize> {
    // `/usr/sbin`, where macOS keeps it, is often not on an agent's `PATH`.
    let found = battleground_testkit::find_on_path("sysctl").or_else(|| ["/usr/sbin/sysctl", "/sbin/sysctl"].into_iter().map(std::path::PathBuf::from).find(|p| p.is_file()));
    let Some(sysctl) = found else {
        eprintln!("scale: no `sysctl` (Linux without procps): the free ptys are not checked");
        return None;
    };
    let out = battleground_testkit::output(std::process::Command::new(sysctl).args(["-n", "kern.tty.ptmx_max"]));
    let Ok(max) = String::from_utf8_lossy(&out.stdout).trim().parse::<usize>() else {
        eprintln!("scale: `sysctl` has no kern.tty.ptmx_max (not macOS): the free ptys are not checked");
        return None;
    };
    let used = std::fs::read_dir("/dev").ok()?.flatten().filter(|e| e.file_name().to_string_lossy().starts_with("ttys")).count();
    Some(max.saturating_sub(used))
}

/// The program each terminal runs: waits for a line, prints the burst and
/// the marker, then echoes.
fn burster() -> Vec<String> {
    let line = format!(
        "read x; i=0; while [ $i -lt {BURST_LINES} ]; do echo \"burst $i ................................................\"; i=$((i+1)); done; echo {}; exec cat",
        String::from_utf8_lossy(MARK)
    );
    vec!["/bin/sh".into(), "-c".into(), line]
}

fn scale(n: usize) {
    let hc = need_hc!();
    let _turn = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(free) = free_ptys() {
        assert!(free >= n + 8, "{n} terminals need {n} ptys and only {free} are free (kern.tty.ptmx_max)");
    }
    let mut traces = Traces::new();
    let root = Root::new(&format!("scale{n}"));
    let core = Core::new(&root, &hc, "a");
    let client = core.client();
    traces.cores.extend(core.pid());
    traces.paths.extend([root.0.clone(), core.dir.join("hc.sock")]);
    run(n, &core, &client);
    // Clients first, and their children looked for while the core still
    // runs: a live `hc connect` child exits with its core, so a leaked client
    // would not show after it.
    drop(client);
    let kids = traces.children_left(budget(Duration::from_secs(15)));
    assert!(kids.is_empty(), "children left with the core still up: {kids:#?}");
    drop(core);
    drop(root);
    let left = traces.left(budget(Duration::from_secs(15)));
    assert!(left.is_empty(), "left behind: {left:#?}");
}

fn run(n: usize, core: &Core, client: &Arc<Client>) {
    let t = budget(Duration::from_secs(60) + Duration::from_millis(500) * n as u32);
    // The app's view, watching from the start (its events drained on a
    // thread, as the app's loop does).
    let (app, events) = within(t, State::watch(client.clone(), Options::default())).unwrap();
    let drained = std::thread::spawn(move || {
        let mut k = 0usize;
        while block_on(events.recv()).is_some() {
            k += 1;
        }
        k
    });

    let addrs = timed(&format!("start {n} terminals"), limit(1_000, 60, n), || {
        (0..n)
            .map(|i| {
                let mut spec = Spec { argv: burster(), size: Some((100, 30)), ..Spec::default() };
                spec.labels.insert("bg".into(), "1".into());
                spec.labels.insert("bg.name".into(), format!("s{i}"));
                within(t, client.create(&spec)).unwrap().addr
            })
            .collect::<Vec<_>>()
    });

    timed("list them (hc)", limit(300, 1, n), || {
        let l = within(t, client.list()).unwrap();
        assert!(l.terminals.len() >= n, "listed {}", l.terminals.len());
    });
    timed("list them (bgr: State::once and refresh)", limit(500, 2, n), || {
        let once = within(t, State::once(client.clone(), Options::default())).unwrap();
        within(t, once.refresh()).unwrap();
        assert!(once.terminals().len() >= n);
    });
    timed("the app sees them all", limit(2_000, 10, n), || {
        common::until(t, "watched", || addrs.iter().all(|a| app.node_of(a).is_some()));
    });

    timed(&format!("label {n} terminals"), limit(500, 50, n), || {
        for a in &addrs {
            let labels: BTreeMap<String, String> = [("bg.scale".to_string(), "on".to_string())].into();
            within(t, client.label(a, &labels)).unwrap();
        }
    });
    timed("every label reaches the app's event stream", limit(1_000, 10, n), || {
        common::until(t, "labels seen", || {
            let seen = app.terminals();
            addrs.iter().all(|a| seen.iter().any(|s| &s.addr == a && s.labels.get("bg.scale").map(String::as_str) == Some("on")))
        });
    });

    let region = within(t, app.create_region(&Machine::Local, NewRegion { name: "crowd".into(), rect: (0.0, 0.0, 20_000.0, 20_000.0), ..NewRegion::default() })).unwrap();
    timed(&format!("place {n} nodes in one region ({n} writes to one document)"), limit(500, 60, n), || {
        for (i, a) in addrs.iter().enumerate() {
            let node = app.node_of(a).expect("a node");
            let at = ((i % 20) as f64 * 900.0, (i / 20) as f64 * 700.0);
            within(t, app.place(&node, &region, Some(at))).unwrap();
        }
    });
    timed("read the canvas back (bgr)", limit(500, 2, n), || {
        let once = within(t, State::once(client.clone(), Options::default())).unwrap();
        within(t, once.load_all());
        let c = once.canvas();
        let placed = c.region(&region).map(|r| r.nodes.len()).unwrap_or(0);
        assert_eq!(placed, n, "nodes in the region");
    });

    let terms: Vec<Terminal> = timed(&format!("attach to {n} terminals"), limit(500, 3, n), || addrs.iter().map(|a| within(t, client.attach(a, 100, 30)).unwrap()).collect());
    let bytes = timed(&format!("a burst of {BURST_LINES} lines from each at once"), limit(800, 6, n), || burst(&terms, t));
    eprintln!("scale: burst bytes: {bytes}");
    drop(terms);

    let kib = |pid: i32| rss_kib(pid).unwrap_or_else(|| panic!("no rss for {pid}"));
    let (core_kib, me_kib) = (kib(core.pid().expect("the core runs")), kib(std::process::id() as i32));
    let (core_max, me_max) = (budget_kib(32 * 1024 + 2 * 1024 * n as u64), budget_kib(64 * 1024 + 256 * n as u64));
    eprintln!("scale: rss core {core_kib} KiB (budget {core_max}), this process {me_kib} KiB (budget {me_max})");
    assert!(core_kib <= core_max, "the core holds {core_kib} KiB, over {core_max}");
    assert!(me_kib <= me_max, "this process holds {me_kib} KiB, over {me_max}");

    drop(app);
    let told = drained.join().unwrap();
    eprintln!("scale: changes told to the app: {told}");
}

/// Type a line into every terminal, then read them all until each has
/// printed the marker. Returns the bytes read.
fn burst(terms: &[Terminal], t: Duration) -> usize {
    for term in terms {
        term.input(b"go\r").unwrap();
    }
    let mut tails: Vec<Vec<u8>> = vec![Vec::new(); terms.len()];
    let mut done = vec![false; terms.len()];
    let mut bytes = 0;
    let end = Instant::now() + t;
    while done.iter().any(|d| !d) {
        assert!(Instant::now() < end, "no burst end from {} terminals", done.iter().filter(|d| !**d).count());
        let mut got = false;
        for (i, term) in terms.iter().enumerate() {
            while let Some(o) = term.try_recv() {
                got = true;
                if let Output::Data(d) = o {
                    bytes += d.len();
                    let tail = &mut tails[i];
                    tail.extend_from_slice(&d);
                    if tail.windows(MARK.len()).any(|w| w == MARK) {
                        done[i] = true;
                    }
                    let keep = tail.len().saturating_sub(MARK.len());
                    tail.drain(..keep);
                }
            }
        }
        if !got {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    bytes
}

#[test]
fn ten_terminals_against_one_core_within_budget() {
    scale(10);
}

/// The slow set: `#[ignore = "slow: …"]` in a module named `slow`
/// (docs/testing.md, "Speed"; `just slow` runs them).
mod slow {
    use super::*;

    #[test]
    #[ignore = "slow: 50 live terminals (about 3 s; the scale steps with their budgets)"]
    fn fifty_terminals_against_one_core_within_budget() {
        scale(50);
    }

    #[test]
    #[ignore = "slow: 200 live terminals (about 10 s; needs 200 free ptys)"]
    fn two_hundred_terminals_against_one_core_within_budget() {
        scale(200);
    }
}

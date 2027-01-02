//! The contract with herdr-core: what Battleground relies on it doing.
//!
//! The table "Facts" in `docs/design/state.md` says what was checked by hand
//! against one hc version. Each row of it is asserted here, one test per row,
//! on isolated cores (own state, config, session and socket; never the
//! user's), through `battleground-hcclient` where the client covers it and
//! through raw `hc` or `call_raw` where it does not. When the pinned
//! herdr-core is upgraded and a fact stops holding, the test that fails is
//! named for it and its message names the hc version. Run with `--nocapture`
//! to see that version.
//!
//! **The table and this file agree one to one**, and
//! `the_table_and_the_tests_agree` fails when a row has no test here or a
//! test here has no row. Every test starts with `fact(&hc, "<first cell of
//! the row, as written>", ...)`.
//!
//! Skipped when `herdr-core` isn't on PATH, unless `BG_REQUIRE_HC` is set.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use battleground_hcclient::*;
use battleground_transport::{Target, Transports};
use futures_lite::future::block_on;
use serde_json::{Value, json};

use battleground_testkit::{Core, Root, need_hc, until, within};

const T: Duration = Duration::from_secs(15);
/// Read when a test runs, not compiled in: the Nix build's source has no `docs/`
/// (`flake.nix` `fileset`), and clippy there compiles this file.
fn doc() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/design/state.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}
const SOURCE: &str = include_str!("hc_facts.rs");

// ---------------------------------------------------------------------------
// The table

/// The first cell of each row of the Facts table, as written.
fn table() -> (String, Vec<String>) {
    let doc = doc();
    let start = doc.find("\n## Facts checked against hc ").expect("state.md has no Facts section") + 1;
    let mut lines = doc[start..].lines();
    let heading = lines.next().unwrap_or_default();
    let version = heading.trim_start_matches("## Facts checked against hc ").trim().to_string();
    let rows = lines
        .skip_while(|l| !l.starts_with('|'))
        .take_while(|l| l.starts_with('|'))
        .skip(2) // the header and its rule
        .filter_map(|l| l.trim_start_matches('|').split(" | ").next().map(|c| c.trim().to_string()))
        .collect();
    (version, rows)
}

/// The labels the tests here claim, read from this file's own source.
fn claimed() -> Vec<String> {
    let opener = concat!("fact(&", "hc, \"");
    SOURCE
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix(opener))
        .filter_map(|rest| {
            // The literal, with Rust's escapes undone (only `\"` and `\\` occur).
            let mut s = String::new();
            let mut chars = rest.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => return Some(s),
                    '\\' => s.push(chars.next()?),
                    c => s.push(c),
                }
            }
            None
        })
        .collect()
}

#[test]
fn the_table_and_the_tests_agree() {
    let (_, rows) = table();
    let claimed = claimed();
    assert!(rows.len() >= 10, "the Facts table was not found or is nearly empty: {rows:?}");
    let untested: Vec<_> = rows.iter().filter(|r| !claimed.contains(r)).collect();
    let unlisted: Vec<_> = claimed.iter().filter(|c| !rows.contains(c)).collect();
    assert!(untested.is_empty(), "rows of the Facts table in docs/design/state.md with no test in hc_facts.rs: {untested:?}");
    assert!(unlisted.is_empty(), "tests in hc_facts.rs for a fact that is not a row of the table: {unlisted:?}");
    let mut seen = claimed.clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), claimed.len(), "two tests claim the same fact: {claimed:?}");
}

// ---------------------------------------------------------------------------
// Running a fact

/// The version `hc` says it is, e.g. `hc 0.1.23`.
fn version(hc: &Path) -> &'static str {
    static V: OnceLock<String> = OnceLock::new();
    V.get_or_init(|| {
        let root = Root::new("ver");
        let core = Core::in_dir(root.0.join("v"), hc, "v");
        let out = core.hc(&["--version"]);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    })
}

/// One fact: its table row and the hc it is checked against.
struct Fact {
    hc: PathBuf,
}

/// Runs `body` as the test of the table row `label`. A panic inside it is
/// raised again with the fact and the hc version in front.
fn fact(hc: &Path, label: &'static str, body: impl FnOnce(&Fact)) {
    let (doc_version, rows) = table();
    assert!(rows.iter().any(|r| r == label), "{label:?} is not a row of the Facts table in docs/design/state.md: {rows:?}");
    let v = version(hc);
    eprintln!("fact {label:?}: hc says {v:?}; the table was checked against hc {doc_version}");
    let f = Fact { hc: hc.into() };
    if let Err(e) = catch_unwind(AssertUnwindSafe(|| body(&f))) {
        let what = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "a panic".into());
        resume_unwind(Box::new(format!("FACT FAILS against {v} (the table says hc {doc_version}): {label}\n{what}")));
    }
}

impl Fact {
    /// A fresh isolated core.
    fn core(&self, root: &Root, tag: &str) -> Core {
        Core::new(root, &self.hc, tag)
    }
}

/// What these tests ask of a core that needs the client.
trait CoreExt {
    fn options(&self) -> Options;
    fn options_with(&self, more: Vec<(String, Option<String>)>) -> Options;
    fn client(&self) -> Client;
}

impl CoreExt for Core {
    fn options(&self) -> Options {
        self.options_with(Vec::new())
    }

    /// [`Self::options`] with more of the child's environment.
    fn options_with(&self, more: Vec<(String, Option<String>)>) -> Options {
        let mut env = self.env();
        env.extend(more);
        let transports = Transports { env, forward_stderr: false, grace: Duration::from_millis(300), ..Transports::new() };
        Options::new(transports, Target::new("local", &format!("{} connect", self.hc.display())))
    }

    fn client(&self) -> Client {
        within(Duration::from_secs(20), Client::connect(self.options())).expect("connect")
    }
}

/// The next event matching `want`, skipping others.
fn expect(sub: &Subscription, d: Duration, what: &str, mut want: impl FnMut(&Event) -> bool) -> Event {
    let until = Instant::now() + d;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no event: {what}");
        let e = block_on(futures_lite::future::or(async { sub.recv().await }, async {
            async_io::Timer::after(left).await;
            None
        }));
        match e {
            Some(e) if want(&e) => return e,
            Some(_) => {}
            None => panic!("no event: {what}"),
        }
    }
}

fn here() -> Machine {
    Machine::Local
}

fn set(c: &Client, name: &str, value: &Value, version: u64) -> Result<u64, Error> {
    within(T, c.doc_set(&here(), name, value, version))
}

fn get(c: &Client, name: &str) -> Doc {
    within(T, c.doc_get(&here(), name)).unwrap()
}

fn sh(line: &str) -> Vec<String> {
    vec!["sh".into(), "-c".into(), line.into()]
}

fn spec(line: &str) -> Spec {
    Spec { argv: sh(line), size: Some((80, 24)), ..Spec::default() }
}

fn cat() -> Spec {
    spec("exec cat")
}

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

// ---------------------------------------------------------------------------
// Documents

#[test]
fn document_names() {
    let hc = need_hc!();
    fact(&hc, "Document names", |f| {
        let root = Root::new("names");
        let core = f.core(&root, "a");
        let c = core.client();
        let long = "a".repeat(32);
        for ok in ["bg.regions", "1abc", "a-b_c.d", long.as_str()] {
            assert_eq!(set(&c, ok, &json!(1), 0).unwrap(), 1, "{ok:?} should be accepted");
        }
        let too_long = "a".repeat(33);
        for bad in ["t7", "BG", "-x", "a/b", too_long.as_str()] {
            let r = set(&c, bad, &json!(1), 0);
            assert!(matches!(r, Err(Error::Rpc(_))), "{bad:?} should be refused, got {r:?}");
            assert_eq!(get(&c, "bg-after").version, 0);
        }
    });
}

#[test]
fn size() {
    let hc = need_hc!();
    fact(&hc, "Size", |f| {
        let root = Root::new("size");
        let core = f.core(&root, "a");
        let c = core.client();
        // A JSON string is its characters and two quotes.
        let at = |n: usize| Value::String("x".repeat(n - 2));
        assert_eq!(serde_json::to_string(&at(1_048_576)).unwrap().len(), 1_048_576);
        assert_eq!(set(&c, "bg-big", &at(1_048_576), 0).unwrap(), 1, "1 048 576 bytes are accepted");
        let r = set(&c, "bg-bigger", &at(1_048_586), 0);
        assert!(matches!(r, Err(Error::Rpc(_))), "1 048 586 bytes are refused, got {:?}", r.map(|_| "accepted"));
        assert_eq!(get(&c, "bg-bigger").version, 0);
    });
}

#[test]
fn writing_the_same_value() {
    let hc = need_hc!();
    fact(&hc, "Writing the same value", |f| {
        let root = Root::new("same");
        let core = f.core(&root, "a");
        let c = core.client();
        let sub = within(T, c.subscribe(Filter::docs(["bg-*"]))).unwrap();
        assert_eq!(set(&c, "bg-same", &json!({"a": 1}), 0).unwrap(), 1);
        assert_eq!(set(&c, "bg-same", &json!({"a": 1}), 1).unwrap(), 2, "the same value still bumps the version");
        assert_eq!(get(&c, "bg-same").version, 2);
        for v in [1, 2] {
            expect(&sub, T, "a doc event per write", |e| *e == Event::Doc { machine: here(), name: "bg-same".into(), version: v });
        }
    });
}

#[test]
fn null() {
    let hc = need_hc!();
    fact(&hc, "`null`", |f| {
        let root = Root::new("null");
        let core = f.core(&root, "a");
        let c = core.client();
        assert_eq!(set(&c, "bg-n", &json!({"a": 1}), 0).unwrap(), 1);
        assert_eq!(set(&c, "bg-n", &Value::Null, 1).unwrap(), 2, "null bumps the version");
        let d = get(&c, "bg-n");
        assert_eq!((d.version, d.value), (2, Value::Null));
        for stale in [0, 1] {
            let r = set(&c, "bg-n", &json!(1), stale);
            assert!(matches!(r, Err(Error::Conflict { .. })), "a set at {stale} is a conflict, got {r:?}");
        }
        assert_eq!(set(&c, "bg-n", &json!(3), 2).unwrap(), 3, "at the current version it writes");
    });
}

#[test]
fn events() {
    let hc = need_hc!();
    fact(&hc, "Events", |f| {
        let root = Root::new("events");
        let b = f.core(&root, "b");
        let a = f.core(&root, "a");
        let via = b.via(&root);
        let c = a.client();
        let sub = within(T, c.subscribe(Filter::docs(["bg-*"]))).unwrap();
        expect(&sub, T, "start", |e| matches!(e, Event::Resync { why: Resync::Start, .. }));

        // One event per write, in order, on the client that wrote.
        set(&c, "bg-one", &json!(1), 0).unwrap();
        set(&c, "bg-two", &json!(1), 0).unwrap();
        set(&c, "bg-one", &json!(2), 1).unwrap();
        let mut heard = Vec::new();
        for _ in 0..3 {
            match expect(&sub, T, "an own write", |e| matches!(e, Event::Doc { .. })) {
                Event::Doc { machine, name, version } => heard.push((machine, name, version)),
                _ => unreachable!(),
            }
        }
        assert_eq!(heard, [(here(), "bg-one".into(), 1), (here(), "bg-two".into(), 1), (here(), "bg-one".into(), 2)]);

        // Another machine's writes name the machine.
        within(Duration::from_secs(30), c.ensure_machine("b", &Reach::Via(via.display().to_string()), None)).unwrap();
        until(T, "b connected", || c.machine("b").is_some_and(|m| m.usable()));
        let bm = Machine::named("b");
        within(T, c.doc_set(&bm, "bg-far", &json!(1), 0)).unwrap();
        expect(&sub, T, "a write on b", |e| *e == Event::Doc { machine: bm.clone(), name: "bg-far".into(), version: 1 });

        // Nothing is replayed after a line drop: a write made while it is
        // down is not heard when it returns; only `missed` says so.
        b.cut_live();
        until(T, "b unreachable", || c.machine("b").is_some_and(|m| !m.link.is_connected()));
        let direct = b.client();
        assert_eq!(within(T, direct.doc_set(&here(), "bg-far", &json!(2), 1)).unwrap(), 2);
        drop(direct);
        b.up();
        let mut missed = false;
        let until_t = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until_t && !missed {
            let e = block_on(futures_lite::future::or(async { sub.recv().await }, async {
                async_io::Timer::after(Duration::from_millis(200)).await;
                None
            }));
            match e {
                Some(Event::Resync { why: Resync::Missed, .. }) => missed = true,
                Some(Event::Doc { machine, version: 2, .. }) if machine == bm => panic!("the write made while the line was down was replayed"),
                _ => {}
            }
        }
        assert!(missed, "no `missed` after the line came back");
        // And nothing arrives later either.
        std::thread::sleep(Duration::from_millis(1500));
        while let Some(e) = sub.try_recv() {
            assert!(!matches!(e, Event::Doc { version: 2, .. }), "replayed: {e:?}");
        }
        assert_eq!(within(T, c.doc_get(&bm, "bg-far")).unwrap().version, 2);
    });
}

// ---------------------------------------------------------------------------
// Cores and addresses

fn is_core_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Stops the core the way a restart does, and leaves it for the next
/// `client()` to start again (hc's `connect` starts a stopped core).
fn restart(core: &Core, client: Client) {
    client.close();
    drop(client);
    let out = core.hc(&["server", "stop"]);
    assert!(out.status.success(), "server stop: {}", String::from_utf8_lossy(&out.stderr));
}

#[test]
fn core_ids() {
    let hc = need_hc!();
    fact(&hc, "Core ids", |f| {
        let root = Root::new("ids");
        // Cores that make their own identity (not the seeded one of `Core::new`).
        let b = Core::in_dir(root.0.join("b"), &f.hc, "b");
        let a = Core::in_dir(root.0.join("a"), &f.hc, "a");
        let via = b.via(&root);
        let client = a.client();
        let a_id = client.core().unwrap().id;
        assert!(is_core_id(&a_id), "hello.core.id is 32 hex characters: {a_id:?}");

        within(Duration::from_secs(30), client.ensure_machine("b", &Reach::Via(via.display().to_string()), None)).unwrap();
        until(T, "b connected", || client.machine("b").is_some_and(|m| m.usable()));
        let b_id = b.client().core().unwrap().id;
        assert!(is_core_id(&b_id), "{b_id:?}");
        assert_ne!(a_id, b_id);
        assert_eq!(client.machine("b").unwrap().id, b_id, "hello.core.id equals machine.list[].id on the other core");

        // It survives `server stop` / `start` (the next connect starts it).
        restart(&a, client);
        let again = a.client();
        assert_eq!(again.core().unwrap().id, a_id, "the core id changed across a restart");
    });
}

#[test]
fn addresses() {
    let hc = need_hc!();
    fact(&hc, "Addresses", |f| {
        let root = Root::new("addr");
        let core = f.core(&root, "a");
        let mut client = core.client();
        let mut seen: Vec<String> = Vec::new();
        let mut note = |id: &str| {
            assert!(!seen.iter().any(|s| s == id), "address {id} was handed out twice: {seen:?}");
            seen.push(id.to_string());
        };

        let t = within(T, client.create(&cat())).unwrap();
        note(&t.addr.id);
        // After `rm`.
        within(T, client.kill(&t.addr)).unwrap();
        within(T, client.remove(&t.addr)).unwrap();
        let t2 = within(T, client.create(&cat())).unwrap();
        note(&t2.addr.id);
        // After a failed spawn (whether hc refuses or starts a terminal that exits).
        let failed = within(T, client.create(&Spec { argv: vec!["/no/such/program".into()], ..Spec::default() }));
        eprintln!("a spawn of a program that isn't there: {:?}", failed.as_ref().map(|t| t.addr.to_string()));
        if let Ok(t) = &failed {
            note(&t.addr.id);
        }
        let t3 = within(T, client.create(&cat())).unwrap();
        note(&t3.addr.id);
        // After `server stop` / `start`.
        restart(&core, client);
        client = core.client();
        let t4 = within(T, client.create(&cat())).unwrap();
        note(&t4.addr.id);
    });
}

#[test]
fn terminal_pid() {
    let hc = need_hc!();
    fact(&hc, "`Terminal.pid`", |f| {
        let root = Root::new("pid");
        let core = f.core(&root, "a");
        let client = core.client();
        // A finished terminal keeps its pid.
        let done = within(T, client.create(&spec("exit 3"))).unwrap();
        let pid = done.pid.expect("a running terminal has a pid");
        until(T, "finished", || !within(T, client.get(&done.addr)).unwrap().is_live());
        assert_eq!(within(T, client.get(&done.addr)).unwrap().pid, Some(pid), "a finished terminal keeps its old pid");

        // A kept one, recovered after a restart, has a new pid.
        let kept = within(T, client.create(&Spec { keep: true, ..cat() })).unwrap();
        let old = kept.pid.expect("pid");
        restart(&core, client);
        let client = core.client();
        let mut now = None;
        until(T, "the kept terminal is back", || {
            now = within(T, client.get(&kept.addr)).ok().filter(|t| t.is_live()).and_then(|t| t.pid);
            now.is_some()
        });
        assert_ne!(now, Some(old), "a recovered terminal has a new pid");
        // The finished one is still finished, with its old pid.
        assert_eq!(within(T, client.get(&done.addr)).map(|t| t.pid).ok(), Some(Some(pid)));
    });
}

// ---------------------------------------------------------------------------
// Labels

#[test]
fn labels_of_a_terminal() {
    let hc = need_hc!();
    fact(&hc, "Labels", |f| {
        let root = Root::new("labels");
        let core = f.core(&root, "a");
        let c1 = core.client();
        let c2 = core.client();
        let t = within(T, c1.create(&cat())).unwrap();
        let sub = within(T, c1.subscribe(Filter::all())).unwrap();

        // Any key; merged per key; `key=` removes one.
        let l = within(T, c1.label(&t.addr, &labels(&[("bg.name", "x"), ("weird key/ü", "v w"), ("a", "1")]))).unwrap();
        assert_eq!(l.len(), 3, "{l:?}");
        let l = within(T, c1.label(&t.addr, &labels(&[("b", "2")]))).unwrap();
        assert_eq!(l.len(), 4, "a second call merges: {l:?}");
        let l = within(T, c1.label(&t.addr, &labels(&[("a", "")]))).unwrap();
        assert!(!l.contains_key("a") && l.len() == 3, "key= removes one: {l:?}");
        // A labels event carries the whole set.
        expect(&sub, T, "the whole set", |e| matches!(e, Event::Terminal { change: Change::Labels(set), .. } if *set == l));

        // Same-key races: last writer wins, whichever it was; nobody gets an error.
        for round in 0..5 {
            let (ta, tb) = (t.addr.clone(), t.addr.clone());
            let (c1, c2) = (&c1, &c2);
            let (r1, r2) = std::thread::scope(|s| {
                let h1 = s.spawn(|| within(T, c1.label(&ta, &labels(&[("race", "one")]))));
                let h2 = s.spawn(|| within(T, c2.label(&tb, &labels(&[("race", "two")]))));
                (h1.join().unwrap(), h2.join().unwrap())
            });
            r1.unwrap();
            r2.unwrap();
            let got = within(T, c1.get(&t.addr)).unwrap().labels.get("race").cloned();
            assert!(matches!(got.as_deref(), Some("one" | "two")), "round {round}: {got:?}");
        }
        within(T, c1.label(&t.addr, &labels(&[("race", "first")]))).unwrap();
        within(T, c2.label(&t.addr, &labels(&[("race", "second")]))).unwrap();
        assert_eq!(within(T, c1.get(&t.addr)).unwrap().labels.get("race").map(String::as_str), Some("second"));

        // A 1 MiB value, and 300 labels in one call.
        let big = "v".repeat(1 << 20);
        let l = within(T, c1.label(&t.addr, &labels(&[("big", big.as_str())]))).unwrap();
        assert_eq!(l.get("big").map(String::len), Some(1 << 20));
        let many: BTreeMap<String, String> = (0..300).map(|i| (format!("k{i}"), i.to_string())).collect();
        let l = within(T, c1.label(&t.addr, &many)).unwrap();
        assert!((0..300).all(|i| l.contains_key(&format!("k{i}"))), "300 labels in one call: {} back", l.len());
    });
}

// ---------------------------------------------------------------------------
// Parents

fn kid(parent: Parent, outlive: bool, machine: Machine) -> Spec {
    Spec { machine, parent, outlive_parent: outlive, ..cat() }
}

fn live(c: &Client, a: &Addr) -> bool {
    within(T, c.get(a)).is_ok_and(|t| t.is_live())
}

#[test]
fn parent() {
    let hc = need_hc!();
    fact(&hc, "`parent`", |f| {
        let root = Root::new("parent");
        let core = f.core(&root, "a");
        let c = core.client();
        let p = within(T, c.create(&cat())).unwrap();
        assert_eq!(p.parent, None, "no parent by default through the API");

        // From `HC_TERMINAL_ID` (the caller), or `--parent`; none with `--no-parent`.
        let k1 = within(T, c.create(&kid(Parent::Caller(p.addr.clone()), false, here()))).unwrap();
        let k2 = within(T, c.create(&kid(Parent::Of(p.addr.clone()), true, here()))).unwrap();
        let k3 = within(T, c.create(&kid(Parent::None, false, here()))).unwrap();
        assert_eq!(k1.parent.as_deref(), Some(p.addr.id.as_str()));
        assert_eq!(k2.parent.as_deref(), Some(p.addr.id.as_str()));
        assert_eq!(k3.parent, None);

        // A label `parent=…` doesn't change it.
        within(T, c.label(&k3.addr, &labels(&[("parent", p.addr.id.as_str())]))).unwrap();
        within(T, c.label(&k1.addr, &labels(&[("parent", "t99")]))).unwrap();
        assert_eq!(within(T, c.get(&k3.addr)).unwrap().parent, None);
        assert_eq!(within(T, c.get(&k1.addr)).unwrap().parent.as_deref(), Some(p.addr.id.as_str()));

        // Killing the parent kills its children, except `--outlive-parent` ones.
        within(T, c.kill(&p.addr)).unwrap();
        until(T, "the child is killed", || !live(&c, &k1.addr));
        assert_eq!(within(T, c.get(&k1.addr)).unwrap().reason.as_deref(), Some("killed"));
        assert!(live(&c, &k2.addr) && live(&c, &k3.addr));
        // An outliving child's `parent` still names the finished parent...
        assert_eq!(within(T, c.get(&k2.addr)).unwrap().parent.as_deref(), Some(p.addr.id.as_str()));
        // ... and the removed one, which is then `not_found`.
        within(T, c.remove(&p.addr)).unwrap();
        assert_eq!(within(T, c.get(&k2.addr)).unwrap().parent.as_deref(), Some(p.addr.id.as_str()));
        assert!(matches!(within(T, c.get(&p.addr)), Err(Error::NotFound { .. })));
    });
}

#[test]
fn parent_across_machines() {
    let hc = need_hc!();
    fact(&hc, "`parent` across machines", |f| {
        let root = Root::new("xparent");
        let b = Core::in_dir(root.0.join("b"), &f.hc, "b");
        let a = Core::in_dir(root.0.join("a"), &f.hc, "a");
        let via = b.via(&root);
        let c = a.client();
        within(Duration::from_secs(30), c.ensure_machine("b", &Reach::Via(via.display().to_string()), None)).unwrap();
        until(T, "b connected", || c.machine("b").is_some_and(|m| m.usable()));
        let bm = Machine::named("b");
        let a_id = c.core().unwrap().id;

        // `run --on box` from laptop `t1`: box stores `<laptop core id>/t1`,
        // read from the laptop as `t1`; killing laptop `t1` kills it.
        let p = within(T, c.create(&cat())).unwrap();
        let k = within(T, c.create(&kid(Parent::Caller(p.addr.clone()), false, bm.clone()))).unwrap();
        assert_eq!(within(T, c.get(&k.addr)).unwrap().parent.as_deref(), Some(p.addr.id.as_str()), "read from the laptop");
        let on_b = b.client();
        let stored = within(T, on_b.get(&Addr::local(k.addr.id.clone()))).unwrap().parent;
        assert_eq!(stored, Some(format!("{a_id}/{}", p.addr.id)), "what box stores");
        within(T, c.kill(&p.addr)).unwrap();
        until(T, "the child on b is killed with its parent", || !live(&c, &k.addr));

        // `--parent` with `--on` is resolved on box.
        let bp = within(T, c.create(&cat_on(bm.clone()))).unwrap();
        let bk = within(T, c.create(&kid(Parent::Of(bp.addr.clone()), false, bm.clone()))).unwrap();
        assert_eq!(within(T, c.get(&bk.addr)).unwrap().parent.as_deref().and_then(Addr::parse), Some(bp.addr.clone()));
        assert_eq!(within(T, on_b.get(&Addr::local(bk.addr.id.clone()))).unwrap().parent.as_deref(), Some(bp.addr.id.as_str()));
    });
}

fn cat_on(machine: Machine) -> Spec {
    Spec { machine, ..cat() }
}

/// Types `text` and Enter into `a` as a paste (a program that `read`s gets it).
fn say(c: &Client, a: &Addr, text: &str) {
    within(T, c.send_text(a, text, true)).unwrap();
}

#[test]
fn children_and_parents() {
    let hc = need_hc!();
    fact(&hc, "Children and parents", |f| {
        let root = Root::new("kids");
        let core = f.core(&root, "a");
        let c = core.client();

        // A child ends when its parent's program exits normally, or is
        // killed, kept children too, and stays listed `finished`;
        // `--outlive-parent` ones live on.
        for how in ["exits", "is killed"] {
            let p = within(T, c.create(&spec("read go; exit 0; "))).unwrap();
            let kept = within(T, c.create(&Spec { keep: true, ..kid(Parent::Of(p.addr.clone()), false, here()) })).unwrap();
            let plain = within(T, c.create(&kid(Parent::Of(p.addr.clone()), false, here()))).unwrap();
            let outliving = within(T, c.create(&kid(Parent::Of(p.addr.clone()), true, here()))).unwrap();
            if how == "exits" {
                say(&c, &p.addr, "go");
            } else {
                within(T, c.kill(&p.addr)).unwrap();
            }
            until(T, "the children end", || !live(&c, &kept.addr) && !live(&c, &plain.addr));
            let listed = within(T, c.list_all()).unwrap().terminals;
            for k in [&kept, &plain] {
                let t = listed.iter().find(|t| t.addr == k.addr).unwrap_or_else(|| panic!("a child of a parent that {how} is no longer listed"));
                assert_eq!(t.state, "finished", "parent {how}: {t:?}");
            }
            assert!(live(&c, &outliving.addr), "an --outlive-parent child lives on when its parent {how}");
        }

        // A kept parent recovered after its root was killed keeps its
        // children, and has `reported: false`.
        let p = within(T, c.create(&Spec { keep: true, ..spec("printf '\\033]7501;state=done:app=x\\007'; exec cat") })).unwrap();
        until(T, "reported", || within(T, c.get(&p.addr)).unwrap().reported);
        let k = within(T, c.create(&kid(Parent::Of(p.addr.clone()), false, here()))).unwrap();
        let old = p.pid.expect("pid");
        // SAFETY: kills the root of a terminal this test started, by the pid hc reported for it.
        unsafe { libc::kill(old as i32, libc::SIGKILL) };
        until(T, "recovered with a new pid", || within(T, c.get(&p.addr)).is_ok_and(|t| t.is_live() && t.pid.is_some() && t.pid != Some(old)));
        let back = within(T, c.get(&p.addr)).unwrap();
        assert!(!back.reported, "a recovered kept parent has reported: false");
        assert!(live(&c, &k.addr), "a recovered kept parent keeps its children");
    });
}

#[test]
fn turn() {
    let hc = need_hc!();
    fact(&hc, "`turn`", |f| {
        let root = Root::new("turn");
        let core = f.core(&root, "a");
        let c = core.client();
        let osc = |state: &str| format!("printf '\\033]7501;state={state}:app=x\\007'");
        // working, then (on each line typed) done / working / blocked / working / idle / ...
        let line = format!(
            "{}; read a; {}; read a; {}; read a; {}; read a; {}; read a; {}; exec cat",
            osc("working"),
            osc("done"),
            osc("working"),
            osc("blocked"),
            osc("working"),
            osc("done"),
        );
        let t = within(T, c.create(&spec(&line))).unwrap();
        let turn = |why: &str| {
            std::thread::sleep(Duration::from_millis(400));
            let t = within(T, c.get(&t.addr)).unwrap();
            eprintln!("turn {} after {why}: status {:?}", t.turn, t.status.as_ref().map(|s| (s.state.clone(), s.kind.clone())));
            t.turn
        };
        until(T, "reported working", || within(T, c.get(&t.addr)).unwrap().status.is_some_and(|s| s.state == "working"));
        assert_eq!(turn("working"), 0);
        say(&c, &t.addr, "x"); // done
        until(T, "turn 1", || within(T, c.get(&t.addr)).unwrap().turn == 1);
        // Labels don't move it.
        within(T, c.label(&t.addr, &labels(&[("bg.turn", "5"), ("bg.hook", "Stop")]))).unwrap();
        assert_eq!(turn("labels"), 1);
        say(&c, &t.addr, "x"); // working
        assert_eq!(turn("working again"), 1, "entering working does not move it");
        say(&c, &t.addr, "x"); // blocked: a permission prompt leaves working
        until(T, "turn 2", || within(T, c.get(&t.addr)).unwrap().turn == 2);
        say(&c, &t.addr, "x"); // working
        assert_eq!(turn("working after the prompt"), 2);
        say(&c, &t.addr, "x"); // done
        until(T, "turn 3", || within(T, c.get(&t.addr)).unwrap().turn == 3);
    });
}

#[test]
fn notes_into_a_parent() {
    let hc = need_hc!();
    fact(&hc, "Notes into a parent", |f| {
        let root = Root::new("notes");
        let core = f.core(&root, "a");
        let c = core.client();
        // An agent is a program named `claude` that reports an agent status.
        let dir = root.0.join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let stand_in = dir.join("claude");
        std::os::unix::fs::symlink(battleground_testkit::system_tool("cat"), &stand_in).unwrap();
        let agent = within(T, c.create(&spec(&format!("printf '\\033]7501;state=idle:app=claude-code\\007'; exec {}", stand_in.display())))).unwrap();
        let shell = within(T, c.create(&cat())).unwrap();
        until(T, "the agent is idle", || within(T, c.get(&agent.addr)).unwrap().status.is_some_and(|s| s.state == "idle" && s.app == "claude-code"));

        let osc = |s: &str| format!("printf '\\033]7501;state={s}:app=x\\007'; exec cat");
        let make = |p: &TerminalInfo, line: &str| within(T, c.create(&Spec { parent: Parent::Of(p.addr.clone()), ..spec(line) })).unwrap();
        let exits = make(&agent, "exit 0");
        let errors = make(&agent, "exit 3");
        let blocked = make(&agent, &osc("blocked"));
        let done = make(&agent, &osc("done"));
        let in_shell: Vec<_> = ["exit 0", "exit 3"].iter().map(|l| make(&shell, l)).chain([make(&shell, &osc("blocked")), make(&shell, &osc("done"))]).collect();

        let screen = |t: &TerminalInfo| within(T, c.read(&t.addr, 100)).unwrap().text;
        let noted = |t: &TerminalInfo| screen(&agent).contains(&format!("<hc>{} ", t.addr));
        until(T, "notes for a child that blocks, errors and exits", || noted(&exits) && noted(&errors) && noted(&blocked));
        // The child's `done` is not noted; the shell is told nothing.
        // (Everything above has arrived; these would have come with them.)
        assert!(until_done(&c, &done), "the `done` child reported nothing");
        assert!(!noted(&done), "a note for a child's `done`: {}", screen(&agent));
        for k in &in_shell {
            assert!(!screen(&shell).contains(&format!("{} ", k.addr)), "a note typed into a plain shell: {}", screen(&shell));
        }
        assert!(!screen(&shell).contains("<hc>"), "a note typed into a plain shell: {}", screen(&shell));
    });
}

/// The child has reported `done` (so a note for it would have been typed by now).
fn until_done(c: &Client, k: &TerminalInfo) -> bool {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if within(T, c.get(&k.addr)).unwrap().status.is_some_and(|s| s.state == "done") {
            std::thread::sleep(Duration::from_secs(2));
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

// ---------------------------------------------------------------------------
// Machines

/// Two joined cores, and a client on `a` (its machine `b`), with `tune`
/// applied to the client's options.
struct Pair {
    client: Client,
    sub: Subscription,
    cores: battleground_testkit::Pair,
}

fn pair(f: &Fact, tag: &str, tune: impl FnOnce(&mut Options)) -> Pair {
    let cores = battleground_testkit::pair(tag, &f.hc);
    let mut opts = cores.a.options();
    tune(&mut opts);
    let client = within(Duration::from_secs(20), Client::connect(opts)).expect("connect");
    let sub = within(T, client.subscribe(Filter::all())).unwrap();
    within(Duration::from_secs(30), client.ensure_machine("b", &Reach::Via(cores.via.display().to_string()), None)).unwrap();
    until(T, "b connected", || client.machine("b").is_some_and(|m| m.usable()));
    Pair { client, sub, cores }
}

#[test]
fn machine_silent() {
    let hc = need_hc!();
    fact(&hc, "`MachineSilent`", |f| {
        let p = pair(f, "silent", |o| o.probe_timeout = Some(Duration::from_millis(1500)));
        let c = &p.client;
        let bm = Machine::named("b");
        let info = within(T, c.create(&cat_on(bm.clone()))).unwrap();
        let term = within(T, c.attach(&info.addr, 80, 24)).unwrap();
        let frozen = p.cores.b.freeze_guard();
        until(T, "the probe finds b silent", || c.machine("b").is_some_and(|m| matches!(m.link, Link::Silent { .. })));

        // Terminal input is refused as MachineSilent...
        assert!(matches!(term.input(b"x"), Err(Error::MachineSilent { ref machine, .. }) if machine == "b"));
        // ... a document call to the silent line is sent, and waits.
        let mut read = Box::pin(c.doc_get(&bm, "bg-x"));
        let value = json!(1);
        let mut write = Box::pin(c.doc_set(&bm, "bg-x", &value, 0));
        let early = block_on(futures_lite::future::or(async { Some(read.as_mut().await.map(|_| ())) }, async {
            async_io::Timer::after(Duration::from_secs(2)).await;
            None
        }));
        assert!(early.is_none(), "a doc_get to a silent line answered at once: {early:?}");
        let early = block_on(futures_lite::future::or(async { Some(write.as_mut().await.map(|_| ())) }, async {
            async_io::Timer::after(Duration::from_secs(1)).await;
            None
        }));
        assert!(early.is_none(), "a doc_set to a silent line answered at once: {early:?}");
        drop((read, write));
        drop(frozen);
        drop(term);
    });
}

#[test]
fn listing_documents() {
    let hc = need_hc!();
    fact(&hc, "Listing documents", |f| {
        let root = Root::new("doclist");
        let core = f.core(&root, "a");
        let c = core.client();
        set(&c, "bg-listed", &json!(1), 0).unwrap();
        // The API has `doc.get` and `doc.set` and no other `doc.` method...
        let schema = String::from_utf8_lossy(&core.hc(&["schema"]).stdout).into_owned();
        let mut methods: Vec<&str> = schema
            .match_indices("doc.")
            .map(|(i, _)| {
                let rest = &schema[i..];
                let end = rest.find(|ch: char| !(ch.is_ascii_lowercase() || ch == '.' || ch == '_')).unwrap_or(rest.len());
                &rest[..end]
            })
            .collect();
        methods.sort();
        methods.dedup();
        assert_eq!(methods, ["doc.get", "doc.set"], "the schema's document methods");
        // ... and the obvious guesses are refused.
        for m in ["doc.list", "doc.ls", "doc.names", "doc.keys", "doc.delete"] {
            let r = within(T, c.call_raw(m, json!({}), &here()));
            assert!(matches!(&r, Err(Error::Rpc(e)) if e.kind == "unknown_method"), "{m}: {r:?}");
        }
    });
}

#[test]
fn machine_rm() {
    let hc = need_hc!();
    fact(&hc, "`machine.rm`", |f| {
        let p = pair(f, "rm", |_| {});
        let bm = Machine::named("b");
        let t1 = within(T, p.client.create(&cat_on(bm.clone()))).unwrap();
        let t2 = within(T, p.client.create(&cat_on(bm.clone()))).unwrap();
        expect(&p.sub, T, "created", |e| matches!(e, Event::Terminal { addr, change: Change::Created(_) } if *addr == t2.addr));
        let out = p.cores.a.hc(&["machine", "rm", "b"]);
        assert!(out.status.success(), "machine rm: {}", String::from_utf8_lossy(&out.stderr));
        for t in [&t1, &t2] {
            expect(&p.sub, T, "a `removed` for each terminal of the machine", |e| matches!(e, Event::Terminal { addr, change: Change::Removed } if *addr == t.addr));
        }
        // The terminals keep running there.
        let direct = p.cores.b.client();
        assert!(within(T, direct.get(&Addr::local(t1.addr.id.clone()))).unwrap().is_live());
    });
}

#[test]
fn terminal_list_and_a_machine_that_does_not_answer() {
    let hc = need_hc!();
    fact(&hc, "`terminal.list` and a machine that doesn't answer", |f| {
        let p = pair(f, "listsilent", |o| o.probe_timeout = None);
        let bm = Machine::named("b");
        let on_b = within(T, p.client.create(&cat_on(bm.clone()))).unwrap();
        let here_t = within(T, p.client.create(&cat())).unwrap();
        let fresh = within(T, p.client.list()).unwrap();
        assert!(fresh.terminals.iter().any(|t| t.addr == on_b.addr), "b's terminal is listed while b answers");

        let frozen = p.cores.b.freeze_guard();
        let start = Instant::now();
        let listing = within(T, p.client.list()).unwrap();
        let took = start.elapsed();
        eprintln!(
            "terminal.list with b stopped: {took:?}, {} terminals, machines {:?}",
            listing.terminals.len(),
            listing.machines.iter().map(|m| (&m.name, &m.link)).collect::<Vec<_>>()
        );
        drop(frozen);
        assert!(took >= Duration::from_millis(2000) && took < Duration::from_secs(8), "about 3 s, took {took:?}");
        let b = listing.machines.iter().find(|m| m.name == "b").expect("b is listed");
        assert_eq!(b.link, Link::Connected, "a machine that doesn't answer is listed as connected");
        assert!(!listing.terminals.iter().any(|t| t.addr.machine == bm), "...without its terminals");
        assert!(listing.terminals.iter().any(|t| t.addr == here_t.addr));
    });
}

/// What a terminal's root and its foreground are, as (root pid, foreground pid, foreground name).
fn roots(c: &Client, a: &Addr) -> Option<(u64, u64, String)> {
    let t = within(T, c.get(a)).ok().filter(|t| t.is_live())?;
    let fg = t.foreground?;
    Some((t.pid?, fg.pid, fg.name))
}

#[test]
fn osc_7577_recovery() {
    let hc = need_hc!();
    fact(&hc, "OSC 7577 recovery", |f| {
        let root = Root::new("resume");
        // Not `Core::new`: its seeded `core.json` has no secret to sign resume tokens with.
        let core = Core::in_dir(root.0.join("a"), &f.hc, "a");
        let c = client_with_runtime_dir(&core);
        // A program that tells hc how to resume it (OSC 7577, signed with the
        // terminal's token; the frame is `crates/harness/src/osc7577.rs`'s)
        // and then becomes `cat`, keeping its pid.
        let script = r#"use Digest::SHA qw(sha256_hex); use MIME::Base64 qw(encode_base64);
my $body = "pid=$$:time=" . time . ":argv=" . join(",", map { encode_base64($_, "") } ("sh", "-c", "echo RESUMED-HERE; exec cat"));
my $mac = sha256_hex("$body:" . $ENV{OSC7577_TOKEN});
$| = 1; print "\e]7577;$body:mac=$mac\a"; exec "cat";"#;
        let with =
            within(T, c.create(&Spec { keep: true, argv: vec![battleground_testkit::tool_str("perl"), "-e".into(), script.into()], size: Some((80, 24)), ..Spec::default() }))
                .unwrap();
        let plain = within(T, c.create(&Spec { keep: true, size: Some((80, 24)), ..Spec::default() })).unwrap();
        // The frame is taken once the program is `cat`, and the 2 s grace is not over.
        until(T, "the resume frame is printed and the program is cat", || roots(&c, &with.addr).is_some_and(|(_, _, n)| n == "cat"));
        std::thread::sleep(Duration::from_millis(500));
        let old: Vec<u64> = [&with, &plain].iter().map(|t| within(T, c.get(&t.addr)).unwrap().pid.expect("pid")).collect();
        // `server stop` parks kept terminals; the next start resumes them.
        restart(&core, c);
        let c = client_with_runtime_dir(&core);

        // Recovery: watch the root and the foreground until the resumed program runs.
        let mut seen: Vec<(u64, u64, String)> = Vec::new();
        let end = Instant::now() + Duration::from_secs(40);
        let resumed = loop {
            assert!(
                Instant::now() < end,
                "never resumed; saw {seen:?}; screen {:?}; argv {:?}",
                within(T, c.read(&with.addr, 30)).unwrap().text,
                within(T, c.get(&with.addr)).unwrap().argv
            );
            if let Some(r) = roots(&c, &with.addr).filter(|r| r.0 != old[0])
                && seen.last() != Some(&r)
            {
                seen.push(r.clone());
                if r.2 == "cat" {
                    break r;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        eprintln!("recovery, as observed (root pid, foreground pid, foreground): {seen:?}");
        assert!(seen.iter().all(|(root, fg, _)| root == fg), "foreground.pid == pid throughout: {seen:?}");
        assert!(seen.iter().all(|(root, _, _)| *root == resumed.0), "the pid changed across the exec: {seen:?}");
        if !seen.iter().any(|(_, _, n)| n == "zsh") {
            eprintln!("note: the launcher's zsh was never seen in the foreground (it exec'd faster than the poll)");
        }
        assert!(seen.iter().all(|(_, _, n)| n == "zsh" || n == "cat"), "hc's launcher is zsh: {seen:?}");
        assert!(within(T, c.read(&with.addr, 50)).unwrap().text.contains("RESUMED-HERE"), "the resume command ran");

        // A plain shell, recovered, shows the terminal's own argv (not hc's launcher).
        let mut shell = None;
        until(Duration::from_secs(40), "the plain terminal is back", || {
            shell = roots(&c, &plain.addr).filter(|(pid, _, _)| *pid != old[1]);
            shell.is_some()
        });
        let (pid, fg_pid, fg) = shell.unwrap();
        assert_eq!((pid, fg.as_str()), (fg_pid, "zsh"), "hc's launcher is a zsh that is the foreground, with foreground.pid == pid");
        let again = within(T, c.get(&plain.addr)).unwrap();
        assert_eq!(again.argv, plain.argv, "a recovered plain shell shows the terminal's own argv");
    });
}

/// A client whose core has a runtime directory of its own (in the core's
/// temp dir, never the user's): without one herdr-core gives its terminals no
/// `OSC7577_TOKEN` ("OSC 7577 resume disabled"), and nothing can be resumed.
/// The isolation of the test kit removes `XDG_RUNTIME_DIR`, for the user's
/// core is found through it.
fn client_with_runtime_dir(core: &Core) -> Client {
    use std::os::unix::fs::DirBuilderExt;
    let run = core.dir.join("run");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&run).unwrap();
    let opts = core.options_with(vec![("XDG_RUNTIME_DIR".into(), Some(run.display().to_string()))]);
    within(Duration::from_secs(20), Client::connect(opts)).expect("connect")
}

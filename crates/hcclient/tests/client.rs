//! The client against real herdr-cores, each isolated (own state, config,
//! session and socket; never the user's core). Remote cases join two cores
//! on this machine with `hc machine add --via`. Skipped when `herdr-core`
//! isn't on PATH.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use battleground_hcclient::*;
use battleground_transport::{Target, Transports};
use futures_lite::future::block_on;
use serde_json::json;

fn hc_bin() -> Option<PathBuf> {
    Transports::new().find("herdr-core")
}

/// `BG_REQUIRE_HC` is on when it is non-empty and not `0`.
fn hc_required(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Says why a test can't run. With `BG_REQUIRE_HC` set to anything but empty or `0` (the dev shell sets `1`) that is a failure, not a skip.
fn skip(why: &str) {
    assert!(!hc_required(std::env::var_os("BG_REQUIRE_HC").as_deref()), "BG_REQUIRE_HC is set, but: {why}");
    eprintln!("skipped: {why}");
}

macro_rules! need_hc {
    () => {
        match hc_bin() {
            Some(b) => b,
            None => {
                skip("herdr-core isn't on PATH");
                return;
            }
        }
    };
}

/// A private temp dir, removed on drop (after the cores in it stop).
struct Root(PathBuf);

impl Root {
    fn new(tag: &str) -> Self {
        // Under /tmp, to keep socket paths short.
        let template = std::ffi::CString::new(format!("/tmp/bghcc-{tag}-XXXXXX")).unwrap();
        let mut buf = template.into_bytes_with_nul();
        // SAFETY: a writable, NUL-terminated template ending in XXXXXX.
        let p = unsafe { libc::mkdtemp(buf.as_mut_ptr().cast()) };
        assert!(!p.is_null(), "mkdtemp: {}", std::io::Error::last_os_error());
        buf.pop();
        Root(PathBuf::from(String::from_utf8(buf).unwrap()))
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = self.0.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One isolated core, named `core-NAME` (so its name is never this
/// machine's host name). Stopped on drop.
struct Core {
    dir: PathBuf,
    hc: PathBuf,
    session: String,
}

impl Core {
    fn new(root: &Root, hc: &Path, tag: &str) -> Self {
        let dir = root.0.join(tag);
        let session = format!("bghcc{tag}");
        // Seed its identity: a name of its own.
        let state = dir.join("state/herdr-core").join(&session);
        std::fs::create_dir_all(&state).unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let id = format!("{:016x}{:016x}", nanos as u64, (std::process::id() as u64) << 8 | tag.len() as u64);
        let name = format!("core-{tag}");
        std::fs::write(state.join("core.json"), json!({"id": id, "name": name}).to_string()).unwrap();
        Core { dir, hc: hc.into(), session }
    }

    fn env(&self) -> Vec<(String, Option<String>)> {
        vec![
            ("XDG_STATE_HOME".into(), Some(self.dir.join("state").display().to_string())),
            ("XDG_CONFIG_HOME".into(), Some(self.dir.join("config").display().to_string())),
            ("HC_SESSION".into(), Some(self.session.clone())),
            ("HC_SOCKET".into(), Some(self.dir.join("hc.sock").display().to_string())),
            ("XDG_RUNTIME_DIR".into(), None),
            ("HC_TERMINAL_SOCKET".into(), None),
            ("HC_TERMINAL_ID".into(), None),
        ]
    }

    fn hc(&self, args: &[&str]) -> std::process::Output {
        let mut c = Command::new(&self.hc);
        c.args(args).stdin(Stdio::null());
        for (k, v) in self.env() {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        c.output().unwrap()
    }

    fn transports(&self) -> Transports {
        Transports { env: self.env(), forward_stderr: false, grace: Duration::from_millis(300), ..Transports::new() }
    }

    fn target(&self) -> Target {
        Target::new("local", &format!("{} connect", self.hc.display()))
    }

    fn options(&self) -> Options {
        Options::new(self.transports(), self.target())
    }

    fn client(&self) -> Client {
        within(Duration::from_secs(20), Client::connect(self.options())).expect("connect")
    }

    /// A `--via` command that runs hc's remote line against this core.
    /// While `down` exists in its dir it refuses; it adds its pid to
    /// `via.pids`, so a test can cut the line.
    fn via(&self, root: &Root, filter: Option<&str>) -> PathBuf {
        let mut exports = String::new();
        for (k, v) in self.env() {
            match v {
                Some(v) => exports.push_str(&format!("export {k}='{v}'\n")),
                None => exports.push_str(&format!("unset {k}\n")),
            }
        }
        let bin = self.hc.parent().unwrap().display();
        let run = match filter {
            Some(f) => format!("sh -c \"$last\" | {f}"),
            None => "exec sh -c \"$last\"".into(),
        };
        let d = self.dir.display();
        root.script(
            &format!("via-{}", self.session),
            &format!(
                "for last; do :; done\n[ -d '{d}' ] || exit 1\n[ -e '{d}/down' ] && {{ echo 'via: down' >&2; exit 1; }}\necho $$ >> '{d}/via.pids'\n{exports}PATH='{bin}':$PATH\n{run}"
            ),
        )
    }

    /// The links the via script started that are still running (hc dials
    /// more than once: `machine.add` checks, then the line itself).
    fn links(&self) -> Vec<i32> {
        let pids = std::fs::read_to_string(self.dir.join("via.pids")).unwrap_or_default();
        pids.lines().filter_map(|l| l.trim().parse::<i32>().ok()).filter(|&pid| is_link(pid)).collect()
    }

    /// Cut the line to this core and keep it down until `up`.
    fn cut(&self) {
        std::fs::write(self.dir.join("down"), "").unwrap();
        let links = self.links();
        assert!(!links.is_empty(), "no link to cut");
        for pid in links {
            // SAFETY: a plain kill of a link process this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }

    /// Freeze the line (a network gone quiet): stop the links, which hc
    /// can't tell from a slow line. Thawed when the guard goes.
    fn freeze(&self) -> Frozen {
        let links = self.links();
        assert!(!links.is_empty(), "no link to freeze");
        for &pid in &links {
            // SAFETY: stops a link process this test's script started.
            unsafe { libc::kill(pid, libc::SIGSTOP) };
        }
        Frozen(links)
    }

    fn up(&self) {
        let _ = std::fs::remove_file(self.dir.join("down"));
    }
}

/// Still a link (the via script execs into `herdr-core connect`), not a
/// reused pid.
fn is_link(pid: i32) -> bool {
    let out = Command::new("/bin/ps").args(["-o", "command=", "-p", &pid.to_string()]).output().unwrap();
    let cmd = String::from_utf8_lossy(&out.stdout);
    cmd.contains("herdr-core") && cmd.contains("connect")
}

/// Stopped links, continued on drop (a panicking test must not leave them
/// stopped).
struct Frozen(Vec<i32>);

impl Drop for Frozen {
    fn drop(&mut self) {
        for &pid in &self.0 {
            if is_link(pid) {
                // SAFETY: continues a link process this test stopped.
                unsafe { libc::kill(pid, libc::SIGCONT) };
            }
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        // A core that added this one would dial it again, and `connect`
        // starts a stopped core: refuse those dials first.
        let _ = std::fs::write(self.dir.join("down"), "");
        let _ = self.hc(&["server", "stop"]);
    }
}

/// `f`, or a panic after `d`.
fn within<T>(d: Duration, f: impl Future<Output = T>) -> T {
    block_on(futures_lite::future::or(async { Some(f.await) }, async {
        async_io::Timer::after(d).await;
        None
    }))
    .unwrap_or_else(|| panic!("timed out after {d:?}"))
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

/// Output until `needle` shows up in the data; returns everything that
/// wasn't data, in order.
fn output_until(t: &Terminal, needle: &str, d: Duration) -> (String, Vec<Output>) {
    let until = Instant::now() + d;
    let (mut text, mut other) = (String::new(), Vec::new());
    while !text.contains(needle) {
        let left = until.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "never saw {needle:?}; got {text:?} and {other:?}");
        let o = block_on(futures_lite::future::or(async { t.recv().await }, async {
            async_io::Timer::after(left).await;
            None
        }));
        match o {
            Some(Output::Data(b)) => text.push_str(&String::from_utf8_lossy(&b)),
            Some(Output::Resize { .. }) => {}
            Some(o) => other.push(o),
            None => panic!("stream ended before {needle:?}; got {text:?} and {other:?}"),
        }
    }
    (text, other)
}

/// The next non-data output.
fn next_signal(t: &Terminal, d: Duration) -> Output {
    let until = Instant::now() + d;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no signal on the stream");
        let o = block_on(futures_lite::future::or(async { t.recv().await }, async {
            async_io::Timer::after(left).await;
            None
        }));
        match o {
            // Size notes come whenever hc repaints at a size: not what
            // these tests wait for.
            Some(Output::Data(_) | Output::Resize { .. }) => {}
            Some(o) => return o,
            None => panic!("stream ended"),
        }
    }
}

fn until(d: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + d;
    while !f() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

const T: Duration = Duration::from_secs(15);

fn cat_on(machine: Machine, size: (u16, u16)) -> Spec {
    Spec { machine, argv: vec!["sh".into(), "-c".into(), "printf 'ready-%s\\n' mark; exec cat".into()], size: Some(size), ..Spec::default() }
}

#[test]
fn sessions_on_the_local_core() {
    let hc = need_hc!();
    let root = Root::new("sess");
    let a = Core::new(&root, &hc, "a");
    let client = a.client();

    // The core's own name, not this machine's host name.
    assert_eq!(client.core().unwrap().name, "core-a");
    assert_eq!(client.host_name(&Machine::Local).as_deref(), Some("core-a"));
    assert_eq!(client.core().unwrap().version, "0.1.23");

    let sub = within(T, client.subscribe(Filter::all())).unwrap();
    expect(&sub, T, "start", |e| matches!(e, Event::Resync { why: Resync::Start, .. }));

    let mut spec = cat_on(Machine::Local, (80, 24));
    spec.labels.insert("bg.name".into(), "first".into());
    let info = within(T, client.create(&spec)).unwrap();
    assert_eq!((info.cols, info.rows, info.addr.machine.clone()), (80, 24, Machine::Local));
    assert_eq!(info.labels.get("bg.name").map(String::as_str), Some("first"));
    let addr = info.addr.clone();
    expect(&sub, T, "created", |e| matches!(e, Event::Terminal { addr: a, change: Change::Created(_) } if *a == addr));

    // Screen restore: the line printed before we attached is in the first paint.
    until(T, "printed", || within(T, client.read(&addr, 0)).unwrap().text.contains("ready-mark"));
    let term = within(T, client.attach(&addr, 90, 28)).unwrap();
    assert_eq!(term.addr(), &addr);
    output_until(&term, "ready-mark", T);

    term.input(b"hello-input\r").unwrap();
    output_until(&term, "hello-input", T);

    term.resize(100, 30).unwrap();
    expect(&sub, T, "size", |e| matches!(e, Event::Terminal { change: Change::Size { cols: 100, rows: 30 }, .. }));
    let got = within(T, client.get(&addr)).unwrap();
    assert_eq!((got.cols, got.rows), (100, 30));

    let labels = within(T, client.label(&addr, &BTreeMap::from([("k".to_string(), "v".to_string())]))).unwrap();
    assert_eq!(labels.get("k").map(String::as_str), Some("v"));
    expect(&sub, T, "labels", |e| matches!(e, Event::Terminal { change: Change::Labels(l), .. } if l.get("k").is_some_and(|v| v == "v")));

    let listing = within(T, client.list()).unwrap();
    assert!(listing.terminals.iter().any(|t| t.addr == addr && t.is_live()));

    within(T, client.kill(&addr)).unwrap();
    let Output::Ended(exit) = next_signal(&term, T) else { panic!("not ended") };
    assert_eq!(exit.reason.as_deref(), Some("killed"));
    assert!(within(T, term.recv()).is_none());
    assert_eq!(term.input(b"x"), Err(Error::Ended { addr: addr.clone() }));
    expect(&sub, T, "finished", |e| matches!(e, Event::Terminal { change: Change::Finished(x), .. } if x.reason.as_deref() == Some("killed")));

    within(T, client.remove(&addr)).unwrap();
    expect(&sub, T, "removed", |e| matches!(e, Event::Terminal { addr: a, change: Change::Removed } if *a == addr));
    assert!(matches!(within(T, client.get(&Addr::local("t99"))), Err(Error::NotFound { .. })));

    // An exit code, and a stream that ends on its own.
    let info = within(T, client.create(&Spec { argv: vec!["sh".into(), "-c".into(), "read x; exit 7".into()], size: Some((80, 24)), ..Spec::default() })).unwrap();
    let t2 = within(T, client.attach(&info.addr, 80, 24)).unwrap();
    t2.input(b"go\r").unwrap();
    let Output::Ended(exit) = next_signal(&t2, T) else { panic!("not ended") };
    assert_eq!((exit.exit_code, exit.reason.as_deref()), (Some(7), Some("exited")));
    drop((t2, term, sub));
    client.close();
}

#[test]
fn documents_on_the_local_core() {
    let hc = need_hc!();
    let root = Root::new("docs");
    let a = Core::new(&root, &hc, "a");
    let client = a.client();
    let here = Machine::Local;

    let d = within(T, client.doc_get(&here, "bg-test")).unwrap();
    assert_eq!((d.version, d.value.clone()), (0, serde_json::Value::Null));

    let sub = within(T, client.subscribe(Filter::docs(["bg-*"]))).unwrap();
    let Event::Resync { why: Resync::Start, terminals } = expect(&sub, T, "start", |_| true) else { panic!() };
    assert!(terminals.is_empty());

    assert_eq!(within(T, client.doc_set(&here, "bg-test", &json!({"a": 1}), 0)).unwrap(), 1);
    expect(&sub, T, "doc", |e| *e == Event::Doc { machine: Machine::Local, name: "bg-test".into(), version: 1 });

    match within(T, client.doc_set(&here, "bg-test", &json!({"a": 2}), 0)) {
        Err(Error::Conflict { machine, name, .. }) => {
            assert_eq!((machine, name.as_str()), (Machine::Local, "bg-test"))
        }
        other => panic!("{other:?}"),
    }
    let d = within(T, client.doc_get(&here, "bg-test")).unwrap();
    assert_eq!((d.version, d.value), (1, json!({"a": 1})));

    // Outside the filter: not heard.
    within(T, client.doc_set(&here, "other", &json!(1), 0)).unwrap();
    within(T, client.doc_set(&here, "bg-two", &json!(1), 0)).unwrap();
    let e = expect(&sub, T, "next doc", |e| matches!(e, Event::Doc { .. }));
    assert_eq!(e, Event::Doc { machine: Machine::Local, name: "bg-two".into(), version: 1 });
}

#[test]
fn a_machine_through_the_local_core() {
    let hc = need_hc!();
    let root = Root::new("remote");
    let b = Core::new(&root, &hc, "b");
    let a = Core::new(&root, &hc, "a");
    let via = b.via(&root, None);
    let client = a.client();
    let sub = within(T, client.subscribe(Filter::all())).unwrap();
    let docs = within(T, client.subscribe(Filter::docs(["bg-*"]))).unwrap();
    expect(&docs, T, "docs start", |e| matches!(e, Event::Resync { why: Resync::Start, .. }));

    // Added once; idempotent after.
    let reach = Reach::Via(via.display().to_string());
    let added = within(Duration::from_secs(30), client.ensure_machine("b", &reach, None)).unwrap();
    assert!(matches!(added, Ensured::Added(_)), "{added:?}");
    let again = within(T, client.ensure_machine("b", &reach, None)).unwrap();
    assert!(matches!(again, Ensured::Existing(_)), "{again:?}");
    // The same core under another name.
    assert!(matches!(within(Duration::from_secs(30), client.ensure_machine("b2", &reach, None)), Err(Error::AlreadyAdded { .. })));
    expect(&sub, T, "b connected", |e| matches!(e, Event::Machine { name, after: Some(m) } if name == "b" && m.link == Link::Connected));
    let m = client.machine("b").unwrap();
    assert_eq!((m.version.as_str(), &m.compat, m.host.as_str()), ("0.1.23", &Compat::Ok, "core-b"));
    // Its own name, not this machine's (and not the local core's).
    assert_eq!(client.host_name(&Machine::named("b")).as_deref(), Some("core-b"));
    assert_eq!(client.host_name(&Machine::Local).as_deref(), Some("core-a"));

    // Sessions on b.
    let bm = Machine::named("b");
    let info = within(T, client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    assert_eq!(info.addr.machine, bm);
    let addr = info.addr.clone();
    assert_eq!(addr.to_string(), format!("b/{}", addr.id));
    let term = within(T, client.attach(&addr, 80, 24)).unwrap();
    output_until(&term, "ready-mark", T);
    term.input(b"one-b\r").unwrap();
    output_until(&term, "one-b", T);
    term.resize(101, 31).unwrap();
    until(T, "resized on b", || {
        let g = within(T, client.get(&addr)).unwrap();
        (g.cols, g.rows) == (101, 31)
    });
    let labels = within(T, client.label(&addr, &BTreeMap::from([("on".to_string(), "b".to_string())]))).unwrap();
    assert_eq!(labels.get("on").map(String::as_str), Some("b"));

    // Documents on b: separate from the local one of the same name.
    assert_eq!(within(T, client.doc_set(&bm, "bg-cards", &json!(["b"]), 0)).unwrap(), 1);
    expect(&sub, T, "doc on b", |e| *e == Event::Doc { machine: bm.clone(), name: "bg-cards".into(), version: 1 });
    assert_eq!(within(T, client.doc_get(&Machine::Local, "bg-cards")).unwrap().version, 0);
    match within(T, client.doc_set(&bm, "bg-cards", &json!(["stale"]), 0)) {
        Err(Error::Conflict { machine, .. }) => assert_eq!(machine, bm),
        other => panic!("{other:?}"),
    }

    // The line drops.
    let cut = Instant::now();
    b.cut();
    expect(&sub, Duration::from_secs(5), "b unreachable", |e| matches!(e, Event::Machine { name, after: Some(m) } if name == "b" && matches!(m.link, Link::Unreachable { .. })));
    let noticed = cut.elapsed();
    eprintln!("drop noticed after {noticed:?}");
    assert!(noticed < Duration::from_secs(4), "{noticed:?}");
    assert!(matches!(next_signal(&term, T), Output::LinkLost { .. }));
    // Input is refused, not swallowed.
    assert!(matches!(term.input(b"lost-keys\r"), Err(Error::MachineUnreachable { machine, .. }) if machine == "b"));
    assert!(matches!(within(T, client.doc_get(&bm, "bg-cards")), Err(Error::MachineUnreachable { .. })));

    // b takes a write while the line is down (a client of its own).
    let direct = b.client();
    assert_eq!(within(T, direct.doc_set(&Machine::Local, "bg-cards", &json!(["during"]), 1)).unwrap(), 2);
    drop(direct);

    // The line returns (hc redials by itself).
    b.up();
    // Both, in either order: hc's `missed` comes as soon as it has redialled,
    // the machine event at the next poll. The write made meanwhile isn't
    // replayed: the resync says re-read.
    let (mut back, mut missed) = (false, false);
    expect(&sub, Duration::from_secs(20), "b back and missed", |e| {
        match e {
            Event::Machine { name, after: Some(m) } if name == "b" && m.link == Link::Connected => back = true,
            Event::Resync { why: Resync::Missed, .. } => missed = true,
            Event::Doc { machine, .. } if *machine == bm => panic!("a replayed doc event: {e:?}"),
            _ => {}
        }
        back && missed
    });
    assert_eq!(next_signal(&term, T), Output::LinkBack);
    // A documents-only subscription is told too.
    expect(&docs, T, "docs missed", |e| matches!(e, Event::Resync { why: Resync::Missed, .. }));
    assert_eq!(within(T, client.doc_get(&bm, "bg-cards")).unwrap().value, json!(["during"]));
    // The same stream works again.
    term.input(b"two-b\r").unwrap();
    let (text, _) = output_until(&term, "two-b", T);
    assert!(!text.contains("lost-keys"));

    within(T, client.kill(&addr)).unwrap();
    assert!(matches!(next_signal(&term, T), Output::Ended(_)));
    expect(&sub, T, "finished on b", |e| matches!(e, Event::Terminal { addr: a, change: Change::Finished(_) } if *a == addr));
    drop(term);

    // Again with nothing attached, so no banner: the poll alone notices.
    let cut = Instant::now();
    b.cut();
    expect(
        &sub,
        Duration::from_secs(5),
        "b unreachable (poll)",
        |e| matches!(e, Event::Machine { name, after: Some(m) } if name == "b" && matches!(m.link, Link::Unreachable { .. })),
    );
    let noticed = cut.elapsed();
    eprintln!("drop noticed by the poll after {noticed:?}");
    assert!(noticed < Duration::from_secs(4), "{noticed:?}");
    b.up();
    expect(&sub, Duration::from_secs(20), "b back again", |e| matches!(e, Event::Machine { name, after: Some(m) } if name == "b" && m.link == Link::Connected));
    drop(sub);
    client.close();
}

#[test]
fn a_machine_too_old_is_refused() {
    let hc = need_hc!();
    let root = Root::new("old");
    // Declared first, so it stops last: a stopped first can't dial it again.
    let c = Core::new(&root, &hc, "c");
    let a = Core::new(&root, &hc, "a");
    // c's hello says 0.1.5.
    let via = c.via(&root, Some(r#"awk '{gsub(/"version":"0\.1\.23"/, "\"version\":\"0.1.5\""); print; fflush()}'"#));
    let client = a.client();
    let ensured = within(Duration::from_secs(30), client.ensure_machine("c", &Reach::Via(via.display().to_string()), None)).unwrap();
    assert_eq!(ensured.machine().version, "0.1.5");
    let m = within(T, client.machines()).unwrap().into_iter().find(|m| m.name == "c").unwrap();
    assert_eq!(m.compat, Compat::TooOld { minimum: MIN_VERSION });
    assert!(!m.usable());
    let cm = Machine::named("c");
    assert!(matches!(within(T, client.create(&cat_on(cm.clone(), (80, 24)))), Err(Error::MachineTooOld { version, .. }) if version == "0.1.5"));
    assert!(matches!(within(T, client.doc_get(&cm, "bg-cards")), Err(Error::MachineTooOld { .. })));
    assert!(matches!(within(T, client.attach(&Addr::on(cm, "t1"), 80, 24)), Err(Error::MachineTooOld { .. })));

    // The same check for the local core.
    let mut opts = a.options();
    opts.min_version = Version(0, 2, 0);
    assert!(matches!(within(T, Client::connect(opts)), Err(Error::CoreTooOld { version, .. }) if version == "0.1.23"));
}

#[test]
fn reconnects_after_the_local_connection_is_killed() {
    let hc = need_hc!();
    let root = Root::new("reconn");
    let a = Core::new(&root, &hc, "a");
    // A dialer that can be held down, so "while disconnected" is testable.
    let allow = Arc::new(AtomicBool::new(true));
    let (transports, target, gate) = (a.transports(), a.target(), allow.clone());
    let mut opts = Options::with_dialer(Arc::new(move || {
        if !gate.load(Ordering::SeqCst) {
            return Err(battleground_transport::Error::Spawn(std::io::Error::other("test: held down")));
        }
        transports.connect(&target)
    }));
    opts.backoff.first = Duration::from_millis(50);
    let client = within(T, Client::connect(opts)).unwrap();
    let sub = within(T, client.subscribe(Filter::all())).unwrap();
    expect(&sub, T, "start", |e| matches!(e, Event::Resync { why: Resync::Start, .. }));
    let info = within(T, client.create(&cat_on(Machine::Local, (80, 24)))).unwrap();
    let term = within(T, client.attach(&info.addr, 91, 27)).unwrap();
    output_until(&term, "ready-mark", T);
    term.input(b"before\r").unwrap();
    output_until(&term, "before", T);

    // A call in flight when the connection dies: `terminal.wait` on cat
    // (which never reports a status) waits until it exits.
    let mut waiting = Box::pin(client.call_raw("terminal.wait", json!({"terminal": info.addr.to_string()}), &Machine::Local));
    assert!(block_on(futures_lite::future::poll_once(&mut waiting)).is_none());

    let pid = client.connection().unwrap().pid;
    allow.store(false, Ordering::SeqCst);
    // SAFETY: kill the `hc connect` this client started.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    expect(&sub, T, "disconnected", |e| matches!(e, Event::Disconnected { .. }));
    assert_eq!(within(T, waiting), Err(Error::ConnectionLost));
    assert!(!client.is_connected());
    assert_eq!(term.input(b"x"), Err(Error::NotConnected));
    assert_eq!(within(T, client.doc_get(&Machine::Local, "x")), Err(Error::NotConnected));
    // Its size is still what we gave it, for the reattach.
    term.resize(92, 26).unwrap();

    allow.store(true, Ordering::SeqCst);
    assert!(within(T, client.wait_connected(T)));
    assert_ne!(client.connection().unwrap().pid, pid);
    expect(&sub, T, "reconnected", |e| matches!(e, Event::Resync { why: Resync::Reconnected, terminals } if terminals.iter().any(|t| t.addr == info.addr)));
    assert_eq!(next_signal(&term, T), Output::Restored);
    // A fresh first paint with the screen.
    output_until(&term, "before", T);
    until(T, "size kept", || {
        let g = within(T, client.get(&info.addr)).unwrap();
        (g.cols, g.rows) == (92, 26)
    });
    term.input(b"after\r").unwrap();
    output_until(&term, "after", T);
    // Events flow on the new subscription.
    within(T, client.doc_set(&Machine::Local, "bg-after", &json!(1), 0)).unwrap();
    expect(&sub, T, "doc after reconnect", |e| matches!(e, Event::Doc { name, .. } if name == "bg-after"));
}

#[test]
fn hello_has_its_own_timeout() {
    let root = Root::new("hello");
    let silent = root.script("silent", "exec sleep 30");
    let junk = root.script("junk", "echo 'not json'; exec sleep 30");
    let t = Transports { forward_stderr: false, grace: Duration::from_millis(200), ..Transports::new() };
    let target = |p: &Path| Target::new("x", &p.display().to_string());

    let mut opts = Options::new(t.clone(), target(&silent));
    opts.hello_timeout = Duration::from_millis(300);
    let started = Instant::now();
    assert_eq!(within(T, Client::connect(opts)).err(), Some(Error::HelloTimeout(Duration::from_millis(300))));
    assert!(started.elapsed() < Duration::from_secs(3));

    assert!(matches!(within(T, Client::connect(Options::new(t.clone(), target(&junk)))), Err(Error::Handshake(_))));
    let missing = within(T, Client::connect(Options::new(t, target(Path::new("/nonexistent/hc"))))).err().unwrap();
    assert!(matches!(missing, Error::Transport { permanent: true, .. }), "{missing:?}");
}

/// Two joined cores: `a` (the client's) and `b`, added as machine `b`.
struct Pair {
    // Fields drop in order: the client first, then a, then b (a stopped
    // first can't dial b again).
    client: Client,
    sub: Subscription,
    a: Core,
    b: Core,
    _root: Root,
}

/// `filter`: a command b's output to a passes through (see [`Core::via`]).
fn pair(tag: &str, hc: &Path, filter: Option<&str>, tune: impl FnOnce(&mut Options)) -> Pair {
    let root = Root::new(tag);
    let b = Core::new(&root, hc, "b");
    let a = Core::new(&root, hc, "a");
    let via = b.via(&root, filter);
    let mut opts = a.options();
    tune(&mut opts);
    let client = within(Duration::from_secs(20), Client::connect(opts)).expect("connect");
    let sub = within(T, client.subscribe(Filter::all())).unwrap();
    within(Duration::from_secs(30), client.ensure_machine("b", &Reach::Via(via.display().to_string()), None)).unwrap();
    until(T, "b connected", || client.machine("b").is_some_and(|m| m.usable()));
    Pair { client, sub, a, b, _root: root }
}

fn machine_down(e: &Event, name: &str) -> bool {
    matches!(e, Event::Machine { name: n, after: Some(m) } if n == name && !m.link.is_connected())
}

/// Read `sub` up to an event that `f` accepts; returns what came before.
fn events_until(sub: &Subscription, what: &str, mut f: impl FnMut(&Event) -> bool) -> Vec<Event> {
    let mut before = Vec::new();
    expect(sub, T, what, |e| {
        if f(e) {
            return true;
        }
        before.push(e.clone());
        false
    });
    before
}

/// B2: the banner text printed by a program is only a reason to poll. No
/// machine state changes, input to the machine's other terminals goes on,
/// and printing it nonstop costs at most one extra poll per 100 ms.
#[test]
fn a_forged_banner_changes_nothing() {
    let hc = need_hc!();
    let p = pair("banner", &hc, None, |_| {});
    let bm = Machine::named("b");
    let t1 = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let t2 = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let one = within(T, p.client.attach(&t1.addr, 80, 24)).unwrap();
    let two = within(T, p.client.attach(&t2.addr, 80, 24)).unwrap();
    output_until(&one, "ready-mark", T);
    output_until(&two, "ready-mark", T);

    // cat echoes it: the bytes the client sees are exactly hc's banner.
    one.input(b"\r[line to b lost; reconnecting...]\r").unwrap();
    output_until(&one, "lost; reconnecting...]", T);
    // The other terminal on b still takes input.
    two.input(b"still-here\r").unwrap();
    output_until(&two, "still-here", T);
    // Nothing about b before a marker written after the banner arrived.
    within(T, p.client.doc_set(&Machine::Local, "bg-sync", &json!(1), 0)).unwrap();
    let before = events_until(&p.sub, "sync", |e| matches!(e, Event::Doc { name, .. } if name == "bg-sync"));
    assert!(!before.iter().any(|e| machine_down(e, "b")), "{before:?}");
    while let Some(o) = one.try_recv() {
        assert!(!matches!(o, Output::LinkLost { .. }), "a forged banner gated the stream");
    }
    assert!(p.client.machine("b").unwrap().usable());

    // Printed nonstop: polls stay paced.
    let t3 = within(
        T,
        p.client.create(&Spec {
            machine: bm.clone(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                "i=0; while [ $i -lt 100 ]; do echo '[line to b lost; reconnecting...]'; sleep 0.01; i=$((i+1)); done; echo banners-done; exec cat".into(),
            ],
            size: Some((80, 24)),
            ..Spec::default()
        }),
    )
    .unwrap();
    let three = within(T, p.client.attach(&t3.addr, 80, 24)).unwrap();
    let (polls, started) = (p.client.stats().polls, Instant::now());
    output_until(&three, "banners-done", T);
    let (polls, took) = (p.client.stats().polls - polls, started.elapsed());
    // One per 100 ms at most, plus the regular ones, plus slack for the edges.
    let most = (took.as_millis() / 100 + took.as_millis() / 500 + 3) as u64;
    eprintln!("{polls} polls in {took:?} (at most {most})");
    assert!(polls <= most, "{polls} polls in {took:?}");
    assert!(p.client.machine("b").unwrap().usable());
    two.input(b"after-banners\r").unwrap();
    output_until(&two, "after-banners", T);
}

/// B3: a dropped `attach()` or `subscribe()` future leaves no viewer on hc
/// and nothing in the client, also after a reconnect.
#[test]
fn cancelled_calls_leave_nothing_behind() {
    let hc = need_hc!();
    let root = Root::new("cancel");
    let a = Core::new(&root, &hc, "a");
    let mut opts = a.options();
    opts.backoff.first = Duration::from_millis(50);
    let client = within(T, Client::connect(opts)).unwrap();
    let info = within(T, client.create(&cat_on(Machine::Local, (80, 24)))).unwrap();
    let addr = info.addr.clone();
    let idle = client.stats();

    // Each sent, then dropped before its reply.
    for _ in 0..3 {
        let mut f = Box::pin(client.attach(&addr, 50, 10));
        assert!(block_on(futures_lite::future::poll_once(&mut f)).is_none());
        drop(f);
        let mut f = Box::pin(client.subscribe(Filter::all()));
        assert!(block_on(futures_lite::future::poll_once(&mut f)).is_none());
        drop(f);
    }
    until(T, "replies in", || client.stats().pending == 0);
    let s = client.stats();
    assert_eq!((s.terminals, s.subscriptions, s.routes), (idle.terminals, idle.subscriptions, idle.routes), "{s:?}");

    // A real viewer resizes it; when it goes, no hidden viewer pulls it back.
    let term = within(T, client.attach(&addr, 90, 30)).unwrap();
    output_until(&term, "ready-mark", T);
    drop(term);
    until(T, "detached", || client.stats().routes == idle.routes);
    // (hc goes back to its own default size with no viewer left.)
    let g = within(T, client.get(&addr)).unwrap();
    assert_ne!((g.cols, g.rows), (50, 10), "a cancelled attach is still a viewer");

    // And a reconnect attaches nothing again.
    let pid = client.connection().unwrap().pid;
    // SAFETY: kill the `hc connect` this client started.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    until(T, "reconnected", || client.connection().is_some_and(|c| c.pid != pid));
    let polls = client.stats().polls;
    until(T, "two rounds", || client.stats().polls >= polls + 2);
    let s = client.stats();
    assert_eq!((s.terminals, s.subscriptions, s.routes), (idle.terminals, idle.subscriptions, idle.routes), "{s:?}");
    let g = within(T, client.get(&addr)).unwrap();
    assert_ne!((g.cols, g.rows), (50, 10), "a cancelled attach was attached again");
}

/// B4: a subscriber that doesn't read holds at most hc's window of events;
/// once it reads, the rest flows (or hc says it missed some).
#[test]
fn a_slow_subscriber_stays_bounded() {
    let hc = need_hc!();
    let root = Root::new("slow");
    let a = Core::new(&root, &hc, "a");
    let client = a.client();
    let sub = within(T, client.subscribe(Filter::all())).unwrap();
    expect(&sub, T, "start", |e| matches!(e, Event::Resync { why: Resync::Start, .. }));

    // Some 50 000 title changes, which hc turns into many thousands of
    // events: megabytes, far over the 256 KiB window.
    let program = r#"BEGIN { for (i = 0; i < 50000; i++) { printf "\033]0;title-%d\007", i; fflush() }; print "titles-done"; system("exec cat") }"#;
    let info = within(T, client.create(&Spec { argv: vec!["awk".into(), program.into()], size: Some((80, 24)), ..Spec::default() })).unwrap();
    until(T, "titles printed", || within(T, client.read(&info.addr, 0)).unwrap().text.contains("titles-done"));
    // A title event is ~110 bytes; the window holds ~2400 of them. Give the
    // events time to arrive: the old client would have queued them all.
    let end = Instant::now() + Duration::from_secs(2);
    let mut most = 0;
    while Instant::now() < end {
        most = most.max(sub.queued());
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!("at most {most} events queued");
    assert!(most > 100, "no events arrived: {most}");
    assert!(most <= 3500, "{most} events queued: the window doesn't bound it");

    // Reading lets the rest through, up to a label set after them.
    within(T, client.label(&info.addr, &BTreeMap::from([("done".to_string(), "1".to_string())]))).unwrap();
    let mut titles = 0;
    expect(&sub, Duration::from_secs(30), "the label after the titles", |e| match e {
        Event::Terminal { change: Change::Title(_), .. } => {
            titles += 1;
            false
        }
        Event::Terminal { change: Change::Labels(l), .. } => l.contains_key("done"),
        Event::Resync { why: Resync::Missed, terminals } => terminals.iter().any(|t| t.labels.contains_key("done")),
        _ => false,
    });
    eprintln!("{titles} title events read");
    assert!(titles > most, "{titles} titles read, {most} queued at most");
}

/// N1, R1, B5 and R2: a line that goes silent (frozen, not cut) with only
/// keystrokes out is noticed by the probe, as silent (not hc's
/// "unreachable"); a write sent then still goes (hc calls b connected), so
/// when the line is cut it fails "may have happened".
#[test]
fn a_silent_line_is_noticed() {
    let hc = need_hc!();
    let p = pair("silent", &hc, None, |o| o.probe_timeout = Some(Duration::from_millis(1500)));
    let bm = Machine::named("b");
    let info = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let term = within(T, p.client.attach(&info.addr, 80, 24)).unwrap();
    output_until(&term, "ready-mark", T);
    term.input(b"one\r").unwrap();
    output_until(&term, "one", T);

    let frozen = p.b.freeze();
    let froze = Instant::now();
    term.input(b"typed-into-the-void\r").unwrap();
    // Within T (15 s): well before the 30 s a call out would allow.
    expect(&p.sub, T, "b silent", |e| machine_down(e, "b"));
    eprintln!("silence noticed after {:?}", froze.elapsed());
    // hc itself still calls it connected; the client's probe says otherwise.
    assert!(matches!(p.client.machine("b").unwrap().link, Link::Silent { for_ms } if for_ms >= 1500));
    let lost = next_signal(&term, T);
    assert!(matches!(lost, Output::LinkLost { maybe_lost } if maybe_lost >= b"typed-into-the-void\r".len()), "{lost:?}");
    assert!(matches!(term.input(b"x"), Err(Error::MachineSilent { ref machine, .. }) if machine == "b"));

    // A write goes out: hc forwards it into the frozen line.
    let value = json!("v");
    let mut write = Box::pin(p.client.doc_set(&bm, "bg-x", &value, 0));
    assert!(block_on(futures_lite::future::poll_once(&mut write)).is_none());
    // The line is cut while the write is out: it may have happened.
    p.b.cut();
    drop(frozen);
    match within(T, write) {
        Err(e @ Error::LineLost { .. }) => assert!(e.may_have_happened()),
        other => panic!("{other:?}"),
    }
    p.b.up();
    expect(&p.sub, Duration::from_secs(20), "b back", |e| matches!(e, Event::Machine { name, after: Some(m) } if name == "b" && m.usable()));
    assert_eq!(next_signal(&term, T), Output::LinkBack);
    term.input(b"two\r").unwrap();
    output_until(&term, "two", T);
    // Not marked silent again: probes are answered.
    assert!(p.client.machine("b").unwrap().usable());
    drop(p.a);
}

/// Typing into `term` every 100 ms until `deadline`, while `calls` keeps
/// calls about b coming and going, from `froze`. Returns when b was shown
/// silent (`None`: never), and panics on a `LinkBack` or b shown usable.
fn frozen_with_calls(
    p: &Pair,
    term: &Terminal,
    froze: Instant,
    deadline: Duration,
    watch: Duration,
    calls: impl FnOnce(Client, Arc<AtomicBool>) + Send + 'static,
) -> Option<Duration> {
    let stop = Arc::new(AtomicBool::new(false));
    let caller = {
        let (client, stop) = (p.client.clone(), stop.clone());
        std::thread::spawn(move || calls(client, stop))
    };
    let mut silent_at = None;
    while froze.elapsed() < watch && (silent_at.is_some() || froze.elapsed() < deadline) {
        let _ = term.input(b"k");
        let link = p.client.machine("b").unwrap().link;
        if silent_at.is_none() && matches!(link, Link::Silent { .. }) {
            silent_at = Some(froze.elapsed());
        }
        if silent_at.is_some() {
            assert!(!link.is_connected(), "b shown {link:?} at {:?} while frozen", froze.elapsed());
        }
        while let Some(o) = term.try_recv() {
            assert!(!matches!(o, Output::LinkBack), "LinkBack at {:?} while frozen", froze.elapsed());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, Ordering::SeqCst);
    caller.join().unwrap();
    silent_at
}

/// R1-a: a retry loop about a frozen machine, whose attempts give up after
/// 1 s and go again, doesn't hold the verdict off for ever: the cap counts
/// from the last thing heard. With a 3 s cap (hidden option);
/// `the_cap_lands_before_hcs_own_timeout` runs the defaults.
#[test]
fn calls_that_come_and_go_dont_hide_a_frozen_line() {
    let hc = need_hc!();
    let (probe, cap) = (Duration::from_millis(1500), Duration::from_secs(3));
    let p = pair("churn", &hc, None, |o| {
        o.probe_timeout = Some(probe);
        o.busy_cap = cap;
    });
    let bm = Machine::named("b");
    let info = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let term = within(T, p.client.attach(&info.addr, 80, 24)).unwrap();
    output_until(&term, "ready-mark", T);

    let frozen = p.b.freeze();
    let froze = Instant::now();
    // Each attempt gives up after 1 s, well inside the cap, and goes again.
    let silent_at = frozen_with_calls(&p, &term, froze, cap + probe + Duration::from_secs(8), Duration::from_secs(15), move |client, stop| {
        let b = Machine::named("b");
        while !stop.load(Ordering::SeqCst) {
            let get = client.doc_get(&b, "bg-x");
            let _ = block_on(futures_lite::future::or(async { Some(get.await) }, async {
                async_io::Timer::after(Duration::from_secs(1)).await;
                None
            }));
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    eprintln!("silent after {silent_at:?}");
    assert!(silent_at.is_some(), "b never shown silent");
    drop(frozen);
    drop(p.a);
}

/// B1: calls about a frozen machine that the local core answers itself
/// (`server.status` "on b", an unknown method "on b") are not heard from
/// it, nor traffic on its line: b is shown silent as with nothing out.
#[test]
fn local_answers_dont_hide_a_frozen_line() {
    let hc = need_hc!();
    let probe = Duration::from_millis(1500);
    let p = pair("local", &hc, None, |o| o.probe_timeout = Some(probe));
    let bm = Machine::named("b");
    let info = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let term = within(T, p.client.attach(&info.addr, 80, 24)).unwrap();
    output_until(&term, "ready-mark", T);

    let addr = info.addr.to_string();
    let frozen = p.b.freeze();
    let froze = Instant::now();
    // Silent within probe + poll + slack, well before the 20 s cap.
    let silent_at = frozen_with_calls(&p, &term, froze, probe + Duration::from_secs(3), Duration::from_secs(8), move |client, stop| {
        let b = Machine::named("b");
        while !stop.load(Ordering::SeqCst) {
            let status = within(T, client.call_raw("server.status", json!({"on": "b"}), &b));
            assert!(status.is_ok(), "{status:?}");
            let unknown = within(T, client.call_raw("nonsense.method", json!({"on": "b"}), &b));
            assert!(matches!(unknown, Err(Error::Rpc(ref e)) if e.kind == "unknown_method"), "{unknown:?}");
            // Listed as forwarded, but the local core rejects bad base64 itself.
            let put = within(T, client.call_raw("terminal.put", json!({"terminal": addr, "name": "f", "data": "!!!"}), &b));
            assert!(matches!(put, Err(Error::Rpc(ref e)) if e.kind == "invalid_params"), "{put:?}");
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    eprintln!("silent after {silent_at:?}");
    assert!(silent_at.is_some(), "b never shown silent");
    drop(frozen);
    drop(p.a);
}

/// R1-a with the defaults (probe 5 s, cap 20 s) and a plain retry loop: b
/// is shown silent before hc's own 30 s call timeout, and stays down
/// through it (no LinkBack blip when hc answers the calls `unavailable`).
/// About 40 s, so run on its own: `--ignored`.
#[test]
#[ignore = "about 40 s; run with --ignored"]
fn the_cap_lands_before_hcs_own_timeout() {
    let hc = need_hc!();
    let p = pair("cap", &hc, None, |_| {});
    let bm = Machine::named("b");
    let info = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let term = within(T, p.client.attach(&info.addr, 80, 24)).unwrap();
    output_until(&term, "ready-mark", T);

    let frozen = p.b.freeze();
    let froze = Instant::now();
    // Watched to 36 s: past hc's 30 s timeout, before its own drop (~45 s).
    let silent_at = frozen_with_calls(&p, &term, froze, Duration::from_secs(28), Duration::from_secs(36), move |client, stop| {
        let b = Machine::named("b");
        while !stop.load(Ordering::SeqCst) {
            let _ = block_on(client.doc_get(&b, "bg-x"));
        }
    });
    eprintln!("silent after {silent_at:?}");
    assert!(silent_at.is_some(), "b never shown silent");
    drop(frozen);
    drop(p.a);
}

/// R1: a slow but live line with a big reply on it, which holds the probe's
/// answer for several probe timeouts, is neither shown silent nor refuses
/// input.
#[test]
fn a_slow_line_with_a_big_reply_stays_up() {
    let hc = need_hc!();
    // b's output to a at about 50 KB/s.
    let throttle = "/usr/bin/perl -e '$|=1; while (sysread(STDIN, $b, 1024)) { syswrite(STDOUT, $b); select(undef, undef, undef, 0.02) }'";
    let probe = Duration::from_millis(1500);
    let p = pair("slowline", &hc, Some(throttle), |o| o.probe_timeout = Some(probe));
    let bm = Machine::named("b");
    // ~300 KB that doesn't compress: some 6 s to come back.
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let big: String = (0..300_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            char::from(b"0123456789abcdef"[(x & 15) as usize])
        })
        .collect();
    let big = json!(big);
    within(T, p.client.doc_set(&bm, "bg-big", &big, 0)).unwrap();
    let info = within(T, p.client.create(&cat_on(bm.clone(), (80, 24)))).unwrap();
    let term = within(T, p.client.attach(&info.addr, 80, 24)).unwrap();
    output_until(&term, "ready-mark", T);

    let done = Arc::new(AtomicBool::new(false));
    let reader = {
        let (client, bm, done) = (p.client.clone(), bm.clone(), done.clone());
        std::thread::spawn(move || {
            let started = Instant::now();
            let d = within(Duration::from_secs(60), client.doc_get(&bm, "bg-big"));
            done.store(true, Ordering::SeqCst);
            (d, started.elapsed())
        })
    };
    let (mut typed, mut refused, mut down) = (0, Vec::new(), 0);
    while !done.load(Ordering::SeqCst) {
        match term.input(b"k") {
            Ok(()) => typed += 1,
            Err(e) => refused.push(e),
        }
        if !p.client.machine("b").unwrap().usable() {
            down += 1;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let (d, took) = reader.join().unwrap();
    eprintln!("doc_get took {took:?}; {typed} keys typed, {} refused, {down} samples down", refused.len());
    assert_eq!(d.unwrap().value, big);
    assert!(took >= probe * 3, "the line isn't slow enough to test anything: {took:?}");
    assert!(refused.is_empty(), "{refused:?}");
    assert_eq!(down, 0);
    // No down/up on the subscription either, before a marker written now.
    within(T, p.client.doc_set(&Machine::Local, "bg-sync", &json!(1), 0)).unwrap();
    let before = events_until(&p.sub, "sync", |e| matches!(e, Event::Doc { name, .. } if name == "bg-sync"));
    assert!(!before.iter().any(|e| machine_down(e, "b")), "{before:?}");
    while let Some(o) = term.try_recv() {
        assert!(!matches!(o, Output::LinkLost { .. }), "the stream was gated");
    }
}

/// N7, N8 and N11: watch-only attaches, scrollback, raw calls, another
/// viewer's resize, and calls and attaches at once from many threads.
#[test]
fn options_raw_calls_and_concurrency() {
    let hc = need_hc!();
    let root = Root::new("opts");
    let a = Core::new(&root, &hc, "a");
    let client = a.client();

    let status = within(T, client.call_raw("server.status", json!({}), &Machine::Local)).unwrap();
    assert_eq!(status["version"], "0.1.23");
    assert!(matches!(within(T, client.call_raw("terminal.attach", json!({}), &Machine::Local)), Err(Error::Rpc(_))));
    assert!(matches!(within(T, client.call_raw("terminal.get", json!({"terminal": "t99"}), &Machine::Local)), Err(Error::NotFound { .. })));
    // R3: `about` must be the machine the params name; refused before it goes.
    let b = Machine::named("b");
    for (method, params, about) in [
        ("doc.get", json!({"name": "d", "on": "b"}), &Machine::Local),
        ("doc.get", json!({"name": "d"}), &b),
        ("terminal.get", json!({"terminal": "b/t1"}), &Machine::Local),
        ("terminal.get", json!({"terminal": "t1", "on": "b"}), &b),
    ] {
        match within(T, client.call_raw(method, params.clone(), about)) {
            Err(Error::Rpc(e)) if e.kind == "invalid_params" => {}
            other => panic!("{method} {params} about {about}: {other:?}"),
        }
    }

    let lines = "i=1; while [ $i -le 200 ]; do echo \"h-$i\"; i=$((i+1)); done; exec cat";
    let info = within(T, client.create(&Spec { argv: vec!["sh".into(), "-c".into(), lines.into()], size: Some((80, 24)), ..Spec::default() })).unwrap();
    until(T, "printed", || within(T, client.read(&info.addr, 0)).unwrap().text.contains("h-200"));
    let main = within(T, client.attach(&info.addr, 90, 30)).unwrap();
    output_until(&main, "h-200", T);

    // Watching at another size doesn't resize it, and takes no input.
    let watch = within(T, client.attach_with(&info.addr, 50, 10, AttachOptions { observe: true, history: 150 })).unwrap();
    // Scrollback first: a line far above the screen.
    output_until(&watch, "h-60\r\n", T);
    assert_eq!(watch.input(b"x"), Err(Error::ObserveOnly { addr: info.addr.clone() }));
    let g = within(T, client.get(&info.addr)).unwrap();
    assert_eq!((g.cols, g.rows), (90, 30));

    // The other viewer resizes it: the watcher hears the size.
    assert!(watch.resize_notifications());
    main.resize(100, 33).unwrap();
    let end = Instant::now() + T;
    loop {
        assert!(Instant::now() < end, "no resize on the watcher");
        let o = block_on(futures_lite::future::or(async { watch.recv().await }, async {
            async_io::Timer::after(Duration::from_millis(200)).await;
            None
        }));
        if o == Some(Output::Resize { cols: 100, rows: 33 }) {
            break;
        }
    }

    // Many at once, from many threads, on the one connection.
    let threads: Vec<_> = (0..8)
        .map(|i| {
            let client = client.clone();
            let addr = info.addr.clone();
            std::thread::spawn(move || {
                let name = format!("bg-c{i}");
                for v in 0..10u64 {
                    assert_eq!(within(T, client.doc_set(&Machine::Local, &name, &json!(v), v)).unwrap(), v + 1);
                }
                let t = within(T, client.attach_with(&addr, 90, 30, AttachOptions { observe: true, history: 0 })).unwrap();
                output_until(&t, "h-200", T);
                within(T, client.doc_get(&Machine::Local, &name)).unwrap()
            })
        })
        .collect();
    for (i, t) in threads.into_iter().enumerate() {
        let d = t.join().unwrap();
        assert_eq!((d.name, d.version, d.value), (format!("bg-c{i}"), 10, json!(9)));
    }
}

/// What T4 reads to compute attention: `parent` set once at start (here and
/// across machines), `outlive_parent`, `turn` and `reported`.
#[test]
fn parents_turns_and_reports() {
    let hc = need_hc!();
    let p = pair("parent", &hc, None, |_| {});
    let client = &p.client;
    let bm = Machine::named("b");
    let sh = |line: &str| vec!["sh".to_string(), "-c".to_string(), line.to_string()];

    // A program that reports by OSC 7501: working, then done (turn 1).
    let parent = within(
        T,
        client.create(&Spec {
            argv: sh("printf '\\033]7501;state=working:app=x\\007'; read go; printf '\\033]7501;state=done:app=x\\007'; exec cat"),
            size: Some((80, 24)),
            ..Spec::default()
        }),
    )
    .unwrap();
    assert_eq!(parent.parent, None);
    until(T, "reported", || within(T, client.get(&parent.addr)).unwrap().reported);
    assert_eq!(within(T, client.get(&parent.addr)).unwrap().turn, 0);
    within(T, client.send_text(&parent.addr, "go", true)).unwrap();
    until(T, "turn 1", || within(T, client.get(&parent.addr)).unwrap().turn == 1);

    let kid = |parent: Parent, outlive: bool, m: Machine| Spec { machine: m, argv: sh("exec cat"), size: Some((80, 24)), parent, outlive_parent: outlive, ..Spec::default() };
    let a1 = within(T, client.create(&kid(Parent::Caller(parent.addr.clone()), false, Machine::Local))).unwrap();
    let a2 = within(T, client.create(&kid(Parent::Of(parent.addr.clone()), true, Machine::Local))).unwrap();
    assert_eq!(a1.parent.as_deref(), Some(parent.addr.id.as_str()));
    assert_eq!(a2.parent.as_deref(), Some(parent.addr.id.as_str()));
    assert!(!a1.reported);

    // On b, a parent on b: read from here as `b/tN`.
    let bp = within(T, client.create(&kid(Parent::None, false, bm.clone()))).unwrap();
    let bk = within(T, client.create(&kid(Parent::Of(bp.addr.clone()), false, bm.clone()))).unwrap();
    let got = within(T, client.get(&bk.addr)).unwrap();
    eprintln!("b child's parent as read here: {:?}", got.parent);
    assert_eq!(got.parent.as_deref().and_then(Addr::parse), Some(bp.addr.clone()));
    // On b, a parent here: b stores this core's id, read here as `tN`.
    let cross = within(T, client.create(&kid(Parent::Caller(parent.addr.clone()), true, bm.clone()))).unwrap();
    let got = within(T, client.get(&cross.addr)).unwrap();
    eprintln!("b child of a local parent, as read here: {:?}", got.parent);
    assert_eq!(got.parent.as_deref(), Some(parent.addr.id.as_str()));

    // The parent ends: a1 ends with it, a2 (outlive) doesn't.
    within(T, client.kill(&parent.addr)).unwrap();
    until(T, "a1 ended", || !within(T, client.get(&a1.addr)).unwrap().is_live());
    assert!(within(T, client.get(&a2.addr)).unwrap().is_live());
    assert_eq!(within(T, client.get(&a2.addr)).unwrap().parent.as_deref(), Some(parent.addr.id.as_str()));
    drop(p);
}

#[test]
fn a_file_put_beside_a_terminal() {
    let hc = need_hc!();
    let p = pair("put", &hc, None, |_| {});
    let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    for machine in [Machine::Local, Machine::Named("b".into())] {
        let addr = within(T, p.client.create(&cat_on(machine.clone(), (80, 24)))).unwrap().addr;
        let put = within(T, p.client.put(&addr, "shot.png", &bytes)).unwrap();
        // Both cores are on this computer, so the path can be read here.
        assert_eq!(put.bytes, bytes.len() as u64, "{machine:?}");
        assert!(put.path.ends_with(".png"), "{}", put.path);
        assert_eq!(std::fs::read(&put.path).unwrap(), bytes, "{machine:?}");
        // The same name again never replaces the first.
        let again = within(T, p.client.put(&addr, "shot.png", b"second")).unwrap();
        assert_ne!(again.path, put.path);
        assert_eq!(std::fs::read(&put.path).unwrap(), bytes);
        // Too big: refused here, nothing sent.
        let big = vec![0u8; PUT_MAX + 1];
        assert!(matches!(within(T, p.client.put(&addr, "big.bin", &big)), Err(Error::Rpc(e)) if e.kind == "invalid_params"));
        // The files go when the finished terminal is removed.
        within(T, p.client.kill(&addr)).unwrap();
        until(T, "removed", || within(T, p.client.remove(&addr)).is_ok());
        until(T, "the folder goes", || !Path::new(&put.path).exists());
    }
    // A terminal that isn't there.
    let gone = Addr::parse("t999").unwrap();
    assert!(matches!(within(T, p.client.put(&gone, "x.png", b"x")), Err(Error::NotFound { .. })));
    let _ = (&p.sub, &p.a, &p.b);
}

#[test]
fn a_file_read_from_a_machine_in_pieces() {
    let hc = need_hc!();
    let p = pair("fetch", &hc, None, |_| {});
    // Two whole pieces and a bit, with a name a shell would trip on.
    let bytes: Vec<u8> = (0..(2 * PIECE + 12345) as u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let path = p._root.0.join("-out $(x) 'q'.bin");
    std::fs::write(&path, &bytes).unwrap();
    let path = path.to_str().unwrap();
    for machine in [Machine::Local, Machine::Named("b".into())] {
        let (mut got, mut sum) = (Vec::new(), Cksum::default());
        for n in 0.. {
            let piece = within(T, p.client.file_piece(&machine, path, n)).unwrap();
            sum.update(&piece);
            got.extend_from_slice(&piece);
            if piece.len() < PIECE {
                assert_eq!(n, 2, "{machine:?}");
                break;
            }
        }
        assert!(got == bytes, "{machine:?}: {} bytes", got.len());
        // The machine's own cksum agrees with ours.
        assert_eq!(within(T, p.client.file_cksum(&machine, path)).unwrap(), sum.finish(), "{machine:?}");
        assert_eq!(sum.finish().1, bytes.len() as u64);
        // Past the end: nothing. A missing file: said so.
        assert!(within(T, p.client.file_piece(&machine, path, 9)).unwrap().is_empty());
        assert!(matches!(within(T, p.client.file_piece(&machine, "/no/such/file", 0)), Err(Error::NotFound { .. })));
        assert!(matches!(within(T, p.client.file_cksum(&machine, "/no/such/file")), Err(Error::NotFound { .. })));
    }
    let _ = (&p.sub, &p.a, &p.b);
}

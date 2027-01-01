//! Isolated herdr-cores for the state tests: each has its own state,
//! config, session and socket under a private temp dir, never the user's
//! core. Two are joined with `hc machine add --via`. The pattern is
//! hcclient's (`crates/hcclient/tests/client.rs`).

#![allow(dead_code, reason = "each test binary uses a different part of this module")]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_hcclient::{Addr, Client, Machine, Options as HcOptions, Reach, Spec};
use battleground_state::{Change, Events};
use battleground_transport::{Target, Transports};
use futures_lite::future::block_on;
use serde_json::{Value, json};

pub const T: Duration = Duration::from_secs(20);

pub fn hc_bin() -> Option<PathBuf> {
    Transports::new().find("herdr-core")
}

/// `BG_REQUIRE_HC` is on when it is non-empty and not `0`.
pub fn hc_required(v: Option<&std::ffi::OsStr>) -> bool {
    v.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Says why a test can't run. With `BG_REQUIRE_HC` set to anything but empty or `0` (the dev shell sets `1`) that is a failure, not a skip.
pub fn skip(why: &str) {
    assert!(!hc_required(std::env::var_os("BG_REQUIRE_HC").as_deref()), "BG_REQUIRE_HC is set, but: {why}");
    eprintln!("skipped: {why}");
}

#[macro_export]
macro_rules! need_hc {
    () => {
        match common::hc_bin() {
            Some(b) => b,
            None => {
                common::skip("herdr-core isn't on PATH");
                return;
            }
        }
    };
}

/// A private temp dir, removed on drop (after the cores in it stop).
pub struct Root(pub PathBuf);

impl Root {
    pub fn new(tag: &str) -> Self {
        // Under /tmp, to keep socket paths short.
        let template = std::ffi::CString::new(format!("/tmp/bgst-{tag}-XXXXXX")).unwrap();
        let mut buf = template.into_bytes_with_nul();
        // SAFETY: a writable, NUL-terminated template ending in XXXXXX.
        let p = unsafe { libc::mkdtemp(buf.as_mut_ptr().cast()) };
        assert!(!p.is_null(), "mkdtemp: {}", std::io::Error::last_os_error());
        buf.pop();
        Root(PathBuf::from(String::from_utf8(buf).unwrap()))
    }

    pub fn script(&self, name: &str, body: &str) -> PathBuf {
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

/// One isolated core, named `core-TAG`. Stopped on drop.
pub struct Core {
    pub dir: PathBuf,
    hc: PathBuf,
    session: String,
    pub id: String,
}

impl Core {
    pub fn new(root: &Root, hc: &Path, tag: &str) -> Self {
        let dir = root.0.join(tag);
        let session = format!("bgst{tag}");
        let state = dir.join("state/herdr-core").join(&session);
        std::fs::create_dir_all(&state).unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let id = format!("{:016x}{:016x}", nanos as u64, (std::process::id() as u64) << 8 | tag.len() as u64);
        std::fs::write(state.join("core.json"), json!({"id": id, "name": format!("core-{tag}")}).to_string()).unwrap();
        Core { dir, hc: hc.into(), session, id }
    }

    pub fn env(&self) -> Vec<(String, Option<String>)> {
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

    pub fn hc(&self, args: &[&str]) -> std::process::Output {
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

    pub fn options(&self) -> HcOptions {
        self.options_with(&format!("{} connect", self.hc.display()))
    }

    fn options_with(&self, service: &str) -> HcOptions {
        let t = Transports { env: self.env(), forward_stderr: false, grace: Duration::from_millis(300), ..Transports::new() };
        HcOptions::new(t, Target::new("local", service))
    }

    pub fn client(&self) -> Arc<Client> {
        Arc::new(within(T, Client::connect(self.options())).expect("connect"))
    }

    /// A client whose local connection is a script that records its pid,
    /// so a test can drop that connection ([`Self::drop_local`]); hcclient
    /// reconnects and its subscriptions resync.
    pub fn logged_client(&self, root: &Root, probe: bool) -> Arc<Client> {
        let pids = self.dir.join("local.pids");
        let script = root.script(&format!("local-{}", self.session), &format!("echo $$ >> '{}'\nexec '{}' connect", pids.display(), self.hc.display()));
        let mut o = self.options_with(&script.display().to_string());
        if !probe {
            o.probe_timeout = None;
        }
        Arc::new(within(T, Client::connect(o)).expect("connect"))
    }

    /// How many local connections [`Self::logged_client`] has started.
    pub fn local_dials(&self) -> usize {
        std::fs::read_to_string(self.dir.join("local.pids")).unwrap_or_default().lines().count()
    }

    /// Kill the local connections [`Self::logged_client`] started (each
    /// pid it recorded that is still a `herdr-core connect`).
    pub fn drop_local(&self) {
        let pids = std::fs::read_to_string(self.dir.join("local.pids")).unwrap_or_default();
        for pid in pids.lines().filter_map(|l| l.trim().parse::<i32>().ok()).filter(|&p| is_link(p)) {
            // SAFETY: a plain kill of a connection this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }

    /// A `--via` command that runs hc's remote line against this core;
    /// refuses while `down` exists in its dir, and records its pids.
    pub fn via(&self, root: &Root) -> PathBuf {
        let mut exports = String::new();
        for (k, v) in self.env() {
            match v {
                Some(v) => exports.push_str(&format!("export {k}='{v}'\n")),
                None => exports.push_str(&format!("unset {k}\n")),
            }
        }
        let bin = self.hc.parent().unwrap().display();
        let d = self.dir.display();
        root.script(
            &format!("via-{}", self.session),
            &format!(
                "for last; do :; done\n[ -d '{d}' ] || exit 1\n[ -e '{d}/down' ] && {{ echo 'via: down' >&2; exit 1; }}\necho $$ >> '{d}/via.pids'\n{exports}PATH='{bin}':$PATH\nexec sh -c \"$last\""
            ),
        )
    }

    /// The live link processes [`Self::via`] started.
    pub fn links(&self) -> Vec<i32> {
        let pids = std::fs::read_to_string(self.dir.join("via.pids")).unwrap_or_default();
        pids.lines().filter_map(|l| l.trim().parse::<i32>().ok()).filter(|&pid| is_link(pid)).collect()
    }

    /// Cut the line to this core and keep it down until `up`.
    pub fn cut(&self) {
        std::fs::write(self.dir.join("down"), "").unwrap();
        for pid in self.links() {
            // SAFETY: a plain kill of a link process this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }

    pub fn up(&self) {
        let _ = std::fs::remove_file(self.dir.join("down"));
    }

    /// Freeze the line to this core (SIGSTOP its link processes): hc still
    /// calls it connected, but nothing comes back. Thawed on drop.
    pub fn freeze(&self) {
        self.signal(libc::SIGSTOP);
    }

    pub fn thaw(&self) {
        self.signal(libc::SIGCONT);
    }

    fn signal(&self, sig: i32) {
        for pid in self.links() {
            // SAFETY: a signal to a link process this test's script started.
            unsafe { libc::kill(pid, sig) };
        }
    }
}

fn is_link(pid: i32) -> bool {
    let out = Command::new("/bin/ps").args(["-o", "command=", "-p", &pid.to_string()]).output().unwrap();
    let cmd = String::from_utf8_lossy(&out.stdout);
    cmd.contains("herdr-core") && cmd.contains("connect")
}

impl Drop for Core {
    fn drop(&mut self) {
        self.thaw();
        let _ = std::fs::write(self.dir.join("down"), "");
        let _ = self.hc(&["server", "stop"]);
    }
}

/// `a` with `b` added as machine `b`. Fields drop in order: b's users
/// first, then a, then b.
pub struct Pair {
    pub a: Core,
    pub b: Core,
    pub via: PathBuf,
    pub root: Root,
}

pub fn pair(tag: &str, hc: &Path) -> Pair {
    let root = Root::new(tag);
    let b = Core::new(&root, hc, "b");
    let a = Core::new(&root, hc, "a");
    let via = b.via(&root);
    Pair { a, b, via, root }
}

impl Pair {
    pub fn add_b(&self, client: &Client) {
        within(Duration::from_secs(30), client.ensure_machine("b", &Reach::Via(self.via.display().to_string()), None)).unwrap();
        until(T, "b connected", || client.machine("b").is_some_and(|m| m.usable()));
    }
}

/// `f`, or a panic after `d`.
pub fn within<O>(d: Duration, f: impl Future<Output = O>) -> O {
    block_on(futures_lite::future::or(async { Some(f.await) }, async {
        async_io::Timer::after(d).await;
        None
    }))
    .unwrap_or_else(|| panic!("timed out after {d:?}"))
}

pub fn until(d: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + d;
    while !f() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The next change matching `want`, skipping others.
pub fn expect(ev: &Events, d: Duration, what: &str, mut want: impl FnMut(&Change) -> bool) -> Change {
    let end = Instant::now() + d;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no change: {what}");
        let c = block_on(futures_lite::future::or(async { ev.recv().await }, async {
            async_io::Timer::after(left).await;
            None
        }));
        match c {
            Some(c) if want(&c) => return c,
            Some(_) => {}
            None => panic!("no change: {what}"),
        }
    }
}

/// A Battleground terminal (label `bg=1`) running `cat`.
pub fn cat(client: &Client, m: Machine, name: &str) -> Addr {
    let mut spec = Spec { machine: m, argv: vec!["sh".into(), "-c".into(), "exec cat".into()], size: Some((80, 24)), ..Spec::default() };
    spec.labels.insert("bg".into(), "1".into());
    spec.labels.insert("bg.name".into(), name.into());
    within(T, client.create(&spec)).unwrap().addr
}

/// A document as it is on the core now.
pub fn raw(client: &Client, m: &Machine, name: &str) -> (u64, Value) {
    let d = within(T, client.doc_get(m, name)).unwrap();
    (d.version, d.value)
}

pub fn put_raw(client: &Client, m: &Machine, name: &str, v: Value) -> u64 {
    let (version, _) = raw(client, m, name);
    within(T, client.doc_set(m, name, &v, version)).unwrap()
}

#[cfg(test)]
mod hc_required_tests {
    use super::hc_required;
    use std::ffi::OsStr;

    #[test]
    fn on_only_when_non_empty_and_not_zero() {
        assert!(!hc_required(None));
        assert!(!hc_required(Some(OsStr::new(""))));
        assert!(!hc_required(Some(OsStr::new("0"))));
        assert!(hc_required(Some(OsStr::new("1"))));
        assert!(hc_required(Some(OsStr::new("true"))));
    }
}

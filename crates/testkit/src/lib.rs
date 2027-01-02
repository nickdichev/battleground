//! The shared kit for the integration tests (`crates/*/tests/`).
//!
//! A dev-dependency only: nothing that ships links it. It knows nothing of
//! the crates under test (no hcclient, state or transport types), so each
//! test file adds its typed clients with a small extension trait.
//!
//! What is here:
//!
//! - [`Root`]: a private temp dir with a short path (a unix socket lives in
//!   it), removed on drop.
//! - [`Core`]: one isolated herdr-core (its own state, config, session and
//!   socket in a [`Root`]; never the user's core), with the `--via` scripts
//!   that join two of them and cut, freeze or slow the line. [`Pair`] is
//!   two joined.
//! - [`isolate`] / [`isolation_env`]: the one environment that keeps a
//!   child away from the user's core. Read the note on it before changing it.
//! - [`output`] / [`wait_output`]: a child with a deadline, so a hang fails.
//! - [`within`], [`until`]: a future or a condition with a deadline.
//! - [`budget`], [`budget_kib`]: time and memory budgets scaled by
//!   `BG_TEST_BUDGET`. Every deadline above is scaled too, so one variable
//!   lets a slow or loaded machine pass (plan item 5.9); a test's own "must
//!   be fast" limit goes through [`budget`], or through [`budget_below`] when
//!   it races a timer of the product's (it must stay under that timer). [`Traces`], [`children`],
//!   [`rss_kib`]: what a test left running or on disk, and how much memory
//!   a process holds.
//! - [`tool`]: `ps`, `cat`, `script`, `zsh`, `perl` found on `PATH`, not at
//!   `/bin/…`, so the tests can run in a Nix build (plan item 2.4).
//! - [`need_hc!`], [`need_hc_dir!`], [`skip`]: a missing herdr-core is a skip
//!   unless `BG_REQUIRE_HC` is set, when it is a failure.
//! - [`stop_units`]: on Linux, the systemd user units herdr-core started for
//!   the cores in a dir, stopped. [`Core`] and [`Root`] call it on drop, so a
//!   test's cores do not outlive it, a failing test's too.

use std::ffi::OsStr;
use std::future::Future;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_lite::future::block_on;
use serde_json::json;

// ---------------------------------------------------------------------------
// Skipping

/// `BG_REQUIRE_HC` is on when it is non-empty and not `0`.
pub fn hc_required(v: Option<&OsStr>) -> bool {
    v.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Says why a test can't run. When `required`, that is a failure, not a skip.
pub fn skip_if(required: bool, why: &str) {
    assert!(!required, "BG_REQUIRE_HC is set, but: {why}");
    eprintln!("skipped: {why}");
}

/// Says why a test can't run. With `BG_REQUIRE_HC` set to anything but empty
/// or `0` (the dev shell sets `1`) that is a failure, not a skip.
pub fn skip(why: &str) {
    skip_if(hc_required(std::env::var_os("BG_REQUIRE_HC").as_deref()), why);
}

/// `name` as an executable file in a directory of `PATH`.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The `herdr-core` binary on `PATH`.
pub fn hc_bin() -> Option<PathBuf> {
    find_on_path("herdr-core")
}

/// The directory of `PATH` that has both `hc` and `herdr-core`.
pub fn hc_dir() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).find(|d| d.join("hc").is_file() && d.join("herdr-core").is_file())
}

/// `hc` itself: `BG_HC` if set, else on `PATH`.
pub fn hc_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BG_HC") {
        return Some(p.into());
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join("hc")).find(|p| p.is_file())
}

/// The path of `herdr-core` on `PATH`, or skip the test (a failure under
/// `BG_REQUIRE_HC`) and return from the function.
#[macro_export]
macro_rules! need_hc {
    () => {
        match $crate::hc_bin() {
            Some(b) => b,
            None => {
                $crate::skip("herdr-core isn't on PATH");
                return;
            }
        }
    };
}

/// The directory of `PATH` that has `hc` and `herdr-core`, or skip.
#[macro_export]
macro_rules! need_hc_dir {
    () => {
        match $crate::hc_dir() {
            Some(d) => d,
            None => {
                $crate::skip("hc isn't on PATH");
                return;
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Tools on PATH

/// The programs the tests run by name. Nothing else is looked up on `PATH`
/// for them (`/bin/sh` is the one path the tests still spell out: every
/// system has it, a Nix sandbox too).
pub const TOOLS: &[&str] = &["ps", "cat", "script", "zsh", "perl", "sleep", "true", "bash", "kill"];

/// `name` on `PATH`, or a panic that says which tool is missing.
pub fn tool(name: &str) -> PathBuf {
    find_on_path(name).unwrap_or_else(|| panic!("the tests need `{name}` on PATH, and it isn't there"))
}

/// [`tool`], but a program the system ships (`/bin/NAME`, `/usr/bin/NAME`)
/// when there is one, else the one on `PATH`. For a test that needs the
/// process to be *that program* (a stand-in named `claude` that is a link to
/// it): a Nix `coreutils` binary is one multi-call executable, and herdr-core
/// reports it by that name.
pub fn system_tool(name: &str) -> PathBuf {
    ["/bin", "/usr/bin"].iter().map(|d| Path::new(d).join(name)).find(|p| is_executable(p)).unwrap_or_else(|| tool(name))
}

/// [`tool`] as a `String`, to put in an argv.
pub fn tool_str(name: &str) -> String {
    tool(name).display().to_string()
}

/// Symlinks to each of [`TOOLS`] found on this `PATH` into `dir` (those
/// already there are left): a child whose `PATH` starts with `dir` can run
/// them without being given the directories they happen to live in (one of
/// which may hold the user's `claude` and `bgr`).
pub fn link_tools(dir: &Path) {
    for t in TOOLS {
        let link = dir.join(t);
        if let Some(target) = find_on_path(t)
            && std::fs::symlink_metadata(&link).is_err()
        {
            std::os::unix::fs::symlink(target, link).unwrap();
        }
    }
}

// ---------------------------------------------------------------------------
// Temp dirs

/// The longest unix socket path: `sun_path`, less the NUL.
pub const SOCKET_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// A clear failure in place of a bind error: `Err` says how long the path is
/// and what to do.
pub fn check_socket_path(p: &Path) -> Result<(), String> {
    let n = p.as_os_str().len();
    if n > SOCKET_PATH_MAX {
        return Err(format!(
            "the socket path {} is {n} bytes; a unix socket's is at most {SOCKET_PATH_MAX}. Shorten TMPDIR (or set BG_TEST_TMP to a short directory) and the test's tag",
            p.display()
        ));
    }
    Ok(())
}

/// Where temp dirs go: `BG_TEST_TMP`, else `TMPDIR` when it is short enough
/// to leave room for a socket (a Nix build's is), else `/tmp` (macOS's
/// `TMPDIR` is long).
fn base_dir() -> PathBuf {
    const SHORT: usize = 48;
    let usable = |p: &Path| p.is_absolute() && p.as_os_str().len() <= SHORT && std::fs::metadata(p).is_ok_and(|m| m.is_dir());
    if let Some(p) = std::env::var_os("BG_TEST_TMP").map(PathBuf::from).filter(|p| usable(p)) {
        return p;
    }
    if let Some(p) = std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| usable(p)) {
        return p;
    }
    PathBuf::from("/tmp")
}

/// An executable `#!/bin/sh` script `name` in `dir`.
pub fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A private temp dir (mkdtemp, 0700), removed on drop (after the cores in
/// it stop: declare it first).
pub struct Root(pub PathBuf);

impl Root {
    pub fn new(tag: &str) -> Self {
        let template = std::ffi::CString::new(format!("{}/bgt-{tag}-XXXXXX", base_dir().display())).unwrap();
        let mut buf = template.into_bytes_with_nul();
        // SAFETY: a writable, NUL-terminated template ending in XXXXXX.
        let p = unsafe { libc::mkdtemp(buf.as_mut_ptr().cast()) };
        assert!(!p.is_null(), "mkdtemp {}: {}", String::from_utf8_lossy(&buf), std::io::Error::last_os_error());
        buf.pop();
        Root(PathBuf::from(String::from_utf8(buf).unwrap()))
    }

    /// An executable script `name` in this dir.
    pub fn script(&self, name: &str, body: &str) -> PathBuf {
        write_script(&self.0, name, body)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // The cores in it have stopped (each `Core` drops first); this
        // catches what they left, and a core started without a `Core`.
        let units = step("stopping the units of a temp dir's cores", || stop_units(&self.0));
        let _ = std::fs::remove_dir_all(&self.0);
        finish([units]);
    }
}

// ---------------------------------------------------------------------------
// Isolation

/// The environment that keeps a child away from the user's herdr-core, as
/// `(name, Some(value))` to set and `(name, None)` to remove.
///
/// The user is almost certainly inside one of their own herdr terminals, so
/// `HC_TERMINAL_SOCKET` is inherited and beats `HC_SESSION` and
/// `XDG_STATE_HOME`; only an `HC_SOCKET` wins over it, so all are set here.
/// The `BG_*` variables name the user's config, hosts and agent.
pub fn isolation_env(dir: &Path, session: &str) -> Vec<(String, Option<String>)> {
    let set = |k: &str, v: String| (k.to_string(), Some(v));
    let unset = |k: &str| (k.to_string(), None);
    vec![
        set("XDG_STATE_HOME", dir.join("state").display().to_string()),
        set("XDG_CONFIG_HOME", dir.join("config").display().to_string()),
        set("HC_SESSION", session.to_string()),
        set("HC_SOCKET", dir.join("hc.sock").display().to_string()),
        unset("XDG_RUNTIME_DIR"),
        unset("HC_TERMINAL_SOCKET"),
        unset("HC_TERMINAL_ID"),
        unset("HC_SCOPE"),
        unset("OSC7577_TOKEN"),
        unset("BG_HOST"),
        unset("BG_HOSTS"),
        unset("BG_CONFIG"),
        // A hook's resume command starts with BG_AGENT_PROGRAM (default
        // `claude`, the user's real one).
        unset("BG_AGENT_PROGRAM"),
        unset("BG_CLAUDE_FLAGS"),
    ]
}

/// [`isolation_env`] applied to a command.
pub fn isolate<'a>(c: &'a mut Command, dir: &Path, session: &str) -> &'a mut Command {
    for (k, v) in isolation_env(dir, session) {
        match v {
            Some(v) => c.env(k, v),
            None => c.env_remove(k),
        };
    }
    c
}

// ---------------------------------------------------------------------------
// Children with a deadline

/// How long a child `bgr` (or `hc`) may run before the test fails (times
/// [`budget_factor`], as every deadline here).
pub const DEADLINE: Duration = Duration::from_secs(120);

/// `cmd` to the end (stdin null, stdout and stderr captured), or a panic
/// after [`DEADLINE`] that shows what it had printed.
pub fn output(cmd: &mut Command) -> Output {
    output_within(cmd, DEADLINE)
}

/// [`output`] with a deadline of your choosing. The child leads a process
/// group of its own, so a deadline kills whatever it started too.
pub fn output_within(cmd: &mut Command, d: Duration) -> Output {
    use std::os::unix::process::CommandExt as _;
    let child = cmd.process_group(0).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap_or_else(|e| panic!("spawn {:?}: {e}", cmd.get_program()));
    wait_output_within(child, d, &describe(cmd))
}

/// The program and arguments of `cmd`, for a failure message.
pub fn describe(cmd: &Command) -> String {
    let mut s = format!("{:?}", cmd.get_program());
    for a in cmd.get_args() {
        s.push_str(&format!(" {a:?}"));
    }
    s
}

/// `child.wait_with_output()` with the [`DEADLINE`]. Its stdout and stderr
/// must be piped (or not: then they come back empty).
pub fn wait_output(child: Child) -> Output {
    wait_output_within(child, DEADLINE, "a child")
}

/// [`wait_output`] with a name for the failure (what the child was).
pub fn wait_output_as(child: Child, what: &str) -> Output {
    wait_output_within(child, DEADLINE, what)
}

/// [`wait_output`] with a deadline of your choosing and a name for the failure.
/// At the deadline (`d` times [`budget_factor`]) the child's process group is
/// killed when it leads one ([`output`] makes it so), else the child alone.
pub fn wait_output_within(mut child: Child, d: Duration, what: &str) -> Output {
    let d = budget(d);
    let drain = |r: Option<Box<dyn std::io::Read + Send>>| -> (Arc<Mutex<Vec<u8>>>, Option<std::thread::JoinHandle<()>>) {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let h = r.map(|mut r| {
            let buf = buf.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                while let Ok(n) = r.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.lock().unwrap().extend_from_slice(&chunk[..n]);
                }
            })
        });
        (buf, h)
    };
    let (out, out_h) = drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>));
    let (err, err_h) = drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>));
    let end = Instant::now() + d;
    let status = loop {
        match child.try_wait().unwrap() {
            Some(s) => break s,
            None if Instant::now() >= end => {
                kill_group_of(&child);
                let _ = child.kill();
                let _ = child.wait();
                let (o, e) = (out.lock().unwrap().clone(), err.lock().unwrap().clone());
                panic!("{what} ran past {d:?} and was killed\nstdout: {}\nstderr: {}", String::from_utf8_lossy(&o), String::from_utf8_lossy(&e));
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    // A grandchild that kept the pipe open must not hold the test up.
    let settle = Instant::now() + Duration::from_secs(5);
    for h in [out_h, err_h].into_iter().flatten() {
        while !h.is_finished() && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let (stdout, stderr) = (out.lock().unwrap().clone(), err.lock().unwrap().clone());
    Output { status, stdout, stderr }
}

/// SIGKILL to the process group `child` leads, if it leads one (not yet
/// reaped, so its pid is still its own).
fn kill_group_of(child: &Child) {
    let Ok(pid) = i32::try_from(child.id()) else { return };
    // SAFETY: plain syscalls about our own unreaped child's group.
    unsafe {
        if libc::getpgid(pid) == pid {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
}

// ---------------------------------------------------------------------------
// Waiting

/// `f`, or a panic after `d` (times [`budget_factor`]).
pub fn within<O>(d: Duration, f: impl Future<Output = O>) -> O {
    let d = budget(d);
    block_on(futures_lite::future::or(async { Some(f.await) }, async {
        async_io::Timer::after(d).await;
        None
    }))
    .unwrap_or_else(|| panic!("timed out after {d:?}"))
}

/// Polls `f` every 50 ms until it is true, or panics after `d` (times
/// [`budget_factor`]).
pub fn until(d: Duration, what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + budget(d);
    while !f() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---------------------------------------------------------------------------
// Budgets and leaks (plan item 5.10)

/// The variable that multiplies every time and memory budget of the tests
/// ([`budget`], [`budget_kib`]) and every deadline of this kit ([`within`],
/// [`until`], [`output`]): a number, default 1. Set it for a slow or loaded
/// machine (`BG_TEST_BUDGET=3`). It never shortens anything, and a wait
/// that proves something did *not* happen is not scaled (a longer one
/// would prove no more).
pub const BUDGET_VAR: &str = "BG_TEST_BUDGET";

/// The largest multiplier taken: a typo such as `1e300` must not overflow a
/// `Duration` (or an `Instant` plus one) and panic.
const MAX_FACTOR: f64 = 1000.0;

/// [`BUDGET_VAR`] as read: a finite number of at least 1 (and at most 1000,
/// which a huge one becomes), else 1.
pub fn budget_factor() -> f64 {
    parse_budget(std::env::var(BUDGET_VAR).ok().as_deref())
}

fn parse_budget(v: Option<&str>) -> f64 {
    v.and_then(|s| s.trim().parse::<f64>().ok()).filter(|f| f.is_finite() && *f >= 1.0).map_or(1.0, |f| f.min(MAX_FACTOR))
}

/// A time budget, times [`budget_factor`].
pub fn budget(d: Duration) -> Duration {
    d.mul_f64(budget_factor())
}

/// A time budget for a limit that **races a product timer**: "this happens
/// before `timer`". Scaling it past the timer would let the test pass whether
/// or not the product is right. So it is `d` times [`budget_factor`], but
/// never above 95% of `timer` (a margin for the scheduler) and never below
/// `d`. Name the timer's constant at the call site. Panics when `d` is
/// longer than `timer`: such a test could never tell the two apart.
pub fn budget_below(d: Duration, timer: Duration) -> Duration {
    scaled_below(d, timer, budget_factor())
}

fn scaled_below(d: Duration, timer: Duration, factor: f64) -> Duration {
    assert!(d <= timer, "a limit of {d:?} is not below the timer it races ({timer:?})");
    d.mul_f64(factor).min(timer - timer / 20).max(d)
}

/// A memory budget in KiB, times [`budget_factor`].
pub fn budget_kib(kib: u64) -> u64 {
    (kib as f64 * budget_factor()) as u64
}

/// Whether process `pid` exists (a zombie counts).
pub fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the pid exists.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// `ps -ax` as (pid, parent, state, command), without the `ps` itself.
fn processes() -> Vec<(i32, i32, String, String)> {
    let ps = tool("ps");
    let out = output(Command::new(&ps).args(["-ax", "-o", "pid=,ppid=,stat=,command="]));
    let ps = ps.display().to_string();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            let ppid = f.next()?.parse().ok()?;
            let stat = f.next()?.to_string();
            let cmd = f.collect::<Vec<_>>().join(" ");
            (!cmd.starts_with(&ps)).then_some((pid, ppid, stat, cmd))
        })
        .collect()
}

/// This process's children, zombies included, as `pid stat command`: what
/// a test started and has not stopped and reaped (an `hc connect`, its
/// watchdog, a script). Other tests of the same binary have theirs too, so
/// compare only while they are held off (a lock the tests share).
pub fn children() -> Vec<String> {
    let me = std::process::id() as i32;
    processes().into_iter().filter(|p| p.1 == me).map(|(pid, _, stat, cmd)| format!("{pid} {stat} {cmd}")).collect()
}

/// Resident memory of `pid` in KiB (`ps -o rss=`), if it is running.
pub fn rss_kib(pid: i32) -> Option<u64> {
    let out = output(Command::new(tool("ps")).args(["-o", "rss=", "-p", &pid.to_string()]));
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// What a test must leave behind: nothing. Record what it made, then call
/// [`Self::left`] once everything it holds has been dropped.
#[derive(Debug, Default)]
pub struct Traces {
    /// This process's children before the test ([`children`]).
    pub before: Vec<String>,
    /// Its cores' processes ([`Core::pid`]).
    pub cores: Vec<i32>,
    /// Its temp dirs and sockets, and any process naming one.
    pub paths: Vec<PathBuf>,
}

impl Traces {
    pub fn new() -> Self {
        Traces { before: children(), ..Traces::default() }
    }

    /// What is still there: children that weren't there before, a core
    /// still running, a path that still exists or that a process names (a
    /// core's holder, `herdr-core hold --socket DIR/…`).
    pub fn now(&self) -> Vec<String> {
        let mut left = self.new_children();
        let me = std::process::id() as i32;
        for (pid, _, _, cmd) in processes() {
            if pid != me && self.paths.iter().any(|p| cmd.contains(&p.display().to_string())) {
                left.push(format!("process {pid} {cmd}"));
            }
        }
        left.extend(self.cores.iter().filter(|&&p| alive(p)).map(|p| format!("core process {p}")));
        left.extend(self.paths.iter().filter(|p| std::fs::symlink_metadata(p).is_ok()).map(|p| format!("path {}", p.display())));
        left
    }

    /// Children of this process that were not there before the test.
    fn new_children(&self) -> Vec<String> {
        children().into_iter().filter(|c| !self.before.contains(c)).map(|c| format!("child {c}")).collect()
    }

    /// Only the children, once there are none or `d` has passed. Call it
    /// after the test's clients are dropped and while its core still runs: a
    /// live `hc connect` child exits with its core, so after the core stops a
    /// leaked client can no longer be seen ([`Self::left`] checks the rest).
    pub fn children_left(&self, d: Duration) -> Vec<String> {
        let end = Instant::now() + d;
        loop {
            let left = self.new_children();
            if left.is_empty() || Instant::now() >= end {
                return left;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// [`Self::now`], once it is empty or `d` has passed: stopping is not
    /// instant (a closed connection gets a grace time before SIGKILL).
    pub fn left(&self, d: Duration) -> Vec<String> {
        let end = Instant::now() + d;
        loop {
            let left = self.now();
            if left.is_empty() || Instant::now() >= end {
                return left;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

// ---------------------------------------------------------------------------
// Cores

/// Whether `pid` is still a link (the via script execs into
/// `herdr-core connect`), not a reused pid.
pub fn is_link(pid: i32) -> bool {
    let out = output(Command::new(tool("ps")).args(["-o", "command=", "-p", &pid.to_string()]));
    let cmd = String::from_utf8_lossy(&out.stdout);
    cmd.contains("herdr-core") && cmd.contains("connect")
}

/// One isolated core. Stopped on drop (its line refused first: a core that
/// added this one would dial it again, and `connect` starts a stopped core).
pub struct Core {
    /// The directory of its `state/`, `config/` and `hc.sock`.
    pub dir: PathBuf,
    /// The `hc` (or `herdr-core`) binary that runs it.
    pub hc: PathBuf,
    pub session: String,
    /// The core's identity, when seeded ([`Self::new`]); empty otherwise.
    pub id: String,
}

impl Core {
    /// A core named `core-TAG` in `root/TAG`, with an identity of its own
    /// (so its name is never this machine's host name).
    pub fn new(root: &Root, hc: &Path, tag: &str) -> Self {
        let mut c = Self::in_dir(root.0.join(tag), hc, tag);
        let state = c.dir.join("state/herdr-core").join(&c.session);
        std::fs::create_dir_all(&state).unwrap();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        c.id = format!("{:016x}{:016x}", nanos as u64, (std::process::id() as u64) << 8 | tag.len() as u64);
        std::fs::write(state.join("core.json"), json!({"id": c.id, "name": format!("core-{tag}")}).to_string()).unwrap();
        c
    }

    /// [`Self::new`], with its state directories private (0700), as
    /// herdr-core makes them for itself. Only then does it sign resume
    /// frames, so only then do its terminals get an `OSC7577_TOKEN`
    /// (otherwise its log says "OSC 7577 resume disabled: state directory
    /// must be private"). For a test of OSC 7577 resume.
    pub fn resumable(root: &Root, hc: &Path, tag: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let c = Self::new(root, hc, tag);
        let state = c.dir.join("state");
        for d in [state.clone(), state.join("herdr-core"), state.join("herdr-core").join(&c.session)] {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        c
    }

    /// A core in `dir` (made if need be) that keeps the identity herdr-core
    /// gives it.
    pub fn in_dir(dir: PathBuf, hc: &Path, tag: &str) -> Self {
        if let Err(why) = check_socket_path(&dir.join("hc.sock")) {
            panic!("{why}");
        }
        std::fs::create_dir_all(dir.join("state")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        Core { dir, hc: hc.into(), session: format!("bgt{tag}"), id: String::new() }
    }

    /// Its server's pid (`hc server status`) while it runs, for
    /// [`Traces::cores`].
    pub fn pid(&self) -> Option<i32> {
        let out = self.hc(&["server", "status"]);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
        v.get("pid")?.as_i64().and_then(|p| i32::try_from(p).ok())
    }

    pub fn env(&self) -> Vec<(String, Option<String>)> {
        isolation_env(&self.dir, &self.session)
    }

    /// [`isolate`] for this core.
    pub fn isolate<'a>(&self, c: &'a mut Command) -> &'a mut Command {
        isolate(c, &self.dir, &self.session)
    }

    /// `hc args...`, isolated, as a command to run yourself.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(&self.hc);
        self.isolate(&mut c).args(args).stdin(Stdio::null());
        c
    }

    /// `hc args...`, isolated, to the end (with the [`DEADLINE`]).
    pub fn hc(&self, args: &[&str]) -> Output {
        output(&mut self.command(args))
    }

    // --- `--via`: joining two cores, and cutting, freezing, slowing the line

    /// A `--via` command that runs hc's remote line against this core, in
    /// `root`. Refuses while `down` exists in the core's dir; records its
    /// pids in `via.pids`; with `nohc` in the core's dir runs the line
    /// without hc on PATH (as on a machine hc isn't installed on).
    pub fn via(&self, root: &Root) -> PathBuf {
        self.via_filtered(root, None)
    }

    /// [`Self::via`] with `filter`: a shell command that this core's output
    /// to the other passes through (a slow line).
    pub fn via_filtered(&self, root: &Root, filter: Option<&str>) -> PathBuf {
        self.via_in(&root.0, &format!("via-{}", self.session), filter)
    }

    /// [`Self::via_filtered`] as the script `name` in `dir`.
    pub fn via_in(&self, dir: &Path, name: &str, filter: Option<&str>) -> PathBuf {
        let run = match filter {
            // The link is the process that records its pid and execs into `herdr-core connect`, so `links()` finds it behind the pipe.
            Some(f) => format!("sh -c \"echo \\$\\$ >> '{}/via.pids'; exec $last\" | {f}", self.dir.display()),
            None => "exec sh -c \"$last\"".into(),
        };
        write_script(dir, name, &self.via_body(&run))
    }

    fn exports(&self) -> String {
        let mut exports = String::new();
        for (k, v) in self.env() {
            match v {
                Some(v) => exports.push_str(&format!("export {k}='{v}'\n")),
                None => exports.push_str(&format!("unset {k}\n")),
            }
        }
        exports
    }

    fn via_body(&self, run: &str) -> String {
        let (exports, d) = (self.exports(), self.dir.display());
        let bin = self.hc.parent().unwrap().display();
        format!(
            "for last; do :; done\n[ -d '{d}' ] || exit 1\n[ -e '{d}/down' ] && {{ echo 'via: down' >&2; exit 1; }}\necho $$ >> '{d}/via.pids'\n{exports}if [ -e '{d}/nohc' ]; then PATH=/bin:/usr/bin; else PATH='{bin}':\"$PATH\"; fi\nexport PATH\n{run}"
        )
    }

    /// Like [`Self::via`], but every chunk each way is held for the seconds
    /// in file `delay` (read per chunk; none: 0): a slow machine. `python`
    /// runs the relay.
    pub fn slow_via(&self, python: &Path, delay: &Path) -> PathBuf {
        std::fs::write(self.dir.join("relay.py"), DELAY_RELAY).unwrap();
        let run = format!("exec '{}' -I '{}/relay.py' '{}' sh -c \"$last\"", python.display(), self.dir.display(), delay.display());
        write_script(&self.dir, "slow-via", &self.via_body(&run))
    }

    /// The live `herdr-core connect` processes [`Self::via`] started (hc
    /// dials more than once: `machine.add` checks, then the line itself).
    pub fn links(&self) -> Vec<i32> {
        let pids = std::fs::read_to_string(self.dir.join("via.pids")).unwrap_or_default();
        pids.lines().filter_map(|l| l.trim().parse::<i32>().ok()).filter(|&pid| is_link(pid)).collect()
    }

    fn signal_links(&self, sig: i32) {
        for pid in self.links() {
            // SAFETY: a signal to a link process this test's script started.
            unsafe { libc::kill(pid, sig) };
        }
    }

    /// Kill the links; the line is dialled again.
    pub fn drop_links(&self) {
        self.signal_links(libc::SIGKILL);
    }

    /// Cut the line to this core and keep it down until [`Self::up`].
    pub fn cut(&self) {
        std::fs::write(self.dir.join("down"), "").unwrap();
        self.drop_links();
    }

    /// [`Self::cut`], which fails when there is no line to cut.
    pub fn cut_live(&self) {
        std::fs::write(self.dir.join("down"), "").unwrap();
        let links = self.links();
        assert!(!links.is_empty(), "no link to cut");
        for pid in links {
            // SAFETY: a plain kill of a link process this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }

    /// Let the line be dialled again.
    pub fn up(&self) {
        let _ = std::fs::remove_file(self.dir.join("down"));
    }

    /// Freeze the line (SIGSTOP its links): hc still calls it connected, but
    /// nothing comes back. Thawed by [`Self::thaw`] or when the core drops.
    pub fn freeze(&self) {
        self.signal_links(libc::SIGSTOP);
    }

    pub fn thaw(&self) {
        self.signal_links(libc::SIGCONT);
    }

    /// [`Self::freeze`] as a guard that thaws when it goes (a panicking test
    /// must not leave links stopped); fails when there is no line.
    pub fn freeze_guard(&self) -> Frozen {
        let links = self.links();
        assert!(!links.is_empty(), "no link to freeze");
        for &pid in &links {
            // SAFETY: stops a link process this test's script started.
            unsafe { libc::kill(pid, libc::SIGSTOP) };
        }
        Frozen(links)
    }

    // --- a local connection a test can drop

    /// A command that records its pid and becomes `herdr-core connect`: a
    /// local connection a test can drop ([`Self::drop_local`]).
    pub fn logged_connect(&self, root: &Root) -> PathBuf {
        let pids = self.dir.join("local.pids");
        root.script(&format!("local-{}", self.session), &format!("echo $$ >> '{}'\nexec '{}' connect", pids.display(), self.hc.display()))
    }

    /// How many connections [`Self::logged_connect`] has started.
    pub fn local_dials(&self) -> usize {
        std::fs::read_to_string(self.dir.join("local.pids")).unwrap_or_default().lines().count()
    }

    /// Kill the connections [`Self::logged_connect`] started that are still a
    /// `herdr-core connect`.
    pub fn drop_local(&self) {
        let pids = std::fs::read_to_string(self.dir.join("local.pids")).unwrap_or_default();
        for pid in pids.lines().filter_map(|l| l.trim().parse::<i32>().ok()).filter(|&p| is_link(p)) {
            // SAFETY: a plain kill of a connection this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// One teardown step of a `Drop`, with a panic in it (a missing tool, a
/// deadline) caught, so the steps after it still run. Returns the panic, for
/// [`finish`].
fn step(what: &str, f: impl FnOnce()) -> Option<Box<dyn std::any::Any + Send>> {
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).err();
    if r.is_some() {
        eprintln!("testkit: {what} failed (see above)");
    }
    r
}

/// After a `Drop`'s steps: a step that failed fails the test (a hung or
/// unspawnable `hc server stop` must not pass unseen). While the test is
/// already panicking it is only printed: a second panic inside a drop aborts
/// the whole test binary and leaves cores running.
fn finish(steps: impl IntoIterator<Item = Option<Box<dyn std::any::Any + Send>>>) {
    if let Some(p) = steps.into_iter().flatten().next()
        && !std::thread::panicking()
    {
        std::panic::resume_unwind(p);
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let thawed = step("thawing a core's links", || self.thaw());
        let _ = std::fs::write(self.dir.join("down"), "");
        let _ = std::fs::write(self.dir.join("nohc"), "");
        let stopped = step("stopping a core", || {
            self.hc(&["server", "stop"]);
        });
        let units = step("stopping a core's units", || stop_units(&self.dir));
        finish([thawed, stopped, units]);
    }
}

/// Stopped links, continued on drop.
pub struct Frozen(Vec<i32>);

impl Drop for Frozen {
    fn drop(&mut self) {
        finish([step("thawing frozen links", || {
            for &pid in &self.0 {
                if is_link(pid) {
                    // SAFETY: continues a link process this test stopped.
                    unsafe { libc::kill(pid, libc::SIGCONT) };
                }
            }
        })]);
    }
}

// ---------------------------------------------------------------------------
// Systemd units
//
// On Linux with a systemd user manager, herdr-core runs each core as user
// units made with `systemd-run`:
//
// - `hc-serve-XXXXXXXX`: the server (`herdr-core serve`);
// - `hc-hold-XXXXXXXX`: the holder of its terminals (`herdr-core hold`),
//   which starts the server again while it has terminals to hold;
// - `hc-shutdown-<16 hex>`: an empty oneshot (`/bin/sh -c :`,
//   `RemainAfterExit=yes`) that orders the other two at logout. herdr-core
//   never stops it, so it stays "active (exited)" for good: one per core
//   session directory, named by the 64-bit FNV-1a hash of that directory
//   (`$XDG_STATE_HOME/herdr-core/$HC_SESSION`).
//
// `hc server stop` stops the first two when all goes well. [`stop_units`]
// stops what is left of them and the third, finding them only by what the
// test set itself: a process whose `HC_SOCKET` is inside the test's dir, and
// the session directories under it. It never touches a unit it cannot tie to
// that dir, so the user's own core and other test runs' cores are safe.

/// How long one `systemctl` may take.
const SYSTEMCTL_DEADLINE: Duration = Duration::from_secs(30);

/// Stop the systemd user units of the cores whose files are in `dir` (a
/// core's dir, or a [`Root`] with cores in it): serve and hold units whose
/// process has an `HC_SOCKET` inside `dir`, and the `hc-shutdown-…` unit of
/// each core session under it. Linux only; elsewhere, or with no
/// `systemctl` on `PATH`, it does nothing. Call it before removing `dir`.
pub fn stop_units(dir: &Path) {
    if !cfg!(target_os = "linux") || !specific(dir) {
        return;
    }
    let Some(systemctl) = find_on_path("systemctl") else { return };
    let mut anchors: Vec<String> = session_dirs(dir).iter().map(|s| anchor_unit(s)).collect();
    // A holder starts its server again under a new unit name: look again
    // until nothing of `dir`'s is running (at most 3 times).
    for _ in 0..3 {
        let show = output_within(
            Command::new(&systemctl).args(["--user", "show", "-p", "Id", "-p", "MainPID", "-p", "After", "-p", "Before", "hc-serve-*", "hc-hold-*"]),
            SYSTEMCTL_DEADLINE,
        );
        let found: Vec<Unit> = parse_show(&String::from_utf8_lossy(&show.stdout)).into_iter().filter(|u| socket_of(u.pid).is_some_and(|s| s.starts_with(dir))).collect();
        if found.is_empty() {
            break;
        }
        let mut ids = Vec::new();
        for u in found {
            anchors.extend(u.anchors);
            ids.push(u.id);
        }
        systemctl_stop(&systemctl, &ids);
    }
    anchors.sort();
    anchors.dedup();
    systemctl_stop(&systemctl, &anchors);
}

/// `systemctl --user stop` of `ids`. One that is not loaded fails alone:
/// systemctl still stops the rest, and its exit code is ignored.
fn systemctl_stop(systemctl: &Path, ids: &[String]) {
    if !ids.is_empty() {
        output_within(Command::new(systemctl).args(["--user", "stop"]).args(ids), SYSTEMCTL_DEADLINE);
    }
}

/// A dir specific enough to tie units to: absolute, and at least two levels
/// below `/` (`/tmp/bgt-x-XXXXXX`), so a wrong argument can never match
/// every core on the machine.
fn specific(dir: &Path) -> bool {
    dir.is_absolute() && dir.components().count() >= 3
}

/// The core session dirs in `dir` (`dir/state/herdr-core/<session>`) and
/// one level down (a [`Root`] holding cores `a` and `b`).
fn session_dirs(dir: &Path) -> Vec<PathBuf> {
    let subdirs = |d: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(d).map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()).unwrap_or_default()
    };
    let mut v = subdirs(&dir.join("state/herdr-core"));
    for sub in subdirs(dir) {
        v.extend(subdirs(&sub.join("state/herdr-core")));
    }
    v.sort();
    v
}

/// herdr-core's `hc-shutdown-…` unit for the core session dir `session`.
fn anchor_unit(session: &Path) -> String {
    format!("hc-shutdown-{:016x}.service", fnv1a64(session.as_os_str().as_encoded_bytes()))
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// One running `hc-serve-*` / `hc-hold-*` unit.
#[derive(Debug, PartialEq)]
struct Unit {
    id: String,
    pid: i32,
    /// The `hc-shutdown-*` units it is ordered against.
    anchors: Vec<String>,
}

/// `systemctl show -p Id -p MainPID -p After -p Before …`: one block of
/// `Key=value` lines per unit, blocks split by a blank line. Units with no
/// running process (MainPID 0) are left out.
fn parse_show(s: &str) -> Vec<Unit> {
    let mut v = Vec::new();
    for block in s.split("\n\n") {
        let (mut id, mut pid, mut anchors) = (None, 0, Vec::new());
        for line in block.lines() {
            let Some((k, val)) = line.split_once('=') else { continue };
            match k {
                "Id" => id = Some(val.to_string()),
                "MainPID" => pid = val.trim().parse().unwrap_or(0),
                "After" | "Before" => anchors.extend(val.split_whitespace().filter(|u| u.starts_with("hc-shutdown-")).map(String::from)),
                _ => {}
            }
        }
        if let Some(id) = id.filter(|i| i.starts_with("hc-serve-") || i.starts_with("hc-hold-"))
            && pid > 0
        {
            v.push(Unit { id, pid, anchors });
        }
    }
    v
}

/// `HC_SOCKET` in `pid`'s environment (`/proc`, so Linux only).
fn socket_of(pid: i32) -> Option<PathBuf> {
    socket_in_environ(&std::fs::read(format!("/proc/{pid}/environ")).ok()?)
}

fn socket_in_environ(env: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    env.split(|&b| b == 0).find_map(|kv| kv.strip_prefix(b"HC_SOCKET=")).filter(|v| !v.is_empty()).map(|v| PathBuf::from(OsStr::from_bytes(v)))
}

/// `a` with `b` added as machine `b` (by the caller, with a client). Fields
/// drop in order: a, then b (a stopped first can't dial b again), then the
/// temp dir.
pub struct Pair {
    pub a: Core,
    pub b: Core,
    pub via: PathBuf,
    pub root: Root,
}

pub fn pair(tag: &str, hc: &Path) -> Pair {
    pair_with(tag, hc, None)
}

/// [`pair`] whose line passes b's output to a through `filter`.
pub fn pair_with(tag: &str, hc: &Path, filter: Option<&str>) -> Pair {
    let root = Root::new(tag);
    let b = Core::new(&root, hc, "b");
    let a = Core::new(&root, hc, "a");
    let via = b.via_filtered(&root, filter);
    Pair { a, b, via, root }
}

/// Relays stdin to `argv[2:]` and its stdout back, holding each chunk for
/// the seconds in file `argv[1]` (read per chunk; none: 0).
const DELAY_RELAY: &str = r#"
import os, queue, subprocess, sys, threading, time
def delay():
    try:
        return float(open(sys.argv[1]).read().strip() or 0)
    except (OSError, ValueError):
        return 0.0
p = subprocess.Popen(sys.argv[2:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
def relay(src, dst):
    q = queue.Queue()
    def write():
        while True:
            due, d = q.get()
            time.sleep(max(0.0, due - time.monotonic()))
            if d is None:
                break
            m = memoryview(d)
            try:
                while m:
                    m = m[os.write(dst, m):]
            except OSError:
                break
        os.close(dst)
    w = threading.Thread(target=write)
    w.start()
    while True:
        try:
            d = os.read(src, 65536)
        except OSError:
            d = b""
        q.put((time.monotonic() + delay(), d or None))
        if not d:
            break
    w.join()
threading.Thread(target=relay, args=(0, p.stdin.fileno()), daemon=True).start()
relay(p.stdout.fileno(), 1)
p.kill()
p.wait()
"#;

#[cfg(test)]
mod tests {
    use super::*;

    /// A teardown whose one step fails.
    struct Failing;

    impl Drop for Failing {
        fn drop(&mut self) {
            finish([step("a step", || panic!("the tool is missing"))]);
        }
    }

    #[test]
    fn every_teardown_step_runs_though_one_panics() {
        let mut after = false;
        let first = step("a step", || panic!("the tool is missing"));
        let second = step("another", || after = true);
        assert!(after && first.is_some() && second.is_none());
    }

    #[test]
    fn a_failed_teardown_fails_a_test_that_passed() {
        let r = std::panic::catch_unwind(|| drop(Failing));
        let msg = *r.unwrap_err().downcast::<&str>().unwrap();
        assert_eq!(msg, "the tool is missing");
    }

    #[test]
    fn a_failed_teardown_in_a_failing_test_is_only_printed() {
        // A second panic here would abort the test binary, not fail the test.
        let r = std::panic::catch_unwind(|| {
            let _core = Failing;
            panic!("the test failed");
        });
        assert_eq!(*r.unwrap_err().downcast::<&str>().unwrap(), "the test failed");
    }

    #[test]
    fn a_budget_multiplier_is_a_number_of_at_least_one() {
        assert_eq!(parse_budget(None), 1.0);
        assert_eq!(parse_budget(Some("3")), 3.0);
        assert_eq!(parse_budget(Some(" 2.5 ")), 2.5);
        for bad in ["", "0", "0.5", "-2", "fast", "inf", "NaN"] {
            assert_eq!(parse_budget(Some(bad)), 1.0, "{bad}");
        }
        // A huge one is capped, not a panic in `Duration::mul_f64`.
        for huge in ["1e9", "1e300", "1.7e308"] {
            assert_eq!(parse_budget(Some(huge)), MAX_FACTOR, "{huge}");
            assert!(Instant::now().checked_add(Duration::from_secs(120).mul_f64(parse_budget(Some(huge)))).is_some(), "{huge}");
        }
    }

    #[test]
    fn a_limit_that_races_a_product_timer_stays_under_it() {
        let (d, timer) = (Duration::from_secs(12), Duration::from_secs(20));
        let ceiling = Duration::from_secs(19);
        // Factor 1 is the limit itself; a small one scales; a big one stops at 95% of the timer.
        assert_eq!(scaled_below(d, timer, 1.0), d);
        assert_eq!(scaled_below(d, timer, 1.5), Duration::from_secs(18));
        assert_eq!(scaled_below(d, timer, 1.7), ceiling);
        assert_eq!(scaled_below(d, timer, 4.4), ceiling);
        assert_eq!(scaled_below(d, timer, MAX_FACTOR), ceiling);
        // What the variable can make of garbage is a factor of 1 or the cap: never a way past the timer.
        for v in [None, Some("0"), Some("-3"), Some("garbage"), Some("NaN"), Some("inf"), Some("1e300")] {
            let got = scaled_below(d, timer, parse_budget(v));
            assert!(got >= d && got <= ceiling, "{v:?}: {got:?}");
        }
        // Never below the limit itself, even when it is already inside the margin (28 s against 30 s).
        assert_eq!(scaled_below(Duration::from_secs(29), Duration::from_secs(30), 3.0), Duration::from_secs(29));
        assert_eq!(scaled_below(Duration::from_secs(5), Duration::from_secs(5), 3.0), Duration::from_secs(5));
    }

    #[test]
    #[should_panic(expected = "is not below the timer")]
    fn a_limit_longer_than_its_timer_is_refused() {
        scaled_below(Duration::from_secs(21), Duration::from_secs(20), 1.0);
    }

    #[test]
    fn require_hc_is_on_only_when_non_empty_and_not_zero() {
        assert!(!hc_required(None));
        assert!(!hc_required(Some(OsStr::new(""))));
        assert!(!hc_required(Some(OsStr::new("0"))));
        assert!(hc_required(Some(OsStr::new("1"))));
        assert!(hc_required(Some(OsStr::new("true"))));
    }

    #[test]
    fn a_socket_path_that_is_too_long_is_a_clear_error() {
        let long = PathBuf::from(format!("/{}/hc.sock", "x".repeat(SOCKET_PATH_MAX)));
        let why = check_socket_path(&long).unwrap_err();
        assert!(why.contains("a unix socket's is at most"), "{why}");
        assert!(check_socket_path(Path::new("/tmp/bgt-a-abcdef/a/hc.sock")).is_ok());
        let edge = PathBuf::from(format!("/{}", "x".repeat(SOCKET_PATH_MAX - 1)));
        assert!(check_socket_path(&edge).is_ok());
    }

    #[test]
    fn a_hung_child_fails_the_test_instead_of_hanging_it() {
        let r = std::panic::catch_unwind(|| output_within(Command::new("sh").args(["-c", "echo partial; sleep 30"]), Duration::from_millis(300)));
        let msg = *r.unwrap_err().downcast::<String>().unwrap();
        assert!(msg.contains("was killed") && msg.contains("partial"), "{msg}");
    }

    #[test]
    fn a_deadline_kills_what_the_child_started_too() {
        let r = std::panic::catch_unwind(|| output_within(Command::new("sh").args(["-c", "sleep 30 & echo \"grandchild $!\"; wait"]), Duration::from_millis(300)));
        let msg = *r.unwrap_err().downcast::<String>().unwrap();
        let pid: i32 = msg.split("stdout: grandchild ").nth(1).and_then(|s| s.split_whitespace().next()).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("{msg}"));
        // SAFETY: signal 0 only asks whether the pid exists.
        until(Duration::from_secs(5), "the grandchild is gone", || unsafe { libc::kill(pid, 0) } != 0);
    }

    #[test]
    fn a_child_that_finishes_returns_its_output() {
        let o = output(Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]));
        assert_eq!((o.status.code(), o.stdout, o.stderr), (Some(3), b"out\n".to_vec(), b"err\n".to_vec()));
    }

    #[test]
    fn the_isolation_reaches_every_variable_that_could_lead_to_the_users_core() {
        let mut c = Command::new("sh");
        isolate(&mut c, Path::new("/tmp/x"), "s");
        let envs: std::collections::BTreeMap<_, _> = c.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        assert_eq!(envs["HC_SOCKET"].as_deref(), Some("/tmp/x/hc.sock"));
        assert_eq!(envs["HC_TERMINAL_SOCKET"], None);
        assert_eq!(envs["BG_CONFIG"], None);
    }

    #[test]
    fn the_shutdown_unit_is_the_fnv1a_hash_of_the_session_dir() {
        // Seen on a real core (herdr-core 0.1.23): this session dir's unit
        // was hc-shutdown-2f0f8082a07ec868.
        assert_eq!(anchor_unit(Path::new("/tmp/bgexp-EKWQLY/state/herdr-core/bg-426728")), "hc-shutdown-2f0f8082a07ec868.service");
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn show_output_parses_into_running_units_with_their_shutdown_units() {
        let s = "Id=hc-serve-f6d190ba.service\nBefore=shutdown.target\nAfter=basic.target hc-shutdown-2f0f8082a07ec868.service app.slice\nMainPID=426772\n\n\
                 Id=hc-hold-3fd58e09.service\nMainPID=0\nBefore=hc-shutdown-2f0f8082a07ec868.service\nAfter=\n\n\
                 Id=other.service\nMainPID=12\nAfter=\nBefore=\n";
        assert_eq!(parse_show(s), vec![Unit { id: "hc-serve-f6d190ba.service".into(), pid: 426772, anchors: vec!["hc-shutdown-2f0f8082a07ec868.service".into()] }]);
    }

    #[test]
    fn the_socket_is_read_from_a_nul_separated_environment() {
        assert_eq!(socket_in_environ(b"A=1\0HC_SOCKET=/tmp/bgt-x/hc.sock\0B=2\0"), Some(PathBuf::from("/tmp/bgt-x/hc.sock")));
        assert_eq!(socket_in_environ(b"XHC_SOCKET=/a\0HC_SOCKET=\0"), None);
    }

    #[test]
    fn only_a_specific_dir_ties_units_to_a_test() {
        assert!(!specific(Path::new("/")));
        assert!(!specific(Path::new("/tmp")));
        assert!(!specific(Path::new("tmp/x")));
        assert!(specific(Path::new("/tmp/bgt-x-abc")));
    }

    #[test]
    fn session_dirs_are_found_in_a_core_dir_and_in_a_root_of_cores() {
        let root = Root::new("sessions");
        for d in ["state/herdr-core/s0", "a/state/herdr-core/sa", "b/state/herdr-core/sb", "b/config"] {
            std::fs::create_dir_all(root.0.join(d)).unwrap();
        }
        let got: Vec<_> = session_dirs(&root.0).into_iter().map(|p| p.strip_prefix(&root.0).unwrap().to_path_buf()).collect();
        assert_eq!(got, ["a/state/herdr-core/sa", "b/state/herdr-core/sb", "state/herdr-core/s0"].map(PathBuf::from));
    }
}

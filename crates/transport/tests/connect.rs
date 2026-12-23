//! Transports against fake host commands (shell scripts in a temp dir), and
//! `local` against an isolated herdr-core when one is installed.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use battleground_transport::{Connection, Error, Target, Transports};
use futures_lite::future::block_on;
use futures_lite::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

/// A temp dir, removed on drop. Short: the core's unix socket lives here.
struct Dir(PathBuf);

impl Dir {
    /// A fresh, private (0700) dir with an unguessable name (mkdtemp). Under
    /// /tmp rather than $TMPDIR, to keep the socket path short.
    fn new(tag: &str) -> Self {
        let template = std::ffi::CString::new(format!("/tmp/bgtr-{tag}-XXXXXX")).unwrap();
        let mut buf = template.into_bytes_with_nul();
        // SAFETY: a writable, NUL-terminated template ending in XXXXXX.
        let p = unsafe { libc::mkdtemp(buf.as_mut_ptr().cast()) };
        assert!(!p.is_null(), "mkdtemp: {}", std::io::Error::last_os_error());
        buf.pop();
        Dir(PathBuf::from(String::from_utf8(buf).unwrap()))
    }

    /// An executable script `name` in this dir.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = self.0.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// Transports that find programs only here (then /bin, /usr/bin).
    fn transports(&self) -> Transports {
        Transports {
            search: vec![self.0.clone(), "/bin".into(), "/usr/bin".into()],
            grace: Duration::from_millis(300),
            forward_stderr: false,
            ..Transports::new()
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(argv: &[&str]) -> Target {
    Target { host: "fake".into(), transport: "command".into(), command: argv.iter().map(|s| s.to_string()).collect(), ..Default::default() }
}

fn read_line(conn: &mut BufReader<battleground_transport::Reader>) -> String {
    let mut line = String::new();
    block_on(conn.read_line(&mut line)).unwrap();
    line.trim_end().to_string()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks the pid exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_until(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(secs);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A host command that ignores stdin EOF and SIGTERM (like a link proxy
/// whose far end never closes) and has a child of its own. Writes
/// "PID CHILDPID" to `pidfile` once running.
fn stubborn_host(dir: &Dir, pidfile: &Path) -> PathBuf {
    dir.script(
        "stubborn",
        &format!(
            "trap '' TERM\nsleep 300 &\necho \"$$ $!\" > {p}.tmp && mv {p}.tmp {p}\nwhile :; do sleep 1; done",
            p = pidfile.display()
        ),
    )
}

fn read_pids(pidfile: &Path) -> Vec<i32> {
    wait_until("the host to start", 10, || pidfile.exists());
    std::fs::read_to_string(pidfile).unwrap().split_whitespace().map(|p| p.parse().unwrap()).collect()
}

#[test]
fn bytes_go_both_ways() {
    let dir = Dir::new("echo");
    let Connection { reader, mut writer, handle } = dir.transports().connect(&command(&["cat"])).unwrap();
    let mut r = BufReader::new(reader);
    block_on(async {
        writer.write_all(b"hello\n").await.unwrap();
        writer.flush().await.unwrap();
    });
    assert_eq!(read_line(&mut r), "hello");
    let info = handle.info();
    assert_eq!((info.host.as_str(), info.transport.as_str()), ("fake", "command"));
    assert!(info.argv[0].ends_with("/cat"), "{:?}", info.argv);
    // Closing our end is a normal end: cat exits 0, and we didn't stop it.
    block_on(writer.close()).unwrap();
    let closed = block_on(handle.closed());
    assert_eq!((closed.code, closed.by_us), (Some(0), false));
}

#[test]
fn a_dropped_connection_says_why() {
    let dir = Dir::new("drop");
    dir.script("flaky", "echo ready\necho 'ssh: connect to host box port 22: Connection refused' >&2\nexit 255");
    let conn = dir.transports().connect(&command(&["flaky"])).unwrap();
    let mut r = BufReader::new(conn.reader);
    assert_eq!(read_line(&mut r), "ready");
    // EOF first: that's how the protocol layer notices.
    let mut rest = Vec::new();
    assert_eq!(block_on(r.read_to_end(&mut rest)).unwrap(), 0);
    let closed = block_on(conn.handle.closed());
    assert_eq!((closed.code, closed.by_us, closed.is_permanent()), (Some(255), false, false));
    assert!(closed.stderr.contains("Connection refused"), "{closed:?}");
    let msg = closed.to_string();
    assert!(msg.starts_with("fake (command) lost after") && msg.ends_with("exit code 255: ssh: connect to host box port 22: Connection refused"), "{msg}");
}

#[test]
fn only_external_transports_report_facts() {
    let dir = Dir::new("facts");
    // As if a remote host said it over ssh.
    dir.script("chatty", "echo 'bg-net: latency-ms=1' >&2\necho ready\nexec cat");
    let conn = dir.transports().connect(&command(&["chatty"])).unwrap();
    let mut r = BufReader::new(conn.reader);
    assert_eq!(read_line(&mut r), "ready");
    conn.handle.close();
    let closed = block_on(conn.handle.closed());
    assert_eq!(conn.handle.latency(), None);
    assert!(closed.stderr.contains("bg-net: latency-ms=1"), "{closed:?}");
}

#[test]
fn stderr_that_isnt_utf8_doesnt_end_the_connection() {
    let dir = Dir::new("latin1");
    // A Latin-1 banner, then more stderr: an early close of our end would
    // kill it with SIGPIPE on the second write.
    dir.script("latin1", "printf 'caf\\351\\n' >&2\nsleep 0.2\necho 'second line' >&2\necho alive\nexec cat");
    let conn = dir.transports().connect(&command(&["latin1"])).unwrap();
    let mut r = BufReader::new(conn.reader);
    assert_eq!(read_line(&mut r), "alive");
    assert!(conn.handle.try_closed().is_none());
    conn.handle.close();
    let closed = block_on(conn.handle.closed());
    assert!(closed.stderr.contains("caf\u{fffd}") && closed.stderr.contains("second line"), "{closed:?}");
}

#[test]
fn unknown_transports_run_battleground_net_programs() {
    let dir = Dir::new("ext");
    dir.script(
        "battleground-net-fake",
        "[ \"$1\" = connect ] || exit 2\necho 'bg-net: latency-ms=7 path=direct' >&2\nshift\nfor a in \"$@\"; do echo \"$a\"; done\nexec cat",
    );
    let t = Target::new("box", "fake", &[("machine", "m1"), ("session", "bg")]);
    let conn = dir.transports().connect(&t).unwrap();
    let mut r = BufReader::new(conn.reader);
    assert_eq!([read_line(&mut r), read_line(&mut r), read_line(&mut r)], ["box", "hc connect --session bg", "machine=m1"]);
    wait_until("the latency report", 5, || conn.handle.latency().is_some());
    let info = conn.handle.info();
    assert_eq!((info.latency, info.facts.get("path").map(String::as_str)), (Some(Duration::from_millis(7)), Some("direct")));
    // The protocol's own measurements are averaged in.
    conn.handle.note_round_trip(Duration::from_millis(15));
    assert_eq!(conn.handle.latency(), Some(Duration::from_millis(8)));

    // An unknown name with no program behind it, and an entry its program rejects.
    let e = dir.transports().connect(&Target::new("box", "nope", &[])).err().unwrap();
    assert!(matches!(e, Error::NotFound { .. }) && e.to_string().contains("battleground-net-nope"), "{e}");
    // Exit 2 is "the entry is wrong", not worth retrying.
    dir.script("battleground-net-picky", "echo 'picky: needs machine=' >&2\nexit 2");
    let conn = dir.transports().connect(&Target::new("box", "picky", &[])).unwrap();
    let closed = block_on(conn.handle.closed());
    assert!(closed.is_permanent(), "{closed:?}");
}

#[test]
fn ssh_hands_the_service_to_the_remote_shell() {
    let dir = Dir::new("ssh");
    // A fake ssh that runs the remote command line locally with sh.
    dir.script("ssh", "for a in \"$@\"; do last=$a; done\necho \"args: $*\"\nexec sh -c \"$last\"");
    dir.script("fake-hc", "echo \"hc $*\"\nexec cat");
    let svc = format!("{} connect", dir.0.join("fake-hc").display());
    let t = Target::new("box", "ssh", &[("target", "me@box"), ("port", "2222"), ("service", &svc), ("session", "bg one")]);
    let conn = dir.transports().connect(&t).unwrap();
    let mut r = BufReader::new(conn.reader);
    let args = read_line(&mut r);
    assert!(args.contains("BatchMode=yes") && args.contains("-p 2222 -- me@box"), "{args}");
    assert_eq!(read_line(&mut r), "hc connect --session bg one");
    assert!(conn.handle.info().argv[0].starts_with(&dir.0.display().to_string()));
}

#[test]
fn closing_kills_the_whole_group_even_if_it_ignores_sigterm() {
    let dir = Dir::new("close");
    let pidfile = dir.0.join("pids");
    let host = stubborn_host(&dir, &pidfile);
    let conn = dir.transports().connect(&command(&[host.to_str().unwrap()])).unwrap();
    let pids = read_pids(&pidfile);
    assert!(pids.iter().all(|p| alive(*p)));
    let handle = conn.handle.clone();
    drop(conn);
    // Still alive through the clone.
    std::thread::sleep(Duration::from_millis(100));
    assert!(pids.iter().all(|p| alive(*p)) && handle.try_closed().is_none());
    drop(handle);
    wait_until("the host and its child to die", 5, || pids.iter().all(|p| !alive(*p)));
}

/// Prints `tty` when it can open a controlling terminal, else `no-tty`, to
/// stdout and to `out` when given.
fn tty_probe(dir: &Dir, out: Option<&Path>) -> PathBuf {
    let save = out.map(|o| format!("echo \"$r\" > {p}.tmp && mv {p}.tmp {p}\n", p = o.display())).unwrap_or_default();
    dir.script("ttyprobe", &format!("if (exec 3</dev/tty) 2>/dev/null; then r=tty; else r=no-tty; fi\n{save}echo \"$r\"\nexec cat"))
}

#[test]
fn the_command_has_no_terminal_and_leads_its_own_session() {
    let dir = Dir::new("tty");
    let probe = tty_probe(&dir, None);
    let conn = dir.transports().connect(&command(&[probe.to_str().unwrap()])).unwrap();
    let mut r = BufReader::new(conn.reader);
    assert_eq!(read_line(&mut r), "no-tty");
    let pid = conn.handle.info().pid as i32;
    // SAFETY: plain queries.
    let (sid, pgid) = unsafe { (libc::getsid(pid), libc::getpgid(pid)) };
    assert_eq!((sid, pgid), (pid, pid));
}

/// The same from a client that has a terminal (`bgr` in a shell): before,
/// the command shared it and a prompt stopped it on SIGTTIN.
#[test]
fn a_client_with_a_terminal_doesnt_lend_it_to_the_command() {
    let script = ["/usr/bin/script", "/bin/script"].into_iter().find(|p| Path::new(p).exists());
    let Some(script) = script else {
        eprintln!("skipped: no script(1) to give the client a terminal");
        return;
    };
    let dir = Dir::new("ctty");
    let out = dir.0.join("result");
    let probe = tty_probe(&dir, Some(&out));
    let exe = std::env::current_exe().unwrap().display().to_string();
    let helper = format!("{exe} helper_client --exact --nocapture --test-threads=1");
    let mut c = Command::new(script);
    if cfg!(target_os = "macos") {
        c.args(["-q", "/dev/null", "/bin/sh", "-c", &helper]);
    } else {
        c.args(["-q", "-e", "-c", &helper, "/dev/null"]);
    }
    let mut client = c.env("BG_TRANSPORT_HELPER", &probe).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_until("the probe to run", 10, || out.exists());
    let got = std::fs::read_to_string(&out).unwrap();
    let _ = client.kill();
    let _ = client.wait();
    assert_eq!(got.trim(), "no-tty");
}

#[test]
fn a_watch_doesnt_keep_the_connection_alive() {
    let dir = Dir::new("watch");
    let conn = dir.transports().connect(&command(&["cat"])).unwrap();
    let pid = conn.handle.info().pid as i32;
    let watch = conn.handle.watch();
    let waiter = std::thread::spawn(move || block_on(watch.closed()));
    drop(conn);
    let closed = waiter.join().unwrap();
    assert!(closed.by_us, "{closed:?}");
    assert!(!alive(pid));
}

/// Not a test on its own: `killed_client_leaves_nothing_running` runs this
/// binary again with BG_TRANSPORT_HELPER set, to be a client it can SIGKILL.
#[test]
fn helper_client() {
    let Ok(host) = std::env::var("BG_TRANSPORT_HELPER") else { return };
    let t = Transports { grace: Duration::from_millis(300), forward_stderr: false, ..Transports::new() };
    let _conn = t.connect(&command(&[&host])).unwrap();
    println!("connected");
    std::thread::sleep(Duration::from_secs(300));
}

#[test]
fn killed_client_leaves_nothing_running() {
    let dir = Dir::new("kill9");
    let pidfile = dir.0.join("pids");
    let host = stubborn_host(&dir, &pidfile);
    let mut client = Command::new(std::env::current_exe().unwrap())
        .args(["helper_client", "--exact", "--nocapture", "--test-threads=1"])
        .env("BG_TRANSPORT_HELPER", &host)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pids = read_pids(&pidfile);
    assert!(pids.iter().all(|p| alive(*p)));
    // SIGKILL: no destructor runs in the client.
    client.kill().unwrap();
    client.wait().unwrap();
    wait_until("the orphaned host and its child to die", 5, || pids.iter().all(|p| !alive(*p)));
}

/// `local` against an isolated core (never the user's). Skipped when
/// herdr-core isn't installed.
#[test]
fn local_reaches_an_isolated_core() {
    let Some(hc) = Transports::new().find("herdr-core") else {
        eprintln!("skipped: herdr-core isn't on PATH");
        return;
    };
    let dir = Dir::new("core");
    let isolate: Vec<(String, Option<String>)> = vec![
        ("XDG_STATE_HOME".into(), Some(dir.0.join("state").display().to_string())),
        ("XDG_CONFIG_HOME".into(), Some(dir.0.join("config").display().to_string())),
        ("HC_SESSION".into(), Some("bgtransport".into())),
        ("HC_SOCKET".into(), Some(dir.0.join("hc.sock").display().to_string())),
        ("XDG_RUNTIME_DIR".into(), None),
        ("HC_TERMINAL_SOCKET".into(), None),
        ("HC_TERMINAL_ID".into(), None),
    ];
    let stop = || {
        let mut c = Command::new(&hc);
        c.args(["server", "stop"]).stdout(Stdio::null()).stderr(Stdio::null());
        for (k, v) in &isolate {
            match v {
                Some(v) => c.env(k, v),
                None => c.env_remove(k),
            };
        }
        let _ = c.status();
    };
    let t = Transports { env: isolate.clone(), ..dir.transports() };
    let target = Target::new("local", "local", &[("service", &format!("{} connect", hc.display()))]);
    // The isolation wins over anything the local transport sets.
    let launch = t.launch(&target).unwrap();
    let socket = launch.env.iter().rev().find(|(k, _)| k == "HC_SOCKET").and_then(|(_, v)| v.clone());
    assert_eq!(socket, Some(dir.0.join("hc.sock").display().to_string()));

    let result = std::panic::catch_unwind(|| {
        let Connection { reader, mut writer, handle } = t.connect(&target).unwrap();
        let mut r = BufReader::new(reader);
        block_on(async {
            writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\",\"params\":{\"generation\":1}}\n").await.unwrap();
            writer.flush().await.unwrap();
        });
        let reply = read_line(&mut r);
        assert!(reply.contains("\"id\":1") && reply.contains("\"result\""), "{reply}");
        handle.close();
        assert!(block_on(handle.closed()).by_us);
    });
    stop();
    result.unwrap();
}

//! The running command behind a connection: its stream, its cleanup, and
//! the report when it ends.
//!
//! Cleanup has to hold when this process is SIGKILLed and no destructor runs
//! (spike-findings §19: a killed client left `battleground-link proxy`
//! running). So:
//! - the command runs in its own session and process group, which takes its
//!   children (ssh's ProxyCommand, …) with it, and has no controlling
//!   terminal, so it can't stop on a prompt;
//! - a watchdog `sh`, in another group and deaf to ^C, holds the read end of
//!   a pipe only we can write to. When we die, for any reason, the pipe hits
//!   EOF and it sends the group SIGTERM, then SIGKILL after the grace time;
//! - closing normally (or dropping the last half) does the same from here,
//!   then retires the watchdog.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
#[cfg(test)]
use std::path::Path;
use std::io::Write as _;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_lite::io::{AsyncRead, AsyncWrite};

use crate::{Error, Launch, Target, Transports};

/// Lines of the command's stderr kept for [`Closed`].
const STDERR_LINES: usize = 20;
/// Bytes of one stderr line that are read; the rest of a longer line is
/// skipped, so a command writing megabytes without a newline can't grow
/// our buffer without bound.
const STDERR_LINE_MAX: usize = 64 * 1024;
/// stderr lines starting with this carry facts about the link
/// (`bg-net: latency-ms=7 path=direct`).
const FACT_PREFIX: &str = "bg-net:";

/// A connected stream to a host's herdr-core. The connection lasts while any
/// of `reader`, `writer` or a [`Handle`] is alive; dropping the last one stops
/// the command (and everything it started).
pub struct Connection {
    pub reader: Reader,
    pub writer: Writer,
    pub handle: Handle,
}

/// Bytes from the far side. EOF (or an error) means the connection dropped;
/// [`Handle::closed`] says why.
pub struct Reader {
    io: Box<dyn AsyncRead + Send + Unpin>,
    _conn: Arc<Inner>,
}

/// Bytes to the far side. Closing it closes the pipe, so the far side
/// sees EOF (a half-close; the reader keeps working).
pub struct Writer {
    io: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    _conn: Arc<Inner>,
}

impl AsyncRead for Reader {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

fn writer_closed() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "writer closed")
}

impl AsyncWrite for Writer {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        match self.io.as_mut() {
            Some(io) => Pin::new(io).poll_write(cx, buf),
            None => Poll::Ready(Err(writer_closed())),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.io.as_mut() {
            Some(io) => Pin::new(io).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let Some(io) = self.io.as_mut() else { return Poll::Ready(Ok(())) };
        let r = std::task::ready!(Pin::new(io).poll_close(cx));
        // Drop the pipe itself: flushing alone doesn't send EOF.
        self.io = None;
        Poll::Ready(r)
    }
}

/// What a connection knows about itself.
#[derive(Clone, Debug)]
pub struct Info {
    pub host: String,
    /// `local`, `ssh`, `iroh`, `command`, or the external transport's name.
    pub transport: String,
    /// The command it runs.
    pub argv: Vec<String>,
    pub pid: u32,
    pub started: Instant,
    /// Round trip, when known: reported by the transport (`bg-net:
    /// latency-ms=N`) or measured by the protocol on top
    /// ([`Handle::note_round_trip`]).
    pub latency: Option<Duration>,
    /// Other `bg-net:` facts from the transport, e.g. `path=relay`.
    pub facts: BTreeMap<String, String>,
}

/// Why a connection ended.
#[derive(Clone, Debug)]
pub struct Closed {
    pub host: String,
    pub transport: String,
    /// The command's exit code, or the signal that ended it.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// We closed it ([`Handle::close`], or every half was dropped).
    pub by_us: bool,
    pub lasted: Duration,
    /// The end of what the command wrote to stderr.
    pub stderr: String,
    external: bool,
}

impl Closed {
    /// The transport said the entry itself is wrong (an external transport
    /// exiting 2): reconnecting won't help.
    pub fn is_permanent(&self) -> bool {
        self.external && self.code == Some(2)
    }
}

impl fmt::Display for Closed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}) ", self.host, self.transport)?;
        if self.by_us {
            write!(f, "closed")?;
        } else {
            write!(f, "lost after {:.1}s", self.lasted.as_secs_f32())?;
            match (self.code, self.signal) {
                (Some(c), _) => write!(f, ": exit code {c}")?,
                (None, Some(s)) => write!(f, ": killed by signal {s}")?,
                _ => {}
            }
            if let Some(last) = self.stderr.lines().rev().find(|l| !l.trim().is_empty()) {
                write!(f, ": {}", last.trim())?;
            }
        }
        Ok(())
    }
}

/// Control and facts for a running connection. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
}

impl Handle {
    pub fn info(&self) -> Info {
        self.inner.shared.info.lock().unwrap().clone()
    }

    pub fn latency(&self) -> Option<Duration> {
        self.inner.shared.info.lock().unwrap().latency
    }

    /// The protocol on top measured a round trip (a request and its reply).
    /// Kept as a moving average.
    pub fn note_round_trip(&self, rtt: Duration) {
        let mut info = self.inner.shared.info.lock().unwrap();
        info.latency = Some(match info.latency {
            Some(old) => old.mul_f64(0.875) + rtt.mul_f64(0.125),
            None => rtt,
        });
    }

    /// Set once the command has exited.
    pub fn try_closed(&self) -> Option<Closed> {
        self.watch().try_closed()
    }

    /// Wait until the command has exited, and say why. This `Handle` keeps
    /// the connection alive meanwhile; use [`Self::watch`] for a watcher
    /// that doesn't.
    pub async fn closed(&self) -> Closed {
        self.watch().closed().await
    }

    /// Stop it now: SIGTERM to its process group, SIGKILL after the grace
    /// time. Returns at once; [`Self::closed`] reports the end.
    pub fn close(&self) {
        self.inner.stop();
    }

    /// Something that waits for the end without keeping the connection
    /// alive (a `Handle` does: a task waiting on [`Self::closed`] would stop
    /// "drop the last half to close" from ever happening).
    pub fn watch(&self) -> Watch {
        Watch { shared: self.inner.shared.clone() }
    }
}

/// Reports a connection's end without keeping it alive. From [`Handle::watch`].
#[derive(Clone)]
pub struct Watch {
    shared: Arc<Shared>,
}

impl Watch {
    /// Set once the command has exited.
    pub fn try_closed(&self) -> Option<Closed> {
        self.shared.closed.lock().unwrap().clone()
    }

    /// Wait until the command has exited, and say why.
    pub async fn closed(&self) -> Closed {
        // Nothing is ever sent: the channel closing is the signal.
        let _ = self.shared.done.recv().await;
        self.try_closed().expect("set before the channel closes")
    }
}

/// Shared with the threads that wait on the process and read its stderr.
struct Shared {
    info: Mutex<Info>,
    closed: Mutex<Option<Closed>>,
    by_us: AtomicBool,
    done: async_channel::Receiver<()>,
    /// True once the group leader is reaped. Its id may then be reused, so
    /// nothing signals the group after that; the flag is set and read
    /// under this lock, so a signal can't cross a reap.
    reaped: Mutex<bool>,
    pgid: i32,
}

impl Shared {
    /// Signal the command's group, unless it's gone.
    fn signal(&self, sig: i32) {
        let reaped = self.reaped.lock().unwrap();
        if !*reaped {
            signal_group(self.pgid, sig);
        }
    }
}

struct Inner {
    shared: Arc<Shared>,
    grace: Duration,
}

impl Inner {
    fn stop(&self) {
        if self.shared.closed.lock().unwrap().is_some() || self.shared.by_us.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shared.signal(libc::SIGTERM);
        let (shared, grace) = (self.shared.clone(), self.grace);
        // Don't block whoever dropped us (often the UI thread).
        let _ = std::thread::Builder::new().name("bg-transport-stop".into()).spawn(move || {
            let until = Instant::now() + grace;
            while Instant::now() < until {
                if shared.closed.lock().unwrap().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            shared.signal(libc::SIGKILL);
        });
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

fn signal_group(pgid: i32, sig: i32) {
    if pgid > 1 {
        // SAFETY: plain syscall; a group that's gone gives ESRCH, which is fine.
        unsafe { libc::kill(-pgid, sig) };
    }
}

/// Kill a process group once its parent (us) is gone. `$1` is the grace
/// time in whole seconds. The group id comes first on stdin (the command
/// writes it itself, before it execs), then nothing until EOF. POSIX sh
/// only: `/bin/sh` is dash on Debian and Ubuntu, whose `kill` takes
/// `-s SIG --` but not `-SIG --`, and whose `sleep` may refuse fractions.
const WATCHDOG: &str = r#"trap '' INT HUP TERM QUIT
read pg || exit 0
while read _; do :; done
kill -s TERM -- "-$pg" 2>/dev/null
sleep "$1"
kill -s KILL -- "-$pg" 2>/dev/null"#;

/// The grace time as the watchdog's `sleep` takes it: whole seconds, rounded up.
fn grace_secs(grace: Duration) -> String {
    grace.as_secs_f64().ceil().max(1.0).to_string()
}

/// Start a watchdog. Its stdin is the pipe: the caller writes the group id
/// and then keeps the write end until it's done.
fn watchdog_in(shell: &str, grace: Duration) -> std::io::Result<std::process::Child> {
    std::process::Command::new(shell)
        .args(["-c", WATCHDOG, "battleground-transport-watchdog", &grace_secs(grace)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own group: a ^C meant for us mustn't take it out first.
        .process_group(0)
        .spawn()
}

/// `n` in decimal plus a newline, into `buf`, without allocating (it runs
/// between fork and exec). Returns the length.
fn pid_line(n: i32, buf: &mut [u8; 16]) -> usize {
    let mut digits = [0u8; 12];
    let (mut n, mut i) = (n.unsigned_abs(), 0);
    loop {
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        i += 1;
        if n == 0 {
            break;
        }
    }
    for j in 0..i {
        buf[j] = digits[i - 1 - j];
    }
    buf[i] = b'\n';
    i + 1
}

/// One line into `line`, newline included, keeping at most `max` bytes of
/// it and skipping the rest. Returns how many bytes were consumed (0 at EOF).
fn read_line_capped(r: &mut impl std::io::BufRead, line: &mut Vec<u8>, max: usize) -> std::io::Result<usize> {
    let mut used = 0;
    loop {
        let buf = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(used);
        }
        let (n, done) = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (buf.len(), false),
        };
        let room = max.saturating_sub(line.len());
        line.extend_from_slice(&buf[..n.min(room)]);
        r.consume(n);
        used += n;
        if done {
            return Ok(used);
        }
    }
}

/// Block until `pid` has exited, without reaping it: while it's a zombie,
/// its id (the group id) can't be reused.
fn wait_exited(pid: i32) {
    loop {
        // SAFETY: a zeroed siginfo_t is valid; waitid only writes it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: plain syscall on our own child.
        let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) };
        if r == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    }
}

pub(crate) fn spawn(env: &Transports, target: &Target, launch: Launch) -> Result<Connection, Error> {
    // The watchdog first, so the command is watched from its first
    // instruction: if we die at any point after the fork, the watchdog
    // still learns the group and kills it.
    let mut dog = watchdog_in("/bin/sh", env.grace).map_err(Error::Spawn)?;
    let kill_dog = |dog: &mut std::process::Child| {
        let _ = dog.kill();
        let _ = dog.wait();
    };
    // A copy of the watchdog's pipe above 2, so the child's stdio setup
    // can't land on it. Close-on-exec, so the command doesn't keep it.
    let dog_in = dog.stdin.as_ref().expect("piped").as_raw_fd();
    // SAFETY: plain fcntl on our own open fd.
    let tell = unsafe { libc::fcntl(dog_in, libc::F_DUPFD_CLOEXEC, 3) };
    if tell < 0 {
        let e = std::io::Error::last_os_error();
        kill_dog(&mut dog);
        return Err(Error::Spawn(e));
    }
    // SAFETY: a fresh fd that nothing else owns.
    let tell = unsafe { OwnedFd::from_raw_fd(tell) };
    let tell_fd = tell.as_raw_fd();

    let mut cmd = std::process::Command::new(&launch.program);
    cmd.args(&launch.args);
    // In the child, before it execs:
    // - a session of its own: its group leader (so the group can be killed
    //   whole) with no controlling terminal, so anything that would prompt
    //   (ssh's password or host-key question) fails at once instead of
    //   stopping on SIGTTIN in a background group of ours;
    // - it tells the watchdog its group id (its pid) itself, so there is no
    //   moment where it runs and the watchdog doesn't know it.
    // SAFETY: only async-signal-safe calls (setsid, getpid, write) and no
    // allocation.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let mut buf = [0u8; 16];
            let n = pid_line(libc::getpid(), &mut buf);
            if libc::write(tell_fd, buf.as_ptr().cast(), n) != n as isize {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    for (k, v) in &launch.env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let spawned = cmd.spawn();
    drop(tell);
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            // Before it can see EOF: the failed child may have told it a pid.
            kill_dog(&mut dog);
            return Err(match e.kind() {
                std::io::ErrorKind::NotFound => Error::NotFound {
                    program: launch.program.clone(),
                    hint: format!("host {:?}: {} isn't installed", target.host, launch.program),
                },
                _ => Error::Spawn(e),
            });
        }
    };
    let pid = child.id();
    let pgid = pid as i32;
    let stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    // Something failed after the spawn (out of fds or threads): kill the
    // group, reap the command and retire the watchdog, so neither is left
    // as a zombie.
    let fail = |e, child: &mut std::process::Child, dog: &mut std::process::Child| {
        // Not reaped yet, so the group id is still ours.
        signal_group(pgid, libc::SIGKILL);
        let _ = child.wait();
        kill_dog(dog);
        Error::Spawn(e)
    };
    let stdin = match async_io::Async::new(stdin) {
        Ok(s) => s,
        Err(e) => return Err(fail(e, &mut child, &mut dog)),
    };
    let stdout = match async_io::Async::new(stdout) {
        Ok(s) => s,
        Err(e) => return Err(fail(e, &mut child, &mut dog)),
    };

    let started = Instant::now();
    let external = !["local", "ssh", "iroh", "command"].contains(&target.transport.as_str());
    let (done_tx, done_rx) = async_channel::bounded::<()>(1);
    let shared = Arc::new(Shared {
        info: Mutex::new(Info {
            host: target.host.clone(),
            transport: target.transport.clone(),
            argv: launch.argv(),
            pid,
            started,
            latency: None,
            facts: BTreeMap::new(),
        }),
        closed: Mutex::new(None),
        by_us: AtomicBool::new(false),
        done: done_rx,
        reaped: Mutex::new(false),
        pgid,
    });

    // stderr: keep the tail, pick out facts, pass the rest on.
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    let (err_done_tx, err_done_rx) = std::sync::mpsc::channel::<()>();
    {
        let (shared, tail, forward) = (shared.clone(), tail.clone(), env.forward_stderr);
        // Only an external transport's own lines are facts. ssh forwards the
        // remote's stderr, which mustn't get to set our latency.
        let facts_from = external.then_some(FACT_PREFIX);
        let spawned = std::thread::Builder::new()
            .name(format!("bg-transport-err-{}", target.host))
            .spawn(move || {
                let mut r = std::io::BufReader::new(stderr);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match read_line_capped(&mut r, &mut line, STDERR_LINE_MAX) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            // Never close the pipe while the command lives: its next
                            // write would get SIGPIPE. Swallow the rest.
                            let _ = std::io::copy(&mut r, &mut std::io::sink());
                            break;
                        }
                    }
                    // Not every program writes UTF-8 (a Latin-1 banner, a plugin's junk).
                    let line = String::from_utf8_lossy(&line);
                    let text = line.trim_end();
                    if let Some(facts) = facts_from.and_then(|p| text.strip_prefix(p)) {
                        let mut info = shared.info.lock().unwrap();
                        for (k, v) in facts.split_whitespace().filter_map(|kv| kv.split_once('=')) {
                            if k == "latency-ms"
                                && let Ok(ms) = v.parse::<f64>()
                            {
                                info.latency = Some(Duration::from_secs_f64(ms.max(0.0) / 1000.0));
                            }
                            info.facts.insert(k.into(), v.into());
                        }
                        continue;
                    }
                    if forward {
                        // Our own stderr may be a closed pipe (`bgr … 2>&1 | head`).
                        let _ = writeln!(std::io::stderr(), "{text}");
                    }
                    let mut t = tail.lock().unwrap();
                    if t.len() == STDERR_LINES {
                        t.pop_front();
                    }
                    t.push_back(text.chars().take(500).collect());
                }
                drop(err_done_tx);
            });
        if let Err(e) = spawned {
            return Err(fail(e, &mut child, &mut dog));
        }
    }

    // Wait for the exit, finish off the group, write the report.
    {
        let (shared, host, transport) = (shared.clone(), target.host.clone(), target.transport.clone());
        // Handed to the thread through a slot, so a failed thread spawn
        // gives them back to be reaped here.
        let slot = Arc::new(Mutex::new(Some((child, dog))));
        let theirs = slot.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("bg-transport-wait-{}", target.host))
            .spawn(move || {
                let Some((mut child, mut dog)) = theirs.lock().unwrap().take() else { return };
                wait_exited(pgid);
                let status = {
                    let mut reaped = shared.reaped.lock().unwrap();
                    // Whatever it left behind in its group goes too. The
                    // leader is a zombie still, so the id is still its group's.
                    signal_group(pgid, libc::SIGKILL);
                    let status = child.wait().ok();
                    *reaped = true;
                    status
                };
                // Let stderr drain, but don't hang on a grandchild holding it.
                let _ = err_done_rx.recv_timeout(Duration::from_millis(300));
                kill_dog(&mut dog);
                let stderr = tail.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
                *shared.closed.lock().unwrap() = Some(Closed {
                    host,
                    transport,
                    code: status.and_then(|s| s.code()),
                    signal: status.and_then(|s| s.signal()),
                    by_us: shared.by_us.load(Ordering::SeqCst),
                    lasted: started.elapsed(),
                    stderr,
                    external,
                });
                drop(done_tx);
            });
        if let Err(e) = spawned
            && let Some((mut child, mut dog)) = slot.lock().unwrap().take()
        {
            return Err(fail(e, &mut child, &mut dog));
        }
    }

    let inner = Arc::new(Inner { shared, grace: env.grace });
    Ok(Connection {
        reader: Reader { io: Box::new(stdout), _conn: inner.clone() },
        writer: Writer { io: Some(Box::new(stdin)), _conn: inner.clone() },
        handle: Handle { inner },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Launch, Target, Transports};
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks the pid exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// exec fails after the child told the watchdog its pid: an error, and
    /// the watchdog is gone before it could signal anything.
    #[test]
    fn a_failed_exec_is_an_error_and_retires_the_watchdog() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let env = Transports { forward_stderr: false, ..Transports::new() };
        let target = Target::new("x", "command", &[]);
        let launch = Launch { program: "/nonexistent/battleground-test".into(), args: Vec::new(), env: Vec::new() };
        let before = watchdogs();
        let e = spawn(&env, &target, launch).err().expect("an error");
        assert!(matches!(e, Error::NotFound { .. }), "{e}");
        let until = Instant::now() + Duration::from_secs(2);
        while watchdogs().len() > before.len() {
            assert!(Instant::now() < until, "a watchdog stayed");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Tests that start watchdogs, so they can count them.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    /// Our own watchdog children.
    fn watchdogs() -> Vec<String> {
        let out = std::process::Command::new("/bin/ps").args(["-o", "pid=,ppid=,command="]).arg("-ax").output().unwrap();
        let me = std::process::id().to_string();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains("battleground-transport-watchdog") && l.split_whitespace().nth(1) == Some(me.as_str()))
            .map(String::from)
            .collect()
    }

    #[test]
    fn pid_lines() {
        let mut b = [0u8; 16];
        for n in [0, 7, 10, 4242, 99999, i32::MAX] {
            let len = pid_line(n, &mut b);
            assert_eq!(&b[..len], format!("{n}\n").as_bytes());
        }
    }

    #[test]
    fn long_stderr_lines_are_capped() {
        let mut input = vec![b'x'; 200_000];
        input.extend_from_slice(b"\nnext\n");
        let mut r = std::io::BufReader::with_capacity(4096, &input[..]);
        let mut line = Vec::new();
        assert_eq!(read_line_capped(&mut r, &mut line, 1000).unwrap(), 200_001);
        assert_eq!(line.len(), 1000);
        line.clear();
        assert_eq!(read_line_capped(&mut r, &mut line, 1000).unwrap(), 5);
        assert_eq!(line, b"next\n");
        line.clear();
        assert_eq!(read_line_capped(&mut r, &mut line, 1000).unwrap(), 0);
    }

    #[test]
    fn grace_is_whole_seconds() {
        assert_eq!(grace_secs(Duration::from_millis(300)), "1");
        assert_eq!(grace_secs(Duration::from_secs(1)), "1");
        assert_eq!(grace_secs(Duration::from_millis(1500)), "2");
    }

    /// The watchdog under every shell we can find, not just this machine's
    /// `/bin/sh` (bash on macOS hid a dash-only failure once).
    #[test]
    fn the_watchdog_kills_the_group_under_each_shell() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let mut shells: Vec<String> = ["/bin/sh", "/bin/dash", "/bin/bash"].iter().filter(|s| Path::new(s).exists()).map(|s| s.to_string()).collect();
        let path = std::env::var_os("PATH").unwrap_or_default();
        for name in ["dash", "busybox"] {
            if let Some(p) = std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file()) {
                let p = p.canonicalize().unwrap_or(p).display().to_string();
                if !shells.contains(&p) {
                    shells.push(p);
                }
            }
        }
        for shell in shells {
            let busybox = shell.ends_with("busybox");
            // A group that ignores SIGTERM, so only the SIGKILL after the grace time ends it.
            let mut group = std::process::Command::new("/bin/sh")
                .args(["-c", "trap '' TERM; sleep 300 & while :; do sleep 1; done"])
                .process_group(0)
                .spawn()
                .unwrap();
            let pgid = group.id() as i32;
            // Killed even when an assert fails.
            struct Reap(i32);
            impl Drop for Reap {
                fn drop(&mut self) {
                    signal_group(self.0, libc::SIGKILL);
                }
            }
            let _reap = Reap(pgid);
            let mut dog = if busybox {
                // `busybox sh -c SCRIPT NAME ARG`
                let mut w = std::process::Command::new(&shell)
                    .args(["sh", "-c", WATCHDOG, "watchdog", "1"])
                    .stdin(Stdio::piped())
                    .process_group(0)
                    .spawn()
                    .unwrap();
                w.stdin.as_mut().unwrap().write_all(format!("{pgid}\n").as_bytes()).unwrap();
                w
            } else {
                let mut w = watchdog_in(&shell, Duration::from_millis(300)).unwrap();
                w.stdin.as_mut().unwrap().write_all(format!("{pgid}\n").as_bytes()).unwrap();
                w
            };
            std::thread::sleep(Duration::from_millis(100));
            assert!(alive(pgid), "{shell}: the group died early");
            // Our end of the pipe goes, as when we die.
            drop(dog.stdin.take());
            let until = Instant::now() + Duration::from_secs(5);
            while group.try_wait().unwrap().is_none() {
                assert!(Instant::now() < until, "{shell}: the watchdog didn't kill the group");
                std::thread::sleep(Duration::from_millis(20));
            }
            // And the rest of the group (the `sleep 300`).
            let until = Instant::now() + Duration::from_secs(2);
            // SAFETY: signal 0 only checks the group exists.
            while unsafe { libc::kill(-pgid, 0) } == 0 {
                assert!(Instant::now() < until, "{shell}: something in the group survived");
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = dog.wait();
            eprintln!("watchdog ok under {shell}");
        }
    }
}

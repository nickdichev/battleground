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
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_lite::io::{AsyncBufReadExt as _, AsyncRead, AsyncWrite, BufReader};

use crate::{Error, Launch, Target, Transports};

/// Lines of the command's stderr kept for [`Closed`].
const STDERR_LINES: usize = 20;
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
        self.inner.shared.closed.lock().unwrap().clone()
    }

    /// Wait until the command has exited, and say why.
    pub async fn closed(&self) -> Closed {
        // Nothing is ever sent: the channel closing is the signal.
        let _ = self.inner.shared.done.recv().await;
        self.try_closed().expect("set before the channel closes")
    }

    /// Stop it now: SIGTERM to its process group, SIGKILL after the grace
    /// time. Returns at once; [`Self::closed`] reports the end.
    pub fn close(&self) {
        self.inner.stop();
    }
}

/// Shared with the threads that wait on the process and read its stderr.
struct Shared {
    info: Mutex<Info>,
    closed: Mutex<Option<Closed>>,
    by_us: AtomicBool,
    done: async_channel::Receiver<()>,
}

struct Inner {
    shared: Arc<Shared>,
    pgid: i32,
    grace: Duration,
}

impl Inner {
    fn stop(&self) {
        if self.shared.closed.lock().unwrap().is_some() || self.shared.by_us.swap(true, Ordering::SeqCst) {
            return;
        }
        signal_group(self.pgid, libc::SIGTERM);
        let (shared, pgid, grace) = (self.shared.clone(), self.pgid, self.grace);
        // Don't block whoever dropped us (often the UI thread).
        let _ = std::thread::Builder::new().name("bg-transport-stop".into()).spawn(move || {
            let until = Instant::now() + grace;
            while Instant::now() < until {
                if shared.closed.lock().unwrap().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            signal_group(pgid, libc::SIGKILL);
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
/// time in whole seconds; the group id comes first on stdin, then nothing
/// until EOF. POSIX sh only: `/bin/sh` is dash on Debian and Ubuntu, whose
/// `kill` takes `-s SIG --` but not `-SIG --`, and whose `sleep` may refuse
/// fractions.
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

fn watchdog(pgid: i32, grace: Duration) -> std::io::Result<std::process::Child> {
    watchdog_in("/bin/sh", pgid, grace)
}

fn watchdog_in(shell: &str, pgid: i32, grace: Duration) -> std::io::Result<std::process::Child> {
    let mut w = std::process::Command::new(shell)
        .args(["-c", WATCHDOG, "battleground-transport-watchdog", &grace_secs(grace)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Its own group: a ^C meant for us mustn't take it out first.
        .process_group(0)
        .spawn()?;
    // Keep the pipe open (its write end lives in `w`, which we keep).
    w.stdin.as_mut().expect("piped").write_all(format!("{pgid}\n").as_bytes())?;
    Ok(w)
}

pub(crate) fn spawn(env: &Transports, target: &Target, launch: Launch) -> Result<Connection, Error> {
    let mut cmd = std::process::Command::new(&launch.program);
    cmd.args(&launch.args);
    // A session of its own: its group leader (so the group can be killed
    // whole) with no controlling terminal, so anything that would prompt
    // (ssh's password or host-key question) fails at once instead of
    // stopping on SIGTTIN in a background group of ours.
    // SAFETY: setsid is async-signal-safe; it can't fail in a fresh child.
    unsafe {
        cmd.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    for (k, v) in &launch.env {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    let mut cmd = async_process::Command::from(cmd);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            Error::NotFound { program: launch.program.clone(), hint: format!("host {:?}: {} isn't installed", target.host, launch.program) }
        }
        _ => Error::Spawn(e),
    })?;
    let pid = child.id();
    let pgid = pid as i32;
    let fail = |e| {
        signal_group(pgid, libc::SIGKILL);
        Error::Spawn(e)
    };
    let mut dog = watchdog(pgid, env.grace).map_err(fail)?;

    let stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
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
    });

    // stderr: keep the tail, pick out facts, pass the rest on.
    let tail = Arc::new(Mutex::new(VecDeque::<String>::new()));
    let (err_done_tx, err_done_rx) = std::sync::mpsc::channel::<()>();
    {
        let (shared, tail, forward) = (shared.clone(), tail.clone(), env.forward_stderr);
        std::thread::Builder::new()
            .name(format!("bg-transport-err-{}", target.host))
            .spawn(move || {
                let mut r = BufReader::new(stderr);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    match futures_lite::future::block_on(r.read_until(b'\n', &mut line)) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            // Never close the pipe while the command lives: its next
                            // write would get SIGPIPE. Swallow the rest.
                            let _ = futures_lite::future::block_on(futures_lite::io::copy(r, futures_lite::io::sink()));
                            break;
                        }
                    }
                    // Not every program writes UTF-8 (a Latin-1 banner, a plugin's junk).
                    let line = String::from_utf8_lossy(&line);
                    let text = line.trim_end();
                    if let Some(facts) = text.strip_prefix(FACT_PREFIX) {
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
            })
            .map_err(fail)?;
    }

    // Wait for the exit, finish off the group, write the report.
    {
        let (shared, host, transport) = (shared.clone(), target.host.clone(), target.transport.clone());
        std::thread::Builder::new()
            .name(format!("bg-transport-wait-{}", target.host))
            .spawn(move || {
                let status = futures_lite::future::block_on(child.status()).ok();
                // Whatever it left behind in its group goes too.
                signal_group(pgid, libc::SIGKILL);
                // Let stderr drain, but don't hang on a grandchild holding it.
                let _ = err_done_rx.recv_timeout(Duration::from_millis(300));
                let _ = dog.kill();
                let _ = dog.wait();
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
            })
            .map_err(fail)?;
    }

    let inner = Arc::new(Inner { shared, pgid, grace: env.grace });
    Ok(Connection {
        reader: Reader { io: Box::new(stdout), _conn: inner.clone() },
        writer: Writer { io: Some(Box::new(stdin)), _conn: inner.clone() },
        handle: Handle { inner },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks the pid exists.
        unsafe { libc::kill(pid, 0) == 0 }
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
                watchdog_in(&shell, pgid, Duration::from_millis(300)).unwrap()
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

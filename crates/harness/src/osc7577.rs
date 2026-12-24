//! OSC 7577, herdr-core's program resume protocol (0.1.23).
//!
//! A program in a kept terminal (`hc run --keep`, `terminal.keep`) tells the
//! core how to bring it back: if it is lost (holder or core gone, death by
//! signal), the core runs that command in the same terminal instead of a
//! shell. Format, from `crates/herdr-core/src/resume/protocol.rs` at v0.1.23:
//!
//! ```text
//! ESC ] 7577 ; pid=<n>:time=<unix s>:argv=<b64>,<b64>...[:cwd=<b64>]:mac=<hex> BEL
//! ESC ] 7577 ; pid=<n>:time=<unix s>:clear=1:mac=<hex> BEL
//! ```
//!
//! `mac` is lowercase hex SHA-256 of `<body> ":" <token>`, where the token is
//! the terminal's `OSC7577_TOKEN` (never sent). `time` must be within 60 s of
//! the core's clock. The core accepts it from any process in the terminal's
//! tree and rejects a pid outside it (checked by hand against 0.1.23, see
//! the design doc); a hook writing to `/dev/tty` works.
//!
//! # Which pid
//!
//! A record **belongs to the pid in it** (herdr-core `src/resume.rs`, v0.1.23).
//! The core drops it 2 s after that process exits (`EXIT_GRACE_MS`), and uses
//! it only once its owner is gone. So the pid must be the **agent's own
//! long-lived process** (Claude), never the hook's own pid and never a shell
//! the agent started to run the hook: a record owned by a `sh -c` that
//! exits with the hook is gone 2 s later and the resume silently never
//! happens. `getppid()` is the agent only when the agent runs the hook with
//! no shell in between, which a compound hook command does not guarantee.
//! Get it with [`agent_pid`], or from hc: `Terminal.pid` of `$HC_TERMINAL_ID`
//! (the agent when it is the terminal's root, which is how Battleground
//! launches it).

use std::io::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use sha2::{Digest, Sha256};

use crate::Resume;

/// Set by herdr-core in each terminal's environment.
pub const ENV_TOKEN: &str = "OSC7577_TOKEN";
/// The core drops longer frames (opener and terminator included).
pub const MAX_FRAME: usize = 8192;
const OPEN: &[u8] = b"\x1b]7577;";

fn mac(body: &str, token: &str) -> String {
    let mut h = Sha256::new();
    h.update(body.as_bytes());
    h.update(b":");
    h.update(token.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The frame that sets or clears `pid`'s resume command.
pub fn encode(resume: &Resume, pid: u32, token: &str, unix_secs: u64) -> Result<Vec<u8>> {
    let mut body = format!("pid={pid}:time={unix_secs}");
    match resume {
        Resume::Set { argv, cwd } => {
            ensure!((1..=64).contains(&argv.len()), "a resume command has 1 to 64 arguments, not {}", argv.len());
            let program = &argv[0];
            ensure!(
                program.starts_with('/') || (!program.is_empty() && !program.starts_with('-') && !program.contains('/')),
                "resume program {program:?} must be an absolute path or a bare name"
            );
            if let Some(arg) = argv.iter().find(|a| a.chars().any(char::is_control)) {
                bail!("resume argument {arg:?} has a control character");
            }
            body.push_str(":argv=");
            body.push_str(&argv.iter().map(|a| B64.encode(a)).collect::<Vec<_>>().join(","));
            if let Some(cwd) = cwd {
                ensure!(cwd.starts_with('/'), "resume cwd {cwd:?} must be absolute");
                body.push_str(":cwd=");
                body.push_str(&B64.encode(cwd));
            }
        }
        Resume::Clear => body.push_str(":clear=1"),
    }
    let mac = mac(&body, token);
    let frame = [OPEN, body.as_bytes(), b":mac=", mac.as_bytes(), b"\x07"].concat();
    ensure!(frame.len() <= MAX_FRAME, "resume command too long ({} bytes, at most {MAX_FRAME})", frame.len());
    Ok(frame)
}

/// Check and read a frame the way herdr-core does (MAC, clock skew, fields).
/// For tests and debugging; the core does its own.
pub fn decode(frame: &[u8], token: &str, now_secs: u64) -> Result<(u32, Resume)> {
    let inner = frame.strip_prefix(OPEN).context("not OSC 7577")?;
    let inner = inner.strip_suffix(b"\x07").or_else(|| inner.strip_suffix(b"\x1b\\")).context("unterminated")?;
    let text = std::str::from_utf8(inner)?;
    let (body, got) = text.rsplit_once(":mac=").context("no mac")?;
    ensure!(mac(body, token) == got, "bad mac");
    let field = |k: &str| body.split(':').find_map(|f| f.strip_prefix(k)?.strip_prefix('='));
    let pid: u32 = field("pid").context("no pid")?.parse()?;
    let time: u64 = field("time").context("no time")?.parse()?;
    ensure!(now_secs.abs_diff(time) <= 60, "time {time} is more than 60 s from {now_secs}");
    let decode = |s: &str| -> Result<String> { Ok(String::from_utf8(B64.decode(s)?)?) };
    let resume = match (field("argv"), field("clear")) {
        (Some(argv), None) => Resume::Set {
            argv: argv.split(',').map(decode).collect::<Result<_>>()?,
            cwd: field("cwd").map(decode).transpose()?,
        },
        (None, Some("1")) => Resume::Clear,
        _ => bail!("needs argv or clear=1"),
    };
    Ok((pid, resume))
}

/// Whether this process runs inside a herdr-core terminal that takes OSC 7577.
pub fn token_from_env() -> Option<String> {
    std::env::var(ENV_TOKEN).ok().filter(|t| !t.is_empty())
}

/// The nearest ancestor of this process whose command (`ps comm`, a name or a
/// path) satisfies `is_agent`: the agent a hook runs under, however many
/// shells sit between. None when there isn't one (or `ps` is missing).
///
/// Uses `ps`; the command name can be truncated (Linux, 15 characters) and
/// is the real executable, which for a node-based agent may be `node`. Check
/// what the agent shows up as before relying on it; hc's `Terminal.pid` is the
/// other way.
pub fn ancestor_pid(is_agent: impl Fn(&str) -> bool) -> Option<u32> {
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..32 {
        if pid <= 1 {
            return None;
        }
        let out = std::process::Command::new("ps").args(["-o", "ppid=,comm=", "-p", &pid.to_string()]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let (ppid, comm) = text.trim().split_once(char::is_whitespace)?;
        if is_agent(comm.trim()) {
            return Some(pid);
        }
        pid = ppid.trim().parse().ok()?;
    }
    None
}

/// [`ancestor_pid`] for a program by file name (`"claude"`).
pub fn agent_pid(program: &str) -> Option<u32> {
    ancestor_pid(|comm| crate::program_name(comm) == program)
}

/// Send `resume` for process `pid` to its terminal, unchecked. Prefer
/// [`send_in`], which makes sure the frame reaches the herdr-core terminal
/// and not a multiplexer nested in it. A hook's stdout goes to its program,
/// not the terminal, so this opens `/dev/tty`, else the terminal device of
/// `pid` ([`tty_of`]).
///
/// Claude Code 2.1.333 runs its hooks in a session of their own, without a
/// controlling terminal (`/dev/tty`: "Device not configured"; checked with a
/// real Claude in T5), so for a hook the second way is the one that works:
/// the agent's own terminal, written to as any program of the user's can.
/// Errors when there is no token (not under herdr-core) or neither terminal
/// can be opened.
///
/// **`pid` must be the agent's own process** (see the module docs), not the
/// hook's parent: the core drops the record 2 s after its owner exits.
pub fn send(resume: &Resume, pid: u32) -> Result<()> {
    let token = token_from_env().context("no OSC7577_TOKEN: not in a herdr-core terminal")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let frame = encode(resume, pid, &token, now)?;
    let open = |p: &std::path::Path| std::fs::OpenOptions::new().write(true).open(p);
    let mut tty = match open(std::path::Path::new("/dev/tty")) {
        Ok(t) => t,
        Err(e) => {
            let dev = tty_of(pid).with_context(|| format!("open /dev/tty: {e}; and process {pid} has no terminal"))?;
            open(&dev).with_context(|| format!("open /dev/tty: {e}; open {}", dev.display()))?
        }
    };
    tty.write_all(&frame)?;
    Ok(())
}

/// [`send`], but only into the herdr-core terminal itself, whose root
/// process is `terminal_root` (hc's `Terminal.pid`): the device written to
/// is `pid`'s own terminal ([`tty_of`]), and it must be the root's. When the
/// agent runs inside tmux, screen or any terminal nested in the herdr one,
/// its device is the multiplexer's, which swallows the frame, and nothing
/// would be registered while the write "worked": that is an error here, so
/// the caller keeps the fallback (`bg.restore`).
///
/// The device is opened without becoming a controlling terminal and
/// without blocking (`O_NOCTTY | O_NONBLOCK`: a stopped terminal fails the
/// write instead of hanging the hook), and must be a character device this
/// user owns.
pub fn send_in(resume: &Resume, pid: u32, terminal_root: u32) -> Result<()> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _};
    let token = token_from_env().context("no OSC7577_TOKEN: not in a herdr-core terminal")?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let frame = encode(resume, pid, &token, now)?;
    let dev = tty_of(pid).with_context(|| format!("process {pid} has no terminal"))?;
    let want = tty_of(terminal_root).with_context(|| format!("the terminal's process {terminal_root} has no terminal"))?;
    ensure!(dev == want, "process {pid} runs in {}, not this terminal's {} (tmux, screen?)", dev.display(), want.display());
    let mut tty = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(&dev)
        .with_context(|| format!("open {}", dev.display()))?;
    let meta = tty.metadata()?;
    // SAFETY: getuid has no preconditions and can't fail.
    let me = unsafe { libc::getuid() };
    ensure!(meta.file_type().is_char_device(), "{} isn't a terminal device", dev.display());
    ensure!(meta.uid() == me, "{} isn't this user's", dev.display());
    write_within(&mut tty, &frame, std::time::Duration::from_secs(2)).with_context(|| format!("write to {}", dev.display()))
}

/// Write all of `buf` to a non-blocking `f` (a terminal takes about 1 KiB
/// at a time), waiting for room at most `d` in all.
fn write_within(f: &mut std::fs::File, buf: &[u8], d: std::time::Duration) -> Result<()> {
    use std::io::Write as _;
    use std::os::fd::AsRawFd as _;
    let end = std::time::Instant::now() + d;
    let mut off = 0;
    while off < buf.len() {
        match f.write(&buf[off..]) {
            Ok(0) => bail!("the terminal took nothing"),
            Ok(n) => off += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let left = end.saturating_duration_since(std::time::Instant::now());
                ensure!(!left.is_zero(), "the terminal took only {off} of {} bytes in {d:?} (stopped?)", buf.len());
                let mut p = libc::pollfd { fd: f.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
                // SAFETY: one valid pollfd, for an fd `f` keeps open.
                unsafe { libc::poll(&mut p, 1, left.as_millis().min(100) as i32) };
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// The terminal device of process `pid` (`ps -o tty=`): `/dev/ttys054` on
/// macOS, `/dev/pts/3` on Linux. None when it has none (`??`, `?`) or `ps`
/// says something else.
pub fn tty_of(pid: u32) -> Option<std::path::PathBuf> {
    let out = std::process::Command::new("ps").args(["-o", "tty=", "-p", &pid.to_string()]).output().ok()?;
    tty_path(String::from_utf8_lossy(&out.stdout).trim())
}

fn tty_path(name: &str) -> Option<std::path::PathBuf> {
    let name = name.strip_prefix("/dev/").unwrap_or(name);
    let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    let ok = match name.split_once('/') {
        Some(("pts", n)) => plain(n),
        None => name.starts_with("tty") && plain(name),
        _ => false,
    };
    ok.then(|| std::path::Path::new("/dev").join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "a2fec13294753e34be1d2d39b5907aad";

    #[test]
    fn set_round_trips() {
        let resume = Resume::Set { argv: vec!["claude".into(), "--resume".into(), "abc".into()], cwd: Some("/work".into()) };
        let frame = encode(&resume, 4242, TOKEN, 1_795_543_200).unwrap();
        let text = String::from_utf8(frame.clone()).unwrap();
        assert!(text.starts_with("\x1b]7577;pid=4242:time=1795543200:argv=Y2xhdWRl,LS1yZXN1bWU=,YWJj:cwd=L3dvcms=:mac="));
        assert_eq!(decode(&frame, TOKEN, 1_795_543_230).unwrap(), (4242, resume));
        assert!(decode(&frame, "other", 1_795_543_200).is_err(), "wrong token");
        assert!(decode(&frame, TOKEN, 1_795_543_261).is_err(), "too old");
    }

    #[test]
    fn clear_round_trips() {
        let frame = encode(&Resume::Clear, 7, TOKEN, 100).unwrap();
        assert!(String::from_utf8_lossy(&frame).contains("pid=7:time=100:clear=1:mac="));
        assert_eq!(decode(&frame, TOKEN, 100).unwrap(), (7, Resume::Clear));
    }

    #[test]
    fn terminal_devices_from_ps() {
        assert_eq!(tty_path("ttys054"), Some("/dev/ttys054".into()));
        assert_eq!(tty_path("pts/3"), Some("/dev/pts/3".into()));
        assert_eq!(tty_path("/dev/pts/3"), Some("/dev/pts/3".into()));
        for bad in ["??", "?", "", "pts/../x", "../etc/passwd", "console", "tty/../../x"] {
            assert_eq!(tty_path(bad), None, "{bad}");
        }
        // This test process: whatever ps says is a device or nothing.
        if let Some(p) = tty_of(std::process::id()) {
            assert!(p.starts_with("/dev"), "{}", p.display());
        }
    }

    #[test]
    fn refuses_what_the_core_refuses() {
        let set = |argv: &[&str], cwd: Option<&str>| Resume::Set {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: cwd.map(String::from),
        };
        assert!(encode(&set(&[], None), 1, TOKEN, 1).is_err());
        assert!(encode(&set(&["bin/claude"], None), 1, TOKEN, 1).is_err());
        assert!(encode(&set(&["-x"], None), 1, TOKEN, 1).is_err());
        assert!(encode(&set(&["claude", "a\nb"], None), 1, TOKEN, 1).is_err());
        assert!(encode(&set(&["claude"], Some("rel")), 1, TOKEN, 1).is_err());
        assert!(encode(&set(&["/bin/claude"], Some("/")), 1, TOKEN, 1).is_ok());
        let long = "x".repeat(MAX_FRAME);
        assert!(encode(&set(&["claude", &long], None), 1, TOKEN, 1).is_err());
    }
}

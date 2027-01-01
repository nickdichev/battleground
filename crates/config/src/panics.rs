//! The panic log: a panic hook that appends every panic (message, where,
//! which thread, a backtrace) to [`log_path`], for the app and `bgr`.
//!
//! `bgr hook` does not install it: a hook must never fail and never take
//! over 4 s, and capturing a backtrace reads the binary's debug info.
//!
//! The hook chains: it writes the log, then calls the hook that was there
//! before (Rust's default, which prints "thread '…' panicked at …" to
//! stderr and, with `RUST_BACKTRACE`, a backtrace). It never panics (a panic
//! inside a panic hook aborts the process): every write error is ignored,
//! and it touches no lock of ours, so it cannot deadlock on one the
//! panicking thread holds. It waits only on the disk and on std's backtrace
//! symbolizer (the first backtrace of a run can take about a second).
//!
//! The log grows by one entry per panic. Past [`KEEP`] bytes it is moved to
//! `panic.log.old` (replacing the last one) and a new one started.
//!
//! In `bgr` only, a failed print to stdout or stderr is neither logged nor
//! counted (see [`skipped`]): until `bgr` restores the default SIGPIPE
//! (plan item 3.6), every `bgr … | head` panics that way, and its entries
//! would push real panics out of the log. The app logs every panic: its
//! `eprintln!`s fail only when something is wrong.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Past this size the log is rotated before the next entry.
pub const KEEP: u64 = 1 << 20;

/// Panics in this process since the hook was installed.
static PANICS: AtomicU64 = AtomicU64::new(0);

/// `$XDG_STATE_HOME/battleground/panic.log`, else
/// `~/.local/state/battleground/panic.log`.
pub fn log_path() -> PathBuf {
    log_path_from(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"))
}

fn log_path_from(state: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> PathBuf {
    let base = state.filter(|s| !s.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        home.map(PathBuf::from).unwrap_or_else(|| "/tmp".into()).join(".local/state")
    });
    base.join("battleground/panic.log")
}

/// Install the hook, writing to [`log_path`] (read now). `program` names
/// the process in each entry ("app", "bgr"). Call once, first thing in
/// `main`.
pub fn install(program: &'static str) {
    install_to(program, log_path());
}

fn install_to(program: &'static str, path: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !skipped(program, info.payload_as_str()) {
            PANICS.fetch_add(1, Ordering::SeqCst);
            append(&path, &entry(program, info));
        }
        // Always: stderr and the exit code stay Rust's.
        previous(info);
    }));
}

/// How many panics the hook has logged in this process (the app polls it
/// to tell the user).
pub fn count() -> u64 {
    PANICS.load(Ordering::SeqCst)
}

/// Is this panic left out of the log: in `bgr`, a failed print.
fn skipped(program: &str, what: Option<&str>) -> bool {
    program == "bgr" && what.is_some_and(failed_print)
}

/// Is this std's panic for a failed `print!` or `eprint!`
/// ("failed printing to stdout: Broken pipe (os error 32)")?
fn failed_print(what: &str) -> bool {
    what.starts_with("failed printing to stdout: ") || what.starts_with("failed printing to stderr: ")
}

/// One log entry: a header line, where, the message, the backtrace.
fn entry(program: &str, info: &std::panic::PanicHookInfo<'_>) -> String {
    let what = info.payload_as_str().unwrap_or("(no message)");
    // The message may carry outside data: no control characters but line
    // breaks and tabs, so `cat` of the log can't drive a terminal.
    let what: String = what.chars().map(|c| if c.is_control() && c != '\n' && c != '\t' { '?' } else { c }).collect();
    let at = info.location().map(|l| l.to_string()).unwrap_or_else(|| "(unknown)".into());
    let thread = std::thread::current();
    let name = thread.name().unwrap_or("(unnamed)");
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let backtrace = std::backtrace::Backtrace::force_capture();
    let mut s = String::new();
    let _ = writeln!(s, "--- {} {program} {} pid {} thread '{name}'", utc(secs), env!("CARGO_PKG_VERSION"), std::process::id());
    let _ = writeln!(s, "panicked at {at}:\n{what}\nbacktrace:\n{backtrace}");
    s
}

/// Append `entry` to the log at `path`, making its folder, rotating it
/// first if it is over [`KEEP`]. Errors are ignored.
fn append(path: &Path, entry: &str) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > KEEP) {
        let _ = fs::rename(path, path.with_extension("log.old"));
    }
    // One write of the whole entry, in append mode: two threads panicking
    // at once don't interleave their lines.
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(entry.as_bytes());
    }
}

/// Seconds since 1970 as `YYYY-MM-DDTHH:MM:SSZ` (the civil-from-days
/// algorithm, Howard Hinnant's).
fn utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3_600, rem / 60 % 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(what: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        std::env::temp_dir().join(format!("bg-panics-{what}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn log_path_respects_xdg_state_home() {
        assert_eq!(log_path_from(Some("/s".into()), Some("/h".into())), PathBuf::from("/s/battleground/panic.log"));
        assert_eq!(log_path_from(None, Some("/h".into())), PathBuf::from("/h/.local/state/battleground/panic.log"));
        assert_eq!(log_path_from(Some("".into()), Some("/h".into())), PathBuf::from("/h/.local/state/battleground/panic.log"));
    }

    /// The only test here that installs the hook (it is process-wide):
    /// a panic on a named thread lands in the log under a temp state
    /// folder with its message, place, thread and a backtrace, and the
    /// previous hook still runs (the thread's panic is still a panic).
    #[test]
    fn hook_writes_the_panic_and_a_backtrace_to_the_log() {
        let dir = temp_dir("hook");
        let path = log_path_from(Some(dir.clone().into_os_string()), None);
        let before = count();
        // As `bgr`, the one program whose failed prints are skipped.
        install_to("bgr", path.clone());
        let joined = std::thread::Builder::new().name("bg-test-panics".into()).spawn(|| panic!("boom \x1b[31m{}", 7)).unwrap().join();
        assert!(joined.is_err(), "the thread panicked");
        // A payload that isn't a string.
        let joined = std::thread::Builder::new().name("bg-test-any".into()).spawn(|| std::panic::panic_any(42_u8)).unwrap().join();
        assert!(joined.is_err());
        assert!(count() >= before + 2);
        // std's panic for a print to a closed pipe: not logged in `bgr`.
        let pipe = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let joined = std::thread::Builder::new().name("bg-test-pipe".into()).spawn(move || panic!("failed printing to {}: {pipe}", "stdout")).unwrap().join();
        assert!(joined.is_err(), "still a panic");

        let log = fs::read_to_string(&path).unwrap();
        let first = log.split("\n--- ").next().unwrap();
        assert!(first.starts_with("--- "), "{first}");
        assert!(first.lines().next().unwrap().contains(" bgr ") &&first.contains("thread 'bg-test-panics'"), "{first}");
        assert!(first.contains("crates/config/src/panics.rs:"), "{first}");
        assert!(first.contains("boom ?[31m7"), "control characters are replaced: {first}");
        assert!(first.contains("backtrace:\n"), "{first}");
        // force_capture: frames, whatever RUST_BACKTRACE says.
        assert!(first.contains("hook_writes_the_panic_and_a_backtrace_to_the_log"), "a frame of this test: {first}");
        assert!(log.contains("thread 'bg-test-any'") && log.contains("(no message)"), "{log}");
        assert!(!log.contains("bg-test-pipe") && !log.contains("failed printing"), "{log}");
        // Back to the default hook, the one before ours in a test binary: a
        // later panic here must not make the deleted folder again.
        let _ = std::panic::take_hook();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_bgrs_failed_print_to_stdout_or_stderr_is_skipped() {
        let pipe = "failed printing to stdout: Broken pipe (os error 32)";
        assert!(skipped("bgr", Some(pipe)));
        // The app logs every panic, a failed print too.
        assert!(!skipped("app", Some(pipe)));
        assert!(!skipped("bgr", Some("index out of bounds")));
        assert!(!skipped("bgr", None));
        assert!(failed_print(pipe));
        assert!(failed_print("failed printing to stderr: Input/output error (os error 5)"));
        assert!(!failed_print("failed printing to stdout"));
        assert!(!failed_print("failed printing to a file: x"));
        assert!(!failed_print("oops: failed printing to stdout: x"));
        assert!(!failed_print("index out of bounds"));
    }

    #[test]
    fn a_full_log_is_rotated() {
        let dir = temp_dir("rotate");
        let path = dir.join("panic.log");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, vec![b'x'; KEEP as usize + 1]).unwrap();
        append(&path, "new\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(fs::metadata(dir.join("panic.log.old")).unwrap().len(), KEEP + 1);
        append(&path, "more\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\nmore\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_868_800), "2000-03-01T00:00:00Z");
        assert_eq!(utc(1_798_675_200 + 3_723), "2026-12-31T01:02:03Z");
        assert_eq!(utc(1_798_761_600), "2027-01-01T00:00:00Z");
    }
}

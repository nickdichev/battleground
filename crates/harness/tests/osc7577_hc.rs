//! OSC 7577 against a real herdr-core: a hook-like process sets the resume
//! command for the agent, the agent dies by SIGTERM, and the core runs the
//! resume command in the same terminal.
//!
//! The hook is started the way a real one can be: through a `sh -c` that does
//! not exec it (`...; s=$?; exit $s`), so its parent is a shell that exits with it. The
//! agent is signalled 4 s after the hook finished, past the core's 2 s grace
//! (`EXIT_GRACE_MS`) for a record whose owner has exited.
//!   - owner = the agent (found with `osc7577::ancestor_pid`): the resume runs;
//!   - owner = the hook's parent, the shell: the record is gone, no resume.
//!
//! And the agent nested in another terminal inside the herdr one (a Python
//! pty wrapper that drops OSC 7577 frames, as tmux or screen would):
//! `send_in` refuses, because the agent's terminal isn't the herdr one.
//!
//! Runs against an isolated core in a temp dir (never the default one).
//! Skipped when `hc` isn't installed; `BG_HC` names another binary.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use battleground_harness::{Resume, osc7577};

const HELPER: &str = "BG_HARNESS_7577_HELPER";

/// Which pid the "hook" reports: the agent (right) or its own parent shell (wrong).
const OWNER: &str = "BG_HARNESS_7577_OWNER";

/// The herdr terminal's root process (hc's `Terminal.pid`): the helper's
/// "root" itself, or the wrapper it runs under.
const ROOT: &str = "BG_HARNESS_7577_ROOT";

/// A terminal nested in the herdr one, like tmux: runs its argv in a pty of
/// its own, passes the output through, and drops OSC 7577 frames.
const NESTED: &str = r#"
import os, pty, select, sys
os.environ["BG_HARNESS_7577_ROOT"] = str(os.getpid())
pid, fd = pty.fork()
if pid == 0:
    os.execvp(sys.argv[1], sys.argv[1:])
OPEN = b"\x1b]7577;"
buf, ins = b"", [fd, 0]
while True:
    r, _, _ = select.select(ins, [], [])
    if 0 in r:
        d = os.read(0, 4096)
        if d:
            os.write(fd, d)
        else:
            ins.remove(0)
    if fd in r:
        try:
            d = os.read(fd, 4096)
        except OSError:
            break
        if not d:
            break
        buf += d
        out = b""
        while True:
            i = buf.find(OPEN)
            if i < 0:
                keep = max([k for k in range(1, len(OPEN)) if buf.endswith(OPEN[:k])] or [0])
                out, buf = out + buf[:len(buf) - keep], buf[len(buf) - keep:]
                break
            j = buf.find(b"\x07", i)
            if j < 0:
                out, buf = out + buf[:i], buf[i:]
                break
            out, buf = out + buf[:i], buf[j + 1:]
        if out:
            os.write(1, out)
os.waitpid(pid, 0)
"#;

/// Not a real test: the program the core runs. "root" is the agent. It starts
/// a hook through a non-exec `sh -c`, waits past the grace period, then idles.
#[test]
fn helper() {
    let Ok(mode) = std::env::var(HELPER) else { return };
    let exe = std::env::current_exe().unwrap();
    if mode == "hook" {
        let resume = Resume::Set {
            argv: vec!["sh".into(), "-c".into(), "echo RESUMED-$((40+2)) in $PWD; exec sleep 300".into()],
            cwd: Some("/tmp".into()),
        };
        let shell = std::os::unix::process::parent_id();
        let pid = match std::env::var(OWNER).as_deref() {
            Ok("shell") => shell,
            _ => {
                let me = std::env::current_exe().unwrap();
                let name = me.file_name().unwrap().to_str().unwrap().to_string();
                // ps may print a truncated name.
                osc7577::ancestor_pid(|comm| {
                    let comm = comm.rsplit('/').next().unwrap_or(comm);
                    !comm.is_empty() && name.starts_with(comm) && comm != "sh"
                })
                .expect("the agent is an ancestor")
            }
        };
        let root: u32 = std::env::var(ROOT).unwrap().parse().unwrap();
        if let Err(e) = osc7577::send_in(&resume, pid, root) {
            // Not println!: the test harness would capture it.
            let _ = writeln!(std::io::stderr(), "SEND-ERR: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let root = std::env::var(ROOT).unwrap_or_else(|_| std::process::id().to_string());
    let script = r#""$0" --exact helper --test-threads=1; s=$?; exit $s"#;
    let ok = Command::new("sh").args(["-c", script]).arg(exe).env(HELPER, "hook").env(ROOT, root).status().unwrap().success();
    // Past EXIT_GRACE_MS, so the core has seen the hook's shell exit.
    std::thread::sleep(Duration::from_secs(4));
    println!("HELPER-{}", if ok { "READY" } else { "FAILED" });
    std::thread::sleep(Duration::from_secs(300));
}

fn find_hc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BG_HC") {
        return Some(p.into());
    }
    find_on_path("hc")
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file()))
}

struct Core {
    hc: PathBuf,
    dir: tempfile::TempDir,
}

impl Core {
    fn cmd(&self, args: &[&str]) -> Command {
        let d = self.dir.path();
        let mut c = Command::new(&self.hc);
        c.args(args)
            .env("XDG_STATE_HOME", d.join("state"))
            .env("XDG_CONFIG_HOME", d.join("config"))
            .env("HC_SESSION", "bgharness")
            .env("HC_SOCKET", d.join("hc.sock"))
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("HC_TERMINAL_SOCKET")
            .env_remove("HC_TERMINAL_ID")
            .env_remove("OSC7577_TOKEN");
        c
    }

    fn run(&self, args: &[&str]) -> String {
        let out = self.cmd(args).output().unwrap();
        assert!(out.status.success(), "hc {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn wait_for_screen(&self, t: &str, text: &str, within: Duration) -> String {
        let start = Instant::now();
        loop {
            let screen = self.cmd(&["read", t]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            if screen.contains(text) || start.elapsed() > within {
                return screen;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.cmd(&["server", "stop"]).output();
    }
}

fn pid_of(core: &Core, t: &str) -> u32 {
    let v: serde_json::Value = serde_json::from_str(&core.run(&["get", t, "--json"])).unwrap();
    v["pid"].as_u64().expect("pid") as u32
}

/// Start the agent in a kept terminal, let the hook report `owner`, signal the
/// agent, and return the screen after the core had time to act. `nested`:
/// the agent runs under [`NESTED`].
fn run_case(owner: &str, wait_for: &str, within: Duration) -> Option<String> {
    run_case_in(owner, wait_for, within, false)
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

fn run_case_in(owner: &str, wait_for: &str, within: Duration, nested: bool) -> Option<String> {
    if std::env::var_os(HELPER).is_some() {
        return None;
    }
    let Some(hc) = find_hc() else {
        skip("no hc on PATH");
        return None;
    };
    let core = Core { hc, dir: tempfile::tempdir().unwrap() };
    let exe = std::env::current_exe().unwrap();
    let exe = exe.to_str().unwrap();
    let (helper, owner) = (format!("{HELPER}=root"), format!("{OWNER}={owner}"));
    let mut argv = vec!["run", "--bg", "--keep", "--name", "r", "--"];
    let wrapper = core.dir.path().join("nested.py");
    let python = find_on_path("python3");
    if nested {
        let Some(py) = python.as_deref() else {
            skip("no python3 on PATH");
            return None;
        };
        std::fs::write(&wrapper, NESTED).unwrap();
        argv.extend([py.to_str().unwrap(), "-I", wrapper.to_str().unwrap()]);
    }
    argv.extend(["env", &helper, &owner, exe, "--exact", "helper", "--test-threads=1", "--nocapture"]);
    core.run(&argv);
    let screen = core.wait_for_screen("r", "HELPER-", Duration::from_secs(30));
    if nested {
        let _ = core.cmd(&["kill", "r"]).output();
        return Some(screen);
    }
    assert!(screen.contains("HELPER-READY"), "helper didn't send:\n{screen}");

    let pid = pid_of(&core, "r");
    assert_eq!(sigterm(pid), 0, "kill {pid}");
    let screen = core.wait_for_screen("r", wait_for, within);
    let _ = core.cmd(&["kill", "r"]).output();
    Some(screen)
}

#[test]
fn a_hook_under_a_shell_sets_the_resume_command_for_the_agent() {
    let Some(screen) = run_case("agent", "RESUMED-42", Duration::from_secs(30)) else { return };
    assert!(screen.contains("RESUMED-42 in /tmp"), "resume command didn't run:\n{screen}");
}

/// The mistake the docs warn about: reporting the hook's parent shell.
#[test]
fn a_record_owned_by_the_hooks_shell_is_gone_after_the_grace_period() {
    let Some(screen) = run_case("shell", "RESUMED-42", Duration::from_secs(10)) else { return };
    assert!(!screen.contains("RESUMED-42"), "the core ran a resume command owned by an exited shell:\n{screen}");
}

/// B3: the agent runs in a terminal nested in the herdr one (tmux,
/// screen): its device is the nested terminal's, which swallows the frame.
/// `send_in` says so instead of "succeeding" with nothing registered.
#[test]
fn a_frame_is_not_sent_into_a_nested_terminal() {
    let Some(screen) = run_case_in("agent", "HELPER-", Duration::from_secs(1), true) else { return };
    assert!(screen.contains("HELPER-FAILED"), "the hook thought it sent the frame:\n{screen}");
    assert!(screen.contains("SEND-ERR") && screen.contains("not this terminal's"), "{screen}");
}

/// SIGTERM, which herdr-core treats as loss (the resume command is kept).
fn sigterm(pid: u32) -> i32 {
    Command::new("kill").args(["-TERM", &pid.to_string()]).status().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
}

//! OSC 7577 against a real herdr-core: a hook-like child process sets the
//! resume command for its parent, the parent dies by SIGTERM, and the core
//! runs the resume command in the same terminal.
//!
//! Runs against an isolated core in a temp dir (never the default one).
//! Skipped when `hc` isn't installed; `BG_HC` names another binary.

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use battleground_harness::{Resume, osc7577};

const HELPER: &str = "BG_HARNESS_7577_HELPER";

/// Not a real test: the program the core runs. "root" starts a "child" (as
/// Claude starts a hook), which sends the resume command for its parent.
#[test]
fn helper() {
    let Ok(mode) = std::env::var(HELPER) else { return };
    let exe = std::env::current_exe().unwrap();
    if mode == "child" {
        let resume = Resume::Set {
            argv: vec!["sh".into(), "-c".into(), "echo RESUMED-$((40+2)) in $PWD; exec sleep 300".into()],
            cwd: Some("/tmp".into()),
        };
        osc7577::send(&resume, std::os::unix::process::parent_id()).unwrap();
        return;
    }
    let ok = Command::new(exe).args(["--exact", "helper", "--test-threads=1"]).env(HELPER, "child").status().unwrap().success();
    println!("HELPER-{}", if ok { "READY" } else { "FAILED" });
    std::thread::sleep(Duration::from_secs(300));
}

fn find_hc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("BG_HC") {
        return Some(p.into());
    }
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join("hc")).find(|p| p.is_file()))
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

#[test]
fn a_hook_sets_the_resume_command_and_the_core_runs_it() {
    if std::env::var_os(HELPER).is_some() {
        return;
    }
    let Some(hc) = find_hc() else {
        eprintln!("skipped: no hc on PATH");
        return;
    };
    let core = Core { hc, dir: tempfile::tempdir().unwrap() };
    let exe = std::env::current_exe().unwrap();
    let exe = exe.to_str().unwrap();
    let helper = format!("{HELPER}=root");
    core.run(&["run", "--bg", "--keep", "--name", "r", "--", "env", &helper, exe, "--exact", "helper", "--test-threads=1", "--nocapture"]);
    let screen = core.wait_for_screen("r", "HELPER-", Duration::from_secs(20));
    assert!(screen.contains("HELPER-READY"), "helper didn't send:\n{screen}");

    let pid = pid_of(&core, "r");
    assert_eq!(sigterm(pid), 0, "kill {pid}");
    let screen = core.wait_for_screen("r", "RESUMED-42", Duration::from_secs(30));
    assert!(screen.contains("RESUMED-42 in /tmp"), "resume command didn't run:\n{screen}");
    let _ = core.cmd(&["kill", "r"]).output();
}

/// SIGTERM, which herdr-core treats as loss (the resume command is kept).
fn sigterm(pid: u32) -> i32 {
    Command::new("kill").args(["-TERM", &pid.to_string()]).status().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
}

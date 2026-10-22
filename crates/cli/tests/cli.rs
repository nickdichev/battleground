//! End-to-end: the real `bgr` binary against a real daemon on a temp socket.

use std::io::{BufReader, BufWriter};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use battleground_proto::{ClientMsg, DaemonMsg, PROTOCOL_VERSION, read_frame, write_frame};
use serde_json::Value;

pub struct Daemon {
    child: Child,
    pub sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = std::fs::remove_file(&self.sock);
    }
}

fn daemon_bin() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_BIN_EXE_bgr")).with_file_name("battleground-daemon");
    assert!(p.exists(), "build the daemon first (cargo build --workspace)");
    p
}

pub fn start_daemon(name: &str) -> Daemon {
    let sock = std::env::temp_dir().join(format!("bg-cli-{name}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&sock);
    let child = Command::new(daemon_bin()).arg("serve").env("BATTLEGROUND_SOCKET", &sock).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while UnixStream::connect(&sock).is_err() {
        assert!(Instant::now() < deadline, "daemon didn't start");
        std::thread::sleep(Duration::from_millis(20));
    }
    Daemon { child, sock }
}

/// Run `bgr args...`; panic on failure; return stdout.
pub fn bg(d: &Daemon, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_bgr"))
        .args(args)
        .env("BATTLEGROUND_SOCKET", &d.sock)
        .env("SHELL", "/bin/sh")
        .env_remove("BG_SESSION_ID")
        .output()
        .unwrap();
    assert!(out.status.success(), "bgr {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

pub fn bg_json(d: &Daemon, args: &[&str]) -> Value {
    serde_json::from_str(&bg(d, args)).unwrap()
}

pub fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn spawn_list_read_set_card() {
    let d = start_daemon("basic");

    // A subscriber, like the app.
    let s = UnixStream::connect(&d.sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut w = BufWriter::new(s.try_clone().unwrap());
    let mut r = BufReader::new(s);
    write_frame(&mut w, &ClientMsg::Hello { version: PROTOCOL_VERSION }).unwrap();
    write_frame(&mut w, &ClientMsg::Subscribe).unwrap();
    assert!(matches!(read_frame(&mut r).unwrap(), DaemonMsg::Hello { .. }));
    assert!(matches!(read_frame(&mut r).unwrap(), DaemonMsg::Cards(c) if c.is_empty()));

    let id = bg_json(
        &d,
        &["spawn", "--role", "worker", "--name", "w1", "--tag", "beads", "--", "/bin/sh", "-c", "echo hello-from-w1; exec cat"],
    )["id"]
        .as_u64()
        .unwrap();

    // The subscriber hears about it, with role and tags.
    match read_frame::<DaemonMsg>(&mut r).unwrap() {
        DaemonMsg::SessionChanged(info) => {
            assert_eq!(info.id, id);
            assert_eq!(info.role.as_deref(), Some("worker"));
            assert_eq!(info.tags, ["beads"]);
        }
        m => panic!("{m:?}"),
    }

    let list = bg_json(&d, &["list"]);
    assert_eq!(list[0]["name"], "w1");
    assert_eq!(list[0]["role"], "worker");
    assert_eq!(bg_json(&d, &["list", "--role", "orchestrator"]).as_array().unwrap().len(), 0);

    wait_for("output", || bg(&d, &["read", "w1"]).contains("hello-from-w1"));
    bg(&d, &["type", "w1", "typed-in", "--enter"]);
    wait_for("echo", || bg(&d, &["read", "w1", "-n", "1"]).trim() == "typed-in");

    let info = bg_json(&d, &["set", "w1", "--role", "orchestrator", "--tag", "lead", "--untag", "beads"]);
    assert_eq!(info["role"], "orchestrator");
    assert_eq!(info["tags"], serde_json::json!(["lead"]));

    let card = bg_json(&d, &["card", "add", "waiting on CI", "--color", "red", "--on", "w1"])["id"].as_u64().unwrap();
    let cards = bg_json(&d, &["card", "list"]);
    assert_eq!(cards[0]["id"].as_u64(), Some(card));
    assert_eq!(cards[0]["color"], "red");
    assert_eq!(cards[0]["session"].as_u64(), Some(id));

    // Killing the session removes its pinned cards.
    bg(&d, &["kill", "w1"]);
    wait_for("cards removed", || bg_json(&d, &["card", "list"]).as_array().unwrap().is_empty());

    // Errors are reported.
    let out = Command::new(env!("CARGO_BIN_EXE_bgr"))
        .args(["read", "nope"])
        .env("BATTLEGROUND_SOCKET", &d.sock)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no session"));
}

#[test]
fn bg_inside_a_session_knows_itself() {
    let d = start_daemon("inside");
    // The session runs `bgr` itself: PATH, socket and BG_SESSION_ID come from the daemon.
    let id = bg_json(
        &d,
        &["spawn", "--name", "agent", "--", "/bin/sh", "-c", "bgr set --role orchestrator --tag self-set >/dev/null && bgr card add hi >/dev/null; exec cat"],
    )["id"]
        .as_u64()
        .unwrap();
    wait_for("self-set role", || bg_json(&d, &["list"])[0]["role"] == "orchestrator");
    let cards = bg_json(&d, &["card", "list"]);
    assert_eq!(cards[0]["session"].as_u64(), Some(id));
    assert_eq!(cards[0]["author"].as_u64(), Some(id));

    // A child spawned from inside records its parent.
    bg(&d, &["type", "agent", "x", "--enter"]);
    let child = Command::new(env!("CARGO_BIN_EXE_bgr"))
        .args(["spawn", "--role", "worker", "--", "/bin/cat"])
        .env("BATTLEGROUND_SOCKET", &d.sock)
        .env("BG_SESSION_ID", id.to_string())
        .output()
        .unwrap();
    assert!(child.status.success());
    let list = bg_json(&d, &["list"]);
    assert_eq!(list[1]["parent"].as_u64(), Some(id));
}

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
pub fn bgr(d: &Daemon, args: &[&str]) -> String {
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

pub fn bgr_json(d: &Daemon, args: &[&str]) -> Value {
    serde_json::from_str(&bgr(d, args)).unwrap()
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

    let id = bgr_json(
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

    let list = bgr_json(&d, &["list"]);
    assert_eq!(list[0]["name"], "w1");
    assert_eq!(list[0]["role"], "worker");
    assert_eq!(bgr_json(&d, &["list", "--role", "orchestrator"]).as_array().unwrap().len(), 0);

    wait_for("output", || bgr(&d, &["read", "w1"]).contains("hello-from-w1"));
    bgr(&d, &["type", "w1", "typed-in", "--enter"]);
    wait_for("echo", || bgr(&d, &["read", "w1", "-n", "1"]).trim() == "typed-in");

    let info = bgr_json(&d, &["set", "w1", "--role", "orchestrator", "--tag", "lead", "--untag", "beads"]);
    assert_eq!(info["role"], "orchestrator");
    assert_eq!(info["tags"], serde_json::json!(["lead"]));

    let card = bgr_json(&d, &["card", "add", "waiting on CI", "--color", "red", "--on", "w1"])["id"].as_u64().unwrap();
    let cards = bgr_json(&d, &["card", "list"]);
    assert_eq!(cards[0]["id"].as_u64(), Some(card));
    assert_eq!(cards[0]["color"], "red");
    assert_eq!(cards[0]["session"].as_u64(), Some(id));

    // Killing the session removes its pinned cards.
    bgr(&d, &["kill", "w1"]);
    wait_for("cards removed", || bgr_json(&d, &["card", "list"]).as_array().unwrap().is_empty());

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
    let id = bgr_json(
        &d,
        &["spawn", "--name", "agent", "--", "/bin/sh", "-c", "bgr set --role orchestrator --tag self-set >/dev/null && bgr card add hi >/dev/null; exec cat"],
    )["id"]
        .as_u64()
        .unwrap();
    wait_for("self-set role", || bgr_json(&d, &["list"])[0]["role"] == "orchestrator");
    let cards = bgr_json(&d, &["card", "list"]);
    assert_eq!(cards[0]["session"].as_u64(), Some(id));
    assert_eq!(cards[0]["author"].as_u64(), Some(id));

    // A child spawned from inside records its parent.
    bgr(&d, &["type", "agent", "x", "--enter"]);
    let child = Command::new(env!("CARGO_BIN_EXE_bgr"))
        .args(["spawn", "--role", "worker", "--", "/bin/cat"])
        .env("BATTLEGROUND_SOCKET", &d.sock)
        .env("BG_SESSION_ID", id.to_string())
        .output()
        .unwrap();
    assert!(child.status.success());
    let list = bgr_json(&d, &["list"]);
    assert_eq!(list[1]["parent"].as_u64(), Some(id));
}

#[test]
fn attention_signals_and_status() {
    let d = start_daemon("attn");
    let state = |d: &Daemon, name: &str| {
        let list = bgr_json(d, &["list"]);
        let s = list.as_array().unwrap().iter().find(|s| s["name"] == name).unwrap().clone();
        s["attention"].clone()
    };

    // The daemon answers Claude Code's Program Status probe (cat -v shows the reply).
    bgr(&d, &["spawn", "--name", "probe", "--", "/bin/sh", "-c", "stty raw -echo; printf '\\033]7501;?\\007'; dd bs=1 count=9 2>/dev/null | od -c; exec cat"]);
    wait_for("probe reply", || bgr(&d, &["read", "probe"]).contains("033   ]   7   5   0   1   ;   ?  \\a"));

    // OSC 7501 status from the program.
    bgr(&d, &["spawn", "--name", "osc", "--", "/bin/sh", "-c",
        "printf '\\033]7501;state=working:app=x\\007'; sleep 0.3; printf '\\033]7501;state=blocked:app=x:kind=permission:msg=QWxsb3c/\\007'; exec cat"]);
    bgr_json(&d, &["wait", "osc", "--until", "blocked", "--timeout", "10"]);
    let a = state(&d, "osc");
    assert_eq!((a["kind"].as_str(), a["message"].as_str(), a["signal"].as_str()), (Some("permission"), Some("Allow?"), Some("program_status")));

    // A bell blocks until the user types.
    bgr(&d, &["spawn", "--name", "bell", "--", "/bin/sh", "-c", "printf 'ding\\007'; exec cat"]);
    bgr_json(&d, &["wait", "bell", "--until", "blocked", "--timeout", "10"]);
    bgr(&d, &["type", "bell", "ok", "--enter"]);
    wait_for("bell cleared", || state(&d, "bell")["state"] == "unknown");

    // Hook-style reports, and done → idle once seen.
    bgr(&d, &["spawn", "--name", "hooked", "--", "/bin/cat"]);
    bgr(&d, &["status", "working", "--on", "hooked"]);
    bgr(&d, &["status", "done", "-m", "all green", "--on", "hooked"]);
    let a = state(&d, "hooked");
    assert_eq!((a["state"].as_str(), a["message"].as_str(), a["signal"].as_str()), (Some("done"), Some("all green"), Some("hook")));
    bgr(&d, &["seen", "hooked"]);
    assert_eq!(state(&d, "hooked")["state"], "idle");
}

#[test]
fn mail_addressing_inbox_and_injection() {
    let d = start_daemon("mail");
    let spawn = |name: &str, role: &str| bgr_json(&d, &["spawn", "--name", name, "--role", role, "--", "/bin/cat"])["id"].as_u64().unwrap();
    let o1 = spawn("o1", "orchestrator");
    spawn("o2", "orchestrator");
    spawn("w1", "worker");
    let as_session = |id: u64, args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bgr"))
            .args(args)
            .env("BATTLEGROUND_SOCKET", &d.sock)
            .env("BG_SESSION_ID", id.to_string())
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };

    // Role address from o1: reaches the other orchestrator only.
    let sent: Value = serde_json::from_str(&as_session(o1, &["mail", "send", "role:orchestrator", "stop pulling new cards"])).unwrap();
    assert_eq!(sent.as_array().unwrap().len(), 1);
    assert_eq!(sent[0]["from_name"], "o1");
    let unread = |name: &str| bgr_json(&d, &["list"]).as_array().unwrap().iter().find(|s| s["name"] == name).unwrap()["unread"].as_u64();
    assert_eq!(unread("o2"), Some(1));

    // Everyone (from the user): all three.
    assert_eq!(bgr_json(&d, &["mail", "send", "all", "standup in 5"]).as_array().unwrap().len(), 3);
    let text = bgr(&d, &["mail", "read", "--on", "o2"]);
    assert!(text.contains("from o1 (to role:orchestrator)\nstop pulling new cards"), "{text}");
    assert!(text.contains("from user (to all)\nstandup in 5"), "{text}");
    assert_eq!(unread("o2"), Some(0));
    assert_eq!(bgr(&d, &["mail", "read", "--on", "o2"]).trim(), "No new messages.");
    assert_eq!(bgr_json(&d, &["mail", "read", "--on", "o2", "--all", "--json"]).as_array().unwrap().len(), 2);

    // Injection types it into the terminal (cat echoes it back).
    bgr(&d, &["mail", "send", "w1", "rebase on main", "--via", "inject"]);
    wait_for("injected", || bgr(&d, &["read", "w1"]).contains("[mail from user] rebase on main"));

    // Held while the recipient is blocked; delivered once it isn't.
    bgr(&d, &["status", "blocked", "--kind", "permission", "--on", "o1"]);
    bgr(&d, &["mail", "send", "o1", "held message", "--via", "inject"]);
    std::thread::sleep(Duration::from_millis(800));
    assert!(!bgr(&d, &["read", "o1"]).contains("held message"));
    bgr(&d, &["status", "working", "--on", "o1"]);
    wait_for("delivered after unblock", || bgr(&d, &["read", "o1"]).contains("[mail from user] held message"));

    // Nobody to send to is an error.
    let out = Command::new(env!("CARGO_BIN_EXE_bgr")).args(["mail", "send", "role:nobody", "x"]).env("BATTLEGROUND_SOCKET", &d.sock).output().unwrap();
    assert!(!out.status.success());
}

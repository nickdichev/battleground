//! The kit against the real thing: its cores (herdr-core) and its leak probe
//! (`ps`, which a Nix build doesn't have, so this is not a unit test).

use std::process::Command;

use battleground_testkit::{Core, Root, Traces, need_hc, tool};

/// What a terminal of `core` says of its `OSC7577_TOKEN`.
fn token(core: &Core) -> String {
    let out = core.hc(&["run", "--", "/bin/sh", "-c", "echo \"token=${OSC7577_TOKEN:+set}.\""]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// herdr-core signs resume frames only with a private state directory:
/// [`Core::resumable`] has one, [`Core::new`] does not.
#[test]
fn a_resumable_core_gives_its_terminals_a_token() {
    let hc = need_hc!();
    let root = Root::new("token");
    let plain = Core::new(&root, &hc, "p");
    let resumable = Core::resumable(&root, &hc, "r");
    assert_eq!(token(&resumable), "token=set.");
    assert_eq!(token(&plain), "token=.");
}

/// `Traces` sees a child left running, and stops seeing it once reaped.
#[test]
fn a_child_left_running_is_seen_until_it_is_reaped() {
    let t = Traces::new();
    let mut c = Command::new(tool("sleep")).arg("30").spawn().unwrap();
    let mine = format!("child {} ", c.id());
    assert!(t.now().iter().any(|l| l.starts_with(&mine)), "{:?}", t.now());
    c.kill().unwrap();
    c.wait().unwrap();
    assert!(!t.now().iter().any(|l| l.starts_with(&mine)), "{:?}", t.now());
}

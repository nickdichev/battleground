//! The kit's cores against a real herdr-core.

use battleground_testkit::{Core, Root, need_hc};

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

//! `bgr sync`: the replicated canvas document on each machine.

use anyhow::Result;

use crate::cmd::{Cmd, SyncCmd};
use crate::ctx::{Ctx, block};
use crate::out::{self, print_json};

pub(super) fn run(c: Ctx, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Sync(SyncCmd::Status { human }) => {
            let copies = block(c.state.sync_status());
            if human {
                print!("{}", out::sync_lines(&copies));
            } else {
                print_json(&out::sync_json(&copies));
            }
            Ok(())
        }
        _ => unreachable!("routed by main"),
    }
}

//! What a terminal says about itself: `status`, `need-user`, `waiting`, `offer`, `on-restart`.

use std::time::Duration;

use anyhow::{Result, bail};
use battleground_harness::Status as HStatus;
use battleground_state::{self as state, Declaration};

use crate::args::{duration_of, hstate_of, now_ms, offered_files};
use crate::cmd::Cmd;
use crate::ctx::{Ctx, block, need_me};

pub(super) fn run(c: Ctx, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Status { state, kind, message, on } => {
            let a = c.resolve(&on)?;
            let s = HStatus { state: hstate_of(&state)?, kind, message };
            Ok(block(c.state.report_hook(&a, Some(s), false))?)
        }
        Cmd::NeedUser { why, clear } => {
            let me = need_me()?;
            let d = if clear { None } else { Some(Declaration::NeedUser { why: why.unwrap_or_default() }) };
            Ok(block(c.state.declare(&me, d))?)
        }
        Cmd::Waiting { what, duration, clear } => {
            let me = need_me()?;
            let d = if clear {
                None
            } else {
                let dur = duration.as_deref().map(duration_of).transpose()?.unwrap_or(Duration::from_millis(state::labels::MAX_WAIT_MS));
                Some(Declaration::Waiting { what: what.unwrap_or_default(), until_ms: now_ms().saturating_add(dur.as_millis() as u64) })
            };
            Ok(block(c.state.declare(&me, d))?)
        }
        Cmd::Offer { files, clear } => {
            let me = need_me()?;
            if clear {
                return Ok(block(c.state.offer(&me, None))?);
            }
            let offered = offered_files(&files)?;
            block(c.state.offer(&me, Some(offered.clone())))?;
            for f in &offered {
                println!("offered {} ({} bytes)", f.path, f.bytes);
            }
            Ok(())
        }
        Cmd::OnRestart { cwd, on, argv } => {
            let a = c.resolve(&on)?;
            let r = (!argv.is_empty()).then_some((argv, cwd));
            Ok(block(c.state.set_restore(&a, r))?)
        }
        // Other groups' commands: `main` never routes them here.
        Cmd::Spawn { .. }
        | Cmd::Browse { .. }
        | Cmd::List { .. }
        | Cmd::Read { .. }
        | Cmd::Send { .. }
        | Cmd::Open { .. }
        | Cmd::Action { .. }
        | Cmd::Source(_)
        | Cmd::Type { .. }
        | Cmd::Set { .. }
        | Cmd::Region(_)
        | Cmd::Card(_)
        | Cmd::Mail(_)
        | Cmd::Sync(_)
        | Cmd::Kill { .. }
        | Cmd::Config { .. }
        | Cmd::Hook { .. }
        | Cmd::Wait { .. }
        | Cmd::Seen { .. }
        | Cmd::Whoami
        | Cmd::Guide => bail!("internal error: routed to the wrong command group"),
    }
}

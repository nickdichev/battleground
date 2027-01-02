//! `bgr mail`: messages between terminals.

use anyhow::{Result, anyhow};
use battleground_hcclient::Machine;
use battleground_state::{Address, clean};
use serde_json::{Value, json};

use crate::args::{delivery_of, read_body};
use crate::cmd::{Cmd, MailCmd};
use crate::ctx::{self, Ctx, block};
use crate::out::{self, print_json};

pub(super) fn run(c: Ctx, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::Mail(MailCmd::Send { to, body, via }) => {
            let (on, to) = mail_target(&c, &to)?;
            let body = read_body(body)?;
            let me = ctx::me();
            let sent = block(c.state.send_mail(&on, me.as_ref(), &to, &body, delivery_of(&via)?))?;
            let from_name = me.as_ref().and_then(|m| c.get(m).ok()).map(|t| {
                let n = out::name_of(&t);
                if n.is_empty() { t.addr.id.clone() } else { n }
            });
            let mut v = Vec::new();
            let mut failed = None;
            for s in &sent {
                match &s.result {
                    Ok(n) => v.push(json!({
                        "id": n, "to": out::addr(&s.to), "from": me.as_ref().map(out::addr),
                        "from_name": from_name.clone().unwrap_or_else(|| "user".into()), "address": clean(&to.to_string()),
                        // typed: in whole, and marked read; inbox: for `bgr mail read` or its next hook.
                        // inbox_only: nothing will tell it (no hooks, no nudge); see the stderr line.
                        "delivery": if s.typed { "typed" } else { "inbox" }, "nudged": s.nudged,
                        "inbox_only": s.inbox_only,
                    })),
                    Err(e) => {
                        v.push(json!({"to": out::addr(&s.to), "error": ctx::one_line(&e.to_string())}));
                        failed.get_or_insert_with(|| (s.to.clone(), e.clone()));
                    }
                }
            }
            for s in sent.iter().filter(|s| s.inbox_only && s.result.is_ok()) {
                eprintln!("bgr: {} has neither hooks nor a nudge: nothing will tell it of this mail, which waits until it runs `bgr mail read`", s.to);
            }
            print_json(&Value::Array(v));
            match failed {
                Some((t, e)) => Err(anyhow::Error::from(e).context(format!("not delivered to {t}"))),
                None => Ok(()),
            }
        }
        Cmd::Mail(MailCmd::Read { on, all, peek, json }) => {
            let a = c.resolve(&on)?;
            let read = block(c.state.read_mail(&a, all, !peek))?;
            if json {
                print_json(&Value::Array(read.mail.iter().map(out::mail_json).collect()));
            } else if read.mail.is_empty() {
                println!("No new messages.");
            } else {
                print!("{}", out::format_mail(&read.mail));
            }
            read.marked.map_err(|e| anyhow::Error::from(e).context("the messages above weren't marked read"))
        }
        _ => unreachable!("routed by main"),
    }
}

/// Where a mail goes. `all`, `role:x` and `tag:x` are groups; anything else
/// is one terminal, found by the same resolver as every other command
/// ([`Ctx::resolve`]: an id, else a name; `box/t7` names its machine). So a
/// duplicate name is the same error here as for `read`, and mail goes to
/// exactly one terminal.
pub(super) fn mail_target(c: &Ctx, s: &str) -> Result<(Machine, Address)> {
    if s == "*" || s == "all" || s.starts_with("role:") || s.starts_with("tag:") {
        return Ok((c.machine.clone(), s.parse::<Address>().map_err(|e| anyhow!(e))?));
    }
    let a = c.resolve(s)?;
    // By id as typed (`t1` or `b/t1`, which `resolve_in` takes as a literal id): the id.
    // By name: delivered by id, recorded as the name typed.
    let s = s.trim();
    let to = if s == a.id || s.contains('/') { Address::Terminal(a.id) } else { Address::Named { id: a.id, name: s.into() } };
    Ok((a.machine, to))
}

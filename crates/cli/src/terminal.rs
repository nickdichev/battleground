//! Commands about one terminal: `list`, `read`, `type`, `set`, `kill`, `wait`, `open`, `seen`, `whoami`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use battleground_hcclient::{self as hc, Addr, AttachOptions, Compat, Link, Machine};
use battleground_state::{self as state, clean};
use serde_json::{Value, json};

use crate::args::{now_ms, shown_of};
use crate::cmd::Cmd;
use crate::ctx::{self, CallError, Ctx, block, need_me};
use crate::out::{self, print_json};
use crate::source;

pub(super) fn run(c: Ctx, cmd: Cmd) -> Result<()> {
    match cmd {
        Cmd::List { role, all, human, every_machine: true } => list_every_machine(&c, role, all, human),
        Cmd::List { role, all, human, every_machine: false } => {
            let now = now_ms();
            let mut list: Vec<_> = c.terminals()?.into_iter().filter(|t| t.addr.machine == c.machine && (all || t.is_live())).collect();
            if let Some(r) = role {
                list.retain(|t| t.labels.get("bg.role") == Some(&r));
            }
            // Oldest first: ids aren't numbers (`t19`, then `t1b`).
            list.sort_by_key(|t| (t.created_ms, t.addr.clone()));
            c.warn_unlisted();
            if human {
                for t in &list {
                    println!("{}", out::terminal_line(t, &c.state.attention(&t.addr, now)));
                }
                return Ok(());
            }
            let mut v = Vec::new();
            for t in &list {
                let unread = if t.is_live() { block(c.state.read_mail(&t.addr, false, false)).map(|r| r.mail.len() as u32).unwrap_or(0) } else { 0 };
                v.push(out::terminal_json(t, &c.state.attention(&t.addr, now), unread));
            }
            print_json(&Value::Array(v));
            Ok(())
        }
        Cmd::Read { target, scrollback, lines, json } => {
            let a = c.resolve(&target)?;
            let screen = block(c.client.read(&a, if scrollback { 100_000 } else { 0 })).map_err(CallError::read)?;
            let text = out::clean_text(&screen.text);
            let mut all: Vec<&str> = text.lines().collect();
            while all.last().is_some_and(|l| l.trim().is_empty()) {
                all.pop();
            }
            let from = lines.map_or(0, |n| all.len().saturating_sub(n));
            if json {
                let text: Vec<&str> = all[from..].iter().map(|l| l.trim_end()).collect();
                print_json(&json!({ "id": out::addr(&a), "text": text.join("\n") }));
                return Ok(());
            }
            for l in &all[from..] {
                println!("{}", l.trim_end());
            }
            Ok(())
        }
        Cmd::Type { target, text, enter } => {
            let a = c.resolve(&target)?;
            type_text(&c, &a, &text, enter)
        }
        Cmd::Set { target, name, role, no_role, tags, untags } => {
            let a = c.resolve(&target)?;
            let info = c.get(&a)?;
            let mut set = BTreeMap::new();
            if let Some(n) = name {
                c.check_name(&n, Some(&a))?;
                set.insert("bg.name".to_string(), n);
            }
            if no_role {
                set.insert("bg.role".to_string(), String::new());
            } else if let Some(r) = role {
                set.insert("bg.role".to_string(), r);
            }
            if !tags.is_empty() || !untags.is_empty() {
                let mut now = out::tags_of(&info);
                for t in tags {
                    if !now.contains(&t) {
                        now.push(t);
                    }
                }
                now.retain(|t| !untags.contains(t));
                set.insert("bg.tags".to_string(), now.join(","));
            }
            if !set.is_empty() {
                block(c.client.label(&a, &set)).map_err(CallError::write)?;
            }
            print_terminal(&c, &a)
        }
        Cmd::Kill { target } => {
            let a = c.resolve(&target)?;
            ctx::test_hold();
            match block(c.client.kill(&a)) {
                Ok(_) | Err(battleground_hcclient::Error::NotFound { .. }) => {}
                Err(e) => return Err(CallError::write(e)),
            }
            match block(c.client.remove(&a)) {
                Ok(()) => Ok(()),
                Err(battleground_hcclient::Error::NotFound { .. }) => bail!("no terminal {a}"),
                Err(e) => Err(CallError::write(e)),
            }
        }
        Cmd::Wait { target, until, timeout, json: _, ok: _ } => {
            let a = c.resolve(&target)?;
            let mut until =
                if until.is_empty() { state::Until::TurnEnd(state::TurnEnd::default()) } else { state::Until::States(until.iter().map(|s| shown_of(s)).collect::<Result<_>>()?) };
            let end = Instant::now() + Duration::from_secs(timeout);
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let (att, met) = block(c.state.wait(&a, &mut until, left.min(Duration::from_secs(2))))?;
                if met && c.state.settled(&a, &att) {
                    return print_terminal(&c, &a);
                }
                // Tests: the reads so far are done (`BGR_TEST_HOLD`).
                ctx::test_hold();
                let info = c.get(&a)?;
                if !info.is_live() {
                    bail!("{a} has ended");
                }
                if Instant::now() >= end {
                    // Whether it is done can't be told while a machine its
                    // children may be on wasn't listed.
                    let slow = if c.state.unlisted(&a.machine) {
                        vec![a.machine.clone()]
                    } else if met {
                        c.state.unlisted_machines()
                    } else {
                        vec![]
                    };
                    if !slow.is_empty() {
                        let m = slow.iter().map(|m| ctx::one_line(&m.to_string())).collect::<Vec<_>>().join(", ");
                        bail!("{m} answered too slowly to be listed, so a child of {a} there can't be seen; {a} itself is {}", out::attention_words(&att));
                    }
                    bail!("timed out; {a} is {}", out::attention_words(&att));
                }
            }
        }
        Cmd::Open { target } => {
            let Some((_, n)) = source::target(&target)? else { bail!("{target:?} isn't a source node (<source>:<kind>/<id>; `bgr source list`)") };
            if !matches!(n.kind(), "run" | "agent" | "item" | "target" | "deployment" | "promotion" | "request" | "alert") {
                bail!("bgr open shows a run, an agent, an item, a deploy node or an alert (got {n})");
            }
            if !c.machine.is_local() {
                bail!("bgr open asks the app on this computer; drop --host");
            }
            let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
            block(c.state.set_view("open", serde_json::json!({"node": n.to_string(), "ms": ms})))?;
            println!("{n}: asked the app to show it");
            Ok(())
        }
        Cmd::Seen { target } => {
            let a = c.resolve(&target)?;
            Ok(block(c.state.mark_seen(&a))?)
        }
        Cmd::Whoami => {
            let me = need_me()?;
            block(c.state.refresh())?;
            let t = c.get(&me)?;
            let unread = block(c.state.read_mail(&me, false, false)).map(|r| r.mail.len() as u32).unwrap_or(0);
            let mut v = out::terminal_json(&t, &c.state.attention_of(&t, now_ms()), unread);
            block(c.state.load_all_checked())?;
            let canvas = c.state.canvas();
            let node = c.state.node_of(&me);
            let region = node.as_ref().and_then(|n| canvas.node(n)).and_then(|n| n.region.clone());
            let project = node.as_ref().and_then(|n| canvas.project_of_node(n));
            v["region"] = out::region_ref(&canvas, region.as_ref());
            v["project"] = out::region_ref(&canvas, project.as_ref());
            // The project's core can't be read from here (a remote machine):
            // the project the app labelled this terminal with.
            if v["project"].is_null()
                && let Some(p) = t.labels.get(state::labels::PROJECT).and_then(|s| state::labels::Project::parse(s))
            {
                v["project"] = out::label_project_ref(&p);
            }
            c.warn_unlisted();
            print_json(&v);
            Ok(())
        }
        // Other groups' commands: `main` never routes them here.
        Cmd::Spawn { .. }
        | Cmd::Browse { .. }
        | Cmd::Send { .. }
        | Cmd::Action { .. }
        | Cmd::Source(_)
        | Cmd::Region(_)
        | Cmd::Card(_)
        | Cmd::Mail(_)
        | Cmd::Sync(_)
        | Cmd::Status { .. }
        | Cmd::NeedUser { .. }
        | Cmd::Waiting { .. }
        | Cmd::Offer { .. }
        | Cmd::OnRestart { .. }
        | Cmd::Config { .. }
        | Cmd::Hook { .. }
        | Cmd::Guide => bail!("internal error: routed to the wrong command group"),
    }
}

fn print_terminal(c: &Ctx, a: &Addr) -> Result<()> {
    block(c.state.refresh())?;
    let t = c.get(a)?;
    let unread = block(c.state.read_mail(a, false, false)).map(|r| r.mail.len() as u32).unwrap_or(0);
    c.warn_unlisted();
    // The record just read: also when the listing left its machine out.
    print_json(&out::terminal_json(&t, &c.state.attention_of(&t, now_ms()), unread));
    Ok(())
}

/// `bgr list --every-machine`: the terminals of this machine and of every
/// machine hc has added. A machine that can't be listed (line down, needs a
/// login, too old, silent, or too slow for hc's ~3 s wait) is one entry
/// (or one line) saying why; the command still succeeds, because this
/// machine answered.
fn list_every_machine(c: &Ctx, role: Option<String>, all: bool, human: bool) -> Result<()> {
    let now = now_ms();
    let mut list: Vec<_> = c.terminals()?.into_iter().filter(|t| all || t.is_live()).collect();
    if let Some(r) = role {
        list.retain(|t| t.labels.get("bg.role") == Some(&r));
    }
    list.sort_by_key(|t| (t.created_ms, t.addr.clone()));
    // Machines that did not give a listing, with why. `machines()` is hc's
    // own view of each line; `unlisted` is the machines hc's listing left out.
    let unlisted = c.state.unlisted_machines();
    let mut down: Vec<(String, String)> = Vec::new();
    for m in block(c.client.machines()).map_err(CallError::read)? {
        let why = match &m.link {
            Link::Connected if m.compat != Compat::Ok => {
                Some(format!("herdr-core {:?} is older than {}; `hc machine update {}`", clean(&m.version), hc::MIN_VERSION, clean(&m.name)))
            }
            Link::Connected if unlisted.contains(&Machine::named(&m.name)) => Some("answered too slowly to be listed (hc waits about 3 s)".to_string()),
            Link::Connected => None,
            Link::Connecting => Some("still connecting".to_string()),
            Link::NeedsLogin { .. } => Some(format!("needs a login: `hc machine login {}`", clean(&m.name))),
            Link::Unreachable { why, .. } => {
                Some(format!("unreachable{}", why.as_deref().filter(|w| !w.trim().is_empty()).map(|w| format!(": {}", ctx::one_line(w))).unwrap_or_default()))
            }
            Link::Silent { .. } => Some("not answering".to_string()),
            Link::Other(s) => Some(format!("link state {}", ctx::one_line(s))),
        };
        if let Some(w) = why {
            down.push((clean(&m.name), w));
        }
    }
    list.retain(|t| !matches!(&t.addr.machine, Machine::Named(n) if down.iter().any(|(d, _)| d == &clean(n))));
    if human {
        for t in &list {
            println!("{}", out::terminal_line(t, &c.state.attention(&t.addr, now)));
        }
        for (m, why) in &down {
            println!("{m:>6}   {why}");
        }
        return Ok(());
    }
    let mut v = Vec::new();
    for t in &list {
        let unread = if t.is_live() { block(c.state.read_mail(&t.addr, false, false)).map(|r| r.mail.len() as u32).unwrap_or(0) } else { 0 };
        let mut e = out::terminal_json(t, &c.state.attention(&t.addr, now), unread);
        e["machine"] = json!(out::machine_name(&t.addr.machine));
        v.push(e);
    }
    for (m, why) in down {
        v.push(json!({"machine": m, "error": why}));
    }
    print_json(&Value::Array(v));
    Ok(())
}

/// Type `text`, then Enter as a separate write: agent TUIs treat a burst
/// that ends in "\r" as a paste with a newline in it, not a submit. Attached
/// at the terminal's own size, so typing doesn't resize it.
fn type_text(c: &Ctx, a: &Addr, text: &str, enter: bool) -> Result<()> {
    let info = c.get(a)?;
    // An explicit act of the caller: typed anyway, but never silently.
    if let Some(why) = c.state.typing_held(&info) {
        eprintln!("bgr: {a} is blocked ({why}); typed into it anyway, which may answer its dialog");
    }
    let opts = AttachOptions::default();
    let t = block(c.client.attach_with(a, info.cols.max(2), info.rows.max(2), opts)).map_err(CallError::read)?;
    t.input(text.as_bytes()).map_err(CallError::write)?;
    if enter {
        std::thread::sleep(Duration::from_millis(150));
        t.input(b"\r").map_err(CallError::write)?;
    }
    // A round trip after the input, so it has reached the core before we go.
    let _ = block(c.client.get(a));
    std::thread::sleep(Duration::from_millis(50));
    drop(t);
    Ok(())
}

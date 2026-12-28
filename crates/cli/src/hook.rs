//! `bgr hook <harness>`: one agent hook call. The harness (`crates/harness`)
//! says what the payload means; this file acts on it through the state
//! layer:
//! - **status**: `report_hook` on this terminal (`bg.hook`), with a turn
//!   start (`bg.turn`) at `UserPromptSubmit` and at a `Stop` that hands
//!   over mail;
//! - **resume**: OSC 7577 to the terminal, for the agent's own process, and
//!   the `bg.restore` label only when 7577 can't be sent into this herdr
//!   terminal's own device (`osc7577::send_in`; not under tmux or screen)
//!   (`state.md`, "Resume fallback");
//! - **mail**: unread mail handed over where the harness takes it, printed
//!   on stdout for the agent.
//!
//! It never fails and never takes long: a broken hook must not get in the
//! agent's way (Claude gives a hook 5 s). It runs only inside a herdr-core
//! terminal, and talks only to that core.

use std::time::Duration;

use anyhow::{Result, bail};
use battleground_harness::{self as harness, HookContext, MailPoint, Resume, osc7577};
use battleground_hcclient::Addr;
use serde_json::Value;

use crate::ctx::{self, Ctx};
use crate::out::format_mail;

/// The whole hook, connect included, gives up after this.
const BUDGET: Duration = Duration::from_secs(4);

/// How this program runs a hook again: `<this bgr> hook <name>`.
pub fn hook_command(harness: &str) -> String {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "bgr".into());
    format!("{} hook {harness}", shell_word(&exe))
}

/// A word for `sh -c`: as is when plain, else single-quoted.
pub fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+=:,@%".contains(&b)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

pub fn run(name: &str, print_settings: bool) -> Result<()> {
    let Some(h) = harness::by_name(name) else {
        let known: Vec<&str> = harness::all().iter().map(|h| h.name()).filter(|n| *n != "generic").collect();
        bail!("unknown harness {name:?} (supported: {})", known.join(", "));
    };
    if print_settings {
        match h.hook_settings(&hook_command(name)) {
            Some(s) => println!("{}", serde_json::to_string_pretty(&s)?),
            None => bail!("{name} has no hooks"),
        }
        return Ok(());
    }
    // From here on, never fail.
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let (Some(me), Ok(payload)) = (ctx::me(), serde_json::from_str::<Value>(&input)) else { return Ok(()) };
    if !core_is_up() {
        // `hc connect` would start it: a hook must not bring a stopped
        // core back (a SessionEnd as it goes down).
        return Ok(());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let out = tx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(Said::Done(handle(h, &me, &payload, &out)));
    });
    // What to print goes out as soon as it is known, before the calls that
    // follow it (marking the mail read, the status) could hang past the
    // budget; then the rest gets what is left of the budget.
    let end = std::time::Instant::now() + BUDGET;
    loop {
        match rx.recv_timeout(end.saturating_duration_since(std::time::Instant::now())) {
            Ok(Said::Stdout(s)) => {
                println!("{s}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }
            Ok(Said::Done(Ok(()))) => break,
            Ok(Said::Done(Err(e))) => {
                eprintln!("bgr hook: {}", ctx::failure(&e).1);
                break;
            }
            Err(_) => {
                eprintln!("bgr hook: herdr-core didn't answer within {BUDGET:?}");
                break;
            }
        }
    }
    // Exit at once: a call still out (past the budget) is left behind.
    std::process::exit(0);
}

/// The core's socket (`$HC_TERMINAL_SOCKET` in a terminal, else
/// `$HC_SOCKET`) takes a connection. When neither is set, hc finds the core
/// itself, and so does this: true.
fn core_is_up() -> bool {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    match var("HC_TERMINAL_SOCKET").or_else(|| var("HC_SOCKET")) {
        Some(sock) => std::os::unix::net::UnixStream::connect(sock).is_ok(),
        None => true,
    }
}

/// From the hook's work to its main thread.
enum Said {
    /// Print this for the agent (once).
    Stdout(String),
    Done(Result<()>),
}

/// One hook call. What to print on stdout goes to `out` as soon as it is
/// known; mail is marked read only after that, so a hook that runs out of
/// time hands it over again next time rather than never.
fn handle(h: &'static dyn harness::Harness, me: &Addr, payload: &Value, out: &std::sync::mpsc::Sender<Said>) -> Result<()> {
    let hctx = HookContext::from_env(hook_command(h.name()));
    let outcome = h.on_hook(payload, &hctx);
    if outcome.status.is_none() && outcome.resume.is_none() && outcome.mail.is_none() {
        return Ok(());
    }
    // Bare: only this terminal is needed, never a listing of every machine.
    let c = Ctx::open(None, Duration::from_secs(3), ctx::Start::Bare)?;
    if let Some(r) = &outcome.resume {
        resume(&c, h, me, r);
    }
    let mut status = outcome.status.clone();
    let mut new_turn = payload["hook_event_name"] == "UserPromptSubmit";
    if let Some(point) = &outcome.mail {
        match ctx::block(c.state.read_mail(me, false, false)) {
            Ok(read) if !read.mail.is_empty() => {
                if let Some(reply) = h.mail_in_hook(point, &format_mail(&read.mail)) {
                    if reply.status.is_some() {
                        status = reply.status;
                    }
                    new_turn |= matches!(point, MailPoint::Stop);
                    let _ = out.send(Said::Stdout(reply.stdout));
                    ctx::test_hold();
                    let ns: Vec<u64> = read.mail.iter().map(|m| m.n).collect();
                    if let Err(e) = ctx::block(c.state.mark_read(me, &ns)) {
                        eprintln!("bgr hook: handed over, but not marked read: {}", ctx::failure(&e.into()).1);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => eprintln!("bgr hook: mail: {}", ctx::failure(&e.into()).1),
        }
    }
    if let Some(s) = status {
        ctx::block(c.state.report_hook(me, Some(s), new_turn))?;
    }
    Ok(())
}

/// The resume command goes to hc as OSC 7577, for the agent's own process;
/// `bg.restore` is written only when that can't be done.
fn resume(c: &Ctx, h: &dyn harness::Harness, me: &Addr, r: &Resume) {
    let info = c.get(me).ok();
    let had_label = info.as_ref().is_some_and(|i| i.labels.get("bg.restore").is_some_and(|v| !v.is_empty()));
    let root = info.as_ref().and_then(|i| i.pid).and_then(|p| u32::try_from(p).ok());
    let pid = agent_pid(h, root.map(u64::from));
    // Only into this herdr terminal's own device: under tmux or screen the
    // frame would be swallowed while the write "worked".
    let send = |r: &Resume| match (pid, root) {
        (Some(p), Some(root)) => osc7577::send_in(r, p, root),
        (None, _) => Err(anyhow::anyhow!("no agent pid")),
        (_, None) => Err(anyhow::anyhow!("no record of this terminal")),
    };
    let sent = send(r);
    let label = match (r, &sent) {
        (Resume::Set { .. }, Ok(())) | (Resume::Clear, _) => had_label.then_some(None),
        (Resume::Set { argv, cwd }, Err(e)) => {
            eprintln!("bgr hook: resume through OSC 7577 isn't possible here ({}); keeping it as a label", ctx::one_line(&format!("{e:#}")));
            // So an older registration doesn't bring the terminal back too
            // (where the device check passes; under tmux or screen this
            // fails too, and an older registration can't be cleared).
            let _ = send(&Resume::Clear);
            Some(Some((argv.clone(), cwd.clone())))
        }
    };
    if let Some(l) = label
        && let Err(e) = ctx::block(c.state.set_restore(me, l))
    {
        eprintln!("bgr hook: resume label: {}", ctx::failure(&anyhow::Error::from(e)).1);
    }
}

/// The agent's own long-lived process: the nearest ancestor that runs the
/// harness's program (`ps comm`), else the terminal's root process (the
/// agent, when Battleground started it).
fn agent_pid(h: &dyn harness::Harness, root: Option<u64>) -> Option<u32> {
    osc7577::ancestor_pid(|comm| h.runs(comm)).or_else(|| root.and_then(|p| u32::try_from(p).ok()))
}

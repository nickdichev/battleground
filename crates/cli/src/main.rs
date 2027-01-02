//! `bgr`: the Battleground CLI, for agents and humans.
//!
//! Talks to the herdr-core it runs on (`hc connect`), through the state
//! layer (`crates/state`), so anything done here shows up on the canvas
//! live. Other machines are reached through that core: `--host box` names
//! a machine it added (`hc machine ls`). Output is JSON where it's data
//! (agents parse it) and plain text where it's text (screens).
//!
//! Inside a herdr-core terminal, `HC_TERMINAL_ID` is set, and "self" means
//! that terminal.
//!
//! Exit codes: 0 ok, 1 failed, 2 usage, 75 a write whose outcome stayed
//! unknown (the line went while it was out; run it again).

// The argument docs below are clap's --help text, where `<source>` is meant literally.
#![allow(rustdoc::invalid_html_tags, reason = "doc comments here are clap --help text")]

mod args;
mod card;
mod cmd;
mod config;
mod ctx;
mod declare;
mod hook;
mod mail;
mod out;
mod region;
mod source;
mod spawn;
mod sync;
mod terminal;

use std::time::Duration;

use anyhow::{Result, bail};
use clap::Parser;

use args::read_body;
use cmd::{Cli, Cmd, MailCmd, SourceCmd};
use ctx::Ctx;

/// How long a write whose outcome is unknown waits for the line (then
/// exit 75).
const PENDING: Duration = Duration::from_secs(10);

const GUIDE: &str = include_str!("guide.md");

/// Rust starts every program with `SIGPIPE` ignored, so a write to a closed
/// pipe (`bgr list | head -1`) comes back as an error, and `println!` turns
/// that into a panic (exit 101). Put the system default back: the write
/// kills `bgr` quietly with the signal, as it does `ls` or `cat`.
///
/// Not for `bgr hook`: a hook must never die from a signal, so it keeps
/// Rust's ignoring (`main` does not call this for it).
fn default_sigpipe() {
    // SAFETY: `signal` with `SIG_DFL` only sets the disposition of one
    // signal; it runs first thing in `main`, before any thread exists, and
    // touches no Rust data.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

fn main() {
    let cli = Cli::parse();
    // Panics go to the panic log, except in a hook, which must never fail
    // and never take over 4 s (a backtrace is slow to capture).
    if !matches!(cli.cmd, Cmd::Hook { .. }) {
        battleground_config::panics::install("bgr");
        default_sigpipe();
    }
    if let Err(e) = run(cli) {
        let (code, msg) = ctx::failure(&e);
        eprintln!("bgr: {msg}");
        std::process::exit(code);
    }
}

fn run(cli: Cli) -> Result<()> {
    match &cli.cmd {
        Cmd::Config { cmd } => return config::config_cmd(cmd),
        Cmd::Hook { harness, print_settings } => return hook::run(harness, *print_settings),
        Cmd::Guide => {
            print!("{GUIDE}");
            return Ok(());
        }
        Cmd::Source(SourceCmd::List { json }) => return source::list(*json),
        _ => {}
    }
    // Source nodes: no herdr-core needed (but `action --open`).
    let mut cli = cli;
    match &cli.cmd {
        Cmd::Read { target, lines, json, .. } => {
            if let Some((e, n)) = source::target(target)? {
                return source::read(&e, &n, *lines, *json);
            }
        }
        Cmd::Wait { target, until, timeout, json, ok } => {
            if let Some((e, n)) = source::target(target)? {
                if !until.is_empty() {
                    bail!("--until is for terminals; a source node is waited on until it finishes");
                }
                return source::wait(&e, &n, Duration::from_secs(*timeout), *json, *ok);
            }
            if *ok {
                bail!("--ok is for a deploy node (<source>:deployment/<id>, …)");
            }
        }
        Cmd::Send { target, text, wait, timeout, json } => {
            if let Some((e, n)) = source::target(target)? {
                return source::send(&e, &n, &read_body(text.clone())?, wait.then(|| Duration::from_secs(*timeout)), *json);
            }
            if *wait {
                bail!("--wait is for source agents; for a terminal, `bgr wait {target}` after the send");
            }
            // A terminal: mail, delivered as `bgr mail send` does by default.
            cli.cmd = Cmd::Mail(MailCmd::Send { to: target.clone(), body: text.clone(), via: "auto".into() });
        }
        Cmd::Action { target, action, args, open, allow_local, json } => {
            let Some((e, n)) = source::target(target)? else { bail!("{target:?} isn't a source node (<source>:<kind>/<id>; `bgr source list`)") };
            if *open && action != "step_in" {
                bail!("--open is for step_in: only a step_in reply's spawn spec is opened (got {action:?})");
            }
            let r = source::action(&e, &n, action, source::args_of(args)?)?;
            if !*open || !r.accepted() || r.spawn.is_none() {
                if *open && r.accepted() && r.spawn.is_none() {
                    eprintln!("bgr: the reply has no spawn spec; nothing to open");
                }
                return source::print_reply(&n, action, &r, *json);
            }
            return spawn::open_spawn(cli.host.as_deref(), &n, r.spawn.as_ref().expect("checked"), *allow_local);
        }
        _ => {}
    }
    // Commands about one terminal (by address) don't list every machine.
    let start = match &cli.cmd {
        Cmd::Status { .. }
        | Cmd::NeedUser { .. }
        | Cmd::Waiting { .. }
        | Cmd::Offer { .. }
        | Cmd::OnRestart { .. }
        | Cmd::Mail(MailCmd::Read { .. })
        | Cmd::Type { .. }
        | Cmd::Read { .. }
        | Cmd::Kill { .. }
        // Machines, not terminals: no listing (hc waits ~3 s for a slow one).
        | Cmd::Sync(_) => ctx::Start::Bare,
        _ => ctx::Start::Listed,
    };
    // `list --every-machine` is about all machines: `--host` (or BG_HOST)
    // must not make it fail on one of them.
    let every = matches!(cli.cmd, Cmd::List { every_machine: true, .. });
    let c = Ctx::open(if every { None } else { cli.host.as_deref() }, PENDING, start)?;
    match cli.cmd {
        Cmd::Spawn { .. } | Cmd::Browse { .. } => spawn::run(c, cli.cmd),
        Cmd::List { .. } | Cmd::Read { .. } | Cmd::Type { .. } | Cmd::Set { .. } | Cmd::Kill { .. } | Cmd::Wait { .. } | Cmd::Open { .. } | Cmd::Seen { .. } | Cmd::Whoami => {
            terminal::run(c, cli.cmd)
        }
        Cmd::Mail(_) => mail::run(c, cli.cmd),
        Cmd::Sync(_) => sync::run(c, cli.cmd),
        Cmd::Status { .. } | Cmd::NeedUser { .. } | Cmd::Waiting { .. } | Cmd::Offer { .. } | Cmd::OnRestart { .. } => declare::run(c, cli.cmd),
        Cmd::Region(cmd) => region::region_cmd(&c, cmd),
        Cmd::Card(cmd) => card::card_cmd(&c, cmd),
        Cmd::Hook { .. } | Cmd::Config { .. } | Cmd::Guide | Cmd::Source(_) | Cmd::Send { .. } | Cmd::Action { .. } => unreachable!("handled before connecting"),
    }
}

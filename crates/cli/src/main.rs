//! `bgr`: the Battleground CLI, for agents and humans.
//!
//! Talks to `battleground-daemon` with the same protocol the app uses, so
//! anything done here shows up on the canvas live. Output is JSON where it's
//! data (agents parse it) and plain text where it's text (screens).
//!
//! Inside a Battleground session, `BG_SESSION_ID` and `BATTLEGROUND_SOCKET`
//! are set, so `bgr` talks to the right daemon and "self" means this session.

mod conn;
mod hook;

use std::io::Read as _;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use battleground_proto::{Address, AgentState, CardColor, ClientMsg, CreateSpec, DaemonMsg, Delivery, Mail, ENV_SESSION_ID, SessionId, SessionInfo};
use clap::{Parser, Subcommand};

use conn::Conn;

#[derive(Parser)]
#[command(name = "bgr", about = "Control Battleground sessions, cards and mail", version)]
struct Cli {
    /// Host to talk to: a name from BG_HOSTS, or any name reachable as
    /// `ssh <name> battleground-daemon proxy`. Default: this machine.
    #[arg(long, global = true, env = "BG_HOST")]
    host: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start a session (an agent, by default `claude`). Prints {"id": N}.
    Spawn {
        /// Role tag, e.g. orchestrator or worker.
        #[arg(long)]
        role: Option<String>,
        /// Name, e.g. worker-3. Must be unique to be used as an address.
        #[arg(long)]
        name: Option<String>,
        /// Extra tags (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Initial prompt. Passed as the first argument (claude, codex and most
        /// agent CLIs accept that), or typed in with --type.
        #[arg(long, short)]
        prompt: Option<String>,
        /// Read the initial prompt from a file ("-" = stdin).
        #[arg(long, conflicts_with = "prompt")]
        prompt_file: Option<String>,
        /// Type the prompt into the terminal once its output settles, instead
        /// of passing it as an argument.
        #[arg(long = "type")]
        type_prompt: bool,
        /// Working directory (default: the caller's current directory).
        #[arg(long)]
        cwd: Option<String>,
        /// Terminal size, COLSxROWS.
        #[arg(long, default_value = "100x30")]
        size: String,
        /// Canvas position, X,Y (default: next to the spawning session).
        #[arg(long)]
        at: Option<String>,
        /// Extra environment variable, KEY=VALUE (repeatable).
        #[arg(long = "env")]
        env: Vec<String>,
        /// Don't record the calling session as the parent.
        #[arg(long)]
        no_parent: bool,
        /// Command to run (default: claude).
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Open a web page in a terminal-browser node (a URL, or a port on this
    /// host). Drive it with `terminal-browser action ...`. Prints {"id": N}.
    Browse {
        url: String,
        #[arg(long)]
        name: Option<String>,
        /// Terminal size, COLSxROWS.
        #[arg(long, default_value = "120x38")]
        size: String,
    },
    /// List sessions as JSON.
    List {
        /// Only sessions with this role.
        #[arg(long)]
        role: Option<String>,
        /// One line per session instead of JSON.
        #[arg(long, short = 'H')]
        human: bool,
    },
    /// Print a session's screen as plain text.
    Read {
        /// Session id, name, or "self".
        target: String,
        /// Include scrollback history.
        #[arg(long, short = 's')]
        scrollback: bool,
        /// Only the last N lines.
        #[arg(long, short = 'n')]
        lines: Option<usize>,
    },
    /// Type text into a session (raw terminal input).
    Type {
        target: String,
        text: String,
        /// Press Enter afterwards.
        #[arg(long, short = 'e')]
        enter: bool,
    },
    /// Change a session's name, role or tags.
    Set {
        /// Session id, name, or "self" (default).
        #[arg(default_value = "self")]
        target: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, conflicts_with = "no_role")]
        role: Option<String>,
        #[arg(long)]
        no_role: bool,
        /// Add a tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Remove a tag (repeatable).
        #[arg(long = "untag")]
        untags: Vec<String>,
    },
    /// Cards on the canvas.
    #[command(subcommand)]
    Card(CardCmd),
    /// Messages between sessions.
    #[command(subcommand)]
    Mail(MailCmd),
    /// End a session.
    Kill { target: String },
    /// Report this session's state (for hooks and scripts).
    Status {
        /// working, blocked, done, idle, or unknown (clears the report).
        state: AgentState,
        /// For blocked: permission, question, ...
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, short)]
        message: Option<String>,
        /// Session (default: self).
        #[arg(long, default_value = "self")]
        on: String,
    },
    /// After a daemon restart, start this session with this command instead
    /// of its original one (e.g. a resume command). No command: forget it.
    OnRestart {
        #[arg(long)]
        cwd: Option<String>,
        /// Session (default: self).
        #[arg(long, default_value = "self")]
        on: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// The config file (~/.config/battleground/config.kdl).
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Handle an agent hook: reads the hook's JSON on stdin and reports the
    /// state. Never fails, so it can't break the agent.
    Hook {
        /// Agent harness. Supported: claude.
        harness: String,
        /// Print the settings JSON that installs the hooks, and exit.
        #[arg(long)]
        print_settings: bool,
    },
    /// Wait until a session reaches one of the given states. Prints its info.
    Wait {
        target: String,
        /// States to wait for (default: blocked, done).
        #[arg(long = "until", value_delimiter = ',')]
        until: Vec<AgentState>,
        /// Give up after this many seconds (exit 1).
        #[arg(long, default_value = "600")]
        timeout: u64,
    },
    /// Mark a session as seen (done becomes idle).
    Seen { target: String },
    /// Print this session's info as JSON.
    Whoami,
}

#[derive(Subcommand)]
enum CardCmd {
    /// Drop a card. Prints {"id": N}.
    Add {
        text: String,
        /// red (blocked), yellow (note), green (done), blue.
        #[arg(long, short, default_value = "yellow")]
        color: CardColor,
        /// Pin to this session's node (default: the calling session, if any).
        #[arg(long)]
        on: Option<String>,
        /// Free-floating, not pinned to any node.
        #[arg(long, conflicts_with = "on")]
        free: bool,
    },
    /// List cards as JSON (archived ones only with --all).
    List {
        #[arg(long)]
        all: bool,
    },
    /// Tick (or with --undo, untick) item N (1-based) on a todo card.
    Check {
        id: u64,
        item: usize,
        #[arg(long)]
        undo: bool,
    },
    /// Add an item to a todo card.
    AddItem { id: u64, text: String },
    /// Hide a card from the canvas but keep it (restore brings it back).
    Archive { id: u64 },
    /// Bring an archived card back.
    Restore { id: u64 },
    /// Delete a card for good.
    Rm { id: u64 },
}


#[derive(Subcommand)]
enum MailCmd {
    /// Send a message. TO: an id, a name, role:ROLE, tag:TAG, or all.
    /// Prints the delivered messages as JSON.
    Send {
        to: Address,
        /// Message text ("-" = stdin).
        body: String,
        /// auto (inbox + a typed nudge when the recipient won't see it otherwise),
        /// inbox (wait for `bgr mail read` or a hook), or inject (type the whole
        /// message into the terminal). Typing is held while the recipient is blocked.
        #[arg(long, default_value = "auto")]
        via: Delivery,
    },
    /// Print your unread messages and mark them read.
    Read {
        /// Whose mailbox (default: self).
        #[arg(long, default_value = "self")]
        on: String,
        /// Include already-read messages.
        #[arg(long)]
        all: bool,
        /// Don't mark them read.
        #[arg(long)]
        peek: bool,
        #[arg(long)]
        json: bool,
    },
}

/// Mail as text an agent reads well.
pub fn format_mail(mail: &[Mail]) -> String {
    let mut out = String::new();
    for m in mail {
        let to = if m.address.parse::<u64>().is_ok() { String::new() } else { format!(" (to {})", m.address) };
        out.push_str(&format!("--- message {} from {}{to}\n{}\n", m.id, m.from_name, m.body.trim_end()));
    }
    out
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("bgr: {e:#}");
        std::process::exit(1);
    }
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Print where the config file is (or would be).
    Path,
    /// Check the config file; exits 1 if anything is wrong.
    Check,
    /// Print a commented config with every setting at its default.
    Default,
    /// Write the default config, unless there already is one.
    Init,
}

fn config_cmd(cmd: &ConfigCmd) -> Result<()> {
    let path = battleground_config::path();
    match cmd {
        ConfigCmd::Path => println!("{}", path.display()),
        ConfigCmd::Default => print!("{}", battleground_config::TEMPLATE),
        ConfigCmd::Init => {
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, battleground_config::TEMPLATE)?;
            println!("wrote {}", path.display());
        }
        ConfigCmd::Check => {
            let loaded = battleground_config::load();
            if !loaded.path.exists() {
                println!("{}: not there, using defaults (`bgr config init` writes one)", loaded.path.display());
            } else if loaded.problems.is_empty() {
                println!("{}: ok", loaded.path.display());
            } else {
                for p in &loaded.problems {
                    eprintln!("{}: {p}", loaded.path.display());
                }
                std::process::exit(1);
            }
        }
    }
    Ok(())
}

/// This session: `BG_SESSION_ID` from battleground-daemon, else
/// `HC_TERMINAL_ID` (`t7`) inside a herdr-core terminal.
pub fn self_id() -> Option<SessionId> {
    if let Some(id) = std::env::var(ENV_SESSION_ID).ok().and_then(|s| s.parse().ok()) {
        return Some(id);
    }
    conn::hc_terminal()
}

fn print_json(v: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// Resolve "self", an id, or a name to a session id.
/// Keys of the running terminal-browser instances (empty if it isn't installed).
fn browser_keys() -> Vec<String> {
    let out = std::process::Command::new("terminal-browser").args(["ls", "--all", "--json"]).output();
    let Ok(out) = out else { return Vec::new() };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    v["browsers"].as_array().into_iter().flatten().filter_map(|b| b["key"].as_str().map(String::from)).collect()
}

fn card_by_id(c: &mut Conn, id: u64) -> Result<battleground_proto::Card> {
    match c.call(ClientMsg::ListCards)? {
        DaemonMsg::Cards(cards) => cards.into_iter().find(|card| card.id == id).with_context(|| format!("no card {id}")),
        m => bail!("unexpected reply {m:?}"),
    }
}

fn resolve(c: &mut Conn, target: &str) -> Result<SessionId> {
    if target == "self" {
        return self_id().context("not inside a Battleground session (BG_SESSION_ID unset)");
    }
    let list = c.sessions()?;
    if let Ok(id) = target.parse::<SessionId>()
        && list.iter().any(|s| s.id == id)
    {
        return Ok(id);
    }
    let named: Vec<&SessionInfo> = list.iter().filter(|s| s.name == target).collect();
    match named.as_slice() {
        [one] => Ok(one.id),
        [] => bail!("no session {target:?}"),
        _ => bail!("{} sessions are named {target:?}; use an id", named.len()),
    }
}

fn run(cli: Cli) -> Result<()> {
    if let Cmd::Config { cmd } = &cli.cmd {
        return config_cmd(cmd);
    }
    if let Cmd::Hook { harness, print_settings } = &cli.cmd {
        return hook::run(harness, *print_settings, cli.host.as_deref());
    }
    let mut c = Conn::open(cli.host.as_deref())?;
    match cli.cmd {
        Cmd::Spawn { role, name, tags, prompt, prompt_file, type_prompt, cwd, size, at, env, no_parent, command } => {
            let prompt = match prompt_file.as_deref() {
                Some("-") => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    Some(s)
                }
                Some(path) => Some(std::fs::read_to_string(path).with_context(|| format!("read {path}"))?),
                None => prompt,
            };
            let (cols, rows) = size
                .split_once('x')
                .and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)))
                .context("--size must be COLSxROWS")?;
            let mut command = if command.is_empty() { vec!["claude".to_string()] } else { command };
            let is_claude = command[0].rsplit('/').next() == Some("claude");
            // Claude's own flags (--model, ...), so a resume after a daemon restart keeps them.
            let claude_flags = is_claude.then(|| serde_json::to_string(&command[1..]).unwrap_or_default());
            if let Some(p) = &prompt
                && !type_prompt
            {
                // Right after the program name: appended last, a variadic flag like
                // claude's `--allowedTools a b` would swallow it.
                command.insert(1, p.clone());
            }
            // Claude gets Battleground's hooks (state, mail, resume after a daemon restart).
            if is_claude && !command.iter().any(|a| a == "--settings") {
                let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "bgr".into());
                command.splice(1..1, ["--settings".to_string(), hook::settings(&exe).to_string()]);
            }
            // Run through the user's login shell so PATH (nvm, nix, ...) matches a
            // normal terminal. `exec "$@"` keeps arguments exactly as given.
            let mut args = vec!["-lc".to_string(), "exec \"$@\"".to_string(), "bg-spawn".to_string()];
            args.extend(command);
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
            // A remote host may not have the caller's directory; an explicit --cwd is kept.
            let cwd = cwd.or_else(|| cli.host.is_none().then(|| std::env::current_dir().ok()).flatten().map(|d| d.display().to_string()));
            let spec = CreateSpec {
                program: shell,
                args,
                cols,
                rows,
                meta: at.unwrap_or_default(),
                name: name.unwrap_or_default(),
                role,
                tags,
                parent: if no_parent { None } else { self_id() },
                cwd,
                env: env
                    .iter()
                    .filter_map(|kv| kv.split_once('='))
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .chain(claude_flags.map(|f| (battleground_proto::ENV_CLAUDE_FLAGS.to_string(), f)))
                    .collect(),
            };
            let id = match c.call(ClientMsg::Create(spec))? {
                DaemonMsg::Created { id } => id,
                m => bail!("unexpected reply {m:?}"),
            };
            if let (Some(p), true) = (prompt, type_prompt) {
                wait_for_quiet(&mut c, id)?;
                type_text(&mut c, id, &p, true)?;
            }
            print_json(&serde_json::json!({ "id": id }))
        }
        Cmd::Browse { url, name, size } => {
            let (cols, rows) = size
                .split_once('x')
                .and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)))
                .context("--size must be COLSxROWS")?;
            let url = if url.chars().all(|c| c.is_ascii_digit()) { format!("localhost:{url}") } else { url };
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
            let args = ["-lc", "exec \"$@\"", "bg-spawn", "terminal-browser", "open", &url].map(String::from).to_vec();
            let spec = CreateSpec {
                program: shell,
                args,
                cols,
                rows,
                name: name.unwrap_or_else(|| "browser".into()),
                tags: vec!["browser".into()],
                parent: self_id(),
                ..Default::default()
            };
            let before = browser_keys();
            let id = match c.call(ClientMsg::Create(spec))? {
                DaemonMsg::Created { id } => id,
                m => bail!("unexpected reply {m:?}"),
            };
            // The new browser's key, for `terminal-browser action --browser KEY -- ...`.
            let deadline = Instant::now() + Duration::from_secs(45);
            let key = loop {
                if let Some(k) = browser_keys().into_iter().find(|k| !before.contains(k)) {
                    break Some(k);
                }
                if Instant::now() > deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(300));
            };
            print_json(&serde_json::json!({ "id": id, "browser": key }))
        }
        Cmd::List { role, human } => {
            let mut list = c.sessions()?;
            if let Some(r) = role {
                list.retain(|s| s.role.as_deref() == Some(r.as_str()));
            }
            if human {
                for s in list {
                    println!(
                        "{:>4}  {:<12} {:<13} {:<8} {:<20} {}",
                        s.id,
                        if s.name.is_empty() { "-" } else { &s.name },
                        s.role.as_deref().unwrap_or("-"),
                        format!("{:?}", s.attention.state).to_lowercase(),
                        s.tags.join(","),
                        if s.title.is_empty() { &s.command } else { &s.title }
                    );
                }
                Ok(())
            } else {
                print_json(&list)
            }
        }
        Cmd::Read { target, scrollback, lines } => {
            let id = resolve(&mut c, &target)?;
            let text = c.screen(id, scrollback)?;
            match lines {
                Some(n) => {
                    let all: Vec<&str> = text.lines().collect();
                    for l in &all[all.len().saturating_sub(n)..] {
                        println!("{l}");
                    }
                }
                None => print!("{text}"),
            }
            Ok(())
        }
        Cmd::Type { target, text, enter } => {
            let id = resolve(&mut c, &target)?;
            type_text(&mut c, id, &text, enter)
        }
        Cmd::Set { target, name, role, no_role, tags, untags } => {
            let id = resolve(&mut c, &target)?;
            let role = if no_role { Some(None) } else { role.map(Some) };
            c.exec(ClientMsg::Update { id, name, role, add_tags: tags, remove_tags: untags })?;
            let info = c.sessions()?.into_iter().find(|s| s.id == id).context("session vanished")?;
            print_json(&info)
        }
        Cmd::Card(CardCmd::Add { text, color, on, free }) => {
            let session = match (on, free) {
                (_, true) => None,
                (Some(t), _) => Some(resolve(&mut c, &t)?),
                (None, false) => self_id(),
            };
            match c.call(ClientMsg::AddCard { text, color, session, author: self_id(), meta: String::new() })? {
                DaemonMsg::CardCreated { id } => print_json(&serde_json::json!({ "id": id })),
                m => bail!("unexpected reply {m:?}"),
            }
        }
        Cmd::Card(CardCmd::List { all }) => match c.call(ClientMsg::ListCards)? {
            DaemonMsg::Cards(cards) => print_json(&cards.into_iter().filter(|c| all || !c.archived).collect::<Vec<_>>()),
            m => bail!("unexpected reply {m:?}"),
        },
        Cmd::Card(CardCmd::Check { id, item, undo }) => {
            let card = card_by_id(&mut c, id)?;
            let text = item
                .checked_sub(1)
                .and_then(|k| battleground_proto::set_todo(&card.text, k, !undo))
                .with_context(|| format!("card {id} has no item {item}"))?;
            c.exec(ClientMsg::SetCardText { id, text })
        }
        Cmd::Card(CardCmd::AddItem { id, text }) => {
            let card = card_by_id(&mut c, id)?;
            let mut items = battleground_proto::todo_items(&card.text);
            items.push((false, text.trim()));
            c.exec(ClientMsg::SetCardText { id, text: battleground_proto::todo_text(&items) })
        }
        Cmd::Card(CardCmd::Archive { id }) => c.exec(ClientMsg::ArchiveCard { id, archived: true }),
        Cmd::Card(CardCmd::Restore { id }) => c.exec(ClientMsg::ArchiveCard { id, archived: false }),
        Cmd::Card(CardCmd::Rm { id }) => c.exec(ClientMsg::RemoveCard { id }),
        Cmd::Mail(MailCmd::Send { to, body, via }) => {
            let body = if body == "-" {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s)?;
                s
            } else {
                body
            };
            match c.call(ClientMsg::SendMail { from: self_id(), to, body, delivery: via })? {
                DaemonMsg::MailSent(sent) => print_json(&sent),
                m => bail!("unexpected reply {m:?}"),
            }
        }
        Cmd::Mail(MailCmd::Read { on, all, peek, json }) => {
            let id = resolve(&mut c, &on)?;
            match c.call(ClientMsg::ReadMail { id, all, mark_read: !peek })? {
                DaemonMsg::Mail(mail) if json => print_json(&mail),
                DaemonMsg::Mail(mail) if mail.is_empty() => {
                    println!("No new messages.");
                    Ok(())
                }
                DaemonMsg::Mail(mail) => {
                    print!("{}", format_mail(&mail));
                    Ok(())
                }
                m => bail!("unexpected reply {m:?}"),
            }
        }
        Cmd::Kill { target } => {
            let id = resolve(&mut c, &target)?;
            c.exec(ClientMsg::Kill { id })
        }
        Cmd::Status { state, kind, message, on } => {
            let id = resolve(&mut c, &on)?;
            c.exec(ClientMsg::SetStatus { id, state, kind, message })
        }
        Cmd::OnRestart { cwd, on, argv } => {
            let id = resolve(&mut c, &on)?;
            c.exec(ClientMsg::SetRestore { id, argv, cwd })
        }
        Cmd::Hook { .. } | Cmd::Config { .. } => unreachable!("handled before connecting"),
        Cmd::Wait { target, until, timeout } => {
            let id = resolve(&mut c, &target)?;
            let until = if until.is_empty() { vec![AgentState::Blocked, AgentState::Done] } else { until };
            let deadline = Instant::now() + Duration::from_secs(timeout);
            loop {
                let info = c.sessions()?.into_iter().find(|s| s.id == id).context("session ended")?;
                if until.contains(&info.attention.state) {
                    return print_json(&info);
                }
                if Instant::now() > deadline {
                    bail!("timed out; state is {:?}", info.attention.state);
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        Cmd::Seen { target } => {
            let id = resolve(&mut c, &target)?;
            c.exec(ClientMsg::MarkSeen { id })
        }
        Cmd::Whoami => {
            let id = self_id().context("not inside a Battleground session (BG_SESSION_ID unset)")?;
            let info = c.sessions()?.into_iter().find(|s| s.id == id).context("this session isn't in the daemon")?;
            print_json(&info)
        }
    }
}

/// Type `text`, then Enter as a separate write. Agent TUIs treat a burst
/// that ends in "\r" as a paste with a newline in it, not a submit.
fn type_text(c: &mut Conn, id: SessionId, text: &str, enter: bool) -> Result<()> {
    c.exec(ClientMsg::Input { id, data: text.as_bytes().to_vec() })?;
    if enter {
        std::thread::sleep(Duration::from_millis(150));
        c.exec(ClientMsg::Input { id, data: b"\r".to_vec() })?;
    }
    Ok(())
}

/// Wait until a new session has drawn something and then stopped changing
/// for a moment (an agent's input box is up). Gives up after 30 s.
fn wait_for_quiet(c: &mut Conn, id: SessionId) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut last = String::new();
    let mut stable_since = Instant::now();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        let s = c.screen(id, false)?;
        if s != last {
            last = s;
            stable_since = Instant::now();
        } else if !last.trim().is_empty() && stable_since.elapsed() > Duration::from_millis(1500) {
            return Ok(());
        }
    }
    Ok(())
}

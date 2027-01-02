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

mod ctx;
mod hook;
mod out;
mod source;

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use battleground_harness::{self as harness, State as HState, Status as HStatus};
use battleground_hcclient::{self as hc, Addr, AttachOptions, Compat, Link, Machine, Parent, Spec};
use battleground_state::{self as state, Address, CardChange, CardRef, Declaration, Delivery, LayoutChange, NewCard, NewRegion, NodeRef, RegionChange, RegionKey, Shown, clean};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use ctx::{CallError, Ctx, block, need_me};
use out::print_json;

/// How long a write whose outcome is unknown waits for the line (then
/// exit 75).
const PENDING: Duration = Duration::from_secs(10);

#[derive(Parser)]
#[command(
    name = "bgr",
    about = "Control Battleground terminals, regions, cards and mail",
    version,
    after_help = "Agents: `bgr guide` says how to work with Battleground.\n\nExit codes: 0 ok, 1 failed (or a wait timed out), 2 usage, 3 `bgr wait` on a source run the source removed (it took no job), 75 a write whose outcome is unknown (run it again)."
)]
struct Cli {
    /// The machine to act on: one this machine's herdr-core added (`hc
    /// machine ls`). Default: this machine.
    #[arg(long, global = true, env = "BG_HOST")]
    host: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start a terminal (an agent, by default the config's `agent`, `claude`).
    /// Prints {"id": "t7"}.
    #[command(group = clap::ArgGroup::new("place").args(["region", "at"]).multiple(true))]
    Spawn {
        /// Role tag, e.g. orchestrator or worker.
        #[arg(long)]
        role: Option<String>,
        /// Name, e.g. worker-3. Refused when it is the id of a terminal, `self`,
        /// `all`, `*`, or has a `:` or `/`. A name another live terminal has
        /// is allowed, with a warning; by name it is then ambiguous.
        #[arg(long)]
        name: Option<String>,
        /// Extra tags (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Initial prompt. Passed as an argument (claude, codex and most
        /// agent CLIs accept that), or typed in with --type.
        #[arg(long, short)]
        prompt: Option<String>,
        /// Read the initial prompt from a file ("-" = stdin).
        #[arg(long, conflicts_with = "prompt")]
        prompt_file: Option<String>,
        /// Type the prompt in once the program is ready, instead of passing
        /// it as an argument.
        #[arg(long = "type")]
        type_prompt: bool,
        /// Working directory (default: the caller's, on this machine).
        #[arg(long)]
        cwd: Option<String>,
        /// Terminal size, COLSxROWS.
        #[arg(long, default_value = "100x30")]
        size: String,
        /// Put it in this region (name or id, on the same machine).
        #[arg(long)]
        region: Option<String>,
        /// Canvas position, X,Y (absolute). Without --region: in no region.
        #[arg(long)]
        at: Option<String>,
        /// Start it minimized: just its header on the canvas. Needs --region
        /// or --at, because it is saved in the entry they write.
        #[arg(long, requires = "place")]
        minimized: bool,
        /// Extra environment variable, KEY=VALUE (repeatable).
        #[arg(long = "env")]
        env: Vec<String>,
        /// No parent: it isn't this terminal's worker.
        #[arg(long, conflicts_with = "die_with_parent")]
        no_parent: bool,
        /// End it when this terminal's program ends (a helper, such as a dev
        /// server).
        #[arg(long)]
        die_with_parent: bool,
        /// Tell the agent to act on Battleground mail its hooks hand over
        /// (Claude: a line in its system prompt, appended to your own
        /// `--append-system-prompt` if you pass one). On by default for an agent
        /// that another terminal spawns, unless you pass your own
        /// `--append-system-prompt`; off otherwise.
        #[arg(long)]
        trust_mail: bool,
        /// Command to run (default: the config's `agent`).
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Open a web page in a terminal-browser node (a URL, or a port on this
    /// host). Drive it with `terminal-browser action ...`. Prints {"id": "t7"}.
    Browse {
        url: String,
        #[arg(long)]
        name: Option<String>,
        /// Terminal size, COLSxROWS.
        #[arg(long, default_value = "120x38")]
        size: String,
    },
    /// List terminals as JSON.
    List {
        /// Only terminals with this role.
        #[arg(long)]
        role: Option<String>,
        /// Finished terminals too.
        #[arg(long)]
        all: bool,
        /// One line per terminal instead of JSON ("!" marks what needs the
        /// user).
        #[arg(long, short = 'H')]
        human: bool,
        /// This machine and every machine hc has added, in one list (each
        /// JSON entry has a "machine"; ignores --host). A machine that
        /// doesn't answer is one entry with an "error", not a failure.
        #[arg(long)]
        every_machine: bool,
    },
    /// Print a terminal's screen as plain text, or a source node's text view
    /// (`portal:agent/o11y-triage`, `portal:run/<id>`, `desk:item/<id>`).
    Read {
        /// Terminal: id (t7, t2q, box/t7), name, or "self"; or a source node.
        target: String,
        /// Include scrollback history.
        #[arg(long, short = 's')]
        scrollback: bool,
        /// Only the last N lines.
        #[arg(long, short = 'n')]
        lines: Option<usize>,
        /// JSON: {"id", "text"} for a terminal, the record for a source node.
        #[arg(long)]
        json: bool,
    },
    /// Send a message to a node: a terminal gets mail (`bgr mail send`), a
    /// source's agent gets a job (its `enqueue_job` action), an item sent
    /// back to its agent gets that agent's reply.
    Send {
        /// A terminal (id, name, role:R, tag:T, all), <source>:agent/<name>
        /// or <source>:item/<id>.
        target: String,
        /// Message text ("-" = stdin).
        text: String,
        /// For a source agent: then wait until the run the job started has
        /// finished (the run with the reply's job id; without one, a run that
        /// began after the send) and print its answer, if it has one; for an
        /// item, until it is decided or sent back again. Exit 1 on timeout.
        #[arg(long)]
        wait: bool,
        /// With --wait: give up after this many seconds.
        #[arg(long, default_value = "600")]
        timeout: u64,
        #[arg(long)]
        json: bool,
    },
    /// Show a source node in the app on this computer: a run opens its run
    /// node (trace, meters, Step in), an agent's card or an item's is flown to.
    /// A deploy node is shown too.
    Open {
        /// <source>:<kind>/<id> where kind is run, agent, item, target,
        /// deployment, promotion or request.
        target: String,
    },
    /// Run an action on a source node (`run_now`, `enqueue_job`, `step_in`;
    /// an item's `answer --arg form=…`, `reply`, `withdraw`).
    /// Prints the reply; exit 1 when refused, 75 when no reply came.
    Action {
        /// <source>:<kind>/<id>, e.g. portal:agent/o11y-triage.
        target: String,
        action: String,
        /// KEY=VALUE argument (repeatable).
        #[arg(long = "arg")]
        args: Vec<String>,
        /// `step_in` only: open the reply's spawn spec as a terminal on its
        /// host, which must be one of hc's machines. Prints the argv first
        /// (stderr) and {"id", "argv"}.
        #[arg(long)]
        open: bool,
        /// With --open: when the spec's host isn't one of hc's machines (or
        /// is empty or `local`), run it on this computer anyway.
        #[arg(long, requires = "open")]
        allow_local: bool,
        #[arg(long)]
        json: bool,
    },
    /// Sources: programs that own nodes (config `source` entries).
    #[command(subcommand)]
    Source(SourceCmd),
    /// Type text into a terminal (raw terminal input). Types also into a
    /// blocked terminal (answering its dialog), and says so.
    Type {
        target: String,
        text: String,
        /// Press Enter afterwards.
        #[arg(long, short = 'e')]
        enter: bool,
    },
    /// Change a terminal's name, role or tags.
    Set {
        /// Terminal: id, name, or "self" (default).
        #[arg(default_value = "self")]
        target: String,
        /// New name; the same rules as `spawn --name`.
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
    /// Regions on the canvas.
    #[command(subcommand)]
    Region(RegionCmd),
    /// Cards on the canvas.
    #[command(subcommand)]
    Card(CardCmd),
    /// Messages between terminals.
    #[command(subcommand)]
    Mail(MailCmd),
    /// The replicated canvas document (`bg-sync`) on each machine.
    #[command(subcommand)]
    Sync(SyncCmd),
    /// End a terminal and forget it.
    Kill { target: String },
    /// Report this terminal's state (for hooks and scripts).
    Status {
        /// working, blocked, done, idle, or unknown (clears the report).
        state: String,
        /// For blocked: permission, question, ...
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, short)]
        message: Option<String>,
        /// Terminal (default: self).
        #[arg(long, default_value = "self")]
        on: String,
    },
    /// I need the user, even while my workers run or I keep working. Counted
    /// at once; ends when my next turn begins.
    NeedUser {
        /// What for, in a few words.
        #[arg(required_unless_present = "clear")]
        why: Option<String>,
        /// Take it back.
        #[arg(long, conflicts_with = "why")]
        clear: bool,
    },
    /// My turn ends, but I'm not done: I wait on something (run it as the
    /// last thing in a turn). Ends when my next turn begins, or after --for.
    Waiting {
        /// What on, in a few words ("CI run 123").
        #[arg(required_unless_present = "clear")]
        what: Option<String>,
        /// How long at most: 90s, 20m, 2h (default and limit: 24h).
        #[arg(long = "for", conflicts_with = "clear")]
        duration: Option<String>,
        /// Take it back.
        #[arg(long, conflicts_with = "what")]
        clear: bool,
    },
    /// Offer the user files from this machine (a build, a log, a report):
    /// they show on my terminal in the app, and a click there saves them to
    /// the user's Downloads. Nothing is sent until that click. A new offer
    /// replaces the last one.
    Offer {
        /// The files: at most 8, each a regular file of at most 1 GB.
        #[arg(required_unless_present = "clear")]
        files: Vec<PathBuf>,
        /// Take it back.
        #[arg(long, conflicts_with = "files")]
        clear: bool,
    },
    /// The command a lost terminal can be resumed with (on a click in the
    /// app, when hc can't resume it by itself). No command: forget it.
    OnRestart {
        #[arg(long)]
        cwd: Option<String>,
        /// Terminal (default: self).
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
    /// Wait until a terminal is blocked or done, or a turn of it that ran
    /// while waiting ends (prints its info), until a source's run finishes /
    /// agent has no live run, or until an item is decided or changes state
    /// (sent back: reply to it).
    Wait {
        /// Terminal, or <source>:run/<id>, <source>:agent/<name>, <source>:item/<id>,
        /// <source>:deployment/<id>, <source>:request/<kind>/<id>, <source>:promotion/<id>.
        target: String,
        /// Terminal states to wait for instead, comma-separated: working,
        /// waiting, blocked, done, idle, unknown. Without it: blocked or
        /// done, or the end of a turn that was running when the wait began
        /// or began after, whatever it shows then (idle after an interrupt,
        /// waiting on its workers). Not for source nodes.
        #[arg(long = "until", value_delimiter = ',')]
        until: Vec<String>,
        /// Give up after this many seconds (exit 1).
        #[arg(long, default_value = "600")]
        timeout: u64,
        /// For a source node: print the record as JSON (a terminal's info is
        /// JSON anyway).
        #[arg(long)]
        json: bool,
        /// For a deploy node: exit 1 unless it went through (a deployment
        /// succeeded, a request admitted or prepared, a promotion approved).
        #[arg(long)]
        ok: bool,
    },
    /// Mark a terminal as seen (a counted done becomes idle).
    Seen { target: String },
    /// Print this terminal's info as JSON, with where the canvas shows it:
    /// `region` (null: in none) and `project` (null: the Inbox), read from
    /// this machine's copy of the canvas every machine shares.
    Whoami,
    /// How agents work with Battleground: workers, waiting, mail.
    Guide,
}

#[derive(Subcommand)]
enum RegionCmd {
    /// Make a workspace (a project with --meta kind=project), in the canvas
    /// every machine shares. Prints {"id": ..., "name": ..., "project": ...}.
    Create {
        name: String,
        /// #rrggbb.
        #[arg(long)]
        color: Option<String>,
        /// X,Y,W,H on the canvas.
        #[arg(long, default_value = "0,0,1400,900")]
        rect: String,
        /// KEY=VALUE (repeatable).
        #[arg(long = "meta")]
        meta: Vec<String>,
        /// The project it belongs to: a project's name or id (on any
        /// machine), "self" (yours), or "inbox" (none). Default inside a
        /// terminal: yours; outside one: the Inbox.
        #[arg(long)]
        project: Option<String>,
    },
    /// List projects and workspaces (every machine has them all) and this
    /// machine's Inbox ("home") as JSON, with their members, each with the
    /// project it is in (null: the Inbox). Members this machine can't reach
    /// are placeholders with their label.
    List {
        /// Every machine's Inbox too (one with a node in it).
        #[arg(long)]
        all: bool,
    },
    /// Change a project or workspace (the Inbox has no name, color, frame
    /// or meta; a project's frame and a region's meta.kind don't change).
    Set {
        /// Region name or id.
        region: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        color: Option<String>,
        /// X,Y,W,H.
        #[arg(long)]
        rect: Option<String>,
        /// KEY=VALUE (repeatable).
        #[arg(long = "meta")]
        meta: Vec<String>,
        /// Remove a meta key (repeatable).
        #[arg(long = "unmeta")]
        unmeta: Vec<String>,
    },
    /// Move a node into a region ("home": out of every region).
    Move {
        /// A terminal (id, name, self), card:N, or a node key from `region list`.
        node: String,
        /// Region name or id, or "home".
        into: String,
        /// X,Y (absolute; default: automatic placement inside it).
        #[arg(long)]
        at: Option<String>,
    },
    /// Take a node out of a region (for a member this machine can't
    /// reach): it shows in no region.
    Remove { node: String, from: String },
    /// Delete a region; its nodes stay where they are, in the Inbox.
    Delete { region: String },
}

#[derive(Subcommand)]
enum CardCmd {
    /// Drop a card. Prints {"id": N}.
    Add {
        text: String,
        /// red (blocked), yellow (note), green (done), blue (todo).
        #[arg(long, short, default_value = "yellow")]
        color: String,
        /// Pin to this terminal's node (default: the calling terminal, if any).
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
    /// Send a message. TO: an id (t7, t2q, or box/t7 on machine box), a name (one terminal: several with it is an error), role:ROLE, tag:TAG, or all.
    /// Prints who got it as JSON. A recipient that neither has hooks nor takes a nudge (a plain
    /// shell; a program Battleground has no harness for) gets "inbox_only": true and a line on
    /// stderr: nothing will tell it of the mail, which is stored anyway (exit 0). A Claude typed
    /// into a shell (no hooks) gets only a fixed nudge without the sender's name, never an inject,
    /// and only while herdr-core says it is an idle claude-code; else it is inbox_only too.
    Send {
        to: String,
        /// Message text ("-" = stdin).
        body: String,
        /// auto (inbox + a typed nudge when the recipient won't see it otherwise),
        /// inbox (wait for `bgr mail read` or a hook), or inject (type the whole
        /// message into the terminal). Never typed into a blocked recipient: it
        /// waits in the inbox, and the agent's hooks hand it over when it goes on.
        #[arg(long, default_value = "auto")]
        via: String,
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

#[derive(Subcommand)]
enum SourceCmd {
    /// Each configured source: connected or why not, and its counts. Records
    /// the source sent that didn't parse are counted (`parse_failures`) with
    /// the last reason (`last_parse_error`).
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum SyncCmd {
    /// Read-only: each machine's copy of `bg-sync` (this one, then every
    /// machine this one added): its size (bytes, and as base64), herdr-core
    /// version, schema `v`, library `lib`, `peer` id, and, from the copies'
    /// version vectors, what each lacks compared with the others (ops per
    /// peer). A copy that can't be read or decoded says why (`state`,
    /// `error`); that is still exit 0. JSON unless --human.
    Status {
        /// One line per machine instead of JSON.
        #[arg(long, short = 'H')]
        human: bool,
    },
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

fn config_cmd(cmd: &ConfigCmd) -> Result<()> {
    let path = battleground_config::path();
    match cmd {
        ConfigCmd::Path => println!("{}", path.display()),
        ConfigCmd::Default => print!("{}", battleground_config::template()),
        ConfigCmd::Init => {
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, battleground_config::template())?;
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

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn size_of(s: &str) -> Result<(u16, u16)> {
    s.split_once('x').and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?))).filter(|&(c, r)| c >= 2 && r >= 2).context("--size must be COLSxROWS")
}

fn point_of(s: &str) -> Result<(f64, f64)> {
    s.split_once(',')
        .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)))
        .filter(|(x, y): &(f64, f64)| x.is_finite() && y.is_finite())
        .context("--at must be X,Y")
}

fn rect_of(s: &str) -> Result<(f64, f64, f64, f64)> {
    let v: Vec<f64> = s
        .split(',')
        .map(|p| p.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()
        .filter(|v: &Vec<f64>| v.len() == 4 && v.iter().all(|x| x.is_finite()))
        .context("--rect must be X,Y,W,H")?;
    Ok((v[0], v[1], v[2], v[3]))
}

fn key_value(s: &str) -> Result<(String, String)> {
    s.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())).filter(|(k, _)| !k.is_empty()).with_context(|| format!("{s:?} isn't KEY=VALUE"))
}

/// The most one offered file may hold (the app fetches no more).
const MAX_OFFER_BYTES: u64 = 1 << 30;

/// `bgr offer`'s files, checked here where they are: each a regular file
/// that can be read now, by its real absolute path, with its size.
fn offered_files(files: &[PathBuf]) -> Result<Vec<state::labels::OfferedFile>> {
    if files.len() > state::labels::MAX_OFFER_FILES {
        bail!("{} files: at most {} can be offered at once (archive them first)", files.len(), state::labels::MAX_OFFER_FILES);
    }
    let mut out = Vec::new();
    for f in files {
        let shown = f.display();
        let real = std::fs::canonicalize(f).map_err(|e| anyhow!("{shown}: {e}"))?;
        let meta = std::fs::metadata(&real).map_err(|e| anyhow!("{shown}: {e}"))?;
        if !meta.is_file() {
            bail!("{shown} is not a file (archive a folder first)");
        }
        if meta.len() > MAX_OFFER_BYTES {
            bail!("{shown} is {} bytes: at most {MAX_OFFER_BYTES} (1 GB) can be offered", meta.len());
        }
        std::fs::File::open(&real).map_err(|e| anyhow!("{shown}: {e}"))?;
        let Some(path) = real.to_str().filter(|p| !p.chars().any(char::is_control)) else {
            bail!("{shown}: its path isn't plain text, so it can't be offered (rename it)");
        };
        out.push(state::labels::OfferedFile { path: path.into(), bytes: meta.len() });
    }
    Ok(out)
}

/// `90s`, `20m`, `2h`, `1h30m`, or plain seconds.
fn duration_of(s: &str) -> Result<Duration> {
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        return Ok(Duration::from_secs(n));
    }
    let mut total = 0u64;
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let n: u64 = num.parse().with_context(|| format!("not a duration: {s:?} (90s, 20m, 2h)"))?;
        num.clear();
        total += n * match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => bail!("not a duration: {s:?} (90s, 20m, 2h)"),
        };
    }
    if !num.is_empty() {
        bail!("not a duration: {s:?} (90s, 20m, 2h)");
    }
    Ok(Duration::from_secs(total))
}

fn hstate_of(s: &str) -> Result<HState> {
    Ok(match s {
        "working" => HState::Working,
        "blocked" => HState::Blocked,
        "done" => HState::Done,
        "idle" => HState::Idle,
        "unknown" => HState::Unknown,
        _ => bail!("unknown state {s:?} (working, blocked, done, idle, unknown)"),
    })
}

fn shown_of(s: &str) -> Result<Shown> {
    Ok(match s.trim() {
        "working" => Shown::Working,
        "waiting" => Shown::Waiting,
        "blocked" => Shown::Blocked,
        "done" => Shown::Done,
        "idle" => Shown::Idle,
        "unknown" => Shown::Unknown,
        _ => bail!("unknown state {s:?} (working, waiting, blocked, done, idle, unknown)"),
    })
}

fn color_of(s: &str) -> Result<&'static str> {
    Ok(match s {
        "red" | "blocked" => "red",
        "yellow" | "note" => "yellow",
        "green" | "done" => "green",
        "blue" | "todo" => "blue",
        _ => bail!("unknown card color {s:?} (red, yellow, green, blue or todo)"),
    })
}

fn delivery_of(s: &str) -> Result<Delivery> {
    Ok(match s {
        "auto" => Delivery::Auto,
        "inbox" => Delivery::Inbox,
        "inject" => Delivery::Inject,
        _ => bail!("unknown delivery {s:?} (auto, inbox, inject)"),
    })
}

/// Where a mail goes. `all`, `role:x` and `tag:x` are groups; anything else
/// is one terminal, found by the same resolver as every other command
/// ([`Ctx::resolve`]: an id, else a name; `box/t7` names its machine). So a
/// duplicate name is the same error here as for `read`, and mail goes to
/// exactly one terminal.
fn mail_target(c: &Ctx, s: &str) -> Result<(Machine, Address)> {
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

fn read_body(body: String) -> Result<String> {
    if body == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        Ok(s)
    } else {
        Ok(body)
    }
}

/// Keys of the running terminal-browser instances (empty if it isn't installed).
fn browser_keys() -> Vec<String> {
    let out = std::process::Command::new("terminal-browser").args(["ls", "--all", "--json"]).output();
    let Ok(out) = out else { return Vec::new() };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    v["browsers"].as_array().into_iter().flatten().filter_map(|b| b["key"].as_str().map(String::from)).collect()
}

fn run(cli: Cli) -> Result<()> {
    match &cli.cmd {
        Cmd::Config { cmd } => return config_cmd(cmd),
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
            return open_spawn(cli.host.as_deref(), &n, r.spawn.as_ref().expect("checked"), *allow_local);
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
        Cmd::Spawn { role, name, tags, prompt, prompt_file, type_prompt, cwd, size, region, at, minimized, env, no_parent, die_with_parent, trust_mail, command } => {
            let prompt = match prompt_file.as_deref() {
                Some("-") => Some(read_body("-".into())?),
                Some(path) => Some(std::fs::read_to_string(path).with_context(|| format!("read {path}"))?),
                None => prompt,
            };
            if let Some(n) = name.as_deref().filter(|n| !n.is_empty()) {
                c.check_name(n, None)?;
            }
            let argv = if command.is_empty() { battleground_config::load().config.agent } else { command };
            let at = at.as_deref().map(point_of).transpose()?;
            let parent = if no_parent { None } else { ctx::me() };
            let project = child_project(&c, region.as_deref(), at.is_some(), parent.is_some());
            let s = SpawnSpec {
                argv,
                prompt,
                type_prompt,
                cwd,
                size: size_of(&size)?,
                name,
                role,
                tags: tags.clone(),
                env: env.iter().map(|kv| key_value(kv)).collect::<Result<_>>()?,
                parent,
                die_with_parent,
                trust_mail,
                project,
            };
            let (addr, typed) = spawn(&c, s)?;
            let placed = place_new(&c, &addr, region.as_deref(), at, minimized);
            let typed = typed.map_or(Ok(()), |p| type_prompt_in(&c, &addr, &p));
            print_json(&json!({ "id": out::addr(&addr) }));
            placed.with_context(|| format!("{addr} started, but placing it failed"))?;
            typed
        }
        Cmd::Browse { url, name, size } => {
            if let Some(n) = name.as_deref() {
                c.check_name(n, None)?;
            }
            let url = if url.chars().all(|c| c.is_ascii_digit()) { format!("localhost:{url}") } else { url };
            let before = browser_keys();
            let s = SpawnSpec {
                argv: ["terminal-browser", "open", &url].map(String::from).to_vec(),
                size: size_of(&size)?,
                name: Some(name.unwrap_or_else(|| "browser".into())),
                tags: vec!["browser".into()],
                parent: ctx::me(),
                ..SpawnSpec::default()
            };
            let (addr, _) = spawn(&c, s)?;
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
            print_json(&json!({ "id": out::addr(&addr), "browser": key }));
            Ok(())
        }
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
        Cmd::Region(cmd) => region_cmd(&c, cmd),
        Cmd::Sync(SyncCmd::Status { human }) => {
            let copies = block(c.state.sync_status());
            if human {
                print!("{}", out::sync_lines(&copies));
            } else {
                print_json(&out::sync_json(&copies));
            }
            Ok(())
        }
        Cmd::Card(cmd) => card_cmd(&c, cmd),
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
            if !matches!(n.kind(), "run" | "agent" | "item" | "target" | "deployment" | "promotion" | "request") {
                bail!("bgr open shows a run, an agent, an item or a deploy node (got {n})");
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
        Cmd::Hook { .. } | Cmd::Config { .. } | Cmd::Guide | Cmd::Source(_) | Cmd::Send { .. } | Cmd::Action { .. } => unreachable!("handled before connecting"),
    }
}

/// Where a spawn spec runs: its host when it is one of hc's machines;
/// anything else (empty, `local`, unknown) only with `allow_local`, since a
/// source must not be able to start programs on this computer by naming no
/// host.
fn spawn_machine(spawn_host: &str, machines: &[&str], allow_local: bool, argv: &str) -> Result<Machine> {
    if !spawn_host.is_empty() && spawn_host != "local" && machines.contains(&spawn_host) {
        return Ok(Machine::named(spawn_host));
    }
    let why = if spawn_host.is_empty() || spawn_host == "local" {
        "names no host".to_string()
    } else {
        format!("names host {:?}, which isn't one of hc's machines (`hc machine ls`)", clean(spawn_host))
    };
    if !allow_local {
        bail!("not opened: the spawn spec {why}, so it would run on this computer: {argv}\n  (--allow-local runs it here)");
    }
    eprintln!("bgr: the spawn spec {why}; running it on this computer (--allow-local)");
    Ok(Machine::Local)
}

/// `bgr action ... step_in --open`: the reply's spawn spec as a terminal, on
/// its host (one of this core's machines), or here with `--allow-local`.
fn open_spawn(host: Option<&str>, node: &battleground_source::NodeAddr, s: &battleground_source::Spawn, allow_local: bool) -> Result<()> {
    if s.argv.is_empty() {
        bail!("the spawn spec from {node} has no argv");
    }
    let argv = clean(&battleground_source::text::command(&s.argv));
    // No core needed to refuse a spec that names no host.
    if !allow_local && (s.host.is_empty() || s.host == "local") {
        spawn_machine(&s.host, &[], false, &argv)?;
    }
    let c = Ctx::open(host, PENDING, ctx::Start::Bare)?;
    let machines = block(c.client.machines()).unwrap_or_default();
    let names: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
    let machine = spawn_machine(&s.host, &names, allow_local, &argv)?;
    eprintln!("bgr: opening on {}: {argv}", if machine.is_local() { "this computer".to_string() } else { clean(&s.host) });
    // A directory on the agent's host means nothing here.
    let cwd = s.cwd.clone().filter(|d| !machine.is_local() || std::path::Path::new(d).is_dir());
    let mut labels = BTreeMap::from([("bg".to_string(), "1".to_string()), ("bg.source".to_string(), node.to_string()), ("bg.role".to_string(), "step-in".to_string())]);
    if !s.title.is_empty() {
        labels.insert("bg.name".into(), s.title.chars().take(64).collect());
    }
    let spec = Spec {
        machine,
        argv: s.argv.clone(),
        cwd,
        labels,
        name: Some(source::terminal_name(s)),
        size: Some((120, 36)),
        parent: match ctx::me() {
            Some(p) => Parent::Caller(p),
            None => Parent::None,
        },
        outlive_parent: true,
        ..Spec::default()
    };
    let info = block(c.client.create(&spec)).map_err(CallError::write)?;
    print_json(&json!({ "id": out::addr(&info.addr), "node": node.to_string(), "argv": s.argv }));
    Ok(())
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

#[derive(Default)]
struct SpawnSpec {
    argv: Vec<String>,
    prompt: Option<String>,
    type_prompt: bool,
    cwd: Option<String>,
    size: (u16, u16),
    name: Option<String>,
    role: Option<String>,
    tags: Vec<String>,
    env: Vec<(String, String)>,
    parent: Option<Addr>,
    die_with_parent: bool,
    trust_mail: bool,
    /// Its `bg.project` label to start with ([`child_project`]).
    project: Option<String>,
}

/// Start a terminal through its harness: hooks and the prompt where the
/// harness wants them, labels for Battleground, `parent` = the caller, and
/// outliving its parent unless `--die-with-parent`. Returns the prompt to type, for
/// `--type` ([`type_prompt_in`]).
fn spawn(c: &Ctx, s: SpawnSpec) -> Result<(Addr, Option<String>)> {
    // The hook runs on the machine the program runs on.
    let hook_command = match &c.machine {
        Machine::Local => hook::hook_command(harness::for_argv(&s.argv).name()),
        Machine::Named(_) => format!("bgr hook {}", harness::for_argv(&s.argv).name()),
    };
    // A remote machine may not have the caller's directory; an explicit --cwd is kept.
    let cwd = s.cwd.or_else(|| c.machine.is_local().then(|| std::env::current_dir().ok()).flatten().map(|d| d.display().to_string()));
    let (spec, type_prompt, warnings) = state::launch::agent_spec(state::launch::AgentLaunch {
        machine: c.machine.clone(),
        argv: s.argv,
        prompt: s.prompt,
        type_prompt: s.type_prompt,
        cwd,
        size: Some(s.size),
        name: s.name,
        role: s.role,
        tags: s.tags,
        env: s.env,
        parent: s.parent,
        parent_kind: state::launch::ParentKind::Caller,
        die_with_parent: s.die_with_parent,
        trust_mail: s.trust_mail,
        project: s.project,
        hook_command: Some(hook_command),
        login_shell: false,
    })?;
    let info = block(c.client.create(&spec)).map_err(CallError::write)?;
    // On stderr only: stdout's JSON and the exit code are what they were.
    for w in warnings {
        eprintln!("bgr: warning: {}: {}", info.addr, ctx::one_line(&w));
    }
    Ok((info.addr, type_prompt))
}

/// `spawn --type`: the prompt, typed once the program is ready, and never
/// into a dialog (a folder-trust prompt, a login): the typed Enter would
/// answer it.
fn type_prompt_in(c: &Ctx, a: &Addr, prompt: &str) -> Result<()> {
    wait_ready(c, a);
    let now = c.get(a)?;
    if let Some(why) = c.state.typing_held(&now) {
        bail!("{a} started, but it is blocked ({why}), so the prompt wasn't typed; `bgr read {a}` shows it, `bgr type {a} TEXT -e` types it");
    }
    // Working, with hooks that run: a dialog it opens while hc waits for
    // quiet may show only in its hook, so hc's check wouldn't see it.
    if c.state.attention_of(&now, now_ms()).state == Shown::Working && state::attention::hook_live(&now) {
        bail!("{a} started, but it is working, so the prompt wasn't typed; `bgr read {a}` shows it, `bgr type {a} TEXT -e` types it");
    }
    // hc types after its wait for quiet; `if idle`: only if the program's
    // own status still says idle then (hc refuses a blocked one itself).
    match block(c.client.send_text_if(a, prompt, false, state::typing_if(&now))) {
        Err(e) if e.is_status_mismatch() => {
            bail!("{a} started, but its status changed before the prompt could be typed, so it wasn't; `bgr read {a}` shows it, `bgr type {a} TEXT -e` types it")
        }
        r => r.map_err(|e| CallError::write(e).context(format!("{a} started, but typing the prompt failed"))),
    }
}

/// Until `a`'s screen shows something and has stayed the same for 1.5 s,
/// at most 30 s. hc's `terminal.send` waits only for quiet, and a program
/// that hasn't drawn yet is quiet too: what is typed before it reads can be
/// lost (a TUI going raw flushes it).
fn wait_ready(c: &Ctx, a: &Addr) {
    let end = Instant::now() + Duration::from_secs(30);
    let (mut last, mut since) = (String::new(), Instant::now());
    while Instant::now() < end {
        let Ok(screen) = block(c.client.read(a, 0)) else { return };
        if screen.text != last {
            (last, since) = (screen.text, Instant::now());
        } else if !last.trim().is_empty() && since.elapsed() >= Duration::from_millis(1500) {
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `--region R [--at X,Y]`: a real entry in R; `--at` alone: in no region,
/// at that point (the machine's `home`). Neither: the app places it.
/// `minimized`: `min: true` on the entry just written, which the app draws
/// as just the header. (Nothing placed, nothing saved: clap refuses
/// `--minimized` without `--region` or `--at`.)
fn place_new(c: &Ctx, a: &Addr, region: Option<&str>, at: Option<(f64, f64)>, minimized: bool) -> Result<()> {
    if region.is_none() && at.is_none() {
        return Ok(());
    }
    block(c.state.refresh())?;
    let n = c.state.node_of(a).with_context(|| format!("{}'s core id", a.machine))?;
    let into = match region {
        Some(r) => block(c.state.find_region(&c.machine, r))?,
        None => RegionKey::home(a.machine.clone()),
    };
    block(c.state.place(&n, &into, at))?;
    if minimized {
        c.state.set_layout(&n, LayoutChange::Min(true));
        block(c.state.flush())?;
    }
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

/// A node by terminal (id, name, self), `card:N`, or node key (`t/<core>/t7`).
fn node_arg(c: &Ctx, s: &str) -> Result<NodeRef> {
    if let Some(n) = s.strip_prefix("card:") {
        let n: u64 = n.parse().with_context(|| format!("not a card number: {s:?}"))?;
        return c.state.card_node(&CardRef { machine: c.machine.clone(), n }).with_context(|| format!("{}'s core id", c.machine));
    }
    if (s.starts_with("t/") || s.starts_with("c/")) && s.matches('/').count() == 2 {
        return Ok(NodeRef::parse(s));
    }
    let a = c.resolve(s)?;
    c.state.node_of(&a).with_context(|| format!("{}'s core id", a.machine))
}

/// The machine whose core id a node key names.
fn machine_of_node(c: &Ctx, n: &NodeRef) -> Result<Machine> {
    let core = n.core().context("not a node of a known kind")?;
    if core == c.state.core_id() {
        return Ok(Machine::Local);
    }
    let machines = block(c.client.machines()).map_err(CallError::read)?;
    machines.into_iter().find(|m| m.id == core).map(|m| Machine::Named(m.name)).with_context(|| format!("no machine here has core {}", clean(core)))
}

fn region_cmd(c: &Ctx, cmd: RegionCmd) -> Result<()> {
    match cmd {
        RegionCmd::Create { name, color, rect, meta, project } => {
            let by = ctx::me().filter(|_| c.machine.is_local()).map(|m| m.id);
            let mut meta: BTreeMap<String, String> = meta.iter().map(|kv| key_value(kv)).collect::<Result<_>>()?;
            let given = meta.contains_key(state::META_PROJECT);
            if given && project.is_some() {
                bail!("--project and --meta project=… both name its project; give one");
            }
            let mut shown = Value::Null;
            if !given && let Some((id, v)) = project_for_new(c, project.as_deref())? {
                meta.insert(state::META_PROJECT.into(), id);
                shown = v;
            }
            let new = NewRegion { name: name.clone(), color, rect: rect_of(&rect)?, meta, by, ..NewRegion::default() };
            let k = block(c.state.create_region(&c.machine, new))?;
            let canvas = c.state.canvas();
            // A project this machine can't read is known from the label only.
            let project = match out::region_ref(&canvas, canvas.project_of(&k).as_ref()) {
                Value::Null => shown,
                v => v,
            };
            print_json(&json!({"id": k.id, "name": clean(&name), "project": project}));
            Ok(())
        }
        RegionCmd::List { all } => {
            let rs = if all {
                block(c.state.load_all_checked())?;
                c.state.canvas().regions
            } else {
                block(c.state.regions(&c.machine))?
            };
            let canvas = c.state.canvas();
            print_json(&Value::Array(rs.iter().map(|r| out::region_json(r, &canvas)).collect()));
            Ok(())
        }
        RegionCmd::Set { region, name, color, rect, meta, unmeta } => {
            let r = block(c.state.find_region(&c.machine, &region))?;
            let mut changes = Vec::new();
            if let Some(n) = name {
                changes.push(RegionChange::Name(n));
            }
            if let Some(col) = color {
                changes.push(RegionChange::Color(col));
            }
            if let Some(rc) = rect {
                let (x, y, w, h) = rect_of(&rc)?;
                changes.push(RegionChange::Rect { x, y, w, h });
            }
            for kv in meta {
                let (k, v) = key_value(&kv)?;
                changes.push(RegionChange::Meta(k, Some(v)));
            }
            for k in unmeta {
                changes.push(RegionChange::Meta(k, None));
            }
            if changes.is_empty() {
                bail!("nothing to change (--name, --color, --rect, --meta, --unmeta)");
            }
            for ch in changes {
                block(c.state.update_region(&r, ch))?;
            }
            Ok(())
        }
        RegionCmd::Move { node, into, at } => {
            let n = node_arg(c, &node)?;
            let at = at.as_deref().map(point_of).transpose()?;
            let into = if into == "home" { RegionKey::home(machine_of_node(c, &n)?) } else { region_anywhere(c, &into)? };
            Ok(block(c.state.place(&n, &into, at))?)
        }
        RegionCmd::Remove { node, from } => {
            let n = node_arg(c, &node)?;
            let r = block(c.state.find_region(&c.machine, &from))?;
            Ok(block(c.state.remove_entry(&n, &r))?)
        }
        RegionCmd::Delete { region } => {
            let r = block(c.state.find_region(&c.machine, &region))?;
            Ok(block(c.state.delete_region(&r))?)
        }
    }
}

/// The project a new region goes in (`None`: the Inbox), as `--project`
/// says: "self" (the caller's, read from every machine's regions),
/// "inbox", or a project's name or id on any machine. Not given: the
/// caller's inside a terminal, the Inbox outside one.
fn project_for_new(c: &Ctx, asked: Option<&str>) -> Result<Option<(String, Value)>> {
    let canvas_or_label = |canvas: &state::Canvas, found: Option<RegionKey>, label: Option<state::labels::Project>| match found {
        Some(k) => Some((k.id.clone(), out::region_ref(canvas, Some(&k)))),
        None => label.map(|p| (p.id.clone(), out::label_project_ref(&p))),
    };
    let label = my_project_label(c);
    let asked = match asked.map(str::trim) {
        None => match ctx::me() {
            Some(_) => "self",
            None => return Ok(None),
        },
        Some(a) => a,
    };
    if asked.is_empty() || asked.eq_ignore_ascii_case("inbox") {
        return Ok(None);
    }
    block(c.state.load_all_checked())?;
    let canvas = c.state.canvas();
    if asked == "self" {
        let me = need_me()?;
        // Where the canvas shows the caller, else (its project's core can't
        // be read from here) the project the app labelled it with.
        return Ok(canvas_or_label(&canvas, c.state.node_of(&me).and_then(|n| canvas.project_of_node(&n)), label));
    }
    let by_id: Vec<_> = canvas.projects().filter(|p| p.key.id == asked).collect();
    let by_name: Vec<_> = canvas.projects().filter(|p| p.name == asked).collect();
    match (by_id.as_slice(), by_name.as_slice()) {
        ([one], _) | ([], [one]) => Ok(canvas_or_label(&canvas, Some(one.key.clone()), None)),
        ([], []) => match label.filter(|p| p.id == asked || p.name == asked) {
            Some(p) => Ok(canvas_or_label(&canvas, None, Some(p))),
            None => bail!("no project {asked:?} (`bgr region list --all` lists them: meta.kind = \"project\")"),
        },
        (ids, names) => {
            let many = if ids.len() > 1 { ids } else { names };
            bail!("more than one project is {asked:?} ({}); give its id", many.iter().map(|p| clean(&p.key.to_string())).collect::<Vec<_>>().join(", "))
        }
    }
}

/// The `bg.project` label a new terminal starts with: the caller's, when
/// the terminal goes where the caller is (its worker, not placed: the app
/// puts it by its parent) or into a region of the caller's project. So a
/// worker knows its project from its first command; the app corrects the
/// label once it places the terminal.
fn child_project(c: &Ctx, region: Option<&str>, at: bool, has_parent: bool) -> Option<String> {
    let p = my_project_label(c)?;
    let same = match region {
        None => has_parent && !at,
        Some(r) => {
            let rs = block(c.state.regions(&c.machine)).ok()?;
            let g = rs.iter().find(|g| !g.home && g.key.id == r).or_else(|| rs.iter().find(|g| !g.home && g.name == r))?;
            g.meta.get(state::META_PROJECT).is_some_and(|m| *m == p.id || *m == p.name)
        }
    };
    same.then(|| p.to_label())
}

/// The caller's `bg.project` label (the app keeps it): its project when
/// the project's core can't be read from here.
fn my_project_label(c: &Ctx) -> Option<state::labels::Project> {
    let me = ctx::me()?;
    c.get(&me).ok()?.labels.get(state::labels::PROJECT).and_then(|s| state::labels::Project::parse(s))
}

/// A region by name or id on `--host`'s machine; failing that, one with
/// that id on any machine, or the one project with that name (a project
/// often lives on another machine than the terminals in it).
fn region_anywhere(c: &Ctx, s: &str) -> Result<RegionKey> {
    let e = match block(c.state.find_region(&c.machine, s)) {
        Err(e @ state::Error::NotFound { .. }) => e,
        r => return Ok(r?),
    };
    let canvas = c.state.canvas();
    let by_id: Vec<_> = canvas.regions.iter().filter(|r| !r.home && r.key.id == s).collect();
    let by_name: Vec<_> = canvas.projects().filter(|p| p.name == s).collect();
    match (by_id.as_slice(), by_name.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one.key.clone()),
        _ => Err(e.into()),
    }
}

fn card_cmd(c: &Ctx, cmd: CardCmd) -> Result<()> {
    let card = |n: u64| CardRef { machine: c.machine.clone(), n };
    match cmd {
        CardCmd::Add { text, color, on, free } => {
            let me = ctx::me();
            let (machine, pin) = match (on, free) {
                (_, true) => (c.machine.clone(), None),
                (Some(t), _) => {
                    let a = c.resolve(&t)?;
                    (a.machine.clone(), Some(a))
                }
                (None, false) => match me.clone().filter(|_| c.machine.is_local()) {
                    Some(m) => (Machine::Local, Some(m)),
                    None => (c.machine.clone(), None),
                },
            };
            let author = me.filter(|_| machine.is_local()).map(|m| m.id);
            let new = NewCard { text, color: color_of(&color)?.into(), author, pin: pin.map(|p| (p.id, 0.0, -180.0)), ..NewCard::default() };
            let r = block(c.state.add_card(&machine, new))?;
            print_json(&json!({"id": r.n}));
            Ok(())
        }
        CardCmd::List { all } => {
            let cards = block(c.state.cards(&c.machine, all))?;
            print_json(&Value::Array(cards.iter().map(out::card_json).collect()));
            Ok(())
        }
        CardCmd::Check { id, item, undo } => {
            let cards = block(c.state.cards(&c.machine, true))?;
            let cv = cards.iter().find(|x| x.data.n == id).with_context(|| format!("no card {id}"))?;
            let (text, k) = item.checked_sub(1).and_then(|i| state::ops::item_ref(&cv.data.text, i)).with_context(|| format!("card {id} has no item {item}"))?;
            Ok(block(c.state.update_card(&card(id), CardChange::Tick { text, k, done: !undo }))?)
        }
        CardCmd::AddItem { id, text } => {
            let text = text.trim().to_string();
            if text.is_empty() {
                bail!("an item needs text");
            }
            Ok(block(c.state.update_card(&card(id), CardChange::AddItem { text, token: state::keys::new_token() }))?)
        }
        CardCmd::Archive { id } => Ok(block(c.state.update_card(&card(id), CardChange::Archived(true)))?),
        CardCmd::Restore { id } => Ok(block(c.state.update_card(&card(id), CardChange::Archived(false)))?),
        CardCmd::Rm { id } => {
            let cards = block(c.state.cards(&c.machine, true))?;
            if !cards.iter().any(|x| x.data.n == id) {
                bail!("no card {id}");
            }
            Ok(block(c.state.remove_card(&card(id)))?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_specs_open_only_on_hc_machines() {
        let ms = ["netc-man-agents-1"];
        assert_eq!(spawn_machine("netc-man-agents-1", &ms, false, "x").unwrap(), Machine::named("netc-man-agents-1"));
        for host in ["", "local", "elsewhere"] {
            let e = spawn_machine(host, &ms, false, "rm -rf ~").unwrap_err().to_string();
            assert!(e.contains("not opened") && e.contains("rm -rf ~") && e.contains("--allow-local"), "{e}");
            assert!(spawn_machine(host, &ms, true, "x").unwrap().is_local());
        }
    }

    #[test]
    fn durations() {
        assert_eq!(duration_of("90").unwrap(), Duration::from_secs(90));
        assert_eq!(duration_of("20m").unwrap(), Duration::from_secs(1200));
        assert_eq!(duration_of("1h30m").unwrap(), Duration::from_secs(5400));
        for bad in ["", "m", "20x", "5m3"] {
            assert!(duration_of(bad).is_err() || bad.is_empty(), "{bad}");
        }
        assert!(duration_of("20x").is_err());
        assert!(duration_of("5m3").is_err());
    }

    #[test]
    fn addresses_and_words() {
        assert_eq!(color_of("todo").unwrap(), "blue");
        assert!(color_of("pink").is_err());
        assert_eq!(shown_of("waiting").unwrap(), Shown::Waiting);
        assert!(hstate_of("waiting").is_err(), "a hook can't say waiting");
        assert_eq!(rect_of("1, 2,3,4").unwrap(), (1.0, 2.0, 3.0, 4.0));
        assert!(rect_of("1,2,3").is_err());
        assert!(point_of("1,nan").is_err());
    }

    #[test]
    fn addresses_and_invisible_characters_are_cleaned() {
        let evil = Addr::local("t1\u{1b}]0;x\u{7}\u{202E}\u{2066}\u{200B}");
        assert_eq!(out::addr(&evil), "t1]0;x");
        let a = state::Attention { state: Shown::Done, reports_to: Some(evil.clone()), waiting_on: Some(state::WaitingOn::Children(vec![evil])), ..Default::default() };
        let words = out::attention_words(&a);
        assert!(!words.chars().any(|c| c.is_control() || state::invisible(c)), "{words:?}");
        assert_eq!(clean("li\u{202E}ve\u{FEFF}"), "live");
        assert_eq!(out::clean_text("a\u{2028}b\nc\u{202D}"), "ab\nc");
    }
}

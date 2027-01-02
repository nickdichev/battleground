//! The command line: `bgr`'s arguments (clap), one enum per command group.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::ctx::Start;

#[derive(Parser)]
#[command(
    name = "bgr",
    about = "Control Battleground terminals, regions, cards and mail",
    version,
    after_help = "Agents: `bgr guide` says how to work with Battleground.\n\nExit codes: 0 ok, 1 failed (or a wait timed out), 2 usage, 3 `bgr wait` on a source run the source removed (it took no job), 75 a write whose outcome is unknown (run it again)."
)]
pub(super) struct Cli {
    /// The machine to act on: one this machine's herdr-core added (`hc
    /// machine ls`). Default: this machine.
    #[arg(long, global = true, env = "BG_HOST")]
    pub(super) host: Option<String>,
    #[command(subcommand)]
    pub(super) cmd: Cmd,
}

#[derive(Subcommand)]
pub(super) enum Cmd {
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
    /// node (trace, meters, Step in), an agent's card, an item's or an alert's is
    /// flown to. A deploy node is shown too.
    Open {
        /// <source>:<kind>/<id> where kind is run, agent, item, target,
        /// deployment, promotion, request or alert.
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
        /// <source>:deployment/<id>, <source>:request/<kind>/<id>, <source>:promotion/<id>,
        /// <source>:alert/<rule id> (until its state changes).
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
        /// For an alert: wait until it recovers, not just until it changes.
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
pub(super) enum RegionCmd {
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
pub(super) enum CardCmd {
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
pub(super) enum MailCmd {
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
pub(super) enum SourceCmd {
    /// Each configured source: connected or why not, and its counts. Records
    /// the source sent that didn't parse are counted (`parse_failures`) with
    /// the last reason (`last_parse_error`).
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub(super) enum SyncCmd {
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
pub(super) enum ConfigCmd {
    /// Print where the config file is (or would be).
    Path,
    /// Check the config file; exits 1 if anything is wrong.
    Check,
    /// Print a commented config with every setting at its default.
    Default,
    /// Write the default config, unless there already is one.
    Init,
}

impl Cmd {
    /// What the command reads before it starts: commands about one terminal
    /// (by address) list nothing (`Bare`); every other one lists every
    /// machine's terminals (`Listed`).
    pub(super) fn start(&self) -> Start {
        // No wildcard, down to the subcommands: a new command or subcommand
        // does not compile until its start is decided here.
        match self {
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
            | Cmd::Sync(SyncCmd::Status { .. }) => Start::Bare,
            Cmd::Spawn { .. }
            | Cmd::Browse { .. }
            | Cmd::List { .. }
            | Cmd::Send { .. }
            | Cmd::Open { .. }
            | Cmd::Action { .. }
            | Cmd::Source(SourceCmd::List { .. })
            | Cmd::Set { .. }
            | Cmd::Region(
                RegionCmd::Create { .. } | RegionCmd::List { .. } | RegionCmd::Set { .. } | RegionCmd::Move { .. } | RegionCmd::Remove { .. } | RegionCmd::Delete { .. },
            )
            | Cmd::Card(
                CardCmd::Add { .. } | CardCmd::List { .. } | CardCmd::Check { .. } | CardCmd::AddItem { .. } | CardCmd::Archive { .. } | CardCmd::Restore { .. } | CardCmd::Rm { .. },
            )
            | Cmd::Mail(MailCmd::Send { .. })
            | Cmd::Config { cmd: ConfigCmd::Path | ConfigCmd::Check | ConfigCmd::Default | ConfigCmd::Init }
            | Cmd::Hook { .. }
            | Cmd::Wait { .. }
            | Cmd::Seen { .. }
            | Cmd::Whoami
            | Cmd::Guide => Start::Listed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every command and subcommand, with the start it needs. `Cmd::start` has no
    /// wildcard, so a new one cannot compile without a start; the last check below
    /// fails until it is also listed here.
    #[test]
    fn each_command_says_which_start_it_needs() {
        let bare = ["status working", "need-user why", "waiting what", "offer f", "on-restart", "mail read", "type t1 x", "read t1", "kill t1", "sync status"];
        let listed = [
            "spawn",
            "browse 3000",
            "list",
            "list --every-machine",
            "send t1 hi",
            "open portal:run/1",
            "action portal:agent/x run_now",
            "source list",
            "set",
            "region create r",
            "region list",
            "region set r",
            "region move n r",
            "region remove n r",
            "region delete r",
            "card add x",
            "card list",
            "card check 1 1",
            "card add-item 1 x",
            "card archive 1",
            "card restore 1",
            "card rm 1",
            "mail send t1 hi",
            "config path",
            "config check",
            "config default",
            "config init",
            "hook claude",
            "wait t1",
            "seen t1",
            "whoami",
            "guide",
        ];
        let start_of = |line: &str| {
            let argv = std::iter::once("bgr").chain(line.split(' '));
            Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("{line}: {e}")).cmd.start()
        };
        for line in bare {
            assert!(start_of(line) == Start::Bare, "{line} should start bare");
        }
        for line in listed {
            assert!(start_of(line) == Start::Listed, "{line} should start listed");
        }
        // Every command and subcommand clap knows is listed above (`list` and
        // `list --every-machine` are one command).
        use clap::CommandFactory;
        fn leaves(c: &clap::Command, path: String, out: &mut std::collections::BTreeSet<String>) {
            let subs: Vec<_> = c.get_subcommands().filter(|s| s.get_name() != "help").collect();
            if subs.is_empty() {
                out.insert(path.clone());
            }
            for s in subs {
                leaves(s, format!("{path} {}", s.get_name()), out);
            }
        }
        let mut known = std::collections::BTreeSet::new();
        leaves(&Cli::command(), String::new(), &mut known);
        let mut listed_here = std::collections::BTreeSet::new();
        for line in bare.iter().chain(listed.iter()) {
            let argv = std::iter::once("bgr").chain(line.split(' '));
            let mut m = Cli::command().try_get_matches_from(argv).unwrap_or_else(|e| panic!("{line}: {e}"));
            let mut path = String::new();
            while let Some((name, sub)) = m.remove_subcommand() {
                path = format!("{path} {name}");
                m = sub;
            }
            listed_here.insert(path);
        }
        assert_eq!(known, listed_here, "a command clap knows is missing from the lists above (or the reverse)");
    }
}

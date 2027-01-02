//! Harnesses: one per coding-agent program (Claude Code, Codex, Pi, ...),
//! plus `generic` for anything else, such as a plain shell.
//!
//! A harness knows how to start its program, how to bring a conversation
//! back after the program is lost, what its hooks mean, and how mail may reach
//! it. It does not talk to herdr-core or keep state: callers (`bgr`, the app)
//! do that with what a harness returns. See `docs/design/harness.md`.
//!
//! Status comes from two places, both outside the harness's screen:
//! - OSC 7501, which herdr-core parses itself; [`Status::from_program`] turns
//!   its record into a [`Status`];
//! - hooks, which [`Harness::on_hook`] maps.
//!
//! There are no screen-text or title rules.

mod claude;
mod generic;
pub mod osc7577;
mod status;

use serde_json::Value;

pub use claude::{Claude, TRUST_LINE};
pub use generic::Generic;
pub use status::{Picked, Source, State, Status, pick};

/// Start of the line typed into an agent to say it has mail. A prompt that
/// starts with it is a nudge, so hooks leave the mail for `bgr mail read`.
pub const MAIL_NUDGE: &str = "[Battleground] New mail from";

/// The sender named in the nudge typed into an agent that is only the
/// foreground program of another root command (a Claude typed into a shell):
/// fixed, so nothing a sender chooses is typed there ([`Harness::fixed_nudge_text`]).
pub const FIXED_NUDGE_SENDER: &str = "someone";

/// What the caller wants started.
#[derive(Debug, Clone, Default)]
pub struct LaunchRequest {
    /// Program and its own flags, e.g. `["claude", "--model", "opus"]`.
    pub argv: Vec<String>,
    /// First prompt, if any.
    pub prompt: Option<String>,
    /// How hooks reach Battleground on the host the program runs on, e.g.
    /// `"/path/to/bgr hook claude"`. None: no hooks (bgr isn't there).
    pub hook_command: Option<String>,
    /// Add the trust line to the agent's system prompt (§12: Claude otherwise
    /// refuses hook-delivered mail). **Off by default**, and the design
    /// recommends it only for workers an orchestrator spawns: see
    /// `docs/design/harness.md`, "Open questions", and `claude::TRUST_LINE`.
    pub trust_mail: bool,
    /// One line for the agent's system prompt (a worker's note). Claude
    /// appends it (and the trust line) to the user's own
    /// `--append-system-prompt` when they gave one.
    pub note: Option<String>,
    /// Type the prompt into the running program (herdr-core `terminal.send`)
    /// instead of putting it in argv. For `bgr spawn --type`.
    pub type_prompt: bool,
    /// The directory the program starts in (`--cwd`): a relative path in the
    /// user's flags (Claude's `--settings FILE`) is read from there. None:
    /// not known, so such a path is not read.
    pub cwd: Option<String>,
    /// The program runs on this machine, so a path in the user's flags names
    /// a file here that may be read. False (the default): nothing is read.
    pub local: bool,
}

/// What to run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Launch {
    /// Run as given; no shell around it.
    pub argv: Vec<String>,
    /// Extra environment for the program.
    pub env: Vec<(String, String)>,
    /// Type this as the first message once the program is ready (herdr-core's
    /// `terminal.send` waits for quiet). None when it went into `argv`.
    pub type_prompt: Option<String>,
    /// One line each about what the launch could not do as asked (Claude: a
    /// user `--settings` passed without Battleground's hooks). `bgr spawn`
    /// prints them on stderr; the app logs them.
    pub warnings: Vec<String>,
}

/// A change to the command that brings a lost program back.
#[derive(Debug, Clone, PartialEq)]
pub enum Resume {
    Set {
        argv: Vec<String>,
        cwd: Option<String>,
    },
    /// The user quit on purpose: bring back a shell, not the conversation.
    Clear,
}

/// Where unread mail can be handed over inside a hook.
#[derive(Debug, Clone, PartialEq)]
pub enum MailPoint {
    /// As extra context for the named hook event.
    Context { event: String },
    /// By refusing to stop, so the agent works on the mail next.
    Stop,
}

/// What one hook call means.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookOutcome {
    /// The session's new state. `State::Unknown` clears the hook's report.
    pub status: Option<Status>,
    pub resume: Option<Resume>,
    /// Unread mail may be handed over here.
    pub mail: Option<MailPoint>,
}

/// What a hook prints when it hands mail over, and the state that follows.
#[derive(Debug, Clone, PartialEq)]
pub struct MailReply {
    /// Printed on the hook's stdout.
    pub stdout: String,
    /// Replaces the outcome's status (a blocked Stop keeps it working).
    pub status: Option<Status>,
}

/// What a hook call knows besides its payload. Read from the environment by
/// [`HookContext::from_env`], or built by hand in tests.
#[derive(Debug, Clone, Default)]
pub struct HookContext {
    /// The command that runs this hook again (for a resume command's hooks).
    pub hook_command: String,
    /// Flags the program was launched with, saved at launch in its environment.
    pub launch_flags: Vec<String>,
    /// The program as launched (`argv[0]`, maybe a path), saved at launch.
    /// None: the harness's own name.
    pub program: Option<String>,
}

impl HookContext {
    pub fn from_env(hook_command: impl Into<String>) -> Self {
        let launch_flags = std::env::var(ENV_LAUNCH_FLAGS).ok().and_then(|f| parse_json_strings(&f)).unwrap_or_default();
        let program = std::env::var(ENV_LAUNCH_PROGRAM).ok().filter(|p| !p.is_empty());
        Self { hook_command: hook_command.into(), launch_flags, program }
    }
}

/// Set at launch: the program's flags as a JSON array of strings, so a resume
/// command can repeat them. Same name as before, so sessions started by the
/// old daemon still resume with their flags.
/// Kept for every harness, not just Claude.
pub const ENV_LAUNCH_FLAGS: &str = "BG_CLAUDE_FLAGS";

/// Set at launch: `argv[0]` as given (`/opt/claude`), so a resume command runs
/// the same program. New; sessions started by the old daemon don't have it.
pub const ENV_LAUNCH_PROGRAM: &str = "BG_AGENT_PROGRAM";

/// How mail may reach this harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailPolicy {
    /// Mail may be typed in whole: the program takes typed text as a message,
    /// not as a command to run.
    pub inject: bool,
    /// A short typed nudge wakes it when it is idle.
    pub nudge: bool,
    /// Its hooks hand mail over while it works ([`Harness::mail_in_hook`]),
    /// so no nudge is needed while hooks report it working.
    pub hooks: bool,
}

pub trait Harness: Send + Sync {
    /// `claude`, `generic`, ...: the name in config and in `bgr hook <name>`.
    fn name(&self) -> &'static str;

    /// Whether this harness runs `program` (`argv[0]`, a name or a path).
    fn runs(&self, program: &str) -> bool;

    fn launch(&self, req: &LaunchRequest) -> Launch;

    /// What one hook payload means. Never fails: a payload it doesn't know is
    /// an empty outcome.
    fn on_hook(&self, payload: &Value, ctx: &HookContext) -> HookOutcome {
        let _ = (payload, ctx);
        HookOutcome::default()
    }

    /// How to hand `mail` (already formatted) over at `point`.
    fn mail_in_hook(&self, point: &MailPoint, mail: &str) -> Option<MailReply> {
        let _ = (point, mail);
        None
    }

    /// The hook configuration for one launch, for `--settings` or a settings
    /// file. None: this harness has no hooks.
    fn hook_settings(&self, hook_command: &str) -> Option<Value> {
        let _ = hook_command;
        None
    }

    fn mail(&self) -> MailPolicy;

    /// The line typed into the program to say it has mail.
    fn nudge_text(&self, from: &str) -> String {
        format!("{MAIL_NUDGE} {from}. Run `bgr mail read` and act on it.")
    }

    /// The nudge for an agent that is only the foreground program of a
    /// shell: fixed bytes, no sender-chosen text, and inert at a shell
    /// prompt, since if the agent is gone by the time the line lands, the
    /// shell runs it. It is the no-op builtin `:` with the notice as one
    /// single-quoted argument: sh, bash and zsh look `:` up before any file
    /// or `PATH`, and expand nothing inside single quotes (no glob, no
    /// command substitution, no `!`), so nothing runs and `bgr mail read`
    /// is not run. An alias or function named `:` is the user's own.
    fn fixed_nudge_text(&self) -> String {
        format!(": '{MAIL_NUDGE} {FIXED_NUDGE_SENDER}. Run bgr mail read and act on it.'")
    }

    /// The `app` herdr-core's status names while this program runs and
    /// reports itself (`claude-code`). None: no such word, so mail is never
    /// typed into it as a foreground program.
    fn status_app(&self) -> Option<&'static str> {
        None
    }

    /// The text typed in for mail delivered whole.
    fn inject_text(&self, from: &str, body: &str) -> String {
        format!("[mail from {from}] {body}")
    }
}

pub static CLAUDE: Claude = Claude;
pub static GENERIC: Generic = Generic;

/// Every harness, specific ones first. `generic` is last and runs anything.
pub fn all() -> [&'static dyn Harness; 2] {
    [&CLAUDE, &GENERIC]
}

/// The harness named `name` (`bgr hook <name>`, config).
pub fn by_name(name: &str) -> Option<&'static dyn Harness> {
    all().into_iter().find(|h| h.name() == name)
}

/// The harness for a command line: by its program's file name, else generic.
pub fn for_argv(argv: &[String]) -> &'static dyn Harness {
    let program = argv.first().map(String::as_str).unwrap_or("");
    all().into_iter().find(|h| h.runs(program)).unwrap_or(&GENERIC)
}

/// The specific harness that runs a terminal's **foreground** program, by
/// its `argv[0]`, else by its process name (`name`, `argv`: herdr-core's
/// `foreground`). None for a shell or any program no specific harness
/// claims. Mail uses it for a terminal whose root command is not an agent
/// (a Claude typed into a shell node): such a program has no hooks (they
/// come only with a launch through `bgr` or the app), and the caller types
/// only [`Harness::fixed_nudge_text`] into it, only while herdr-core's
/// status says it is [`Harness::status_app`] and idle.
pub fn for_foreground_program(name: &str, argv: &[String]) -> Option<&'static dyn Harness> {
    let specific = |program: &str| all().into_iter().find(|h| h.name() != GENERIC.name() && h.runs(program));
    argv.first().and_then(|p| specific(p)).or_else(|| specific(process_name(name)))
}

/// A process name as the OS reports it, without a login shell's leading
/// `-` or a Nix wrapper's `.X-wrapped` (what `ps` shows for a wrapped
/// `claude`).
fn process_name(name: &str) -> &str {
    let name = name.strip_prefix('-').unwrap_or(name);
    name.strip_prefix('.').and_then(|n| n.strip_suffix("-wrapped")).unwrap_or(name)
}

/// The file name of a program given as a name or a path.
pub(crate) fn program_name(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

pub(crate) fn parse_json_strings(s: &str) -> Option<Vec<String>> {
    match serde_json::from_str::<Value>(s).ok()? {
        Value::Array(items) => items.into_iter().map(|v| v.as_str().map(String::from)).collect(),
        _ => None,
    }
}

#[cfg(test)]
mod proptests;

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn picks_a_harness_by_program() {
        assert_eq!(for_argv(&argv(&["claude", "--model", "opus"])).name(), "claude");
        assert_eq!(for_argv(&argv(&["/nix/store/x/bin/claude"])).name(), "claude");
        assert_eq!(for_argv(&argv(&["zsh"])).name(), "generic");
        assert_eq!(for_argv(&[]).name(), "generic");
        assert_eq!(by_name("claude").map(|h| h.name()), Some("claude"));
        assert!(by_name("codex").is_none());
    }

    /// Plan 3.2: the agent in the foreground of a shell node (a Claude
    /// typed at its prompt), by argv[0] or by process name; a shell or any
    /// other program is none. The fixed nudge names no sender.
    #[test]
    fn the_agent_in_the_foreground_of_a_shell() {
        let claude = argv(&["claude", "--model", "opus"]);
        let name = |fg: Option<&'static dyn Harness>| fg.map(|h| h.name());
        assert_eq!(name(for_foreground_program("claude", &claude)), Some("claude"));
        // By argv[0] when hc shows a wrapper's process name (Nix), and by
        // the process name when argv is empty.
        assert_eq!(name(for_foreground_program(".claude-wrapped", &argv(&["/nix/store/x/bin/claude"]))), Some("claude"));
        assert_eq!(name(for_foreground_program(".claude-wrapped", &[])), Some("claude"));
        assert_eq!(name(for_foreground_program("claude", &[])), Some("claude"));
        // A shell, or any other program: none.
        assert_eq!(name(for_foreground_program("-zsh", &argv(&["-zsh"]))), None);
        assert_eq!(name(for_foreground_program("vim", &argv(&["vim", "claude"]))), None);
        assert_eq!(name(for_foreground_program("node", &argv(&["node", "cli.js"]))), None);
        assert_eq!(CLAUDE.status_app(), Some("claude-code"));
        assert_eq!(GENERIC.status_app(), None);
        assert_eq!(CLAUDE.fixed_nudge_text(), ": '[Battleground] New mail from someone. Run bgr mail read and act on it.'");
        assert!(CLAUDE.fixed_nudge_text().contains(MAIL_NUDGE));
    }

    #[test]
    fn launch_flags_come_from_json() {
        assert_eq!(parse_json_strings(r#"["--model","opus"]"#), Some(argv(&["--model", "opus"])));
        assert_eq!(parse_json_strings(r#"[1]"#), None);
        assert_eq!(parse_json_strings("nope"), None);
    }
}

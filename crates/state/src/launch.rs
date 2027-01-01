//! Starting an agent: the one path `bgr spawn` and the app share.
//!
//! [`agent_spec`] turns "run this agent here" into the [`Spec`] for
//! herdr-core: the harness's hooks, the prompt's position, a worker's note
//! and trust line, the launch environment a resume command reads
//! ([`battleground_harness::ENV_LAUNCH_FLAGS`]) and the labels. It sends
//! nothing; the caller creates the terminal.

use std::collections::BTreeMap;

use battleground_harness::{self as harness, LaunchRequest, TRUST_LINE};
use battleground_hcclient::{Addr, Machine, Parent, Spec};

use crate::labels;

/// What the caller wants started.
#[derive(Debug, Clone, Default)]
pub struct AgentLaunch {
    pub machine: Machine,
    /// Program and its own flags (`["claude", "--model", "opus"]`).
    pub argv: Vec<String>,
    pub prompt: Option<String>,
    /// Type the prompt once the program is ready instead of passing it in argv.
    pub type_prompt: bool,
    pub cwd: Option<String>,
    pub size: Option<(u16, u16)>,
    pub name: Option<String>,
    pub role: Option<String>,
    pub tags: Vec<String>,
    /// Extra environment (wins over the launch's own).
    pub env: Vec<(String, String)>,
    /// The terminal that started it (its worker note names it).
    pub parent: Option<Addr>,
    /// How `parent` is given to herdr-core.
    pub parent_kind: ParentKind,
    pub die_with_parent: bool,
    /// `--trust-mail`.
    pub trust_mail: bool,
    /// Its `bg.project` label to start with.
    pub project: Option<String>,
    /// How hooks run on the machine the program runs on. None: no hooks.
    pub hook_command: Option<String>,
    /// Start it through the user's login shell (their `PATH`), as the app does.
    pub login_shell: bool,
}

/// How `parent` is given to herdr-core.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ParentKind {
    /// The calling terminal (`bgr spawn`).
    #[default]
    Caller,
    /// A named terminal (the app's worker under an orchestrator).
    Of,
}

/// Why an agent can't be launched as asked; nothing was sent.
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchError {
    NoCommand,
    /// `--trust-mail` together with the user's own system prompt.
    TrustWithOwnPrompt,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoCommand => f.write_str("no command to run (the config's `agent` is empty)"),
            Self::TrustWithOwnPrompt => write!(f, "--trust-mail can't be combined with your own --append-system-prompt; add this line to yours instead: {TRUST_LINE}"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Whether an agent is told to act on the mail its hooks hand over (the
/// trust line; `--trust-mail`). **The one place its default is decided**: on
/// for workers (spawned by another terminal), off otherwise (Nick,
/// 2026-12-24; harness.md, "Open questions" 1). A worker given a system
/// prompt of its own doesn't get the line: only an explicit `--trust-mail`
/// may fail over that.
pub fn trusts_mail(asked: bool, parent: Option<&Addr>, own_prompt: bool) -> bool {
    asked || (parent.is_some() && !own_prompt)
}

/// One line for a worker's system prompt.
pub fn worker_note(parent: &Addr) -> String {
    format!(
        "You run in a Battleground terminal, started by terminal {parent} (your parent). When your task is done, or you are stuck, tell your parent in one line with `hc send {parent} \"<what happened>\"` before you end your turn; if that says your parent is blocked, use `bgr mail send {parent} \"<what happened>\"` instead (its hooks hand it over)."
    )
}

/// `exec "$@"` in the user's login shell, so the program is found on their
/// `PATH` even when the app was started from the Dock.
const LOGIN_OUTER: &str = r#"exec "${SHELL:-/bin/sh}" -lc 'exec "$0" "$@"' "$@""#;

/// The terminal to create, and the prompt to type into it (`type_prompt`).
pub fn agent_spec(a: AgentLaunch) -> Result<(Spec, Option<String>), LaunchError> {
    if a.argv.is_empty() {
        return Err(LaunchError::NoCommand);
    }
    let h = harness::for_argv(&a.argv);
    let local = a.machine.is_local();
    let mut argv = a.argv.clone();
    let own_prompt = argv.iter().any(|x| x == "--append-system-prompt" || x.starts_with("--append-system-prompt="));
    let mut trust = trusts_mail(a.trust_mail, a.parent.as_ref(), own_prompt);
    if trust && h.name() == "claude" && own_prompt {
        return Err(LaunchError::TrustWithOwnPrompt);
    }
    // A worker's note (Claude): who its parent is and how to tell it it's
    // done, on one line (a multi-line system prompt can't be resumed by OSC
    // 7577). Not when the user gave a system prompt of their own.
    if let Some(p) = a.parent.as_ref().filter(|_| local && h.name() == "claude")
        && !own_prompt
    {
        let mut note = worker_note(p);
        if trust {
            note.push(' ');
            note.push_str(TRUST_LINE);
            trust = false;
        }
        argv.splice(1..1, ["--append-system-prompt".to_string(), note]);
    }
    let launch = h.launch(&LaunchRequest { argv, prompt: a.prompt, hook_command: a.hook_command, trust_mail: trust, type_prompt: a.type_prompt });
    let mut labels = BTreeMap::from([("bg".to_string(), "1".to_string())]);
    if let Some(n) = a.name.filter(|n| !n.is_empty()) {
        labels.insert("bg.name".into(), n);
    }
    if let Some(r) = a.role.filter(|r| !r.is_empty()) {
        labels.insert("bg.role".into(), r);
    }
    if !a.tags.is_empty() {
        labels.insert("bg.tags".into(), a.tags.join(","));
    }
    if let Some(p) = a.project {
        labels.insert(labels::PROJECT.into(), p);
    }
    let argv = if a.login_shell { ["/bin/sh".to_string(), "-c".into(), LOGIN_OUTER.into(), "sh".into()].into_iter().chain(launch.argv).collect() } else { launch.argv };
    let spec = Spec {
        machine: a.machine,
        argv,
        cwd: a.cwd,
        // terminal-browser asks the terminal whether it can show Kitty images.
        // herdr-core answers for the app and says no, but the app draws them.
        env: [("PIXEL_SKIP_GRAPHICS_CHECK".to_string(), "1".to_string())].into_iter().chain(launch.env).chain(a.env).collect(),
        labels,
        size: a.size,
        // Agents come back after a loss (OSC 7577, else a shell); plain
        // programs end.
        keep: h.name() != "generic",
        parent: match (a.parent, a.parent_kind) {
            (Some(p), ParentKind::Caller) => Parent::Caller(p),
            (Some(p), ParentKind::Of) => Parent::Of(p),
            (None, _) => Parent::None,
        },
        outlive_parent: !a.die_with_parent,
        ..Spec::default()
    };
    Ok((spec, launch.type_prompt))
}

/// A word for `sh -c`: as is when plain, else single-quoted.
pub fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+=:,@%".contains(&b)) { s.to_string() } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_harness::{ENV_LAUNCH_FLAGS, ENV_LAUNCH_PROGRAM};

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn worker(login_shell: bool, kind: ParentKind) -> AgentLaunch {
        AgentLaunch {
            argv: s(&["claude", "--model", "opus"]),
            prompt: Some("  fix it \n".into()),
            name: Some("worker-1".into()),
            role: Some("worker".into()),
            parent: Some(Addr::local("t3")),
            parent_kind: kind,
            hook_command: Some("/bin/bgr hook claude".into()),
            login_shell,
            ..Default::default()
        }
    }

    #[test]
    fn mail_trust_is_on_for_workers_only_unless_asked() {
        let parent = Addr::local("t3");
        assert!(!trusts_mail(false, None, false), "off for an agent the user starts");
        assert!(trusts_mail(false, Some(&parent), false), "on for a worker");
        assert!(!trusts_mail(false, Some(&parent), true), "a worker's own system prompt still starts");
        assert!(trusts_mail(true, None, false));
    }

    #[test]
    fn the_worker_note_is_one_line() {
        let n = worker_note(&Addr::local("t3"));
        assert!(!n.contains('\n') && n.contains("hc send t3") && n.contains("bgr mail send t3"));
        assert!(harness::osc7577::encode(&harness::Resume::Set { argv: vec!["claude".into(), "--append-system-prompt".into(), n], cwd: None }, 1, "x", 1).is_ok());
    }

    /// The app's launch and `bgr spawn`'s of one request differ only in the
    /// login shell around the program and how the parent is given.
    #[test]
    fn an_app_launch_and_a_spawn_of_one_request_agree() {
        let (spawned, _) = agent_spec(worker(false, ParentKind::Caller)).unwrap();
        let (app, _) = agent_spec(worker(true, ParentKind::Of)).unwrap();
        assert_eq!(app.argv[..4], s(&["/bin/sh", "-c", LOGIN_OUTER, "sh"])[..]);
        assert_eq!(app.argv[4..], spawned.argv[..]);
        assert_eq!((&app.env, &app.labels, app.keep, app.outlive_parent), (&spawned.env, &spawned.labels, spawned.keep, spawned.outlive_parent));
        // Hooks, the note (with the trust line), the prompt before the user's flags.
        let argv = &spawned.argv;
        assert_eq!(argv[0], "claude");
        assert_eq!(argv[1], "--settings");
        assert_eq!(argv[3], "fix it");
        assert_eq!(argv[4], "--append-system-prompt");
        assert!(argv[5].contains("started by terminal t3") && argv[5].ends_with(TRUST_LINE));
        assert_eq!(argv[6..], s(&["--model", "opus"])[..]);
        // The resume record: the flags launched with, and the program.
        assert_eq!(spawned.env[ENV_LAUNCH_PROGRAM], "claude");
        let flags = serde_json::from_str::<Vec<String>>(&spawned.env[ENV_LAUNCH_FLAGS]).unwrap();
        assert_eq!(flags[flags.len() - 2..], s(&["--model", "opus"])[..]);
        assert!(!flags.contains(&"fix it".to_string()));
        assert_eq!(spawned.labels["bg.role"], "worker");
        assert_eq!(app.parent, Parent::Of(Addr::local("t3")));
        assert_eq!(spawned.parent, Parent::Caller(Addr::local("t3")));
    }

    #[test]
    fn an_app_agent_gets_hooks_and_a_prompt_in_argv() {
        let (spec, typed) =
            agent_spec(AgentLaunch { argv: s(&["claude"]), prompt: Some("hi".into()), hook_command: Some("bgr hook claude".into()), login_shell: true, ..Default::default() })
                .unwrap();
        assert_eq!(typed, None);
        assert_eq!(spec.argv[4], "claude");
        assert_eq!(spec.argv[5], "--settings");
        assert_eq!(spec.argv[7], "hi");
        assert!(spec.keep);
    }

    #[test]
    fn errors_send_nothing() {
        assert_eq!(agent_spec(AgentLaunch::default()).unwrap_err(), LaunchError::NoCommand);
        let own = AgentLaunch { argv: s(&["claude", "--append-system-prompt", "mine"]), trust_mail: true, ..Default::default() };
        assert_eq!(agent_spec(own).unwrap_err(), LaunchError::TrustWithOwnPrompt);
    }
}

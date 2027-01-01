//! Starting an agent: the one path `bgr spawn` and the app share.
//!
//! [`agent_spec`] turns "run this agent here" into the [`Spec`] for
//! herdr-core: the harness's hooks, the prompt's position, a worker's note
//! and trust line, the launch environment a resume command reads
//! ([`battleground_harness::ENV_LAUNCH_FLAGS`]) and the labels. It sends
//! nothing; the caller creates the terminal.

use std::collections::BTreeMap;

use battleground_harness::{self as harness, LaunchRequest};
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
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoCommand => f.write_str("no command to run (the config's `agent` is empty)"),
        }
    }
}

impl std::error::Error for LaunchError {}

/// Whether an agent is told to act on the mail its hooks hand over (the
/// trust line; `--trust-mail`). **The one place its default is decided**: on
/// for workers (spawned by another terminal), off otherwise (Nick,
/// 2026-12-24; harness.md, "Open questions" 1). A worker given a system
/// prompt of its own doesn't get the line by default (4.2 left mail trust as
/// it was); an explicit `--trust-mail` appends it to theirs.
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

/// The terminal to create, the prompt to type into it (`type_prompt`), and
/// the launch's warnings ([`harness::Launch::warnings`]: one line each, for
/// the caller to show; the terminal still starts).
pub fn agent_spec(a: AgentLaunch) -> Result<(Spec, Option<String>, Vec<String>), LaunchError> {
    if a.argv.is_empty() {
        return Err(LaunchError::NoCommand);
    }
    let h = harness::for_argv(&a.argv);
    let local = a.machine.is_local();
    let own_prompt = a.argv.iter().any(|x| x == "--append-system-prompt" || x.starts_with("--append-system-prompt="));
    let trust = trusts_mail(a.trust_mail, a.parent.as_ref(), own_prompt);
    // A worker's note (Claude): who its parent is and how to tell it it's
    // done, on one line (a multi-line system prompt can't be resumed by OSC
    // 7577). The harness appends it, and the trust line, to a system prompt
    // of the user's own, and merges its hooks into their `--settings` (a
    // file only when it is on this machine, a relative path from `cwd`).
    let note = a.parent.as_ref().filter(|_| local && h.name() == "claude").map(worker_note);
    let launch =
        h.launch(&LaunchRequest { argv: a.argv, prompt: a.prompt, hook_command: a.hook_command, trust_mail: trust, note, type_prompt: a.type_prompt, cwd: a.cwd.clone(), local });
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
    Ok((spec, launch.type_prompt, launch.warnings))
}

/// A word for `sh -c`: as is when plain, else single-quoted.
pub fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+=:,@%".contains(&b)) { s.to_string() } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_harness::{ENV_LAUNCH_FLAGS, ENV_LAUNCH_PROGRAM, TRUST_LINE};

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
        assert!(!trusts_mail(false, Some(&parent), true), "a worker's own system prompt: off unless asked (4.2 left this as it was)");
        assert!(trusts_mail(true, Some(&parent), true), "asked for: on, appended to theirs");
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
        let (spawned, _, _) = agent_spec(worker(false, ParentKind::Caller)).unwrap();
        let (app, _, _) = agent_spec(worker(true, ParentKind::Of)).unwrap();
        assert_eq!(app.argv[..4], s(&["/bin/sh", "-c", LOGIN_OUTER, "sh"])[..]);
        assert_eq!(app.argv[4..], spawned.argv[..]);
        assert_eq!((&app.env, &app.labels, app.keep, app.outlive_parent), (&spawned.env, &spawned.labels, spawned.keep, spawned.outlive_parent));
        // Hooks, the note (with the trust line), the prompt before the user's flags.
        let argv = &spawned.argv;
        assert_eq!(argv[0], "claude");
        assert_eq!(argv[1], "--settings");
        assert_eq!(argv[3], "--append-system-prompt");
        assert!(argv[4].contains("started by terminal t3") && argv[4].ends_with(TRUST_LINE));
        assert_eq!(argv[5], "fix it");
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
        let (spec, typed, _) =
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
    }

    /// 4.2: a worker with a system prompt and settings of its own gets the
    /// note and the hooks merged into them, through the one shared path, and
    /// no trust line (mail trust left as it was: review B3); what the resume
    /// record keeps is theirs plus the merged prompt, never a merged copy of
    /// the settings.
    #[test]
    fn a_launch_with_the_users_own_flags_merges_both_and_the_record_keeps_theirs() {
        let mut a = worker(false, ParentKind::Caller);
        a.argv = s(&["claude", "--settings={\"model\":\"mine\"}", "--append-system-prompt", "be brief", "--model", "opus"]);
        let (spec, _, warnings) = agent_spec(a).unwrap();
        let argv = &spec.argv;
        assert_eq!((argv[1].as_str(), argv[3].as_str()), ("--settings", "--append-system-prompt"));
        let merged: serde_json::Value = serde_json::from_str(&argv[2]).unwrap();
        assert_eq!(merged["model"], "mine");
        assert!(merged["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap().contains("hook claude"));
        assert!(argv[4].starts_with("be brief ") && argv[4].contains("started by terminal t3") && !argv[4].contains(TRUST_LINE), "{}", argv[4]);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(argv[4].matches("--append-system-prompt").count(), 0);
        assert_eq!(argv[5..], s(&["fix it", "--model", "opus"])[..]);
        assert_eq!(argv.iter().filter(|x| *x == "--settings" || *x == "--append-system-prompt").count(), 2, "{argv:?}");
        let saved = serde_json::from_str::<Vec<String>>(&spec.env[ENV_LAUNCH_FLAGS]).unwrap();
        assert_eq!(saved[..2], s(&["--settings", "{\"model\":\"mine\"}"])[..], "their settings, as given");
        assert_eq!((saved[2].as_str(), saved[3].as_str()), ("--append-system-prompt", argv[4].as_str()));
        assert_eq!(saved[4..], s(&["--model", "opus"])[..]);
    }

    /// Review B3: the old default, pinned. A worker with its own
    /// `--append-system-prompt` gets the note appended but not the trust
    /// line; `--trust-mail` appends the line too (it used to be an error).
    #[test]
    fn a_worker_with_its_own_system_prompt_trusts_mail_only_when_asked() {
        for form in [&["--append-system-prompt", "be brief"][..], &["--append-system-prompt=be brief"][..]] {
            for asked in [false, true] {
                let mut a = worker(false, ParentKind::Caller);
                a.argv = std::iter::once("claude".to_string()).chain(form.iter().map(|x| x.to_string())).collect();
                a.trust_mail = asked;
                let (spec, _, _) = agent_spec(a).unwrap();
                let i = spec.argv.iter().position(|x| x == "--append-system-prompt").unwrap();
                let prompt = &spec.argv[i + 1];
                assert!(prompt.starts_with("be brief ") && prompt.contains("started by terminal t3"), "{prompt}");
                assert_eq!(prompt.contains(TRUST_LINE), asked, "{form:?} asked={asked}: {prompt}");
            }
        }
    }

    /// Review B2: a settings file is read only on the machine the agent runs
    /// on, and a relative one from the launch's `cwd`; otherwise it is passed
    /// as given and the caller gets a warning. (No file is written here: each
    /// case is one that isn't merged.)
    #[test]
    fn a_settings_file_is_read_only_locally_and_from_the_launch_cwd() {
        let launch = |machine: Machine, cwd: Option<&str>| {
            let a = AgentLaunch {
                machine,
                argv: s(&["claude", "--settings", "rel-bg-test.json"]),
                cwd: cwd.map(String::from),
                hook_command: Some("bgr hook claude".into()),
                ..Default::default()
            };
            agent_spec(a).unwrap()
        };
        let (remote, _, w) = launch(Machine::Named("box".into()), Some("/work"));
        assert_eq!(remote.argv, s(&["claude", "--settings", "rel-bg-test.json"]));
        assert!(w.len() == 1 && w[0].contains("another machine"), "{w:?}");
        let (_, _, w) = launch(Machine::Local, None);
        assert!(w.len() == 1 && w[0].contains("directory is not known"), "{w:?}");
        let (local, _, w) = launch(Machine::Local, Some("/no-such-bg-dir"));
        assert!(w.len() == 1 && w[0].contains("can't be read"), "{w:?}");
        let saved = serde_json::from_str::<Vec<String>>(&local.env[ENV_LAUNCH_FLAGS]).unwrap();
        assert_eq!(saved, s(&["--settings", "/no-such-bg-dir/rel-bg-test.json"]), "the path the launch looked at");
    }
}

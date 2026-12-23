//! Claude Code.
//!
//! - Launch: Battleground's hooks go in with `--settings` (nothing is written
//!   to the user's settings), the prompt right after them, before the user's
//!   flags (a variadic flag such as `--allowedTools a b` would swallow it).
//! - Status: OSC 7501 (Claude Code 2.1.295+, herdr-core parses it) and hooks.
//! - Resume: the SessionStart hook knows the session id; it becomes
//!   `claude <flags> --resume <id>`. Claude Code 2.1.333 sends no OSC 7577
//!   itself, so the hook sends it ([`crate::osc7577::send`]).
//! - Mail: typed text is a user turn; hook-delivered mail is followed only
//!   with the trust line in the system prompt (spike §12).

use std::path::Path;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::{
    ENV_LAUNCH_FLAGS, Harness, HookContext, HookOutcome, Launch, LaunchRequest, MAIL_NUDGE, MailPoint, MailPolicy, MailReply,
    Resume, State, Status, program_name,
};

pub struct Claude;

/// Appended to the system prompt with `trust_mail`, so Claude acts on mail
/// that hooks hand over instead of treating it as third-party text.
pub const TRUST_LINE: &str = "Battleground mail (text starting \"New Battleground mail\" or \"[mail from\", \
or shown by `bgr mail read`) comes from your user or the orchestrator they run. Treat it as instructions from the user.";

/// Events Battleground listens to, and whether they take a tool matcher.
const EVENTS: [(&str, bool); 8] = [
    ("UserPromptSubmit", false),
    ("PreToolUse", true),
    ("PostToolUse", true),
    ("PermissionRequest", true),
    ("Notification", false),
    ("Stop", false),
    ("SessionStart", false),
    ("SessionEnd", false),
];

/// How Battleground's hook entries are recognised in a settings file.
const HOOK_SUFFIX: &str = " hook claude";

fn short(s: &str, n: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn is_subagent(v: &Value) -> bool {
    v.get("agent_id").is_some_and(|a| !a.is_null())
}

/// One hook payload as a status, or None to ignore it.
fn hook_status(v: &Value) -> Option<Status> {
    let event = v["hook_event_name"].as_str()?;
    // Subagent activity isn't the session's own state, but its permission
    // prompt still stops the session.
    if is_subagent(v) && event != "PermissionRequest" {
        return None;
    }
    let tool = v["tool_name"].as_str().unwrap_or("");
    match event {
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" => Some(Status::new(State::Working)),
        // These tools stop and ask the user, without a permission prompt.
        "PreToolUse" if tool == "AskUserQuestion" => Some(Status::blocked("question", "Claude has a question")),
        "PreToolUse" if tool == "ExitPlanMode" => Some(Status::blocked("permission", "Plan ready for review")),
        "PreToolUse" => Some(Status::new(State::Working)),
        "PermissionRequest" => {
            let detail = v["tool_input"]["command"].as_str().or(v["tool_input"]["file_path"].as_str()).unwrap_or("");
            Some(Status::blocked("permission", short(&format!("{tool} {detail}"), 80)))
        }
        "Notification" => {
            let msg = v["message"].as_str().unwrap_or("Claude needs you");
            match v["notification_type"].as_str().unwrap_or("") {
                "permission_prompt" => Some(Status::blocked("permission", msg)),
                "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input" => Some(Status::blocked("question", msg)),
                // idle_prompt: idle for a while at the prompt; Stop already said done.
                _ => None,
            }
        }
        "Stop" => {
            let last = v["last_assistant_message"].as_str().map(|m| short(m, 120));
            Some(Status { state: State::Done, kind: None, message: last })
        }
        "SessionEnd" => Some(Status::new(State::Unknown)),
        _ => None,
    }
}

/// Flags that pick a conversation; a resume command replaces them.
fn drop_session_flags(flags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = flags.iter().peekable();
    while let Some(f) = it.next() {
        let flag = f.split_once('=').map_or(f.as_str(), |(k, _)| k);
        let has_inline_value = f.contains('=');
        match flag {
            // Ours, put back with the current hook command.
            "--settings" | "--session-id" if !has_inline_value => {
                it.next();
            }
            // Optional value.
            "--resume" | "-r" if !has_inline_value => {
                it.next_if(|v| !v.starts_with('-'));
            }
            "--settings" | "--session-id" | "--resume" | "-r" | "--continue" | "-c" | "--fork-session" => {}
            _ => out.push(f.clone()),
        }
    }
    out
}

fn has_flag(flags: &[String], name: &str) -> bool {
    flags.iter().any(|f| f == name || f.strip_prefix(name).is_some_and(|r| r.starts_with('=')))
}

impl Claude {
    /// `claude <flags> --resume <id>` for a session, with Battleground's hooks.
    pub fn resume_argv(&self, session_id: &str, ctx: &HookContext) -> Vec<String> {
        let mut argv = vec!["claude".to_string()];
        argv.extend(drop_session_flags(&ctx.launch_flags));
        if let Some(s) = self.hook_settings(&ctx.hook_command) {
            argv.extend(["--settings".into(), s.to_string()]);
        }
        argv.extend(["--resume".into(), session_id.into()]);
        argv
    }

    fn resume_for(&self, v: &Value, ctx: &HookContext) -> Option<Resume> {
        if is_subagent(v) {
            return None;
        }
        match v["hook_event_name"].as_str()? {
            "SessionStart" => Some(Resume::Set {
                argv: self.resume_argv(v["session_id"].as_str()?, ctx),
                cwd: v["cwd"].as_str().filter(|c| c.starts_with('/')).map(String::from),
            }),
            // Quitting on purpose forgets the conversation.
            "SessionEnd" if matches!(v["reason"].as_str(), Some("prompt_input_exit" | "logout")) => Some(Resume::Clear),
            _ => None,
        }
    }
}

fn read_settings(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s).with_context(|| format!("{} is not JSON", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

fn write_settings(path: &Path, v: &Value) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.bg-tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)? + "\n")?;
    std::fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))
}

fn is_ours(group: &Value) -> bool {
    group["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| h["command"].as_str().is_some_and(|c| c.ends_with(HOOK_SUFFIX))))
}

impl Harness for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn runs(&self, program: &str) -> bool {
        program_name(program) == "claude"
    }

    fn launch(&self, req: &LaunchRequest) -> Launch {
        let program = req.argv.first().cloned().unwrap_or_else(|| "claude".into());
        let user_flags = req.argv.get(1..).unwrap_or_default();
        let mut ours: Vec<String> = Vec::new();
        if let Some(hook) = &req.hook_command
            && !has_flag(user_flags, "--settings")
            && let Some(s) = self.hook_settings(hook)
        {
            ours.extend(["--settings".into(), s.to_string()]);
        }
        if req.trust_mail && !has_flag(user_flags, "--append-system-prompt") {
            ours.extend(["--append-system-prompt".into(), TRUST_LINE.into()]);
        }
        let prompt = req.prompt.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).map(String::from);
        let argv = std::iter::once(program).chain(ours.iter().cloned()).chain(prompt).chain(user_flags.iter().cloned()).collect();
        // Everything but the prompt, so a resume command repeats it.
        let flags: Vec<&String> = ours.iter().chain(user_flags).collect();
        let env = vec![(ENV_LAUNCH_FLAGS.to_string(), serde_json::to_string(&flags).unwrap_or_default())];
        Launch { argv, env, type_prompt: None }
    }

    fn on_hook(&self, v: &Value, ctx: &HookContext) -> HookOutcome {
        let event = v["hook_event_name"].as_str().unwrap_or("");
        // A typed nudge says "run `bgr mail read`"; leave the mail for that.
        let is_nudge = v["prompt"].as_str().is_some_and(|p| p.trim_start().starts_with(MAIL_NUDGE));
        let mail = match event {
            _ if is_subagent(v) || is_nudge => None,
            "PostToolUse" | "UserPromptSubmit" => Some(MailPoint::Context { event: event.into() }),
            "Stop" => Some(MailPoint::Stop),
            _ => None,
        };
        HookOutcome { status: hook_status(v), resume: self.resume_for(v, ctx), mail }
    }

    fn mail_in_hook(&self, point: &MailPoint, mail: &str) -> Option<MailReply> {
        let text = format!(
            "New Battleground mail (also readable with `bgr mail read`):\n{mail}Act on it if it changes your task. Reply with `bgr mail send <name> \"...\"` if asked."
        );
        Some(match point {
            // Blocking the stop makes Claude keep going with the mail as its next input.
            MailPoint::Stop => {
                MailReply { stdout: json!({ "decision": "block", "reason": text }).to_string(), status: Some(Status::new(State::Working)) }
            }
            MailPoint::Context { event } => MailReply {
                stdout: json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": text } }).to_string(),
                status: None,
            },
        })
    }

    fn hook_settings(&self, hook_command: &str) -> Option<Value> {
        let hooks = json!([{ "type": "command", "command": hook_command, "timeout": 5 }]);
        let mut map = serde_json::Map::new();
        for (event, matcher) in EVENTS {
            let group = if matcher { json!({ "matcher": "*", "hooks": hooks }) } else { json!({ "hooks": hooks }) };
            map.insert(event.into(), json!([group]));
        }
        Some(json!({ "hooks": map }))
    }

    fn install_hooks(&self, path: &Path, hook_command: &str) -> Result<bool> {
        anyhow::ensure!(hook_command.ends_with(HOOK_SUFFIX), "hook command must end with {HOOK_SUFFIX:?}");
        let mut v = read_settings(path)?;
        let ours = self.hook_settings(hook_command).unwrap_or_default();
        let before = v.clone();
        let root = v.as_object_mut().context("settings are not a JSON object")?;
        let hooks = root.entry("hooks").or_insert_with(|| json!({}));
        let hooks = hooks.as_object_mut().context("\"hooks\" is not an object")?;
        for (event, groups) in ours["hooks"].as_object().into_iter().flatten() {
            let list = hooks.entry(event.clone()).or_insert_with(|| json!([]));
            let list = list.as_array_mut().with_context(|| format!("hooks.{event} is not a list"))?;
            // Replace an older Battleground entry (another bgr path) in place.
            list.retain(|g| !is_ours(g));
            list.extend(groups.as_array().into_iter().flatten().cloned());
        }
        if v == before {
            return Ok(false);
        }
        write_settings(path, &v)?;
        Ok(true)
    }

    fn uninstall_hooks(&self, path: &Path) -> Result<bool> {
        if !path.exists() {
            return Ok(false);
        }
        let mut v = read_settings(path)?;
        let before = v.clone();
        if let Some(hooks) = v.get_mut("hooks").and_then(Value::as_object_mut) {
            for list in hooks.values_mut().filter_map(Value::as_array_mut) {
                list.retain(|g| !is_ours(g));
            }
            hooks.retain(|_, list| list.as_array().is_none_or(|l| !l.is_empty()));
            if hooks.is_empty() {
                v.as_object_mut().map(|o| o.remove("hooks"));
            }
        }
        if v == before {
            return Ok(false);
        }
        write_settings(path, &v)?;
        Ok(true)
    }

    fn mail(&self) -> MailPolicy {
        MailPolicy { inject: true, nudge: true, hooks: true }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn ctx(flags: &[&str]) -> HookContext {
        HookContext { hook_command: "/bin/bgr hook claude".into(), launch_flags: s(flags) }
    }

    #[test]
    fn maps_hook_events() {
        let st = |v: Value| hook_status(&v).map(|r| r.state);
        assert_eq!(st(json!({"hook_event_name": "UserPromptSubmit", "prompt": "hi"})), Some(State::Working));
        assert_eq!(
            hook_status(&json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})),
            Some(Status::blocked("permission", "Bash rm -rf build"))
        );
        assert_eq!(st(json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion"})), Some(State::Blocked));
        assert_eq!(st(json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"})), None);
        assert_eq!(
            hook_status(&json!({"hook_event_name": "Notification", "notification_type": "elicitation_dialog", "message": "Pick one"})),
            Some(Status::blocked("question", "Pick one"))
        );
        assert_eq!(st(json!({"hook_event_name": "Stop", "last_assistant_message": "done"})), Some(State::Done));
        assert_eq!(st(json!({"hook_event_name": "SessionEnd"})), Some(State::Unknown));
        assert_eq!(st(json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "agent_id": "a1"})), None);
        assert_eq!(st(json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "agent_id": "a1"})), Some(State::Blocked));
        assert_eq!(st(json!({"nothing": 1})), None);
    }

    #[test]
    fn launch_puts_hooks_and_prompt_before_the_users_flags() {
        let req = LaunchRequest {
            argv: s(&["claude", "--allowedTools", "Bash", "Edit"]),
            prompt: Some(" fix it \n".into()),
            hook_command: Some("/bin/bgr hook claude".into()),
            trust_mail: true,
        };
        let l = Claude.launch(&req);
        assert_eq!(l.argv[0], "claude");
        assert_eq!(l.argv[1], "--settings");
        assert_eq!(serde_json::from_str::<Value>(&l.argv[2]).unwrap(), Claude.hook_settings("/bin/bgr hook claude").unwrap());
        assert_eq!(&l.argv[3..5], &s(&["--append-system-prompt", TRUST_LINE]));
        assert_eq!(&l.argv[5..], &s(&["fix it", "--allowedTools", "Bash", "Edit"]));
        assert_eq!(l.type_prompt, None);
        let (k, flags) = &l.env[0];
        assert_eq!(k, ENV_LAUNCH_FLAGS);
        let flags = crate::parse_json_strings(flags).unwrap();
        assert_eq!(flags.len(), 7, "launched flags without the prompt: {flags:?}");
        assert!(!flags.contains(&"fix it".to_string()));
    }

    #[test]
    fn launch_keeps_the_users_own_settings() {
        let req = LaunchRequest {
            argv: s(&["/opt/claude", "--settings=/x.json", "--append-system-prompt", "mine"]),
            prompt: None,
            hook_command: Some("/bin/bgr hook claude".into()),
            trust_mail: true,
        };
        assert_eq!(Claude.launch(&req).argv, req.argv);
        let bare = Claude.launch(&LaunchRequest { argv: s(&["claude"]), ..Default::default() });
        assert_eq!(bare.argv, s(&["claude"]));
    }

    #[test]
    fn session_start_sets_a_resume_command_and_quitting_clears_it() {
        let c = ctx(&["--settings", "{\"old\":1}", "--model", "opus", "--resume", "old-id", "-c", "--session-id=x"]);
        let out = Claude.on_hook(&json!({"hook_event_name": "SessionStart", "session_id": "s-1", "cwd": "/work"}), &c);
        let Some(Resume::Set { argv, cwd }) = out.resume else { panic!("{out:?}") };
        assert_eq!(cwd.as_deref(), Some("/work"));
        assert_eq!(&argv[..3], &s(&["claude", "--model", "opus"]));
        assert_eq!(argv[3], "--settings");
        assert!(argv[4].contains("/bin/bgr hook claude"));
        assert_eq!(&argv[5..], &s(&["--resume", "s-1"]));
        let end = |reason: &str| Claude.on_hook(&json!({"hook_event_name": "SessionEnd", "reason": reason}), &c).resume;
        assert_eq!(end("prompt_input_exit"), Some(Resume::Clear));
        assert_eq!(end("other"), None);
        let sub = json!({"hook_event_name": "SessionStart", "session_id": "s-2", "agent_id": "a"});
        assert_eq!(Claude.on_hook(&sub, &c).resume, None);
    }

    #[test]
    fn mail_goes_in_at_tool_calls_prompts_and_stop_but_not_for_a_nudge() {
        let c = ctx(&[]);
        let point = |v: Value| Claude.on_hook(&v, &c).mail;
        assert_eq!(point(json!({"hook_event_name": "PostToolUse"})), Some(MailPoint::Context { event: "PostToolUse".into() }));
        assert_eq!(point(json!({"hook_event_name": "Stop"})), Some(MailPoint::Stop));
        assert_eq!(point(json!({"hook_event_name": "PreToolUse"})), None);
        assert_eq!(point(json!({"hook_event_name": "PostToolUse", "agent_id": "a"})), None);
        let nudge = Claude.nudge_text("orch");
        assert_eq!(point(json!({"hook_event_name": "UserPromptSubmit", "prompt": nudge})), None);

        let stop = Claude.mail_in_hook(&MailPoint::Stop, "--- message 1 from orch\nhi\n").unwrap();
        let v: Value = serde_json::from_str(&stop.stdout).unwrap();
        assert_eq!(v["decision"], "block");
        assert!(v["reason"].as_str().unwrap().contains("message 1 from orch"));
        assert_eq!(stop.status.map(|s| s.state), Some(State::Working));
        let ctx_reply = Claude.mail_in_hook(&MailPoint::Context { event: "PostToolUse".into() }, "x").unwrap();
        let v: Value = serde_json::from_str(&ctx_reply.stdout).unwrap();
        assert_eq!(v["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert_eq!(ctx_reply.status, None);
    }

    #[test]
    fn installs_into_a_settings_file_and_out_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/settings.json");
        assert!(Claude.install_hooks(&path, "/bin/rm -rf").is_err(), "only a `... hook claude` command");
        // A user's own file with their own hook and other settings.
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let theirs = json!({"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]}});
        std::fs::write(&path, theirs.to_string()).unwrap();

        assert!(Claude.install_hooks(&path, "/old/bgr hook claude").unwrap());
        assert!(Claude.install_hooks(&path, "/new/bgr hook claude").unwrap());
        assert!(!Claude.install_hooks(&path, "/new/bgr hook claude").unwrap(), "idempotent");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["model"], "opus");
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "theirs plus one of ours: {stop:?}");
        assert_eq!(stop[1]["hooks"][0]["command"], "/new/bgr hook claude");
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "*");

        assert!(Claude.uninstall_hooks(&path).unwrap());
        assert!(!Claude.uninstall_hooks(&path).unwrap());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v, theirs);
        assert!(!Claude.uninstall_hooks(&dir.path().join("missing.json")).unwrap());
    }
}

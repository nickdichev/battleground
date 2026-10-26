//! `bgr hook claude`: turn Claude Code hook events into session states.
//!
//! Install with `bgr hook claude --print-settings` (a settings JSON for
//! `claude --settings`, or to merge into `.claude/settings.json`).

use anyhow::Result;
use battleground_proto::{AgentState, ClientMsg, DaemonMsg};
use serde_json::{Value, json};

use crate::conn::Conn;
use crate::{format_mail, self_id};

type Report = (AgentState, Option<String>, Option<String>);

fn short(s: &str, n: usize) -> String {
    let s = s.trim();
    match s.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

/// Map one Claude Code hook payload to a state, or None to ignore it.
pub fn claude_state(v: &Value) -> Option<Report> {
    let event = v["hook_event_name"].as_str()?;
    // Subagent activity isn't the session's own state.
    if v.get("agent_id").is_some_and(|a| !a.is_null()) && event != "PermissionRequest" {
        return None;
    }
    let tool = v["tool_name"].as_str().unwrap_or("");
    let blocked = |kind: &str, msg: String| Some((AgentState::Blocked, Some(kind.to_string()), Some(msg)));
    match event {
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" => Some((AgentState::Working, None, None)),
        // These tools stop and ask the user, without a permission prompt.
        "PreToolUse" if tool == "AskUserQuestion" => blocked("question", "Claude has a question".into()),
        "PreToolUse" if tool == "ExitPlanMode" => blocked("permission", "Plan ready for review".into()),
        "PreToolUse" => Some((AgentState::Working, None, None)),
        "PermissionRequest" => {
            let detail = v["tool_input"]["command"].as_str().or(v["tool_input"]["file_path"].as_str()).unwrap_or("");
            blocked("permission", short(&format!("{tool} {detail}"), 80))
        }
        "Notification" => {
            let msg = v["message"].as_str().unwrap_or("Claude needs you").to_string();
            match v["notification_type"].as_str().unwrap_or("") {
                "permission_prompt" => blocked("permission", msg),
                "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input" => blocked("question", msg),
                // Idle for a while at the prompt: the turn already ended (Stop).
                _ => None,
            }
        }
        "Stop" => {
            let last = v["last_assistant_message"].as_str().map(|m| short(m, 120));
            Some((AgentState::Done, None, last))
        }
        "SessionEnd" => Some((AgentState::Unknown, None, None)),
        _ => None,
    }
}

pub fn settings(bgr: &str) -> Value {
    let cmd = json!([{ "hooks": [{ "type": "command", "command": format!("{bgr} hook claude"), "timeout": 5 }] }]);
    let with = |m: &str| json!([{ "matcher": m, "hooks": cmd[0]["hooks"].clone() }]);
    json!({
        "hooks": {
            "UserPromptSubmit": cmd,
            "PreToolUse": with("*"),
            "PostToolUse": with("*"),
            "PermissionRequest": with("*"),
            "Notification": cmd,
            "Stop": cmd,
            "SessionStart": cmd,
            "SessionEnd": cmd,
        }
    })
}

pub fn run(harness: &str, print_settings: bool, host: Option<&str>) -> Result<()> {
    if harness != "claude" {
        anyhow::bail!("unknown harness {harness:?} (supported: claude)");
    }
    if print_settings {
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "bgr".into());
        println!("{}", serde_json::to_string_pretty(&settings(&exe))?);
        return Ok(());
    }
    // From here on, never fail: a broken hook must not get in the agent's way.
    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let (Some(id), Ok(v)) = (self_id(), serde_json::from_str::<Value>(&input)) else { return Ok(()) };
    // Only an existing daemon: a hook must never start one.
    let conn = match host {
        None => Conn::open_existing(),
        Some(_) => Conn::open(host),
    };
    let Ok(mut c) = conn else { return Ok(()) };
    let mut report = claude_state(&v);
    if let Some(restore) = restore_for(&v) {
        let _ = c.exec(restore(id));
    }
    // Mail delivery: hand unread mail to the agent at points where Claude Code
    // accepts extra context from hooks.
    let event = v["hook_event_name"].as_str().unwrap_or("");
    let is_subagent = v.get("agent_id").is_some_and(|a| !a.is_null());
    // A typed mail nudge tells the agent to run `bgr mail read`; leave the
    // mail unread for that instead of handing it over here.
    let is_nudge = v["prompt"].as_str().is_some_and(|p| p.trim_start().starts_with(battleground_proto::MAIL_NUDGE));
    if matches!(event, "PostToolUse" | "UserPromptSubmit" | "Stop") && !is_subagent && !is_nudge
        && let Ok(DaemonMsg::Mail(mail)) = c.call(ClientMsg::ReadMail { id, all: false, mark_read: true })
        && !mail.is_empty()
    {
        let text = format!(
            "New Battleground mail (also readable with `bgr mail read`):\n{}Act on it if it changes your task. Reply with `bgr mail send <name> \"...\"` if asked.",
            format_mail(&mail)
        );
        let out = match event {
            // Blocking the stop makes Claude keep going with the mail as its next input.
            "Stop" => {
                report = Some((AgentState::Working, None, None));
                json!({ "decision": "block", "reason": text })
            }
            _ => json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": text } }),
        };
        println!("{out}");
    }
    if let Some((state, kind, message)) = report
        && let Err(e) = c.exec(ClientMsg::SetStatus { id, state, kind, message })
    {
        eprintln!("bgr hook: {e:#}");
    }
    Ok(())
}

/// After a daemon restart, start this conversation again: `claude --resume`
/// with the same hooks. Quitting Claude on purpose forgets it.
fn restore_for(v: &Value) -> Option<impl FnOnce(battleground_proto::SessionId) -> ClientMsg> {
    if v.get("agent_id").is_some_and(|a| !a.is_null()) {
        return None;
    }
    let cwd = v["cwd"].as_str().map(str::to_string);
    let argv = match v["hook_event_name"].as_str()? {
        "SessionStart" => {
            let sid = v["session_id"].as_str()?;
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "bgr".into());
            let flags: Vec<String> = std::env::var(battleground_proto::ENV_CLAUDE_FLAGS).ok().and_then(|f| serde_json::from_str(&f).ok()).unwrap_or_default();
            let mut argv = vec!["claude".to_string()];
            argv.extend(flags.into_iter().filter(|f| f != "--settings"));
            argv.extend(["--settings".into(), settings(&exe).to_string(), "--resume".into(), sid.to_string()]);
            argv
        }
        "SessionEnd" if matches!(v["reason"].as_str(), Some("prompt_input_exit" | "logout")) => Vec::new(),
        _ => return None,
    };
    Some(move |id| ClientMsg::SetRestore { id, argv, cwd })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_claude_events() {
        let s = |v: Value| claude_state(&v).map(|r| r.0);
        assert_eq!(s(json!({"hook_event_name": "UserPromptSubmit", "prompt": "hi"})), Some(AgentState::Working));
        assert_eq!(
            claude_state(&json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "rm -rf build"}})),
            Some((AgentState::Blocked, Some("permission".into()), Some("Bash rm -rf build".into())))
        );
        assert_eq!(s(json!({"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion"})), Some(AgentState::Blocked));
        assert_eq!(s(json!({"hook_event_name": "Notification", "notification_type": "idle_prompt"})), None);
        assert_eq!(s(json!({"hook_event_name": "Stop", "last_assistant_message": "done"})), Some(AgentState::Done));
        assert_eq!(s(json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "agent_id": "a1"})), None);
    }
}

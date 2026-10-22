//! Working out whether a session's program needs the user.
//!
//! Several signals feed one [`Tracker`] per session, strongest first:
//! - `Hook`: explicit reports via `bgr status` (e.g. from Claude Code hooks).
//! - `ProgramStatus`: OSC 7501, which Claude Code (2.1.295+) emits once the
//!   terminal answers its `OSC 7501 ; ?` probe. The daemon answers it.
//! - `Title`: Claude Code's window title starts with a spinner glyph while
//!   working and `✳` when idle. Also OSC 9;4 progress bars.
//! - `Bell`: BEL, or a desktop notification (OSC 9, OSC 777;notify, OSC 99).
//!   Means "look at me" until the user types or a stronger signal moves on.
//! - `OutputIdle`: output stopped after a burst. Only for sessions with a role.
//!
//! The strongest signal that has reported wins, except that a bell newer than
//! it wins until cleared. A Working → Idle edge becomes `Done` until the user
//! has seen the session.

use std::collections::BTreeMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use battleground_proto::{AgentState, Attention, Signal};

pub const PROGRAM_STATUS: u32 = 7501;
/// Reply to Claude Code's probe so it starts reporting status.
pub const PROGRAM_STATUS_REPLY: &[u8] = b"\x1b]7501;?\x07";

const QUIET_AFTER: Duration = Duration::from_secs(3);
/// Output bursts shorter than this (echo of a keystroke, a prompt redraw) don't count as work.
const MIN_BURST_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub enum ScanEvent {
    Osc { code: u32, data: String },
    Bell,
}

/// Finds OSC sequences and bare BELs in a PTY byte stream, across chunk
/// boundaries. Only what libghostty doesn't report to us.
#[derive(Default)]
pub struct Scanner {
    state: ScanState,
    buf: Vec<u8>,
}

#[derive(Default, PartialEq)]
enum ScanState {
    #[default]
    Ground,
    Esc,
    Osc,
    OscEsc,
    /// DCS/APC/PM/SOS strings: skip to ST (they may contain BEL-like bytes).
    Str,
    StrEsc,
}

impl Scanner {
    /// Events in `chunk`, each with the offset just past its last byte.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<(usize, ScanEvent)> {
        let mut out = Vec::new();
        for (i, &b) in chunk.iter().enumerate() {
            match self.state {
                ScanState::Ground => match b {
                    0x1b => self.state = ScanState::Esc,
                    0x07 => out.push((i + 1, ScanEvent::Bell)),
                    _ => {}
                },
                ScanState::Esc => {
                    self.state = match b {
                        b']' => {
                            self.buf.clear();
                            ScanState::Osc
                        }
                        b'P' | b'_' | b'^' | b'X' => ScanState::Str,
                        0x1b => ScanState::Esc,
                        _ => ScanState::Ground,
                    }
                }
                ScanState::Osc => match b {
                    0x07 => {
                        out.extend(self.finish_osc().map(|e| (i + 1, e)));
                        self.state = ScanState::Ground;
                    }
                    0x1b => self.state = ScanState::OscEsc,
                    _ if self.buf.len() < 4096 => self.buf.push(b),
                    _ => {}
                },
                ScanState::OscEsc => {
                    // ESC \ (ST) ends the OSC; any other ESC aborts it.
                    if b == b'\\' {
                        out.extend(self.finish_osc().map(|e| (i + 1, e)));
                        self.state = ScanState::Ground;
                    } else {
                        self.state = if b == b']' { ScanState::Osc } else { ScanState::Ground };
                        self.buf.clear();
                    }
                }
                ScanState::Str => {
                    if b == 0x1b {
                        self.state = ScanState::StrEsc;
                    }
                }
                ScanState::StrEsc => self.state = if b == b'\\' { ScanState::Ground } else { ScanState::Str },
            }
        }
        out
    }

    fn finish_osc(&mut self) -> Option<ScanEvent> {
        let s = String::from_utf8_lossy(&self.buf).into_owned();
        self.buf.clear();
        let (code, data) = s.split_once(';').unwrap_or((&s, ""));
        Some(ScanEvent::Osc { code: code.parse().ok()?, data: data.to_string() })
    }
}

#[derive(Clone, Debug)]
struct Report {
    state: AgentState,
    kind: Option<String>,
    message: Option<String>,
    at: Instant,
}

pub struct Tracker {
    /// Debug log of every signal and the resulting state (BG_RECORD_DIR).
    pub log: Option<std::fs::File>,
    reports: BTreeMap<Signal, Report>,
    /// Use output-idle as a fallback (sessions with a role, i.e. agents).
    pub output_heuristic: bool,
    burst_bytes: usize,
    last_output: Option<Instant>,
    /// A Working → Idle edge the user hasn't seen yet.
    done_pending: bool,
    last_raw: AgentState,
    current: Attention,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn b64_decode(s: &str) -> Option<String> {
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = (bits << 6) | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    String::from_utf8(out).ok()
}

/// Claude Code sends "Claude is waiting for your input" 60 s after a turn ends;
/// that one is a reminder. Anything else ("needs your permission", ...) blocks.
fn notification_kind(msg: &str) -> String {
    if msg.contains("waiting for your input") { "reminder" } else { "notification" }.into()
}

/// Claude Code's working spinner: braille (≤2.1.227) or quarter circles (2.1.228+).
fn is_spinner(c: char) -> bool {
    ('\u{2800}'..='\u{28FF}').contains(&c) || ('\u{25D0}'..='\u{25D3}').contains(&c)
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            log: None,
            reports: BTreeMap::new(),
            output_heuristic: false,
            burst_bytes: 0,
            last_output: None,
            done_pending: false,
            last_raw: AgentState::Unknown,
            current: Attention::default(),
        }
    }
}

impl Tracker {
    pub fn attention(&self) -> &Attention {
        &self.current
    }

    fn report(&mut self, signal: Signal, state: AgentState, kind: Option<String>, message: Option<String>) {
        if let Some(f) = &mut self.log {
            let _ = std::io::Write::write_fmt(f, format_args!("{} {signal:?} {state:?} {kind:?} {message:?}\n", now_ms()));
        }
        self.reports.insert(signal, Report { state, kind, message, at: Instant::now() });
    }

    /// Explicit report (hooks). `Unknown` clears it.
    pub fn on_hook(&mut self, state: AgentState, kind: Option<String>, message: Option<String>) -> bool {
        if state == AgentState::Unknown {
            self.reports.remove(&Signal::Hook);
        } else {
            self.report(Signal::Hook, state, kind, message);
        }
        self.update()
    }

    /// Output bytes arrived (for the output-idle heuristic).
    pub fn on_output(&mut self, n: usize) -> bool {
        let now = Instant::now();
        if self.last_output.is_none_or(|t| now - t > QUIET_AFTER) {
            self.burst_bytes = 0;
        }
        self.burst_bytes += n;
        self.last_output = Some(now);
        if self.output_heuristic && self.burst_bytes >= MIN_BURST_BYTES {
            self.report(Signal::OutputIdle, AgentState::Working, None, None);
            return self.update();
        }
        false
    }

    /// Periodic check: has output gone quiet?
    pub fn tick(&mut self) -> bool {
        if let Some(r) = self.reports.get(&Signal::OutputIdle)
            && r.state == AgentState::Working
            && self.last_output.is_some_and(|t| t.elapsed() > QUIET_AFTER)
        {
            self.report(Signal::OutputIdle, AgentState::Idle, None, None);
            return self.update();
        }
        false
    }

    /// The user typed into the session: a pending bell is answered.
    pub fn on_user_input(&mut self) -> bool {
        self.reports.remove(&Signal::Bell).is_some() && self.update()
    }

    pub fn mark_seen(&mut self) -> bool {
        let was = self.done_pending;
        self.done_pending = false;
        was && self.update()
    }

    pub fn on_title(&mut self, title: &str) -> bool {
        let first = title.chars().next();
        if first.is_some_and(is_spinner) {
            self.report(Signal::Title, AgentState::Working, None, None);
        } else if title.starts_with("✳") {
            self.report(Signal::Title, AgentState::Idle, None, None);
        } else {
            return false;
        }
        self.update()
    }

    /// Only worth reading the screen when nothing better is reporting.
    pub fn wants_screen(&self) -> bool {
        !self.reports.contains_key(&Signal::Hook) && !self.reports.contains_key(&Signal::ProgramStatus)
    }

    /// Look for an agent waiting on the user in the bottom of the screen.
    pub fn on_screen(&mut self, text: &str) -> bool {
        let lower = text.to_lowercase();
        let blocker = if lower.contains("do you want to proceed?") || lower.contains("do you want to make this edit") {
            Some(("permission", "Permission prompt"))
        } else if lower.contains("esc to cancel")
            && (lower.contains("enter to confirm") || lower.contains("enter to select") || lower.contains("to navigate"))
        {
            Some(("question", "Waiting for an answer"))
        } else {
            None
        };
        let had = self.reports.get(&Signal::Screen).map(|r| r.kind.clone());
        match blocker {
            Some((kind, msg)) if had.as_ref() != Some(&Some(kind.to_string())) => {
                self.report(Signal::Screen, AgentState::Blocked, Some(kind.into()), Some(msg.into()))
            }
            None if had.is_some() => {
                self.reports.remove(&Signal::Screen);
            }
            _ => return false,
        }
        self.update()
    }

    /// Returns whether the attention changed.
    pub fn on_event(&mut self, ev: &ScanEvent) -> bool {
        match ev {
            ScanEvent::Bell => self.report(Signal::Bell, AgentState::Blocked, Some("bell".into()), None),
            ScanEvent::Osc { code: PROGRAM_STATUS, data } => {
                if data.starts_with('?') {
                    return false;
                }
                let fields: Vec<(&str, &str)> = data.split(':').filter_map(|f| f.split_once('=')).collect();
                let get = |k: &str| fields.iter().find(|(key, _)| *key == k).map(|(_, v)| *v);
                // Entries with an id are subagents / background tasks, not the session itself.
                if get("id").is_some() {
                    return false;
                }
                let state = match get("state") {
                    Some("working") => AgentState::Working,
                    Some("blocked") => AgentState::Blocked,
                    Some("done") => AgentState::Done,
                    Some("idle") => AgentState::Idle,
                    Some("clear") => {
                        self.reports.remove(&Signal::ProgramStatus);
                        return self.update();
                    }
                    Some("error") => AgentState::Blocked,
                    _ => return false,
                };
                let kind = get("kind").map(String::from).or_else(|| (get("state") == Some("error")).then(|| "error".into()));
                let message = get("msg").and_then(b64_decode).or_else(|| get("title").and_then(b64_decode));
                self.report(Signal::ProgramStatus, state, kind, message);
            }
            // OSC 9: iTerm2 notification, or ConEmu extensions (9;4 progress, 9;9 cwd, ...).
            ScanEvent::Osc { code: 9, data } => {
                if let Some(p) = data.strip_prefix("4;") {
                    let state = match p.split(';').next() {
                        Some("0") => AgentState::Idle,
                        Some("2") => AgentState::Blocked,
                        Some(_) => AgentState::Working,
                        None => return false,
                    };
                    self.report(Signal::Title, state, None, None);
                } else if data.split(';').next().is_some_and(|f| f.parse::<u32>().is_ok()) {
                    return false;
                } else {
                    self.report(Signal::Bell, AgentState::Blocked, Some(notification_kind(data)), Some(data.clone()));
                }
            }
            ScanEvent::Osc { code: 777, data } => {
                let mut parts = data.splitn(3, ';');
                if parts.next() != Some("notify") {
                    return false;
                }
                let title = parts.next().unwrap_or("");
                let body = parts.next().unwrap_or("");
                let msg = if body.is_empty() { title.to_string() } else { body.to_string() };
                self.report(Signal::Bell, AgentState::Blocked, Some(notification_kind(&msg)), Some(msg));
            }
            ScanEvent::Osc { code: 99, data } => {
                let body = data.split_once(';').map(|(_, b)| b.to_string()).filter(|b| !b.is_empty());
                self.report(Signal::Bell, AgentState::Blocked, Some("notification".into()), body);
            }
            ScanEvent::Osc { .. } => return false,
        }
        self.update()
    }

    /// Recompute the effective attention. Returns whether it changed.
    fn update(&mut self) -> bool {
        let strongest = self.reports.iter().filter(|(s, _)| **s != Signal::Bell).next_back();
        let bell = self.reports.get(&Signal::Bell);
        let (signal, r) = match (strongest, bell) {
            (Some((s, r)), Some(b)) if b.at <= r.at => (Some(*s), Some(r.clone())),
            // Already blocked: keep the stronger signal's details. And Claude Code's
            // 60 s "waiting for your input" after a finished turn is a reminder,
            // not a new blocker.
            (Some((s, r)), Some(b)) if r.state == AgentState::Blocked || b.kind.as_deref() == Some("reminder") => {
                (Some(*s), Some(r.clone()))
            }
            (_, Some(b)) => (Some(Signal::Bell), Some(b.clone())),
            (Some((s, r)), None) => (Some(*s), Some(r.clone())),
            (None, None) => (None, None),
        };
        // A stronger signal reporting after the bell answers it.
        if signal != Some(Signal::Bell) && bell.is_some() {
            self.reports.remove(&Signal::Bell);
        }
        let raw = r.as_ref().map(|r| r.state).unwrap_or_default();
        if raw == AgentState::Working || raw == AgentState::Blocked {
            self.done_pending = false;
        } else if (raw == AgentState::Idle || raw == AgentState::Done) && self.last_raw == AgentState::Working {
            self.done_pending = true;
        } else if raw == AgentState::Done && self.last_raw != AgentState::Done {
            self.done_pending = true;
        }
        self.last_raw = raw;
        let state = match raw {
            AgentState::Idle | AgentState::Done if self.done_pending => AgentState::Done,
            AgentState::Done => AgentState::Idle,
            s => s,
        };
        let (kind, message) = match (&r, state) {
            (Some(r), AgentState::Blocked) => (r.kind.clone(), r.message.clone()),
            (Some(r), _) => (None, r.message.clone().filter(|_| state == AgentState::Done)),
            (None, _) => (None, None),
        };
        let changed = state != self.current.state || kind != self.current.kind || message != self.current.message;
        if changed
            && let Some(f) = &mut self.log
        {
            let _ = std::io::Write::write_fmt(f, format_args!("{} => {state:?} {kind:?} via {signal:?}\n", now_ms()));
        }
        if changed {
            self.current = Attention {
                state,
                kind,
                message,
                signal,
                since_ms: if state != self.current.state { now_ms() } else { self.current.since_ms },
            };
        } else {
            self.current.signal = signal;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scanner_finds_osc_and_bells_across_chunks() {
        let mut s = Scanner::default();
        let a = s.feed(b"hi\x07 \x1b]0;\xe2\x9c\xb3 Claude\x07 \x1b]75");
        assert_eq!(a, vec![(3, ScanEvent::Bell), (19, ScanEvent::Osc { code: 0, data: "✳ Claude".into() })]);
        let b = s.feed(b"01;?\x1b\\ \x1bP1$r\x07\x1b\\ x");
        assert_eq!(b, vec![(6, ScanEvent::Osc { code: 7501, data: "?".into() })]);
    }

    #[test]
    fn title_spinner_then_idle_is_done_until_seen() {
        let mut t = Tracker::default();
        t.on_title("✳ Claude Code");
        assert_eq!(t.attention().state, AgentState::Idle);
        t.on_title("◐ Fix the bug");
        assert_eq!(t.attention().state, AgentState::Working);
        t.on_title("✳ Fix the bug");
        assert_eq!(t.attention().state, AgentState::Done);
        t.mark_seen();
        assert_eq!(t.attention().state, AgentState::Idle);
    }

    #[test]
    fn program_status_beats_title_and_carries_kind() {
        let mut t = Tracker::default();
        t.on_title("◐ x");
        // "Allow?" in base64.
        t.on_event(&ScanEvent::Osc { code: 7501, data: "state=blocked:app=claude-code:kind=permission:msg=QWxsb3c/".into() });
        let a = t.attention();
        assert_eq!((a.state, a.kind.as_deref(), a.message.as_deref()), (AgentState::Blocked, Some("permission"), Some("Allow?")));
        assert_eq!(a.signal, Some(Signal::ProgramStatus));
        // A subagent entry doesn't change the session.
        assert!(!t.on_event(&ScanEvent::Osc { code: 7501, data: "state=working:id=task1".into() }));
        t.on_title("◐ x");
        assert_eq!(t.attention().state, AgentState::Blocked);
    }

    #[test]
    fn bell_blocks_until_input_or_a_stronger_signal() {
        let mut t = Tracker::default();
        t.on_title("◐ x");
        t.on_event(&ScanEvent::Osc { code: 777, data: "notify;Claude Code;Claude needs your permission".into() });
        assert_eq!(t.attention().state, AgentState::Blocked);
        assert_eq!(t.attention().message.as_deref(), Some("Claude needs your permission"));
        t.on_user_input();
        assert_eq!(t.attention().state, AgentState::Working);
        t.on_event(&ScanEvent::Bell);
        assert_eq!(t.attention().state, AgentState::Blocked);
        t.on_hook(AgentState::Working, None, None);
        assert_eq!(t.attention().state, AgentState::Working);
        // After the turn ends, a notification is only a reminder.
        t.on_hook(AgentState::Done, None, None);
        t.on_event(&ScanEvent::Osc { code: 777, data: "notify;Claude Code;Claude is waiting for your input".into() });
        assert_eq!(t.attention().state, AgentState::Done);
        // OSC 9;4 progress and 9;9 cwd aren't notifications.
        assert!(!t.on_event(&ScanEvent::Osc { code: 9, data: "9;/tmp".into() }));
    }

    #[test]
    fn screen_rules_catch_a_prompt_the_title_hides() {
        let mut t = Tracker::default();
        t.on_title("◐ Curl");
        // At a permission prompt Claude Code's title says idle.
        t.on_title("✳ Curl");
        t.on_screen(" Do you want to proceed?\n ❯ 1. Yes\n   2. No\n\n Esc to cancel · Tab to amend");
        assert_eq!((t.attention().state, t.attention().kind.as_deref()), (AgentState::Blocked, Some("permission")));
        // Answered: the prompt is gone and work resumes.
        t.on_screen("⏺ Bash(curl)");
        t.on_title("◐ Curl");
        assert_eq!(t.attention().state, AgentState::Working);
        // With a hook reporting, the screen isn't needed.
        t.on_hook(AgentState::Working, None, None);
        assert!(!t.wants_screen());
    }

    #[test]
    fn output_idle_only_for_agents() {
        let mut t = Tracker::default();
        assert!(!t.on_output(10_000));
        t.output_heuristic = true;
        t.on_output(10_000);
        assert_eq!(t.attention().state, AgentState::Working);
        t.last_output = Some(Instant::now() - QUIET_AFTER * 2);
        t.tick();
        assert_eq!(t.attention().state, AgentState::Done);
    }
}

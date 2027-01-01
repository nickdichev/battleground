//! Ask an agent (⌘K → "Ask agent…"): pick an askable agent on a connected
//! fleet source, type a question, and the source's `enqueue_job` starts one
//! run of it. The reply carries the job's id; the run that carries the same
//! `job_id` opens pinned on the canvas, once, and the camera flies to it.
//! Its answer shows in the run node (`fleetviz.rs`).
//!
//! Commands are never queued: a source that is down refuses here, and the
//! typed text stays. A refusal that arrives after the palette closed never
//! opens it again (that would take the keyboard from whatever the user is
//! typing in): the text is kept as a [`Draft`], and ⌘K → "Ask agent…" fills
//! it in. A pending ask lives in the view (`Fleet::asks`), not in
//! a pane, and is forgotten after [`TTL`] or when the reply refused.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_source::{Error, Model, NodeAddr, Status};
use serde_json::json;

use super::CanvasView;
use crate::remote::clean;

/// How long the app waits for the reply to an ask.
const REPLY: Duration = Duration::from_secs(15);
/// How long a pending ask waits for its run before it is forgotten.
pub const TTL: Duration = Duration::from_secs(15 * 60);
/// The action an askable agent lists.
pub const ACTION: &str = "enqueue_job";

/// One row of the agent list: an askable agent on one source.
#[derive(Clone, Debug, PartialEq)]
pub struct AskRow {
    pub source: String,
    /// The agent's node path (`agent/o11y-triage`).
    pub path: String,
    /// Cleaned, for drawing and for the request's text.
    pub agent: String,
    pub machine: String,
    /// `<agent> · <machine>`, with the source's name added when two rows
    /// would read the same.
    pub title: String,
}

/// The askable agents of each source, as `(source name, model)` in order.
/// An agent is askable when it lists `enqueue_job`.
pub fn rows(models: &[(&str, &Model)]) -> Vec<AskRow> {
    let mut out: Vec<AskRow> = Vec::new();
    for (source, m) in models {
        for (path, a) in &m.agents {
            if !a.actions.iter().any(|x| x == ACTION) {
                continue;
            }
            let name = if a.name.is_empty() { path.strip_prefix("agent/").unwrap_or(path) } else { a.name.as_str() };
            let agent = clean(name);
            let machine = a.host.as_deref().map(clean).filter(|h| !h.is_empty()).unwrap_or_else(|| clean(source));
            out.push(AskRow { source: source.to_string(), path: path.clone(), title: format!("{agent} · {machine}"), agent, machine });
        }
    }
    out.sort_by(|a, b| (&a.agent, &a.machine).cmp(&(&b.agent, &b.machine)));
    let same: Vec<bool> = out.iter().map(|r| out.iter().filter(|o| o.title == r.title).count() > 1).collect();
    for (r, same) in out.iter_mut().zip(same) {
        if same {
            r.title = format!("{} · {}", r.title, clean(&r.source));
        }
    }
    out
}

/// The most rows of an answer that are built (64 KiB of ordinary text stays
/// far under it); past it the last row says how many lines were left out.
const ROWS: usize = 8000;

/// How many terminal cells `c` takes: 2 for East Asian wide characters and
/// emoji, 0 for combining marks, joiners and variation selectors, else 1.
/// The app has no width table of its own (the terminal gets widths from
/// libghostty cell by cell), so this is a small one for the common ranges;
/// it is only used to keep a wrapped row inside its box.
fn cells(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036F | 0x0483..=0x0489 | 0x200B..=0x200F | 0x2060..=0x2064 | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xE0100..=0xE01EF => 0,
        0x1100..=0x115F
        | 0x231A..=0x231B
        | 0x23E9..=0x23EC
        | 0x2614..=0x2615
        | 0x2705
        | 0x274C
        | 0x2B50
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1F9FF
        | 0x1FA70..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// Whether a row may end before `chars[at]`: it takes a cell, so the
/// character before keeps its marks and variation selectors. (`clean` has
/// already dropped zero-width joiners.)
fn clean_break(chars: &[char], at: usize) -> bool {
    chars.get(at).is_some_and(|c| cells(*c) > 0)
}

/// An answer as rows to draw, each at most `cols` terminal cells wide (a
/// CJK character or an emoji takes two) and at most `4 × cols` characters
/// (so a run of zero-width ones cannot make one huge row): every line
/// cleaned (the source's text is untrusted, and `clean` would drop the line
/// breaks), wrapped at a space where there is one and never inside a
/// character's marks or an emoji sequence when the row has room, and a run
/// of blank lines kept as one blank row so paragraphs stay apart. Counts
/// characters, never bytes, and reads no more than 70 000 of them (the
/// contract's 64 KiB).
pub fn answer_rows(answer: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(8);
    let most = cols * 4;
    let mut out: Vec<String> = Vec::new();
    let mut left = 0usize;
    let text: String = answer.chars().take(70_000).collect();
    for line in text.lines() {
        if out.len() >= ROWS {
            left += 1;
            continue;
        }
        let line = clean(line);
        let chars: Vec<char> = line.trim_end().chars().collect();
        if chars.is_empty() {
            if out.last().is_some_and(|l| !l.is_empty()) {
                out.push(String::new());
            }
            continue;
        }
        let mut start = 0;
        while start < chars.len() {
            // As many characters as fit in `cols` cells and `most`
            // characters (at least one).
            let mut end = start;
            let mut used = 0;
            while let Some(c) = chars.get(end) {
                let w = cells(*c);
                if end > start && (used + w > cols || end - start >= most) {
                    break;
                }
                used += w;
                end += 1;
            }
            if end < chars.len() {
                // Back to the last clean break, when the row has one.
                if let Some(e) = (start + 1..=end).rev().find(|e| clean_break(&chars, *e)) {
                    end = e;
                }
                let window = chars.get(start..end).unwrap_or_default();
                if let Some(p) = window.iter().rposition(|c| *c == ' ').filter(|p| *p > 0) {
                    end = start + p + 1;
                }
            }
            let row: String = chars.get(start..end).unwrap_or_default().iter().collect();
            out.push(row.trim_end().to_string());
            start = end;
            while chars.get(start) == Some(&' ') {
                start += 1;
            }
        }
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    if left > 0 {
        out.push(format!("… {left} more lines not shown"));
    }
    out
}

/// The wrapped rows of each open run's answer, so a frame does not wrap 64
/// KiB again. Keyed by the run's node; a row set is reused while the answer
/// text and the width are the same.
#[derive(Default)]
pub struct AnswerCache(RefCell<HashMap<NodeAddr, Wrapped>>);

/// The rows of one answer, and the hash of the text and width they are for.
type Wrapped = (u64, Arc<Vec<String>>);

impl AnswerCache {
    /// At most this many runs are cached; past it the cache starts over.
    const MAX: usize = 32;

    pub fn rows(&self, run: &NodeAddr, answer: &str, cols: usize) -> Arc<Vec<String>> {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (answer, cols).hash(&mut h);
        let key = h.finish();
        let mut map = self.0.borrow_mut();
        if let Some((_, rows)) = map.get(run).filter(|(k, _)| *k == key) {
            return rows.clone();
        }
        if map.len() >= Self::MAX {
            map.clear();
        }
        let rows = Arc::new(answer_rows(answer, cols));
        map.insert(run.clone(), (key, rows.clone()));
        rows
    }

    /// Forget the runs of a source that went away.
    pub fn forget_source(&self, source: &str) {
        self.0.borrow_mut().retain(|k, _| k.source != source);
    }

    /// The rows last drawn for `run`, if it has any.
    pub fn get(&self, run: &NodeAddr) -> Option<Arc<Vec<String>>> {
        self.0.borrow().get(run).map(|(_, r)| r.clone())
    }
}

/// The start of the client's error for an `ok` reply it could not read.
const BAD_REPLY: &str = "bad action reply";
/// Said after a question that was not sent.
const KEPT: &str = "not sent; ⌘K → Ask agent… still has your text";

/// What an error from an ask says: the status line, and whether the text
/// was certainly not sent (so it is kept as a draft). Only `Down` and the
/// source's own refusal are "not sent". A timeout, a line that went after
/// the command, and a reply that could not be read (`bad action reply`: the
/// source answered `ok`, so the job may be queued) "may have happened": the
/// text is not offered again, so it cannot be sent twice.
pub fn failure(what: &str, e: &Error) -> (String, bool) {
    let said = clean(&e.to_string());
    match e {
        Error::Down(_) => (format!("{what}: {said} ({KEPT})"), true),
        Error::Reply(r) if !r.starts_with(BAD_REPLY) => (format!("{what}: {said} ({KEPT})"), true),
        Error::Reply(_) => (format!("{what}: {said}; the source said ok, so it may have happened: nothing was kept or resent, watch the agent for its run"), false),
        Error::Timeout => (format!("{what}: no reply in {} s; it may have happened, so nothing was kept or resent: watch the agent for its run", REPLY.as_secs()), false),
        Error::MayHaveHappened(_) => (format!("{what}: {said}; nothing was kept or resent: watch the agent for its run"), false),
    }
}

/// A question that was not sent, kept for the next time "Ask agent…" opens.
/// One at most. It is dropped when that question is sent, when the user
/// clears it, when its source goes, or when its agent is not askable any more.
#[derive(Default, Debug)]
pub struct Draft(Option<(AskRow, String)>);

impl Draft {
    pub fn keep(&mut self, row: AskRow, text: &str) {
        self.0 = Some((row, text.to_string()));
    }

    /// The draft, if its agent is still among `rows` (else it is dropped).
    pub fn for_rows(&mut self, rows: &[AskRow]) -> Option<(AskRow, String)> {
        let (row, text) = self.0.as_ref()?;
        match rows.iter().find(|r| r.source == row.source && r.path == row.path) {
            Some(r) => Some((r.clone(), text.clone())),
            None => {
                self.0 = None;
                None
            }
        }
    }

    /// The user cleared `row`'s ask line: the draft goes if it is that
    /// agent's. Another agent's line never clears it.
    pub fn clear_for(&mut self, row: &AskRow) {
        self.sent(row);
    }

    /// Sent: the draft for this agent is done.
    pub fn sent(&mut self, row: &AskRow) {
        if self.0.as_ref().is_some_and(|(r, _)| r.source == row.source && r.path == row.path) {
            self.0 = None;
        }
    }

    pub fn drop_source(&mut self, source: &str) {
        if self.0.as_ref().is_some_and(|(r, _)| r.source == source) {
            self.0 = None;
        }
    }

    #[cfg(test)]
    pub fn text(&self) -> Option<&str> {
        self.0.as_ref().map(|(_, t)| t.as_str())
    }
}

/// An ask sent, waiting for its run.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingAsk {
    pub id: u64,
    pub source: String,
    pub agent: String,
    /// From the reply; none until it arrives.
    pub job_id: Option<String>,
    pub asked: Instant,
}

/// The asks waiting for their runs.
#[derive(Default, Debug)]
pub struct Asks {
    list: Vec<PendingAsk>,
    next: u64,
}

impl Asks {
    /// An ask just sent (no job id yet). Returns its id.
    pub fn start(&mut self, source: &str, agent: &str, now: Instant) -> u64 {
        self.next += 1;
        self.list.push(PendingAsk { id: self.next, source: source.into(), agent: agent.into(), job_id: None, asked: now });
        self.next
    }

    /// The reply named the job.
    pub fn accepted(&mut self, id: u64, job_id: String) {
        if let Some(a) = self.list.iter_mut().find(|a| a.id == id) {
            a.job_id = Some(job_id);
        }
    }

    /// The reply refused, or never came: forget it.
    pub fn forget(&mut self, id: u64) {
        self.list.retain(|a| a.id != id);
    }

    pub fn drop_source(&mut self, source: &str) {
        self.list.retain(|a| a.source != source);
    }

    /// Forget the asks older than [`TTL`].
    pub fn expire(&mut self, now: Instant) {
        self.list.retain(|a| now.saturating_duration_since(a.asked) < TTL);
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    #[cfg(test)]
    pub fn pending(&self) -> &[PendingAsk] {
        &self.list
    }

    /// Match the source's runs against the asks that know their job id; the
    /// matched asks are taken out and returned with the run's id. Looks at
    /// every run, so it does not matter whether the run came before the
    /// reply, or carried its `job_id` from the start or only from an update.
    pub fn take_matches(&mut self, source: &str, m: &Model) -> Vec<(PendingAsk, String)> {
        let mut found = Vec::new();
        self.list.retain(|a| {
            let Some(job) = a.job_id.as_deref().filter(|_| a.source == source) else { return true };
            match m.runs.values().find(|r| r.job_id.as_deref() == Some(job)) {
                Some(r) => {
                    found.push((a.clone(), r.id.clone()));
                    false
                }
                None => true,
            }
        });
        found
    }

    /// Put back an ask taken by [`Self::take_matches`] whose run could not
    /// be opened yet.
    fn put_back(&mut self, a: PendingAsk) {
        self.list.push(a);
    }
}

impl CanvasView {
    /// The askable agents on the sources that are on.
    pub(super) fn ask_rows(&self) -> Vec<AskRow> {
        let models: Vec<(String, std::sync::Arc<Model>)> = self.fleet.sources.iter().filter(|s| s.topic() == "fleet").map(|s| (s.name().to_string(), s.model_arc())).collect();
        let refs: Vec<(&str, &Model)> = models.iter().map(|(n, m)| (n.as_str(), &**m)).collect();
        rows(&refs)
    }

    /// The askable agent whose node is focused, if one is.
    fn focused_ask_row(&self, rows: &[AskRow]) -> Option<AskRow> {
        let id = self.focused_node?;
        let n = &self.nodes[self.node_index(id)?];
        let a = self.source_node_of(n).filter(|a| a.kind() == "agent")?;
        rows.iter().find(|r| r.source == a.source && r.path == a.path).cloned()
    }

    /// ⌘K → "Ask agent…". A focused askable agent, or the only row, goes
    /// straight to the ask line; otherwise the list opens.
    pub(super) fn open_ask_picker(&mut self) {
        let rows = self.ask_rows();
        self.palette = None;
        if rows.is_empty() {
            self.status = if self.fleet.sources.is_empty() { "No fleet source is connected: nothing to ask".into() } else { "No agent on a connected source can be asked".into() };
            return;
        }
        // A question that was not sent comes back first, with its text.
        if let Some((row, text)) = self.fleet.ask_draft.for_rows(&rows) {
            self.palette = Some(super::palette::Palette::asking_agent(row, None).with_text(&text));
            return;
        }
        self.palette = Some(match (self.focused_ask_row(&rows), rows.len()) {
            (Some(row), _) => super::palette::Palette::asking_agent(row, None),
            (None, 1) => super::palette::Palette::asking_agent(rows[0].clone(), None),
            _ => super::palette::Palette::picking_agent(rows),
        });
    }

    /// Send the question. False means nothing was sent and the typed text
    /// should stay where it is (the status says why).
    pub(super) fn send_ask(&mut self, row: &AskRow, text: &str, cx: &mut gpui::Context<Self>) -> bool {
        let text = text.trim();
        if text.is_empty() {
            self.status = format!("Type a question for {} first", row.agent);
            return false;
        }
        let Some(src) = self.fleet_source(&row.source) else {
            self.status = format!("{} is off: not sent, your text is kept", clean(&row.source));
            return false;
        };
        // Only a connected source takes a command: `Client::send` refuses
        // the rest, and that refusal would arrive after the palette closed.
        match src.status() {
            Status::Connected => {}
            s => {
                self.status = format!("{} is {}: not sent, your text is kept", clean(&row.source), clean(&s.describe()));
                return false;
            }
        }
        self.fleet.ask_draft.sent(row);
        let id = self.fleet.asks.start(&row.source, &row.agent, Instant::now());
        self.status = format!("Asking {} on {}…", row.agent, row.machine);
        let pending = src.action(&row.path, ACTION, json!({"message": text}));
        let row = row.clone();
        let typed = text.to_string();
        self.run(cx, async move { pending.within(REPLY).await }, move |v, r, cx| {
            let what = format!("{} on {}", row.agent, row.machine);
            match r {
                Ok(reply) if reply.accepted() => {
                    let said = clean(&reply.message);
                    match reply.job_id.filter(|j| !j.is_empty()) {
                        Some(job) => {
                            v.fleet.asks.accepted(id, job);
                            v.status = format!("Asked {what}: {said}");
                            // Its run may already be here.
                            v.sync_fleet();
                            v.follow_asks(&row.source, cx);
                        }
                        None => {
                            v.fleet.asks.forget(id);
                            v.status = format!("Asked {what}: {said} (no job id in the reply: its run will not open by itself)");
                        }
                    }
                }
                // The source refused: nothing was queued. The text is kept as a
                // draft; the palette is never opened from here.
                Ok(reply) => {
                    v.fleet.asks.forget(id);
                    v.status = format!("{what} {}: {} ({KEPT})", clean(&reply.status), clean(&reply.message));
                    v.fleet.ask_draft.keep(row, &typed);
                }
                Err(e) => {
                    v.fleet.asks.forget(id);
                    let (status, unsent) = failure(&what, &e);
                    v.status = status;
                    if unsent {
                        v.fleet.ask_draft.keep(row, &typed);
                    }
                }
            }
        });
        true
    }

    /// Open the runs that carry a pending ask's job id, pinned, and fly to
    /// each once. Called after the source's updates are in the model.
    pub(super) fn follow_asks(&mut self, source: &str, cx: &mut gpui::Context<Self>) {
        if self.fleet.asks.is_empty() {
            return;
        }
        let Some(m) = self.fleet_model(source) else { return };
        for (ask, run) in self.fleet.asks.take_matches(source, &m) {
            let addr = NodeAddr::new(source, &run);
            let Some(id) = self.open_run(&addr, cx) else {
                // The agent is not in the model yet: try again on the next update.
                self.fleet.asks.put_back(ask);
                continue;
            };
            if let Some(o) = self.fleet.open_runs.iter_mut().find(|o| o.node == id) {
                o.pinned = true;
            }
            self.fly_to_node(id, cx);
            self.status = format!("{}: the run of your ask opened", clean(&ask.agent));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_source::{Agent, Run};

    fn agent(name: &str, host: &str, askable: bool) -> Agent {
        Agent {
            id: format!("agent/{name}"),
            name: name.into(),
            host: Some(host.into()),
            actions: if askable { vec!["run_now".into(), ACTION.into()] } else { vec!["run_now".into()] },
            ..Agent::default()
        }
    }

    fn model(agents: &[Agent]) -> Model {
        let mut m = Model::default();
        for a in agents {
            m.upsert_agent(a.clone());
        }
        m
    }

    fn run(id: &str, job: Option<&str>) -> Run {
        Run { id: format!("run/{id}"), agent: "o11y-triage".into(), outcome: "running".into(), job_id: job.map(String::from), ..Run::default() }
    }

    #[test]
    fn only_askable_agents_get_a_row() {
        let m = model(&[agent("o11y-triage", "agents-1", true), agent("pr-review", "agents-1", false)]);
        let r = rows(&[("portal", &m)]);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].title.as_str(), r[0].path.as_str(), r[0].source.as_str()), ("o11y-triage · agents-1", "agent/o11y-triage", "portal"));
    }

    #[test]
    fn the_same_agent_on_two_sources_names_the_source() {
        let a = model(&[agent("o11y-triage", "agents-1", true)]);
        let b = model(&[agent("o11y-triage", "agents-1", true)]);
        let c = model(&[agent("o11y-triage", "agents-2", true)]);
        let two = rows(&[("portal", &a), ("staging", &b)]);
        assert_eq!(two.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["o11y-triage · agents-1 · portal", "o11y-triage · agents-1 · staging"]);
        // Different machines read differently: no source name.
        let mixed = rows(&[("portal", &a), ("other", &c)]);
        assert_eq!(mixed.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["o11y-triage · agents-1", "o11y-triage · agents-2"]);
    }

    #[test]
    fn a_missing_host_falls_back_to_the_source_and_text_is_cleaned() {
        let mut a = agent("x\u{1b}[31my", "h", true);
        a.host = None;
        let m = model(&[a]);
        let r = rows(&[("portal", &m)]);
        assert_eq!(r[0].machine, "portal");
        assert!(!r[0].title.contains('\u{1b}'));
    }

    #[test]
    fn a_source_with_no_models_offers_no_rows() {
        // A source switched off is not in the list handed in at all.
        assert!(rows(&[]).is_empty());
    }

    #[test]
    fn a_pending_ask_matches_its_job_id() {
        let mut asks = Asks::default();
        let now = Instant::now();
        let id = asks.start("portal", "o11y-triage", now);
        let mut m = Model::default();
        m.runs.insert("run/a".into(), run("a", Some("ask-1-aaaa")));
        m.runs.insert("run/b".into(), run("b", Some("ask-2-bbbb")));
        // No job id yet: nothing matches, even with the runs there.
        assert!(asks.take_matches("portal", &m).is_empty());
        asks.accepted(id, "ask-2-bbbb".into());
        // Another source's model does not match.
        assert!(asks.take_matches("staging", &m).is_empty());
        let got = asks.take_matches("portal", &m);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, "run/b");
        // Taken once: a second look finds nothing, so the camera flies once.
        assert!(asks.take_matches("portal", &m).is_empty());
        assert!(asks.is_empty());
    }

    #[test]
    fn the_job_id_may_arrive_in_an_update_after_the_run_did() {
        let mut asks = Asks::default();
        let id = asks.start("portal", "o11y-triage", Instant::now());
        asks.accepted(id, "ask-1-aaaa".into());
        let mut m = Model::default();
        m.runs.insert("run/a".into(), run("a", None));
        assert!(asks.take_matches("portal", &m).is_empty());
        m.runs.insert("run/a".into(), run("a", Some("ask-1-aaaa")));
        assert_eq!(asks.take_matches("portal", &m).len(), 1);
    }

    #[test]
    fn a_run_before_the_reply_is_found_when_the_reply_comes() {
        let mut asks = Asks::default();
        let id = asks.start("portal", "o11y-triage", Instant::now());
        let mut m = Model::default();
        m.runs.insert("run/a".into(), run("a", Some("ask-1-aaaa")));
        assert!(asks.take_matches("portal", &m).is_empty());
        asks.accepted(id, "ask-1-aaaa".into());
        assert_eq!(asks.take_matches("portal", &m).len(), 1);
    }

    #[test]
    fn a_pending_ask_expires_and_a_refusal_forgets_it() {
        let mut asks = Asks::default();
        let t0 = Instant::now();
        let old = asks.start("portal", "a", t0);
        let refused = asks.start("portal", "b", t0);
        asks.forget(refused);
        assert_eq!(asks.pending().len(), 1);
        asks.expire(t0 + TTL - Duration::from_secs(1));
        assert_eq!(asks.pending().len(), 1);
        asks.expire(t0 + TTL);
        assert!(asks.is_empty());
        // Forgetting what is gone is harmless.
        asks.forget(old);
        asks.accepted(old, "ask-1".into());
        assert!(asks.is_empty());
    }

    #[test]
    fn answer_rows_are_clean_wrapped_and_keep_paragraphs() {
        assert_eq!(answer_rows("\n\nfirst\x1b[31m line\n\n\n\nsecond\n\n", 40), ["first[31m line", "", "second"]);
        assert!(answer_rows("  \n ", 40).is_empty());
        // Wrapped at a space when there is one.
        assert_eq!(answer_rows("aaa bbb ccc ddd", 8), ["aaa bbb", "ccc ddd"]);
        // Multi-byte text is cut by characters, not bytes, and none is lost.
        let l = answer_rows(&"é".repeat(5000), 60);
        assert!(l.iter().all(|r| r.chars().count() <= 60));
        assert_eq!(l.iter().map(|r| r.chars().count()).sum::<usize>(), 5000);
    }

    #[test]
    fn a_long_answer_is_all_there_and_bounded() {
        // 64 KiB of ordinary text: every word is in the rows.
        let text: String = (0..20000).map(|i| format!("w{i} ")).collect::<String>().chars().take(65536).collect();
        let rows = answer_rows(&text, 58);
        assert!(rows.len() > 1000 && rows.len() < ROWS);
        assert_eq!(rows.join(" ").split_whitespace().count(), text.split_whitespace().count());
        // Pathological short lines are capped, and the last row says so.
        let rows = answer_rows(&"x\n".repeat(30000), 58);
        assert_eq!(rows.len(), ROWS + 1);
        assert!(rows.last().unwrap().contains("more lines not shown"));
    }

    #[test]
    fn wide_characters_are_wrapped_by_cells() {
        let cjk = "漢字".repeat(60);
        let rows = answer_rows(&cjk, 58);
        assert!(rows.len() > 1);
        assert!(rows.iter().all(|r| r.chars().map(cells).sum::<usize>() <= 58), "{rows:?}");
        assert_eq!(rows.concat(), cjk);
        let emoji = "🎉".repeat(100);
        let rows = answer_rows(&emoji, 58);
        assert!(rows.iter().all(|r| r.chars().map(cells).sum::<usize>() <= 58));
        assert_eq!(rows.concat(), emoji);
        // Combining marks and joiners take no cell; ASCII is as before.
        assert_eq!(cells('e') + cells('\u{301}'), 1);
        assert_eq!(answer_rows(&"a".repeat(120), 58).iter().map(|r| r.len()).collect::<Vec<_>>(), [58, 58, 4]);
    }

    /// Every row fits `cols` cells and `4 × cols` characters.
    fn bounded(rows: &[String], cols: usize) {
        for r in rows {
            assert!(r.chars().count() <= cols * 4, "a row of {} characters", r.chars().count());
            assert!(r.chars().map(cells).sum::<usize>() <= cols);
        }
    }

    #[test]
    fn zero_width_characters_cannot_make_a_huge_row() {
        // 64 KiB of each: rows of at most 4 × 58 characters, none lost.
        for z in ['\u{301}', '\u{FE0F}', '\u{2060}', '\u{20E3}'] {
            let text: String = std::iter::once('e').chain(std::iter::repeat_n(z, 65536 / z.len_utf8())).collect();
            let rows = answer_rows(&text, 58);
            bounded(&rows, 58);
            assert!(rows.len() >= text.chars().count() / (4 * 58), "{z:?}: {} rows", rows.len());
            assert_eq!(rows.concat(), text, "{z:?}");
        }
        // 70 000 of them (past 64 KiB of the 2-byte ones): still bounded.
        let rows = answer_rows(&"\u{301}".repeat(70_000), 58);
        bounded(&rows, 58);
        assert_eq!(rows.concat().chars().count(), 70_000);
    }

    #[test]
    fn marks_and_emoji_sequences_stay_whole_in_mixed_text() {
        // Ordinary text with marks (e + U+0301, two marks on a), a keycap
        // and a VS16 emoji: every row starts with a character of its own.
        let unit = "cafe\u{301} a\u{301}\u{308}b 1\u{FE0F}\u{20E3} ❤\u{FE0F} ok ";
        let text = unit.repeat(400);
        let rows = answer_rows(&text, 58);
        bounded(&rows, 58);
        assert!(rows.iter().all(|r| r.chars().next().is_some_and(|c| cells(c) > 0)), "{rows:?}");
        assert_eq!(rows.join(" ").split_whitespace().collect::<Vec<_>>(), text.split_whitespace().collect::<Vec<_>>());
        // No spaces: the same, broken by cells.
        let text = "漢e\u{301}\u{301}1\u{FE0F}\u{20E3}".repeat(300);
        let rows = answer_rows(&text, 58);
        bounded(&rows, 58);
        assert!(rows.iter().all(|r| r.chars().next().is_some_and(|c| cells(c) > 0)), "{rows:?}");
        assert_eq!(rows.concat(), text);
        // Heavy marks reach the character bound first: the row ends before
        // a whole character, not inside its marks.
        let text = format!("a{}", "\u{301}".repeat(10)).repeat(100);
        let rows = answer_rows(&text, 58);
        bounded(&rows, 58);
        assert!(rows.len() > 1 && rows.iter().all(|r| r.starts_with('a') && r.chars().count() % 11 == 0), "{rows:?}");
        assert_eq!(rows.concat(), text);
        // A long run of zero-width characters inside ordinary text: the
        // text around it is all there and every row is bounded.
        let text = format!("before {} after words here", "\u{301}".repeat(20_000));
        let rows = answer_rows(&text, 58);
        bounded(&rows, 58);
        assert_eq!(rows.concat().replace(' ', ""), text.replace(' ', ""));
    }

    #[test]
    fn the_rows_are_cached_until_the_answer_changes() {
        let cache = AnswerCache::default();
        let run = NodeAddr::new("portal", "run/a");
        let a = cache.rows(&run, "one two three", 58);
        assert!(Arc::ptr_eq(&a, &cache.rows(&run, "one two three", 58)));
        assert!(Arc::ptr_eq(&a, &cache.get(&run).unwrap()));
        let b = cache.rows(&run, "one two three four", 58);
        assert!(!Arc::ptr_eq(&a, &b));
        assert_eq!(*b, ["one two three four"]);
        cache.forget_source("portal");
        assert!(cache.get(&run).is_none());
    }

    fn row(path: &str) -> AskRow {
        AskRow { source: "portal".into(), path: path.into(), agent: "a".into(), machine: "m".into(), title: "a · m".into() }
    }

    #[test]
    fn only_a_refusal_or_a_dead_line_keeps_the_text() {
        let keeps = |e: Error| failure("a on m", &e);
        let (s, unsent) = keeps(Error::Down("gone".into()));
        assert!(unsent && s.contains("not sent") && s.contains("⌘K → Ask agent…"), "{s}");
        assert!(keeps(Error::Reply("not allowed".into())).1);
        // The source said ok and its reply could not be read: it may be queued.
        let (s, unsent) = keeps(Error::Reply("bad action reply: invalid type: integer `7`, expected a string".into()));
        assert!(!unsent && s.contains("may have happened") && !s.contains("your text"), "{s}");
        assert!(!keeps(Error::Timeout).1);
        assert!(!keeps(Error::MayHaveHappened("eof".into())).1);
    }

    #[test]
    fn a_draft_comes_back_for_its_agent_and_goes_when_sent_cleared_or_dropped() {
        let mut d = Draft::default();
        d.keep(row("agent/x"), "why?");
        assert!(d.for_rows(&[row("agent/y")]).is_none(), "an agent that is gone drops it");
        assert!(d.text().is_none());
        d.keep(row("agent/x"), "why?");
        let (r, t) = d.for_rows(&[row("agent/y"), row("agent/x")]).unwrap();
        assert_eq!((r.path.as_str(), t.as_str()), ("agent/x", "why?"));
        // Reading does not spend it: it stays until sent or cleared.
        assert_eq!(d.text(), Some("why?"));
        d.sent(&row("agent/y"));
        assert!(d.text().is_some());
        d.sent(&row("agent/x"));
        assert!(d.text().is_none());
        d.keep(row("agent/x"), "again");
        d.clear_for(&row("agent/y"));
        assert_eq!(d.text(), Some("again"), "another agent's line keeps it");
        d.clear_for(&row("agent/x"));
        assert!(d.text().is_none());
        d.keep(row("agent/x"), "again");
        d.drop_source("staging");
        assert!(d.text().is_some());
        d.drop_source("portal");
        assert!(d.text().is_none());
    }

    #[test]
    fn a_source_going_away_drops_its_asks() {
        let mut asks = Asks::default();
        asks.start("portal", "a", Instant::now());
        asks.start("staging", "a", Instant::now());
        asks.drop_source("portal");
        assert_eq!(asks.pending().iter().map(|a| a.source.as_str()).collect::<Vec<_>>(), ["staging"]);
    }
}

//! Ask an agent (⌘K → "Ask agent…"): pick an askable agent on a connected
//! fleet source, type a question, and the source's `enqueue_job` starts one
//! run of it. The reply carries the job's id; the run that carries the same
//! `job_id` opens pinned on the canvas, once, and the camera flies to it.
//! Its answer shows in the run node (`fleetviz.rs`).
//!
//! Commands are never queued: a source that is down refuses here, and the
//! typed text stays. A pending ask lives in the view (`Fleet::asks`), not in
//! a pane, and is forgotten after [`TTL`] or when the reply refused.

use std::time::{Duration, Instant};

use battleground_source::{Model, NodeAddr, Status};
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

/// An answer as rows to draw, each at most `cols` characters: every line
/// cleaned (the source's text is untrusted, and `clean` would drop the line
/// breaks), wrapped at a space where there is one, and a run of blank lines
/// kept as one blank row so paragraphs stay apart. Counts characters, never
/// bytes, and reads no more than 70 000 of them (the contract's 64 KiB).
pub fn answer_rows(answer: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(8);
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
            let mut end = (start + cols).min(chars.len());
            if end < chars.len() {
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
                // The source refused: nothing was queued, so the text comes back.
                Ok(reply) => {
                    v.fleet.asks.forget(id);
                    v.status = format!("{what} {}: {} (not sent, your text is kept)", clean(&reply.status), clean(&reply.message));
                    v.reopen_ask(&row, &typed);
                }
                // It may have been queued: the text is not offered again, so
                // it cannot be sent twice. The run will not open by itself.
                Err(battleground_source::Error::Timeout) => {
                    v.fleet.asks.forget(id);
                    v.status = format!("{what}: no reply in {} s; it may have happened, so nothing was kept or resent: watch the agent for its run", REPLY.as_secs());
                }
                Err(e @ battleground_source::Error::MayHaveHappened(_)) => {
                    v.fleet.asks.forget(id);
                    v.status = format!("{what}: {}; nothing was kept or resent: watch the agent for its run", clean(&e.to_string()));
                }
                // Nothing was sent (down, or the source answered with an error).
                Err(e) => {
                    v.fleet.asks.forget(id);
                    v.status = format!("{what}: {} (not sent, your text is kept)", clean(&e.to_string()));
                    v.reopen_ask(&row, &typed);
                }
            }
        });
        true
    }

    /// Put the ask line back with its text, after a reply that says nothing
    /// was sent. Leaves whatever the user has open meanwhile alone.
    fn reopen_ask(&mut self, row: &AskRow, text: &str) {
        if self.palette.is_none() {
            self.palette = Some(super::palette::Palette::asking_agent(row.clone(), None).with_text(text));
        }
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
    fn a_source_going_away_drops_its_asks() {
        let mut asks = Asks::default();
        asks.start("portal", "a", Instant::now());
        asks.start("staging", "a", Instant::now());
        asks.drop_source("portal");
        assert_eq!(asks.pending().iter().map(|a| a.source.as_str()).collect::<Vec<_>>(), ["staging"]);
    }
}

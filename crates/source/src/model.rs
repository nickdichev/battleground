//! The records a source sends (Fleet Channel protocol v1) and the model a
//! client keeps from them.
//!
//! Every record is typed for the fields Battleground uses and carries every
//! other field through `extra`, so a newer source's fields survive into
//! `--json` output and the app. Lists are parsed record by record: one bad
//! record is dropped (and counted, see [`Model::parse_note`]), never the whole
//! snapshot.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::deploys::{Deployment, FINISHED_KEPT, Promotion, Request, Target};
use crate::signoz::{Alert, RECOVERED_KEPT};

/// Unknown fields, kept as they came.
pub type Extra = Map<String, Value>;

/// Events kept per run (newest last).
pub const EVENTS_PER_RUN: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub protocol: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_calendar: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LastRun {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `Agent`: a declared agent. `id` is `agent/<name>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Trigger>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// A number in v1; kept as JSON so another shape doesn't drop the agent.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub slots: Value,
    #[serde(default)]
    pub riglets: Vec<Value>,
    #[serde(default)]
    pub outputs: Vec<Value>,
    #[serde(default)]
    pub live_runs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<LastRun>,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Live {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Cumulative tokens so far (the console's `live.tokens`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A run's `attention`: set by the source for `failed` and `interrupted`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AttentionInfo {
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub text: String,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `Run`: one run of an agent. `id` is `run/<run_id>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default)]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub subjects: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<Live>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionInfo>,
    /// The job this run serves: an ask's `ActionReply::job_id`. A running
    /// run may already carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// What started the run (`timer`, `webhook`, `operator`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_kind: Option<String>,
    /// The agent's answer to an ask. Text from another machine: clean it
    /// before printing or drawing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The source cut the answer short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_truncated: Option<bool>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Run {
    /// The run is still going (`outcome == "running"`, or no outcome yet).
    pub fn is_running(&self) -> bool {
        self.outcome.is_empty() || self.outcome == "running"
    }

    /// The agent's node path, `agent/<name>`.
    pub fn agent_path(&self) -> String {
        format!("agent/{}", self.agent)
    }

    pub fn started(&self) -> f64 {
        self.started_at.as_ref().and_then(Number::as_f64).unwrap_or(0.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tokens {
    #[serde(default, rename = "in")]
    pub input: u64,
    #[serde(default)]
    pub out: u64,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `Event`: a step of a run (`init`, `turn`, `tool`, `tool_done`, `result`,
/// `error`). Never message text, tool input or output.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Number>,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    #[serde(default)]
    pub summary: String,
    /// `result`/`error`: the SDK's subtype (`success`, `error_max_turns`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
    /// `tool_done`, `result`: whether it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Event {
    pub fn at(&self) -> Option<f64> {
        self.at.as_ref().and_then(Number::as_f64)
    }
}

/// One row of the `history` reply: a run, without its live state. Live
/// `run` pushes and the snapshot's runs are kept here too, so an agent's
/// history is one list whichever way a run arrived.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryRun {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Number>,
    /// Not in the `history` reply (v1); known for runs that came as `Run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl HistoryRun {
    pub fn from_run(r: &Run) -> HistoryRun {
        HistoryRun {
            run_id: if r.run_id.is_empty() { r.id.trim_start_matches("run/").to_string() } else { r.run_id.clone() },
            agent: r.agent.clone(),
            outcome: r.outcome.clone(),
            started_at: r.started_at.clone(),
            ended_at: r.ended_at.clone(),
            deadline_at: r.deadline_at.clone(),
            turns: r.turns.or(r.live.as_ref().and_then(|l| l.turn)),
            cost_usd: r.cost_usd.or(r.live.as_ref().and_then(|l| l.cost_usd)),
            failure_reason: r.failure_reason.clone(),
            extra: Extra::new(),
        }
    }

    /// `run/<run_id>`.
    pub fn path(&self) -> String {
        run_path(&self.run_id)
    }

    pub fn is_running(&self) -> bool {
        self.outcome.is_empty() || self.outcome == "running"
    }

    pub fn started(&self) -> f64 {
        self.started_at.as_ref().and_then(Number::as_f64).unwrap_or(0.0)
    }

    pub fn ended(&self) -> Option<f64> {
        self.ended_at.as_ref().and_then(Number::as_f64)
    }
}

/// Where the `history` request stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum HistoryState {
    #[default]
    Unasked,
    Asked,
    Loaded {
        since: f64,
        until: f64,
        truncated: bool,
    },
    /// The source refused or doesn't know `history`: the history is the
    /// snapshot's runs and what was pushed since.
    Unsupported(String),
}

/// A run's trace folded from its events: counts that keep going after the
/// event list (bounded) drops old events.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trace {
    pub events: u64,
    pub turns: u64,
    pub tools: u64,
    pub tool_errors: u64,
    /// Cumulative (the digest's `tokens` and `cost_usd` are running totals).
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub cost_usd: Option<f64>,
    pub first_at: Option<f64>,
    pub last_at: Option<f64>,
    /// The tool running now (a `tool` not yet followed by its `tool_done`).
    pub tool: Option<String>,
    /// The `result`/`error` event's summary, once there is one.
    pub result: Option<String>,
    /// When it was last changed (`Model::touch` order): eviction takes the
    /// least recently touched.
    pub touched: u64,
    /// Its backlog was asked for (`run:<id>`: a run node shows it): evicted
    /// only after every other.
    pub kept: bool,
}

impl Trace {
    pub fn fold(&mut self, e: &Event) {
        self.events += 1;
        if let Some(t) = e.turn {
            self.turns = self.turns.max(t);
        }
        if let Some(at) = e.at() {
            self.first_at = Some(self.first_at.map_or(at, |f| f.min(at)));
            self.last_at = Some(self.last_at.map_or(at, |l| l.max(at)));
        }
        if let Some(t) = &e.tokens {
            self.tokens_in = self.tokens_in.max(t.input);
            self.tokens_out = self.tokens_out.max(t.out);
        }
        if let Some(c) = e.cost_usd {
            self.cost_usd = Some(self.cost_usd.map_or(c, |x| x.max(c)));
        }
        match e.kind.as_str() {
            "tool" => {
                self.tools += 1;
                self.tool = e.tool.clone().or_else(|| Some(e.summary.clone()));
            }
            "tool_done" => {
                if e.is_error == Some(true) {
                    self.tool_errors += 1;
                }
                self.tool = None;
            }
            "result" | "error" => {
                self.tool = None;
                self.result = Some(if e.summary.is_empty() { e.subtype.clone().unwrap_or_else(|| e.kind.clone()) } else { e.summary.clone() });
            }
            "turn" => {
                self.tool = None;
                if e.turn.is_none() {
                    self.turns += 1;
                }
            }
            _ => {}
        }
    }

    /// The counts only (what two traces of the same events share).
    pub fn counts(&self) -> (u64, u64, u64, u64, u64, u64) {
        (self.events, self.turns, self.tools, self.tool_errors, self.tokens_in, self.tokens_out)
    }

    pub fn of(events: &[&Event]) -> Trace {
        let mut t = Trace::default();
        for e in events {
            t.fold(e);
        }
        t
    }
}

/// Runs whose events and trace are kept; past it, the finished run whose
/// last event is oldest loses them (a run node fetches them again).
pub const TRACED_RUNS: usize = 256;

/// `Spawn`: a terminal an action asks Battleground to open.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Spawn {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(flatten)]
    pub extra: Extra,
}

/// An action's `result`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ActionReply {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawn: Option<Spawn>,
    /// `enqueue_job` on an askable agent: the job's id, to find its run by
    /// (`Run::job_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl ActionReply {
    pub fn accepted(&self) -> bool {
        self.status == "accepted"
    }
}

/// One of an [`Item`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemOption {
    #[serde(default)]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub recommended: bool,
    #[serde(flatten)]
    pub extra: Extra,
}

/// An item's link: `href` only for an `http(s)` URL the source vouches for;
/// anything else is shown as text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemLink {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A send-back question from the owner, or an asking agent's reply.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemMessage {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// How an item was decided.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ItemAnswer {
    #[serde(default)]
    pub form: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `Item`: a decision an agent filed into a person's queue (agent-desk's
/// Desk source protocol v1). `id` is `item/<item_id>`. All its text is the
/// agent's: shown as text, never acted on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    #[serde(default)]
    pub item_id: String,
    #[serde(default)]
    pub title: String,
    /// `open`, `sent_back`; terminal: `answered`, `expired`, `withdrawn`, `closed`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub queue_owner: String,
    #[serde(default)]
    pub acting_for: String,
    #[serde(default)]
    pub filer: String,
    #[serde(default)]
    pub origin: String,
    /// `low`, `normal`, `urgent`.
    #[serde(default)]
    pub urgency: String,
    #[serde(default)]
    pub blocks_orchestrator: bool,
    /// Unix seconds, while open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<Number>,
    /// While sent back: the paused deadline's time left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_remaining_s: Option<Number>,
    #[serde(default)]
    pub question: String,
    #[serde(default)]
    pub options: Vec<ItemOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    #[serde(default)]
    pub recommendation_reason: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub blocks: String,
    #[serde(default)]
    pub keeps_running: String,
    #[serde(default)]
    pub links: Vec<ItemLink>,
    #[serde(default)]
    pub askers: Vec<Value>,
    #[serde(default)]
    pub messages: Vec<ItemMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<ItemAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<Number>,
    /// What the connected actor may do now: `answer` (the queue owner),
    /// `reply`/`enqueue_job` (an asking agent, sent back), `withdraw` (the filer).
    #[serde(default)]
    pub actions: Vec<String>,
    /// Set on an open or sent-back item that is urgent, blocks an
    /// orchestrator or has a deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionInfo>,
    /// `decision` (options, an answer), `fyi` (a note to read) or `reminder`
    /// (one the owner set). A source from before agent-desk's attention
    /// queue sends none: a decision. FYIs and reminders have no options, no
    /// recommendation and no deadline; `question` holds the note.
    #[serde(default = "decision_kind")]
    pub kind: String,
    /// Unix seconds: snoozed (out of the owner's queue) until then. Sent
    /// only while snoozed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_until: Option<Number>,
    /// Unix seconds: when the owner last pushed it back (snoozed it, or
    /// moved it to the end of the queue).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_at: Option<Number>,
    /// The item's page on the agent-desk web app. Older sources send none:
    /// see [`Item::page_url`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

fn decision_kind() -> String {
    "decision".into()
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// `http(s)://…`, any case.
fn is_web_url(u: &str) -> bool {
    u.split_once("://").is_some_and(|(s, rest)| (s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https")) && !rest.is_empty())
}

/// The web app's page for item `id`, from the Desk socket's URL:
/// `ws(s)://HOST[:port]/…` → `http(s)://HOST[:port]/items/<id>`. `None`
/// for a URL that is not a websocket one (a command source) or an id that
/// is not a plain word.
pub fn item_page_from_socket(socket_url: &str, id: &str) -> Option<String> {
    let (scheme, rest) = socket_url.split_once("://")?;
    let web = match scheme.to_ascii_lowercase().as_str() {
        "ws" | "http" => "http",
        "wss" | "https" => "https",
        _ => return None,
    };
    // The authority: up to the path, the query or the fragment; no login part.
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) {
        return None;
    }
    Some(format!("{web}://{host}/items/{id}"))
}

impl Item {
    /// Still waiting on someone: `open` or `sent_back`.
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "open" | "sent_back")
    }

    /// A decision: it has options and takes every answer form. An empty
    /// kind (a record built in code) is one too.
    pub fn is_decision(&self) -> bool {
        self.kind.is_empty() || self.kind == "decision"
    }

    /// Snoozed now: `deferred_until` is still ahead.
    pub fn snoozed(&self) -> bool {
        self.snoozed_at(now_secs())
    }

    /// Snoozed at `now` (unix seconds).
    pub fn snoozed_at(&self, now: f64) -> bool {
        self.deferred_until().is_some_and(|t| t > now)
    }

    pub fn deferred_until(&self) -> Option<f64> {
        self.deferred_until.as_ref().and_then(Number::as_f64)
    }

    pub fn deferred_at(&self) -> Option<f64> {
        self.deferred_at.as_ref().and_then(Number::as_f64)
    }

    /// In the owner's queue now, and this actor is the owner: open, the
    /// `answer` action listed, not snoozed. Any kind: an FYI or a reminder
    /// wants a look on its page.
    pub fn wants_owner(&self) -> bool {
        self.state == "open" && self.has_action("answer") && !self.snoozed()
    }

    /// A decision waiting on the queue owner's answer now, and this actor
    /// may answer it. Not while snoozed, and never an FYI or a reminder:
    /// they want a look on their page, not an answer ([`Item::wants_owner`]).
    pub fn needs_answer(&self) -> bool {
        self.is_decision() && self.wants_owner()
    }

    /// The `answer` forms this actor may send now: every one on an open
    /// decision; only `close_stale` and `decide_yourself` on a sent-back
    /// item, an FYI or a reminder (agent-desk refuses the rest there).
    pub fn answer_forms(&self) -> &'static [&'static str] {
        const ALL: &[&str] = &["accept_recommendation", "choose_option", "own_words", "send_back", "close_stale", "decide_yourself"];
        const CLOSE: &[&str] = &["close_stale", "decide_yourself"];
        if !self.is_active() || !self.has_action("answer") {
            &[]
        } else if self.state == "open" && self.is_decision() {
            ALL
        } else {
            CLOSE
        }
    }

    /// The item's web page: its `url` when it is an `http(s)` one, else
    /// derived from the Desk socket's URL ([`item_page_from_socket`]) with
    /// `item_id`, or the id in `id` (`item/<id>`).
    pub fn page_url(&self, socket_url: Option<&str>) -> Option<String> {
        if let Some(u) = self.url.as_deref().map(str::trim).filter(|u| is_web_url(u)) {
            return Some(u.to_string());
        }
        let id = if self.item_id.is_empty() { self.id.strip_prefix("item/").unwrap_or(&self.id) } else { self.item_id.as_str() };
        item_page_from_socket(socket_url?, id)
    }

    pub fn has_action(&self, a: &str) -> bool {
        self.actions.iter().any(|x| x == a)
    }

    pub fn created(&self) -> f64 {
        self.created_at.as_ref().and_then(Number::as_f64).unwrap_or(0.0)
    }

    pub fn deadline(&self) -> Option<f64> {
        self.deadline.as_ref().and_then(Number::as_f64)
    }

    /// The option the agent recommends.
    pub fn recommended_option(&self) -> Option<&ItemOption> {
        self.options.iter().find(|o| o.recommended).or_else(|| self.recommended.as_deref().and_then(|r| self.options.iter().find(|o| o.label == r)))
    }

    /// 0 urgent, 1 normal, 2 low (and anything else).
    pub fn urgency_rank(&self) -> u8 {
        match self.urgency.as_str() {
            "urgent" => 0,
            "normal" => 1,
            _ => 2,
        }
    }
}

/// Decided items kept (for `bgr wait` and a card's last word); past it the
/// oldest go.
pub const DECIDED_ITEMS: usize = 100;

/// The item node path for a raw item id.
pub fn item_path(item_id: &str) -> String {
    if item_id.starts_with("item/") { item_id.to_string() } else { format!("item/{item_id}") }
}

/// Everything a client knows about one source: the last snapshot plus the
/// changes since.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub source: SourceInfo,
    /// By `id` (`agent/<name>`).
    pub agents: BTreeMap<String, Agent>,
    /// By `id` (`run/<run_id>`).
    pub runs: BTreeMap<String, Run>,
    /// By run `id`, newest last, at most [`EVENTS_PER_RUN`].
    pub events: BTreeMap<String, VecDeque<Event>>,
    /// Records that didn't parse (in a snapshot or a push), counted while the
    /// client lives: a rejoin adds to it. See [`Model::parse_note`].
    pub parse_failures: usize,
    /// Why the latest one failed: `<list>: <serde's message>`, cut short.
    /// Untrusted text: clean it before printing or drawing.
    pub last_parse_error: Option<String>,
    /// Every run known, by path: the `history` reply, the snapshot's runs
    /// and live `run` pushes (a week; see [`Model::prune_history`]).
    pub history: BTreeMap<String, HistoryRun>,
    pub history_state: HistoryState,
    /// By run path: the trace folded from its events.
    pub traces: BTreeMap<String, Trace>,
    /// A counter for [`Trace::touched`].
    pub touches: u64,
    /// By `id` (`item/<id>`): a Desk source's items. The snapshot lists the
    /// active ones; an `item` push that makes one terminal keeps it here
    /// (at most [`DECIDED_ITEMS`] of those), so a wait sees how it ended.
    pub items: BTreeMap<String, Item>,
    /// A Deploys source's (topic `deploys`) records, by `id`: every
    /// registered target, and deployments, promotions and requests. Final
    /// ones a push brought stay (at most [`FINISHED_KEPT`] of each kind),
    /// so a wait sees how one ended.
    pub targets: BTreeMap<String, Target>,
    pub deployments: BTreeMap<String, Deployment>,
    pub promotions: BTreeMap<String, Promotion>,
    pub requests: BTreeMap<String, Request>,
    /// A Deploys source's restore fence: while it holds, nothing is sent,
    /// admitted or approved (the source enforces it; controls show it).
    pub fenced: bool,
    /// By `id` (`alert/<rule id>`): a SigNoz source's (topic `signoz`)
    /// alerts. The snapshot lists the active ones; an `alert` push that ends
    /// one keeps it here (at most [`RECOVERED_KEPT`]), so a wait sees it end.
    pub alerts: BTreeMap<String, Alert>,
}

/// Drop the oldest of `map`'s finished records past [`FINISHED_KEPT`].
fn prune_finished<T>(map: &mut BTreeMap<String, T>, finished: impl Fn(&T) -> bool, at: impl Fn(&T) -> f64) {
    prune_kept(map, FINISHED_KEPT, finished, at);
}

/// Drop the oldest of `map`'s finished records past `keep`.
fn prune_kept<T>(map: &mut BTreeMap<String, T>, keep: usize, finished: impl Fn(&T) -> bool, at: impl Fn(&T) -> f64) {
    let mut done: Vec<(f64, String)> = map.iter().filter(|(_, v)| finished(v)).map(|(k, v)| (at(v), k.clone())).collect();
    if done.len() > keep {
        done.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let extra = done.len() - keep;
        for (_, k) in done.into_iter().take(extra) {
            map.remove(&k);
        }
    }
}

/// The run node path for a raw run id.
pub fn run_path(run_id: &str) -> String {
    if run_id.starts_with("run/") { run_id.to_string() } else { format!("run/{run_id}") }
}

/// How long the kept error text may be, in characters.
const PARSE_ERROR_CHARS: usize = 200;

/// Records that failed to parse while one list or snapshot was read.
#[derive(Default)]
struct Failures {
    count: usize,
    last: Option<String>,
}

impl Failures {
    fn note(&mut self, what: &str, e: &dyn std::fmt::Display) {
        self.count += 1;
        self.last = Some(format!("{what}: {e}").chars().take(PARSE_ERROR_CHARS).collect());
    }
}

fn parse_list<T: for<'de> Deserialize<'de>>(v: Option<&Value>, what: &str, failed: &mut Failures) -> Vec<T> {
    let Some(Value::Array(items)) = v else { return Vec::new() };
    items
        .iter()
        .filter_map(|i| match serde_json::from_value(i.clone()) {
            Ok(t) => Some(t),
            Err(e) => {
                failed.note(what, &e);
                None
            }
        })
        .collect()
}

impl Model {
    fn add_failures(&mut self, f: Failures) {
        if f.count > 0 {
            self.parse_failures = self.parse_failures.saturating_add(f.count);
            self.last_parse_error = f.last;
        }
    }

    /// A pushed record that didn't parse: counted, its reason kept.
    pub fn note_parse_failure(&mut self, what: &str, e: &dyn std::fmt::Display) {
        let mut f = Failures::default();
        f.note(what, e);
        self.add_failures(f);
    }

    /// One line for a status display when records were dropped (`None` when
    /// none was): the count and the last reason. Untrusted: clean it.
    pub fn parse_note(&self) -> Option<String> {
        if self.parse_failures == 0 {
            return None;
        }
        let n = self.parse_failures;
        let last = self.last_parse_error.as_deref().map(|e| format!(", last: {e}")).unwrap_or_default();
        Some(format!("{n} record{} didn't parse{last}", if n == 1 { "" } else { "s" }))
    }

    /// From a `fleet` join reply: `{"source", "agents", "runs"}`.
    pub fn from_snapshot(v: &Value) -> Model {
        let mut m = Model { source: serde_json::from_value(v.get("source").cloned().unwrap_or_default()).unwrap_or_default(), ..Model::default() };
        let mut failed = Failures::default();
        for a in parse_list::<Agent>(v.get("agents"), "agents", &mut failed) {
            m.agents.insert(a.id.clone(), a);
        }
        for r in parse_list::<Run>(v.get("runs"), "runs", &mut failed) {
            m.history.insert(r.id.clone(), HistoryRun::from_run(&r));
            m.runs.insert(r.id.clone(), r);
        }
        for i in parse_list::<Item>(v.get("items"), "items", &mut failed) {
            m.items.insert(i.id.clone(), i);
        }
        for t in parse_list::<Target>(v.get("targets"), "targets", &mut failed) {
            m.targets.insert(t.id.clone(), t);
        }
        for d in parse_list::<Deployment>(v.get("deployments"), "deployments", &mut failed) {
            m.deployments.insert(d.id.clone(), d);
        }
        for p in parse_list::<Promotion>(v.get("promotions"), "promotions", &mut failed) {
            m.promotions.insert(p.id.clone(), p);
        }
        for r in parse_list::<Request>(v.get("requests"), "requests", &mut failed) {
            m.requests.insert(r.id.clone(), r);
        }
        for a in parse_list::<Alert>(v.get("alerts"), "alerts", &mut failed) {
            m.alerts.insert(a.id.clone(), a);
        }
        m.fenced = v.get("fenced").and_then(Value::as_bool).unwrap_or(false);
        m.parse_failures = failed.count;
        m.last_parse_error = failed.last;
        m
    }

    /// After a rejoin: keep what the old model learnt that a snapshot
    /// doesn't carry (the history, traces and events), under the new
    /// snapshot's runs.
    pub fn carry_over(&mut self, old: Model) {
        // Failures add up over the client's life; the newest reason stays.
        self.parse_failures = self.parse_failures.saturating_add(old.parse_failures);
        if self.last_parse_error.is_none() {
            self.last_parse_error = old.last_parse_error;
        }
        // A run the old model saw running that the new snapshot doesn't list
        // is gone (removed, or ended unseen): its row goes; the history reply,
        // if the source has one, brings it back as it ended.
        for (k, h) in old.history {
            if h.is_running() && !self.runs.contains_key(&k) {
                continue;
            }
            self.history.entry(k).or_insert(h);
        }
        self.history_state = old.history_state;
        for (k, ev) in old.events {
            self.events.entry(k).or_insert(ev);
        }
        for (k, t) in old.traces {
            self.traces.entry(k).or_insert(t);
        }
        // Decided items stay (a wait across a reconnect still sees how one
        // ended); an active one the new snapshot lacks ended unseen: it goes.
        for (k, i) in old.items {
            if !i.is_active() {
                self.items.entry(k).or_insert(i);
            }
        }
        // Likewise finished deploy records; an unfinished one the new
        // snapshot lacks finished unseen (or fell off its page): it goes.
        for (k, d) in old.deployments {
            if d.is_final() {
                self.deployments.entry(k).or_insert(d);
            }
        }
        for (k, p) in old.promotions {
            if !p.is_active() {
                self.promotions.entry(k).or_insert(p);
            }
        }
        for (k, r) in old.requests {
            if r.is_decided() {
                self.requests.entry(k).or_insert(r);
            }
        }
        // Recovered alerts stay; an active one the new snapshot lacks
        // recovered unseen: it goes, and a wait on it counts that as over.
        for (k, a) in old.alerts {
            if !a.is_active() {
                self.alerts.entry(k).or_insert(a);
            }
        }
    }

    /// The `history` reply: `{since, until, runs, truncated?}`. A run held
    /// as a full record (snapshot, push) wins over its history row; a
    /// finished row is not replaced by a running one. Returns how many rows
    /// were read.
    pub fn merge_history(&mut self, v: &Value) -> usize {
        let mut failed = Failures::default();
        let rows = parse_list::<HistoryRun>(v.get("runs"), "history", &mut failed);
        self.add_failures(failed);
        let n = rows.len();
        // A row we hold as running, neither a live record nor in the reply,
        // has ended or gone without us hearing: drop it.
        let listed: std::collections::BTreeSet<String> = rows.iter().map(HistoryRun::path).collect();
        let runs = &self.runs;
        self.history.retain(|k, h| !h.is_running() || runs.contains_key(k) || listed.contains(k));
        for h in rows.into_iter().filter(|h| !h.run_id.is_empty()) {
            let path = h.path();
            if self.runs.contains_key(&path) {
                continue;
            }
            match self.history.get(&path) {
                Some(cur) if !cur.is_running() && h.is_running() => {}
                _ => {
                    self.history.insert(path, h);
                }
            }
        }
        let f = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        self.history_state = HistoryState::Loaded { since: f("since"), until: f("until"), truncated: v.get("truncated").and_then(Value::as_bool).unwrap_or(false) };
        n
    }

    /// Drop history rows that started before `before` (unix seconds),
    /// except runs still going. Finished runs go by the same rule (and their
    /// events and trace with them), so `runs` stays bounded too. A run is kept
    /// when it is live, started since `before`, ended since `before` (a long
    /// run that just finished: a wait on it must see it end), or is the newest
    /// finished run of its agent (the agent's attention and its latest run
    /// read it).
    pub fn prune_history(&mut self, before: f64) {
        self.history.retain(|_, h| h.is_running() || h.started() >= before);
        for k in self.prunable_runs(before) {
            self.runs.remove(&k);
            self.traces.remove(&k);
            self.events.remove(&k);
        }
    }

    /// The finished runs [`Model::prune_history`] would drop: past the cut,
    /// not an agent's newest, and without a kept trace (a `run:<id>` join
    /// just fetched it; bounded by [`TRACED_RUNS`]).
    pub fn prunable_runs(&self, before: f64) -> Vec<String> {
        let mut newest: BTreeMap<&str, (f64, &str)> = BTreeMap::new();
        for r in self.runs.values().filter(|r| !r.is_running()) {
            let e = newest.entry(r.agent.as_str()).or_insert((r.started(), r.id.as_str()));
            if (r.started(), r.id.as_str()) > *e {
                *e = (r.started(), r.id.as_str());
            }
        }
        let keep: std::collections::BTreeSet<String> = newest.values().map(|(_, id)| id.to_string()).collect();
        self.runs
            .values()
            .filter(|r| {
                !r.is_running()
                    && r.started() < before
                    && r.ended_at.as_ref().and_then(Number::as_f64).is_none_or(|e| e < before)
                    && !keep.contains(&r.id)
                    && !self.traces.get(&r.id).is_some_and(|t| t.kept)
            })
            .map(|r| r.id.clone())
            .collect()
    }

    /// An agent's history, oldest first.
    pub fn history_of(&self, agent_name: &str) -> Vec<&HistoryRun> {
        let mut v: Vec<&HistoryRun> = self.history.values().filter(|h| h.agent == agent_name).collect();
        v.sort_by(|a, b| a.started().total_cmp(&b.started()).then_with(|| a.run_id.cmp(&b.run_id)));
        v
    }

    /// A `run:<id>` join's backlog: merged with the events held, the trace
    /// folded again from all of them (the backlog may hold more than the
    /// bounded list), then the list bounded again.
    pub fn set_backlog(&mut self, run_id: &str, events: Vec<Event>) {
        let path = run_path(run_id);
        let mut all: Vec<Event> = self.events.remove(&path).map(Vec::from).unwrap_or_default();
        for e in events {
            let dup = match e.seq {
                Some(s) => all.iter().any(|x| x.seq == Some(s)),
                None => all.contains(&e),
            };
            if !dup {
                all.push(e);
            }
        }
        all.sort_by_key(|e| e.seq.unwrap_or(u64::MAX));
        let mut trace = Trace::of(&all.iter().collect::<Vec<_>>());
        trace.kept = true;
        trace.touched = self.touch();
        let keep = all.len().saturating_sub(EVENTS_PER_RUN);
        self.events.insert(path.clone(), all.into_iter().skip(keep).collect());
        self.traces.insert(path.clone(), trace);
        self.evict_traces(&path);
    }

    fn touch(&mut self) -> u64 {
        self.touches += 1;
        self.touches
    }

    pub fn trace_of(&self, run_id: &str) -> Option<&Trace> {
        self.traces.get(&run_path(run_id))
    }

    /// Past [`TRACED_RUNS`]: drop the least recently touched trace (and its
    /// events), never `spare` (the one just changed) nor a running run's;
    /// a kept one (asked for by a run node) only when nothing else is left.
    fn evict_traces(&mut self, spare: &str) {
        while self.traces.len() > TRACED_RUNS {
            let victim = self
                .traces
                .iter()
                .filter(|(k, _)| k.as_str() != spare && !self.runs.get(*k).is_some_and(Run::is_running))
                .min_by_key(|(_, t)| (t.kept, t.touched))
                .map(|(k, _)| k.clone());
            let Some(k) = victim else { break };
            self.traces.remove(&k);
            self.events.remove(&k);
        }
    }

    /// The snapshot again, as the protocol shapes it.
    pub fn to_snapshot(&self) -> Value {
        let mut v = serde_json::json!({
            "source": self.source,
            "agents": self.agents.values().collect::<Vec<_>>(),
            "runs": self.runs.values().collect::<Vec<_>>(),
        });
        if !self.items.is_empty() {
            v["items"] = serde_json::json!(self.items.values().filter(|i| i.is_active()).collect::<Vec<_>>());
        }
        if !self.targets.is_empty() {
            v["fenced"] = serde_json::json!(self.fenced);
            v["targets"] = serde_json::json!(self.targets.values().collect::<Vec<_>>());
            v["deployments"] = serde_json::json!(self.deployments.values().collect::<Vec<_>>());
            v["promotions"] = serde_json::json!(self.promotions.values().collect::<Vec<_>>());
            v["requests"] = serde_json::json!(self.requests.values().collect::<Vec<_>>());
        }
        if !self.alerts.is_empty() {
            v["alerts"] = serde_json::json!(self.alerts.values().filter(|a| a.is_active()).collect::<Vec<_>>());
        }
        v
    }

    /// An `alert` push: an upsert, recovered ones included (kept, bounded).
    pub fn upsert_alert(&mut self, a: Alert) {
        self.alerts.insert(a.id.clone(), a);
        prune_kept(&mut self.alerts, RECOVERED_KEPT, |a| !a.is_active(), |a| a.ended().or(a.since()).unwrap_or(0.0));
    }

    /// The active alerts: firing first, then by severity, then the oldest.
    pub fn active_alerts(&self) -> Vec<&Alert> {
        let mut v: Vec<&Alert> = self.alerts.values().filter(|a| a.is_active()).collect();
        v.sort_by(|a, b| a.rank().cmp(&b.rank()).then_with(|| a.since().unwrap_or(0.0).total_cmp(&b.since().unwrap_or(0.0))).then_with(|| a.id.cmp(&b.id)));
        v
    }

    pub fn upsert_target(&mut self, t: Target) {
        self.targets.insert(t.id.clone(), t);
    }

    /// A `deployment` push: an upsert, final ones included (kept, bounded).
    pub fn upsert_deployment(&mut self, d: Deployment) {
        self.deployments.insert(d.id.clone(), d);
        prune_finished(&mut self.deployments, Deployment::is_final, |d| d.finished().unwrap_or(d.inserted()));
    }

    pub fn upsert_promotion(&mut self, p: Promotion) {
        self.promotions.insert(p.id.clone(), p);
        prune_finished(&mut self.promotions, |p| !p.is_active(), Promotion::inserted);
    }

    pub fn upsert_request(&mut self, r: Request) {
        self.requests.insert(r.id.clone(), r);
        prune_finished(&mut self.requests, Request::is_decided, Request::inserted);
    }

    /// A target's deployments, newest first.
    pub fn deployments_of(&self, target: &str) -> Vec<&Deployment> {
        let mut v: Vec<&Deployment> = self.deployments.values().filter(|d| d.target == target).collect();
        v.sort_by(|a, b| b.inserted().total_cmp(&a.inserted()).then_with(|| b.id.cmp(&a.id)));
        v
    }

    /// A target's promotions still on their way (open, approved), newest first.
    pub fn promotions_of(&self, target: &str) -> Vec<&Promotion> {
        let mut v: Vec<&Promotion> = self.promotions.values().filter(|p| p.target == target && p.is_active()).collect();
        v.sort_by(|a, b| b.inserted().total_cmp(&a.inserted()));
        v
    }

    /// A target's requests, newest first.
    pub fn requests_of(&self, target: &str) -> Vec<&Request> {
        let mut v: Vec<&Request> = self.requests.values().filter(|r| r.target == target).collect();
        v.sort_by(|a, b| b.inserted().total_cmp(&a.inserted()).then_with(|| b.id.cmp(&a.id)));
        v
    }

    /// Deploy records the source flagged for an operator (`attention`), as
    /// (path, reason, text).
    pub fn deploy_attention(&self) -> Vec<(String, String, String)> {
        let d = self.deployments.values().filter_map(|d| d.attention.as_ref().map(|a| (d.id.clone(), a)));
        let p = self.promotions.values().filter_map(|p| p.attention.as_ref().map(|a| (p.id.clone(), a)));
        let r = self.requests.values().filter_map(|r| r.attention.as_ref().map(|a| (r.id.clone(), a)));
        d.chain(p).chain(r).map(|(id, a)| (id, a.reason.clone(), a.text.clone())).collect()
    }

    /// An `item` push: an upsert, terminal ones included (kept, at most
    /// [`DECIDED_ITEMS`] of them, the least recently changed going first).
    pub fn upsert_item(&mut self, i: Item) {
        self.items.insert(i.id.clone(), i);
        let mut decided: Vec<(f64, String)> =
            self.items.values().filter(|i| !i.is_active()).map(|i| (i.updated_at.as_ref().and_then(Number::as_f64).unwrap_or(0.0), i.id.clone())).collect();
        if decided.len() > DECIDED_ITEMS {
            decided.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let extra = decided.len() - DECIDED_ITEMS;
            for (_, id) in decided.into_iter().take(extra) {
                self.items.remove(&id);
            }
        }
    }

    /// The active items (open, sent back): urgent first, then the oldest;
    /// snoozed ones after all the others.
    pub fn active_items(&self) -> Vec<&Item> {
        let now = now_secs();
        let mut v: Vec<&Item> = self.items.values().filter(|i| i.is_active()).collect();
        v.sort_by(|a, b| {
            a.snoozed_at(now)
                .cmp(&b.snoozed_at(now))
                .then_with(|| a.urgency_rank().cmp(&b.urgency_rank()))
                .then_with(|| a.created().total_cmp(&b.created()))
                .then_with(|| a.id.cmp(&b.id))
        });
        v
    }

    /// Active items snoozed now.
    pub fn snoozed_items(&self) -> usize {
        let now = now_secs();
        self.items.values().filter(|i| i.is_active() && i.snoozed_at(now)).count()
    }

    /// Active items the source flags (`attention`: urgent, blocks an
    /// orchestrator, a deadline), but never a snoozed one, whatever the
    /// source sends.
    pub fn items_needing_attention(&self) -> Vec<&Item> {
        let now = now_secs();
        self.active_items().into_iter().filter(|i| i.attention.is_some() && !i.snoozed_at(now)).collect()
    }

    /// Items waiting on this actor's answer.
    pub fn items_to_answer(&self) -> Vec<&Item> {
        self.active_items().into_iter().filter(|i| i.needs_answer()).collect()
    }

    pub fn upsert_agent(&mut self, a: Agent) {
        self.agents.insert(a.id.clone(), a);
    }

    pub fn upsert_run(&mut self, r: Run) {
        self.history.insert(r.id.clone(), HistoryRun::from_run(&r));
        self.runs.insert(r.id.clone(), r);
    }

    /// A run the source deleted (`run_removed`), with its events. Returns
    /// whether the model had it.
    pub fn remove_run(&mut self, run_id: &str) -> bool {
        let path = run_path(run_id);
        let had = self.runs.remove(&path).is_some();
        let had = self.history.remove(&path).is_some() || had;
        self.traces.remove(&path);
        self.events.remove(&path).is_some() || had
    }

    /// Adds an event to a run's timeline; one already there is dropped: the
    /// same (run, `seq`), or for an event without `seq`, an equal one (a
    /// `run:<id>` join and the `fleet` feed overlap, and a source may repeat
    /// pushes). Returns whether it was new.
    pub fn add_event(&mut self, run_id: &str, e: Event) -> bool {
        let list = self.events.entry(run_path(run_id)).or_default();
        let dup = match e.seq {
            Some(s) => list.iter().any(|x| x.seq == Some(s)),
            None => list.iter().any(|x| *x == e),
        };
        if dup {
            return false;
        }
        let path = run_path(run_id);
        let fresh = !self.traces.contains_key(&path);
        self.touches += 1;
        let tick = self.touches;
        let t = self.traces.entry(path.clone()).or_default();
        t.fold(&e);
        t.touched = tick;
        list.push_back(e);
        while list.len() > EVENTS_PER_RUN {
            list.pop_front();
        }
        if fresh {
            self.evict_traces(&path);
        }
        true
    }

    /// An agent's runs, newest first.
    pub fn runs_of(&self, agent_name: &str) -> Vec<&Run> {
        let mut v: Vec<&Run> = self.runs.values().filter(|r| r.agent == agent_name).collect();
        v.sort_by(|a, b| b.started().total_cmp(&a.started()).then_with(|| b.id.cmp(&a.id)));
        v
    }

    pub fn events_of(&self, run_id: &str) -> Vec<&Event> {
        self.events.get(&run_path(run_id)).map(|l| l.iter().collect()).unwrap_or_default()
    }

    /// Runs that need the user: `attention` set, and the newest finished run
    /// of their agent (a later run that didn't fail supersedes it).
    pub fn needing_attention(&self) -> Vec<&Run> {
        let mut out = Vec::new();
        let mut agents: Vec<&str> = self.runs.values().map(|r| r.agent.as_str()).collect();
        agents.sort();
        agents.dedup();
        for a in agents {
            if let Some(latest) = self.runs_of(a).into_iter().find(|r| !r.is_running())
                && latest.attention.is_some()
            {
                out.push(latest);
            }
        }
        out
    }

    /// The record at a node path, as JSON (`None`: not known).
    pub fn node_json(&self, path: &str) -> Option<Value> {
        if let Some(i) = self.items.get(path) {
            return serde_json::to_value(i).ok();
        }
        if let Some(t) = self.targets.get(path) {
            return serde_json::to_value(t).ok();
        }
        if let Some(d) = self.deployments.get(path) {
            return serde_json::to_value(d).ok();
        }
        if let Some(p) = self.promotions.get(path) {
            return serde_json::to_value(p).ok();
        }
        if let Some(r) = self.requests.get(path) {
            return serde_json::to_value(r).ok();
        }
        if let Some(a) = self.alerts.get(path) {
            return serde_json::to_value(a).ok();
        }
        if let Some(a) = self.agents.get(path) {
            return serde_json::to_value(a).ok();
        }
        let r = self.runs.get(path)?;
        let mut v = serde_json::to_value(r).ok()?;
        v["events"] = serde_json::to_value(self.events_of(&r.id)).ok()?;
        Some(v)
    }

    /// The agent with this name (`agent/<name>` or `<name>`).
    pub fn agent(&self, name_or_path: &str) -> Option<&Agent> {
        self.agents.get(name_or_path).or_else(|| self.agents.get(&format!("agent/{name_or_path}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_fields_survive_and_bad_records_are_skipped() {
        let v = json!({
            "source": {"name": "portal", "protocol": 1, "since": 5},
            "agents": [
                {"id": "agent/a", "name": "a", "host": "h", "trigger": {"kind": "timer", "on_calendar": "07:00", "tz": "UTC"}, "slots": 2, "live_runs": 0, "actions": ["run_now"], "color": "red"},
                {"name": "no id"}
            ],
            "runs": [{"id": "run/1", "run_id": "1", "agent": "a", "outcome": "failed", "started_at": 1766491200, "attention": {"reason": "failed", "text": "timeout"}, "new_field": [1, 2]}]
        });
        let m = Model::from_snapshot(&v);
        assert_eq!(m.parse_failures, 1);
        assert!(m.last_parse_error.as_deref().unwrap().starts_with("agents: missing field `id`"), "{:?}", m.last_parse_error);
        assert_eq!(m.source.extra["since"], 5);
        assert_eq!(m.agents["agent/a"].extra["color"], "red");
        assert_eq!(m.agents["agent/a"].trigger.as_ref().unwrap().extra["tz"], "UTC");
        let back = m.to_snapshot();
        assert_eq!(back["runs"][0]["new_field"], json!([1, 2]));
        // Integers stay integers on the way through.
        assert_eq!(back["runs"][0]["started_at"].to_string(), "1766491200");
        assert_eq!(m.needing_attention().len(), 1);
    }

    #[test]
    fn a_later_run_supersedes_attention() {
        let mut m = Model::default();
        m.upsert_run(Run {
            id: "run/1".into(),
            agent: "a".into(),
            outcome: "failed".into(),
            started_at: Some(1.into()),
            attention: Some(AttentionInfo::default()),
            ..Run::default()
        });
        assert_eq!(m.needing_attention().len(), 1);
        // A live run doesn't supersede it; a finished one does.
        m.upsert_run(Run { id: "run/2".into(), agent: "a".into(), outcome: "running".into(), started_at: Some(2.into()), ..Run::default() });
        assert_eq!(m.needing_attention().len(), 1);
        m.upsert_run(Run { id: "run/2".into(), agent: "a".into(), outcome: "succeeded".into(), started_at: Some(2.into()), ..Run::default() });
        assert!(m.needing_attention().is_empty());
    }

    #[test]
    fn events_dedupe_by_seq_and_are_bounded() {
        let mut m = Model::default();
        assert!(m.add_event("1", Event { seq: Some(1), ..Event::default() }));
        assert!(!m.add_event("run/1", Event { seq: Some(1), ..Event::default() }));
        for i in 2..300 {
            m.add_event("1", Event { seq: Some(i), ..Event::default() });
        }
        assert_eq!(m.events_of("1").len(), EVENTS_PER_RUN);
        assert_eq!(m.events_of("run/1").last().unwrap().seq, Some(299));
    }

    fn ev(seq: u64, kind: &str, turn: Option<u64>, tool: Option<&str>, tokens: Option<(u64, u64)>, cost: Option<f64>) -> Event {
        Event {
            seq: Some(seq),
            at: Some((100 + seq).into()),
            kind: kind.into(),
            turn,
            tool: tool.map(String::from),
            tokens: tokens.map(|(i, o)| Tokens { input: i, out: o, ..Tokens::default() }),
            cost_usd: cost,
            summary: kind.into(),
            ..Event::default()
        }
    }

    #[test]
    fn traces_fold_events_cumulatively_and_once() {
        let mut m = Model::default();
        m.add_event("r", ev(1, "init", None, None, None, None));
        m.add_event("r", ev(2, "turn", Some(1), None, Some((1000, 100)), Some(0.01)));
        m.add_event("r", ev(3, "tool", Some(1), Some("Bash"), None, None));
        assert_eq!(m.trace_of("r").unwrap().tool.as_deref(), Some("Bash"));
        m.add_event("r", Event { is_error: Some(true), ..ev(4, "tool_done", Some(1), Some("Bash"), None, None) });
        m.add_event("r", ev(5, "turn", Some(2), None, Some((2500, 300)), Some(0.03)));
        // A repeat is not counted again.
        m.add_event("r", ev(3, "tool", Some(1), Some("Bash"), None, None));
        let t = m.trace_of("run/r").unwrap();
        assert_eq!((t.turns, t.tools, t.tool_errors, t.tokens_in, t.tokens_out, t.cost_usd, t.tool.clone()), (2, 1, 1, 2500, 300, Some(0.03), None));
        assert_eq!((t.first_at, t.last_at), (Some(101.0), Some(105.0)));
    }

    #[test]
    fn a_backlog_refolds_the_trace_from_everything() {
        let mut m = Model::default();
        // Live events seen first (the run node opened mid-run)...
        m.add_event("r", ev(300, "tool", Some(101), Some("Read"), None, None));
        // ...then the backlog: 300 events, more than the list keeps.
        let backlog: Vec<Event> =
            (0..300).map(|i| if i % 3 == 0 { ev(i, "tool", Some(i / 3), Some("Grep"), None, None) } else { ev(i, "turn", Some(i / 3), None, None, None) }).collect();
        m.set_backlog("r", backlog);
        let t = m.trace_of("r").unwrap();
        assert_eq!((t.tools, t.events, t.turns), (101, 301, 101));
        assert_eq!(m.events_of("r").len(), EVENTS_PER_RUN);
        assert_eq!(m.events_of("r").last().unwrap().seq, Some(300));
    }

    #[test]
    fn history_merges_with_runs_and_survives_a_rejoin() {
        let mut m = Model::from_snapshot(&json!({"source": {"name": "p", "protocol": 1}, "agents": [], "runs": [
            {"id": "run/a", "run_id": "a", "agent": "x", "outcome": "succeeded", "started_at": 500}
        ]}));
        assert_eq!(m.history.len(), 1);
        m.upsert_run(Run { id: "run/b".into(), run_id: "b".into(), agent: "x".into(), outcome: "running".into(), started_at: Some(600.into()), ..Run::default() });
        let n = m.merge_history(&json!({"since": 0, "until": 700, "truncated": true, "runs": [
            {"run_id": "a", "agent": "x", "outcome": "failed", "started_at": 500},
            {"run_id": "b", "agent": "x", "outcome": "succeeded", "started_at": 600},
            {"run_id": "c", "agent": "x", "outcome": "failed", "started_at": 100, "ended_at": 160, "failure_reason": "timeout"},
            {"agent": "x"}
        ]}));
        assert_eq!(n, 4);
        // Full records win over their rows.
        assert_eq!(m.history["run/a"].outcome, "succeeded");
        assert_eq!(m.history["run/b"].outcome, "running");
        assert_eq!(m.history_of("x").iter().map(|h| h.run_id.as_str()).collect::<Vec<_>>(), ["c", "a", "b"]);
        assert_eq!(m.history_state, HistoryState::Loaded { since: 0.0, until: 700.0, truncated: true });
        // A finished run's push updates its row; a running row never replaces a finished one.
        m.upsert_run(Run { id: "run/b".into(), run_id: "b".into(), agent: "x".into(), outcome: "succeeded".into(), started_at: Some(600.into()), ..Run::default() });
        m.runs.remove("run/b");
        m.merge_history(&json!({"runs": [{"run_id": "b", "agent": "x", "outcome": "running", "started_at": 600}]}));
        assert_eq!(m.history["run/b"].outcome, "succeeded");
        m.add_event("c", Event { seq: Some(1), kind: "turn".into(), turn: Some(3), ..Event::default() });
        // A rejoin: the new snapshot's runs, the old history and traces kept.
        let mut fresh = Model::from_snapshot(&json!({"agents": [], "runs": []}));
        fresh.carry_over(m.clone());
        assert_eq!(fresh.history.len(), 3);
        assert_eq!(fresh.trace_of("c").unwrap().turns, 3);
        fresh.prune_history(300.0);
        assert!(!fresh.history.contains_key("run/c"));
        // run_removed drops the row and the trace.
        m.remove_run("c");
        assert!(!m.history.contains_key("run/c") && m.trace_of("c").is_none());
    }

    #[test]
    fn prune_keeps_a_run_a_join_just_fetched() {
        let run = |id: &str, started: u64| Run {
            id: format!("run/{id}"),
            run_id: id.into(),
            agent: "x".into(),
            outcome: "succeeded".into(),
            started_at: Some(started.into()),
            ended_at: Some((started + 1).into()),
            ..Run::default()
        };
        let mut m = Model::default();
        m.upsert_run(run("newer", 5000));
        m.upsert_run(run("old", 10)); // past the cut, not the agent's newest
        m.upsert_run(run("other", 20));
        m.set_backlog("old", vec![Event { seq: Some(1), kind: "turn".into(), turn: Some(2), ..Event::default() }]);
        assert_eq!(m.prunable_runs(1000.0), ["run/other"]);
        m.prune_history(1000.0);
        assert!(m.runs.contains_key("run/old") && m.runs.contains_key("run/newer") && !m.runs.contains_key("run/other"));
        assert_eq!(m.trace_of("old").unwrap().turns, 2);
        assert_eq!(m.events_of("old").len(), 1);
    }

    #[test]
    fn prune_bounds_runs_and_keeps_live_and_recent_ones() {
        let run = |id: &str, agent: &str, outcome: &str, started: u64, ended: Option<u64>| Run {
            id: format!("run/{id}"),
            run_id: id.into(),
            agent: agent.into(),
            outcome: outcome.into(),
            started_at: Some(started.into()),
            ended_at: ended.map(Into::into),
            ..Run::default()
        };
        let mut m = Model::default();
        for i in 0..500u64 {
            m.upsert_run(run(&format!("old{i:03}"), "x", "succeeded", 10 + i, Some(20 + i)));
        }
        m.upsert_run(run("live", "x", "running", 5, None)); // older than the cut, still going
        m.upsert_run(run("fresh", "x", "succeeded", 2000, Some(2100)));
        m.upsert_run(run("justended", "x", "succeeded", 5, Some(1500))); // long run, ended since the cut
        m.upsert_run(run("lonely", "y", "failed", 7, Some(8))); // newest finished run of its agent
        m.add_event("old000", Event { seq: Some(1), kind: "turn".into(), ..Event::default() });
        m.prune_history(1000.0);
        let mut left: Vec<&str> = m.runs.keys().map(String::as_str).collect();
        left.sort();
        assert_eq!(left, ["run/fresh", "run/justended", "run/live", "run/lonely"]);
        // The history holds exactly what it did: the live one and the fresh one.
        assert!(m.history.contains_key("run/live") && m.history.contains_key("run/fresh"));
        assert!(!m.history.contains_key("run/old000") && m.events_of("old000").is_empty() && m.trace_of("old000").is_none());
        // Everything the history still holds that is a full run is still a run.
        assert!(m.history.keys().all(|k| m.runs.contains_key(k)));
        assert_eq!(m.needing_attention().len(), 0);
    }

    #[test]
    fn a_backlog_just_loaded_is_not_evicted_and_kept_ones_go_last() {
        let mut m = Model::default();
        // A full set of traces, all with recent events.
        for i in 0..TRACED_RUNS as u64 {
            m.add_event(&format!("r{i}"), Event { seq: Some(1), at: Some((10_000 + i).into()), kind: "turn".into(), ..Event::default() });
        }
        // An old run's backlog (its events the oldest of all) comes in.
        m.set_backlog("old", vec![Event { seq: Some(1), at: Some(5.into()), kind: "turn".into(), turn: Some(2), ..Event::default() }]);
        assert_eq!(m.trace_of("old").unwrap().turns, 2);
        assert_eq!(m.traces.len(), TRACED_RUNS);
        // The least recently touched went instead.
        assert!(m.trace_of("r0").is_none());
        // More live traffic evicts unkept ones before the kept one.
        for i in 0..10u64 {
            m.add_event(&format!("n{i}"), Event { seq: Some(1), at: Some(1.into()), kind: "turn".into(), ..Event::default() });
        }
        assert!(m.trace_of("old").is_some());
        assert!(m.trace_of("r10").is_none());
    }

    #[test]
    fn running_rows_nobody_lists_any_more_are_dropped() {
        let mut m = Model::default();
        m.upsert_run(Run { id: "run/gone".into(), run_id: "gone".into(), agent: "x".into(), outcome: "running".into(), started_at: Some(10.into()), ..Run::default() });
        m.upsert_run(Run { id: "run/still".into(), run_id: "still".into(), agent: "x".into(), outcome: "running".into(), started_at: Some(20.into()), ..Run::default() });
        // A rejoin whose snapshot lists only one of them.
        let mut fresh = Model::from_snapshot(&json!({"runs": [{"id": "run/still", "run_id": "still", "agent": "x", "outcome": "running", "started_at": 20}]}));
        fresh.carry_over(m);
        assert!(!fresh.history.contains_key("run/gone"));
        assert!(fresh.history.contains_key("run/still"));
        // A running row with no record, not in a history reply, goes too.
        fresh.history.insert("run/orphan".into(), HistoryRun { run_id: "orphan".into(), agent: "x".into(), outcome: "running".into(), ..HistoryRun::default() });
        fresh.merge_history(&json!({"since": 0, "until": 30, "truncated": false, "runs": []}));
        assert!(!fresh.history.contains_key("run/orphan"));
        assert!(fresh.history.contains_key("run/still"));
    }
}

#[cfg(test)]
mod ask_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_record_without_the_ask_fields_parses_and_the_fields_appear_once() {
        // An older source: none of the new fields.
        let r: Run = serde_json::from_value(json!({"id": "run/1", "run_id": "1", "agent": "a", "outcome": "succeeded", "started_at": 5})).unwrap();
        assert_eq!((r.job_id, r.trigger_kind, r.answer, r.answer_truncated), (None, None, None, None));
        let a: ActionReply = serde_json::from_value(json!({"status": "accepted", "message": "ok"})).unwrap();
        assert_eq!(a.job_id, None);
        assert_eq!(serde_json::to_value(&a).unwrap(), json!({"status": "accepted", "message": "ok"}));
        // A newer one: the fields move out of `extra` and serialize once.
        let r: Run =
            serde_json::from_value(json!({"id": "run/2", "job_id": "ask-1-aa", "trigger_kind": "operator", "answer": "42", "answer_truncated": true, "other": 1})).unwrap();
        assert_eq!((r.job_id.as_deref(), r.trigger_kind.as_deref(), r.answer.as_deref(), r.answer_truncated), (Some("ask-1-aa"), Some("operator"), Some("42"), Some(true)));
        assert!(!r.extra.contains_key("job_id") && !r.extra.contains_key("answer") && r.extra["other"] == 1);
        let back = serde_json::to_string(&r).unwrap();
        assert_eq!(back.matches("\"job_id\"").count(), 1);
        assert_eq!(back.matches("\"answer\"").count(), 1);
        let a: ActionReply = serde_json::from_value(json!({"status": "accepted", "message": "queued", "job_id": "ask-1-aa"})).unwrap();
        assert_eq!(a.job_id.as_deref(), Some("ask-1-aa"));
        assert!(!a.extra.contains_key("job_id"));
        assert_eq!(serde_json::to_string(&a).unwrap().matches("job_id").count(), 1);
    }

    #[test]
    fn a_runs_text_ends_with_its_answer() {
        let mut r = Run { id: "run/1".into(), agent: "a".into(), outcome: "succeeded".into(), job_id: Some("ask-1-aa".into()), ..Run::default() };
        let m = Model::default();
        let t = crate::text::run_text(&m, "portal", &r);
        assert!(t.contains("job        ask-1-aa") && !t.contains("answer"), "{t}");
        r.answer = Some("p99 jumped at 14:10\nbecause of X\n".into());
        let t = crate::text::run_text(&m, "portal", &r);
        assert!(t.ends_with("answer:\np99 jumped at 14:10\nbecause of X\n"), "{t}");
        r.answer_truncated = Some(true);
        assert!(crate::text::run_text(&m, "portal", &r).contains("answer (truncated):\n"));
    }

    #[test]
    fn an_items_kind_snooze_and_url_are_typed_and_default_to_a_decision() {
        // An older source: no kind, no snooze, no url.
        let old: Item = serde_json::from_value(json!({"id": "item/A1", "item_id": "A1", "state": "open", "actions": ["answer"]})).unwrap();
        assert_eq!(old.kind, "decision");
        assert!(old.is_decision() && !old.snoozed() && old.needs_answer() && old.wants_owner());
        assert_eq!(old.answer_forms().len(), 6);
        // A newer one: the fields leave `extra` and serialize once.
        let now = now_secs();
        let snoozed: Item = serde_json::from_value(json!({
            "id": "item/A2", "state": "open", "actions": ["answer"], "kind": "decision",
            "deferred_until": now as u64 + 3600, "deferred_at": now as u64 - 60, "url": "https://desk.example/items/A2",
            "attention": {"reason": "urgent", "text": "x"}
        }))
        .unwrap();
        assert!(snoozed.extra.is_empty(), "{:?}", snoozed.extra);
        assert!(snoozed.snoozed() && !snoozed.needs_answer() && !snoozed.wants_owner());
        assert!(!snoozed.snoozed_at(now + 7200.), "a snooze that has run out is over");
        let back = serde_json::to_string(&snoozed).unwrap();
        assert_eq!(back.matches("\"deferred_until\"").count(), 1);
        let fyi: Item = serde_json::from_value(json!({"id": "item/A3", "state": "open", "actions": ["answer"], "kind": "fyi"})).unwrap();
        assert!(!fyi.is_decision() && fyi.wants_owner() && !fyi.needs_answer());
        assert_eq!(fyi.answer_forms(), ["close_stale", "decide_yourself"]);
        let reminder: Item = serde_json::from_value(json!({"id": "item/A4", "state": "sent_back", "actions": ["answer"], "kind": "reminder"})).unwrap();
        assert!(!reminder.wants_owner());
        assert_eq!(reminder.answer_forms(), ["close_stale", "decide_yourself"]);
        // The model: snoozed last, not to answer, not needing attention.
        let mut m = Model::default();
        for i in [snoozed, old, fyi, reminder] {
            m.upsert_item(i);
        }
        assert_eq!(m.active_items().last().map(|i| i.id.as_str()), Some("item/A2"));
        assert_eq!(m.items_to_answer().len(), 1);
        assert_eq!(m.snoozed_items(), 1);
        assert!(m.items_needing_attention().is_empty());
    }

    #[test]
    fn an_items_page_is_its_url_or_derived_from_the_socket() {
        let sock = "wss://agent-desk.tail.ts.net/desk/socket/websocket";
        let mut i = Item { id: "item/01JD8M3Q7Z".into(), item_id: "01JD8M3Q7Z".into(), ..Item::default() };
        assert_eq!(i.page_url(Some(sock)).as_deref(), Some("https://agent-desk.tail.ts.net/items/01JD8M3Q7Z"));
        assert_eq!(i.page_url(Some("ws://127.0.0.1:4711/desk/socket/websocket?token=x")).as_deref(), Some("http://127.0.0.1:4711/items/01JD8M3Q7Z"));
        assert_eq!(i.page_url(Some("WSS://h:8443")).as_deref(), Some("https://h:8443/items/01JD8M3Q7Z"));
        // No item_id: the id in the node address.
        i.item_id.clear();
        assert_eq!(i.page_url(Some(sock)).as_deref(), Some("https://agent-desk.tail.ts.net/items/01JD8M3Q7Z"));
        // The source's url wins, when it is a web one.
        i.url = Some("https://desk.example/items/01JD8M3Q7Z".into());
        assert_eq!(i.page_url(Some(sock)).as_deref(), Some("https://desk.example/items/01JD8M3Q7Z"));
        assert_eq!(i.page_url(None).as_deref(), Some("https://desk.example/items/01JD8M3Q7Z"));
        i.url = Some("javascript:alert(1)".into());
        assert_eq!(i.page_url(Some(sock)).as_deref(), Some("https://agent-desk.tail.ts.net/items/01JD8M3Q7Z"));
        // Nothing to derive from: a command source, a login part, an odd id.
        i.url = None;
        assert_eq!(i.page_url(None), None);
        assert_eq!(i.page_url(Some("bg-fake-source --desk")), None);
        assert_eq!(item_page_from_socket("wss://user:pw@h/desk", "X"), None);
        assert_eq!(item_page_from_socket("file:///etc/passwd", "X"), None);
        assert_eq!(item_page_from_socket("wss://h/desk", "../x"), None);
        assert_eq!(item_page_from_socket("wss:///desk", "X"), None);
    }
}

#[cfg(test)]
mod alert_tests {
    use super::*;
    use serde_json::json;

    fn alert(rule: &str, state: &str, ended: Option<u64>) -> Alert {
        Alert {
            id: crate::signoz::alert_path(rule),
            rule_id: rule.into(),
            name: format!("rule {rule}"),
            state: state.into(),
            ended_at: ended.map(Number::from),
            ..Alert::default()
        }
    }

    #[test]
    fn alerts_in_the_snapshot_and_back() {
        let v = json!({"source": {"name": "signoz"}, "alerts": [{"id": "alert/1", "state": "firing", "severity": "critical"}, {"id": "alert/2", "state": "pending", "labels": {"service.name": 3}}, {"state": "firing"}]});
        let m = Model::from_snapshot(&v);
        assert_eq!(m.alerts.keys().collect::<Vec<_>>(), ["alert/1"]);
        // A label that isn't a string, and a record without an id: dropped and counted.
        assert_eq!(m.parse_failures, 2);
        assert_eq!(m.to_snapshot()["alerts"][0]["id"], "alert/1");
        assert_eq!(m.node_json("alert/1").unwrap()["severity"], "critical");
    }

    #[test]
    fn a_rejoin_keeps_recovered_alerts_and_drops_active_ones_it_lacks() {
        let mut old = Model::default();
        old.upsert_alert(alert("1", "firing", None));
        old.upsert_alert(alert("2", "inactive", Some(100)));
        let mut new = Model::from_snapshot(&json!({"alerts": [{"id": "alert/3", "state": "firing"}]}));
        new.carry_over(old);
        assert_eq!(new.alerts.keys().collect::<Vec<_>>(), ["alert/2", "alert/3"]);
        // The snapshot again lists only what is active.
        assert_eq!(new.to_snapshot()["alerts"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn recovered_alerts_are_bounded_and_active_ones_never_pruned() {
        let mut m = Model::default();
        m.upsert_alert(alert("live", "firing", None));
        for i in 0..crate::signoz::RECOVERED_KEPT as u64 + 5 {
            m.upsert_alert(alert(&format!("r{i}"), "inactive", Some(1000 + i)));
        }
        assert_eq!(m.alerts.len(), crate::signoz::RECOVERED_KEPT + 1);
        assert!(m.alerts.contains_key("alert/live"));
        // The oldest ended go first.
        assert!(!m.alerts.contains_key("alert/r0") && !m.alerts.contains_key("alert/r4"));
        assert!(m.alerts.contains_key("alert/r5"));
    }

    #[test]
    fn active_alerts_are_firing_first_then_by_severity() {
        let mut m = Model::default();
        let mut a = alert("a", "pending", None);
        a.severity = "critical".into();
        let mut b = alert("b", "firing", None);
        b.severity = "warning".into();
        let mut c = alert("c", "firing", None);
        c.severity = "critical".into();
        for x in [a, b, c, alert("d", "inactive", Some(1))] {
            m.upsert_alert(x);
        }
        assert_eq!(m.active_alerts().iter().map(|a| a.rule_id.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
    }
}

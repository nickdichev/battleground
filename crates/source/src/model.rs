//! The records a source sends (Fleet Channel protocol v1) and the model a
//! client keeps from them.
//!
//! Every record is typed for the fields Battleground uses and carries every
//! other field through `extra`, so a newer source's fields survive into
//! `--json` output and the app. Lists are parsed record by record: one bad
//! record is skipped (and counted), never the whole snapshot.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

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
    #[serde(flatten)]
    pub extra: Extra,
}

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
    #[serde(flatten)]
    pub extra: Extra,
}

impl ActionReply {
    pub fn accepted(&self) -> bool {
        self.status == "accepted"
    }
}

/// A record of a kind Battleground doesn't know, or one that didn't parse.
#[derive(Clone, Debug, PartialEq)]
pub struct Unknown {
    pub id: String,
    pub raw: Value,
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
    /// Records that didn't parse, by list (`"agents"`, `"runs"`), for a warning.
    pub skipped: usize,
}

/// The run node path for a raw run id.
pub fn run_path(run_id: &str) -> String {
    if run_id.starts_with("run/") { run_id.to_string() } else { format!("run/{run_id}") }
}

fn parse_list<T: for<'de> Deserialize<'de>>(v: Option<&Value>, skipped: &mut usize) -> Vec<T> {
    let Some(Value::Array(items)) = v else { return Vec::new() };
    items
        .iter()
        .filter_map(|i| match serde_json::from_value(i.clone()) {
            Ok(t) => Some(t),
            Err(_) => {
                *skipped += 1;
                None
            }
        })
        .collect()
}

impl Model {
    /// From a `fleet` join reply: `{"source", "agents", "runs"}`.
    pub fn from_snapshot(v: &Value) -> Model {
        let mut m = Model { source: serde_json::from_value(v.get("source").cloned().unwrap_or_default()).unwrap_or_default(), ..Model::default() };
        let mut skipped = 0;
        for a in parse_list::<Agent>(v.get("agents"), &mut skipped) {
            m.agents.insert(a.id.clone(), a);
        }
        for r in parse_list::<Run>(v.get("runs"), &mut skipped) {
            m.runs.insert(r.id.clone(), r);
        }
        m.skipped = skipped;
        m
    }

    /// The snapshot again, as the protocol shapes it.
    pub fn to_snapshot(&self) -> Value {
        serde_json::json!({
            "source": self.source,
            "agents": self.agents.values().collect::<Vec<_>>(),
            "runs": self.runs.values().collect::<Vec<_>>(),
        })
    }

    pub fn upsert_agent(&mut self, a: Agent) {
        self.agents.insert(a.id.clone(), a);
    }

    pub fn upsert_run(&mut self, r: Run) {
        self.runs.insert(r.id.clone(), r);
    }

    /// A run the source deleted (`run_removed`), with its events. Returns
    /// whether the model had it.
    pub fn remove_run(&mut self, run_id: &str) -> bool {
        let path = run_path(run_id);
        let had = self.runs.remove(&path).is_some();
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
        list.push_back(e);
        while list.len() > EVENTS_PER_RUN {
            list.pop_front();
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
        assert_eq!(m.skipped, 1);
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
        m.upsert_run(Run { id: "run/1".into(), agent: "a".into(), outcome: "failed".into(), started_at: Some(1.into()), attention: Some(AttentionInfo::default()), ..Run::default() });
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
}

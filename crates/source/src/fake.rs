//! A fake Fleet Channel source: the protocol's server side, in memory. Tests
//! use it in-process ([`FakeFleet::serve`], or [`FakeFleet::serve_tls`] for
//! `wss://` with a certificate of the test's own); `bg-fake-source` runs it on a
//! port or on stdio, optionally playing runs in a loop, for demos without the
//! agent console.
//!
//! It answers as the console is specified to (plan "Fleet Channel protocol
//! v1"): a snapshot on join, `action` replies with Control refusing by
//! default, `step_in` with a spawn spec, `read` with a text view, and
//! `run:<id>` joins. [`FakeState::desk`] makes it agent-desk's decision
//! queue instead (topic `queue`; see [`crate::fakedesk`]).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::{Message, handshake::server};

use crate::fakedesk::{self, DeskActor};
use crate::frame::Frame;
use crate::model::{ActionReply, Agent, AttentionInfo, Event, HistoryRun, LastRun, Live, Model, Run, SourceInfo, Spawn, Tokens, Trigger, run_path};
use crate::text;

/// What `run_now` and `enqueue_job` do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// The console's default: refuse, naming the agent.
    Refuse,
    /// The test Command helper: accept.
    Accept,
    /// The console with ask control on: `enqueue_job` is accepted with a
    /// job id (`FakeState::jobs`; `play_ask_run` plays its run), anything
    /// else is refused, as the helper does.
    Ask,
}

pub struct Inner {
    pub model: Model,
    pub token: Option<String>,
    pub control: Control,
    /// Answer `read` (else reply `error`, so clients fall back).
    pub read: bool,
    /// Answer `history` (else reply `error`: an older console).
    pub history: bool,
    /// `history` requests received.
    pub history_asks: Vec<Value>,
    /// Close the channel (`phx_close`) on this many `history` requests
    /// instead of answering (a source that crashes on it).
    pub history_close: u32,
    /// Every `action` payload received.
    pub actions: Vec<Value>,
    /// The jobs `enqueue_job` made under [`Control::Ask`]: `{job_id, agent, message}`.
    pub jobs: Vec<Value>,
    pub joins: u64,
    /// Raw records the snapshot lists carry besides the model's: `(list, record)`.
    /// For a record that won't parse (fleet topic only).
    pub raw_snapshot: Vec<(String, Value)>,
    /// The topic served: `fleet`, or `queue` (a Desk).
    pub topic: String,
    /// A Desk's connected actor.
    pub desk_actor: DeskActor,
    /// Replaces the program (the first argv entry) of a `step_in` spawn: a test names one that
    /// cannot exist outside it (an absolute path in its temp dir), so no real launcher runs.
    pub step_in_program: Option<String>,
    conns: Vec<mpsc::Sender<Frame>>,
}

/// The fake's state, shared by its connections.
#[derive(Clone)]
pub struct FakeState(pub Arc<Mutex<Inner>>);

impl FakeState {
    pub fn new(model: Model) -> FakeState {
        FakeState(Arc::new(Mutex::new(Inner {
            model,
            token: None,
            control: Control::Refuse,
            read: true,
            history: true,
            history_asks: Vec::new(),
            history_close: 0,
            actions: Vec::new(),
            jobs: Vec::new(),
            joins: 0,
            raw_snapshot: Vec::new(),
            topic: "fleet".into(),
            desk_actor: DeskActor::Person,
            step_in_program: None,
            conns: Vec::new(),
        })))
    }

    /// A fake agent-desk: topic `queue`, these items, seen by `actor`.
    pub fn desk(items: Vec<crate::model::Item>, actor: DeskActor) -> FakeState {
        let s = FakeState::new(fakedesk::desk_model(items, actor));
        {
            let mut g = s.0.lock().unwrap();
            g.topic = "queue".into();
            g.desk_actor = actor;
        }
        s
    }

    /// The topic served.
    pub fn topic(&self) -> String {
        self.0.lock().unwrap().topic.clone()
    }

    /// A fake deploy-control: topic `deploys`, this model. Its token (if
    /// any) must come as `Authorization: Bearer`; one in the URL is refused.
    pub fn deploys(model: Model) -> FakeState {
        let s = FakeState::new(model);
        s.0.lock().unwrap().topic = "deploys".into();
        s
    }

    /// A fake `bg-signoz`: topic `signoz`, these alerts. It answers no
    /// `read` and takes no action, as the adapter.
    pub fn signoz(alerts: Vec<crate::signoz::Alert>) -> FakeState {
        let s = FakeState::new(crate::fakesignoz::signoz_model(alerts));
        s.0.lock().unwrap().topic = "signoz".into();
        s
    }

    /// An alert changed (fired, recovered): into the model, pushed as `alert`.
    pub fn push_alert(&self, a: crate::signoz::Alert) {
        self.0.lock().unwrap().model.upsert_alert(a.clone());
        self.broadcast("alert", json!({ "alert": a }));
    }

    /// The model as it is now.
    pub fn model(&self) -> Model {
        self.0.lock().unwrap().model.clone()
    }

    /// A Deploys record changed: into the model, pushed as its kind.
    pub fn push_deploy(&self, r: crate::DeployRecord) {
        let (event, payload) = crate::fakedeploys::push_of(&r);
        r.apply(&mut self.0.lock().unwrap().model);
        self.broadcast(event, payload);
    }

    /// The restore fence changed: pushed as `fence`.
    pub fn set_fence(&self, fenced: bool) {
        self.0.lock().unwrap().model.fenced = fenced;
        self.broadcast("fence", json!({ "fenced": fenced }));
    }

    /// A Desk item changed (filed, answered elsewhere, replied to): pushed
    /// as `item`, its `actions` and `attention` worked out for the actor.
    pub fn push_item(&self, mut i: crate::model::Item) {
        let actor = self.0.lock().unwrap().desk_actor;
        fakedesk::refresh(&mut i, actor);
        self.0.lock().unwrap().model.upsert_item(i.clone());
        self.broadcast("item", json!({ "item": i }));
    }

    pub fn with_token(self, t: &str) -> Self {
        self.0.lock().unwrap().token = Some(t.into());
        self
    }

    pub fn set_control(&self, c: Control) {
        self.0.lock().unwrap().control = c;
    }

    /// Make `step_in` spawns run `program` in place of `agent-<name>-interactive`.
    pub fn set_step_in_program(&self, program: &str) {
        self.0.lock().unwrap().step_in_program = Some(program.into());
    }

    pub fn set_read(&self, on: bool) {
        self.0.lock().unwrap().read = on;
    }

    pub fn set_history(&self, on: bool) {
        self.0.lock().unwrap().history = on;
    }

    pub fn set_history_close(&self, n: u32) {
        self.0.lock().unwrap().history_close = n;
    }

    pub fn history_asks(&self) -> Vec<Value> {
        self.0.lock().unwrap().history_asks.clone()
    }

    /// The jobs asked for under [`Control::Ask`], oldest first.
    pub fn jobs(&self) -> Vec<Value> {
        self.0.lock().unwrap().jobs.clone()
    }

    /// Make an agent askable (it lists `enqueue_job`) or not, and push it.
    pub fn set_askable(&self, agent: &str, on: bool) {
        let a = self.0.lock().unwrap().model.agents.get(&format!("agent/{agent}")).cloned();
        if let Some(mut a) = a {
            a.actions.retain(|x| x != "enqueue_job");
            if on {
                a.actions.push("enqueue_job".into());
            }
            self.push_agent(a);
        }
    }

    pub fn actions(&self) -> Vec<Value> {
        self.0.lock().unwrap().actions.clone()
    }

    pub fn joins(&self) -> u64 {
        self.0.lock().unwrap().joins
    }

    /// Make the next fleet snapshots carry `record` in `list` (`"agents"`,
    /// `"runs"`) as sent, parsed or not.
    pub fn add_raw_snapshot_record(&self, list: &str, record: Value) {
        self.0.lock().unwrap().raw_snapshot.push((list.into(), record));
    }

    /// Push a frame as is (`event`, `payload`), whatever it holds: a record
    /// that won't parse, say. Not added to the model.
    pub fn push_raw(&self, event: &str, payload: Value) {
        self.broadcast(event, payload);
    }

    fn broadcast(&self, event: &str, payload: Value) {
        let mut g = self.0.lock().unwrap();
        let f = Frame::new(None, None, &g.topic, event, payload);
        g.conns.retain(|c| c.send(f.clone()).is_ok());
    }

    pub fn push_agent(&self, a: Agent) {
        self.0.lock().unwrap().model.upsert_agent(a.clone());
        self.broadcast("agent", json!({ "agent": a }));
    }

    pub fn push_run(&self, r: Run) {
        self.0.lock().unwrap().model.upsert_run(r.clone());
        self.broadcast("run", json!({ "run": r }));
    }

    pub fn push_event(&self, run_id: &str, e: Event) {
        self.0.lock().unwrap().model.add_event(run_id, e.clone());
        self.broadcast("event", json!({ "run_id": run_id.trim_start_matches("run/"), "event": e }));
    }

    /// The console deleted a run's ledger row (it took no job).
    pub fn remove_run(&self, run_id: &str) {
        self.0.lock().unwrap().model.remove_run(run_id);
        self.broadcast("run_removed", json!({ "run_id": run_id.trim_start_matches("run/") }));
    }

    /// End every client's session with `phx_error` on the topic, and a
    /// reason in its payload (as `bg-signoz` does when SigNoz stops answering).
    pub fn close_channel(&self, reason: &str) {
        self.broadcast("phx_error", json!({ "reason": reason }));
    }

    /// Close every connection (clients reconnect).
    pub fn drop_all(&self) {
        self.0.lock().unwrap().conns.clear();
    }

    fn register(&self) -> mpsc::Receiver<Frame> {
        let (tx, rx) = mpsc::channel();
        self.0.lock().unwrap().conns.push(tx);
        rx
    }

    /// The replies to one client frame.
    pub fn handle(&self, f: &Frame) -> Vec<Frame> {
        let mut g = self.0.lock().unwrap();
        let reply = |status: &str, v: Value| vec![Frame::reply_to(f, status, v)];
        if g.topic == "signoz" {
            return match (f.topic.as_str(), f.event.as_str()) {
                ("phoenix", "heartbeat") | (_, "phx_leave") => reply("ok", json!({})),
                ("signoz", "phx_join") => {
                    g.joins += 1;
                    reply("ok", crate::fakesignoz::join_reply(&g.model))
                }
                ("signoz", "action") => {
                    g.actions.push(f.payload.clone());
                    reply("error", json!({"reason": "SigNoz nodes take no actions"}))
                }
                (_, event) => reply("error", json!({"reason": format!("unknown event {event:?}")})),
            };
        }
        if g.topic == "deploys" {
            return match (f.topic.as_str(), f.event.as_str()) {
                ("phoenix", "heartbeat") | (_, "phx_leave") => reply("ok", json!({})),
                ("deploys", "phx_join") => {
                    g.joins += 1;
                    reply("ok", crate::fakedeploys::join_reply(&g.model))
                }
                ("deploys", "read") => {
                    let node = f.payload.get("node").and_then(Value::as_str).unwrap_or("");
                    match crate::fakedeploys::read(&g.model, node) {
                        Ok(t) if g.read => reply("ok", json!({ "text": t })),
                        Ok(_) => reply("error", json!({"reason": "unknown_event"})),
                        Err(reason) => reply("error", json!({ "reason": reason })),
                    }
                }
                ("deploys", "action") => {
                    g.actions.push(f.payload.clone());
                    let node = f.payload.get("node").and_then(Value::as_str).unwrap_or("");
                    let action = f.payload.get("action").and_then(Value::as_str).unwrap_or("");
                    let args = f.payload.get("args").cloned().unwrap_or(json!({}));
                    match crate::fakedeploys::act(&g.model, node, action, &args) {
                        Ok((r, changes)) => {
                            for c in changes {
                                let (event, payload) = crate::fakedeploys::push_of(&c);
                                c.apply(&mut g.model);
                                let push = Frame::new(None, None, "deploys", event, payload);
                                g.conns.retain(|conn| conn.send(push.clone()).is_ok());
                            }
                            reply("ok", json!({ "result": r }))
                        }
                        Err(reason) => reply("error", json!({ "reason": reason })),
                    }
                }
                _ => reply("error", json!({"reason": "unknown_event"})),
            };
        }
        if g.topic == "queue" {
            return match (f.topic.as_str(), f.event.as_str()) {
                ("phoenix", "heartbeat") | (_, "phx_leave") => reply("ok", json!({})),
                ("queue", "phx_join") => {
                    g.joins += 1;
                    reply("ok", json!({"source": g.model.source, "items": g.model.active_items()}))
                }
                ("queue", "read") => {
                    let node = f.payload.get("node").and_then(Value::as_str).unwrap_or("");
                    match g.model.items.get(node).filter(|_| g.read) {
                        Some(_) => reply("ok", json!({ "text": text::node_text(&g.model, "desk", node) })),
                        None if !g.read => reply("error", json!({"reason": "unknown event \"read\""})),
                        None => reply("error", json!({"reason": format!("unknown node {node:?}")})),
                    }
                }
                ("queue", "action") => {
                    g.actions.push(f.payload.clone());
                    let node = f.payload.get("node").and_then(Value::as_str).unwrap_or("");
                    let action = f.payload.get("action").and_then(Value::as_str).unwrap_or("");
                    let args = f.payload.get("args").cloned().unwrap_or(json!({}));
                    match fakedesk::act(&g.model, g.desk_actor, node, action, &args) {
                        Ok((r, changed)) => {
                            if let Some(i) = changed {
                                g.model.upsert_item(i.clone());
                                let push = Frame::new(None, None, "queue", "item", json!({ "item": i }));
                                g.conns.retain(|c| c.send(push.clone()).is_ok());
                            }
                            reply("ok", json!({ "result": r }))
                        }
                        Err(reason) => reply("error", json!({ "reason": reason })),
                    }
                }
                _ => reply("error", json!({"reason": format!("unknown event {:?}", f.event)})),
            };
        }
        match (f.topic.as_str(), f.event.as_str()) {
            ("phoenix", "heartbeat") => reply("ok", json!({})),
            ("fleet", "phx_join") => {
                g.joins += 1;
                let mut snap = g.model.to_snapshot();
                for (list, rec) in &g.raw_snapshot {
                    if let Some(a) = snap.get_mut(list).and_then(Value::as_array_mut) {
                        a.push(rec.clone());
                    }
                }
                reply("ok", snap)
            }
            (_, "phx_leave") => reply("ok", json!({})),
            ("fleet", "history") => {
                g.history_asks.push(f.payload.clone());
                if g.history_close > 0 {
                    g.history_close -= 1;
                    return vec![Frame::new(f.join_ref.as_deref(), None, "fleet", "phx_close", json!({}))];
                }
                if !g.history {
                    return reply("error", json!({"reason": "unknown event \"history\""}));
                }
                reply("ok", history_reply(&g.model, &f.payload))
            }
            ("fleet", "read") => {
                let node = f.payload.get("node").and_then(Value::as_str).unwrap_or("");
                if !g.read {
                    return reply("error", json!({"reason": "unknown event read"}));
                }
                match text::node_text(&g.model, "portal", node) {
                    Some(t) => reply("ok", json!({ "text": t })),
                    None => reply("error", json!({"reason": format!("no node {node}")})),
                }
            }
            ("fleet", "action") => {
                g.actions.push(f.payload.clone());
                let node = f.payload.get("node").and_then(Value::as_str).unwrap_or("");
                let action = f.payload.get("action").and_then(Value::as_str).unwrap_or("");
                match act(&g.model, g.control, node, action) {
                    Ok(mut r) => {
                        if let (Some(p), Some(s)) = (&g.step_in_program, r.spawn.as_mut())
                            && let Some(a0) = s.argv.first_mut()
                        {
                            *a0 = p.clone();
                        }
                        if let Some(j) = &r.job_id {
                            let agent = node.trim_start_matches("agent/");
                            let message = f.payload.pointer("/args/message").cloned().unwrap_or(Value::Null);
                            g.jobs.push(json!({ "job_id": j, "agent": agent, "message": message }));
                        }
                        reply("ok", json!({ "result": r }))
                    }
                    Err(reason) => reply("error", json!({ "reason": reason })),
                }
            }
            (topic, "phx_join") if topic.starts_with("run:") => {
                let path = run_path(&topic["run:".len()..]);
                match (g.model.runs.get(&path), g.model.history.get(&path)) {
                    (Some(r), _) => reply("ok", json!({"run": r, "events": g.model.events_of(&path)})),
                    // An older run, known from the history only: its record
                    // and a made-up timeline.
                    (None, Some(h)) => {
                        let (r, events) = synth_run(&g.model, h);
                        reply("ok", json!({"run": r, "events": events}))
                    }
                    _ => reply("error", json!({"reason": "no such run"})),
                }
            }
            _ => reply("error", json!({"reason": format!("unknown event {}", f.event)})),
        }
    }
}

/// Most rows a `history` reply carries (then `truncated`).
pub const HISTORY_ROWS: usize = 5000;

/// The `history` reply: `{since, until, runs, truncated?}`, oldest first.
pub fn history_reply(m: &Model, ask: &Value) -> Value {
    let until = now();
    let since = ask.get("since").and_then(Value::as_u64).unwrap_or(until - 7 * 86_400);
    let agents: Option<Vec<&str>> = ask.get("agents").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect());
    let mut rows: Vec<&HistoryRun> = m.history.values().filter(|h| h.started() >= since as f64 && agents.as_ref().is_none_or(|a| a.contains(&h.agent.as_str()))).collect();
    rows.sort_by(|a, b| a.started().total_cmp(&b.started()));
    let truncated = rows.len() > HISTORY_ROWS;
    let rows: Vec<Value> = rows
        .into_iter()
        .rev()
        .take(HISTORY_ROWS)
        .rev()
        .map(|h| {
            // As the console sends them: no deadline (not in the reply).
            let mut v = serde_json::to_value(h).unwrap_or_default();
            if let Some(o) = v.as_object_mut() {
                o.remove("deadline_at");
            }
            v
        })
        .collect();
    json!({"since": since, "until": until, "runs": rows, "truncated": truncated})
}

/// A run known from the history only, as a `run:<id>` join gives it.
fn synth_run(m: &Model, h: &HistoryRun) -> (Run, Vec<Event>) {
    let agent = m.agents.get(&format!("agent/{}", h.agent));
    let failed = matches!(h.outcome.as_str(), "failed" | "interrupted");
    let run = Run {
        id: h.path(),
        run_id: h.run_id.clone(),
        agent: h.agent.clone(),
        host: agent.and_then(|a| a.host.clone()),
        outcome: h.outcome.clone(),
        failure_reason: h.failure_reason.clone(),
        started_at: h.started_at.clone(),
        ended_at: h.ended_at.clone(),
        deadline_at: h.deadline_at.clone(),
        turns: h.turns,
        cost_usd: h.cost_usd,
        model: agent.and_then(|a| a.model.clone()),
        session_id: Some(format!("{}-5e55-{}", &h.run_id[..h.run_id.len().min(8)], &h.run_id[h.run_id.len().saturating_sub(4)..])),
        subjects: h.extra.get("subjects").and_then(Value::as_array).cloned().unwrap_or_default(),
        attention: failed.then(|| AttentionInfo { reason: h.outcome.clone(), text: h.failure_reason.clone().unwrap_or_default(), ..AttentionInfo::default() }),
        ..Run::default()
    };
    let start = h.started();
    let end = h.ended().unwrap_or(start);
    let turns = h.turns.unwrap_or(3).max(1);
    let tools = tools_for(&h.agent);
    let mut events = Vec::new();
    let mut seq = 1;
    let steps = (turns * 3 + 2) as f64;
    let mut push = |events: &mut Vec<Event>, i: f64, kind: &str, turn: Option<u64>, tool: Option<&str>, summary: String, is_error: Option<bool>| {
        let frac = (i / steps).min(1.0);
        events.push(Event {
            seq: Some(seq),
            at: serde_json::Number::from_f64((start + (end - start) * frac).floor()),
            kind: kind.into(),
            turn,
            tool: tool.map(String::from),
            cost_usd: h.cost_usd.map(|c| (c * frac * 10_000.0).round() / 10_000.0),
            tokens: turn.map(|t| Tokens { input: 4_000 * t, out: 600 * t, ..Tokens::default() }),
            summary,
            is_error,
            ..Event::default()
        });
        seq += 1;
    };
    push(&mut events, 0.0, "init", None, None, "session started".into(), None);
    let mut i = 1.0;
    for t in 1..=turns {
        push(&mut events, i, "turn", Some(t), None, format!("turn {t}"), None);
        let tool = tools[(t as usize * 7 + h.run_id.len()) % tools.len()];
        push(&mut events, i + 1.0, "tool", Some(t), Some(tool), tool.into(), None);
        push(&mut events, i + 2.0, "tool_done", Some(t), Some(tool), format!("{tool} done"), Some(false));
        i += 3.0;
    }
    let summary = match h.outcome.as_str() {
        "succeeded" => format!("success · {turns} turns"),
        _ => h.failure_reason.clone().unwrap_or_else(|| h.outcome.clone()),
    };
    push(&mut events, steps, if h.outcome == "succeeded" { "result" } else { "error" }, None, None, summary, Some(h.outcome != "succeeded"));
    (run, events)
}

/// The agent a node is or belongs to.
fn agent_of<'m>(m: &'m Model, node: &str) -> Option<(&'m Agent, Option<&'m Run>)> {
    if let Some(a) = m.agents.get(node) {
        return Some((a, None));
    }
    let r = m.runs.get(node)?;
    m.agents.get(&r.agent_path()).map(|a| (a, Some(r)))
}

/// What the console's `Fleet` actions answer.
pub fn act(m: &Model, control: Control, node: &str, action: &str) -> Result<ActionReply, String> {
    let (agent, run) = agent_of(m, node).ok_or_else(|| format!("no node {node}"))?;
    if !agent.actions.iter().any(|a| a == action) {
        return Err(format!("{node} has no action {action}"));
    }
    match action {
        "step_in" => {
            // The run asked for, else the agent's newest run with a session.
            let run = run.or_else(|| m.runs_of(&agent.name).into_iter().find(|r| r.session_id.is_some()));
            let mut argv = vec![format!("agent-{}-interactive", agent.name)];
            if let Some(sid) = run.and_then(|r| r.session_id.clone()) {
                argv.extend(["--resume".to_string(), sid]);
            }
            Ok(ActionReply {
                status: "accepted".into(),
                message: format!("step in to {} on {}", agent.name, agent.host.clone().unwrap_or_default()),
                spawn: Some(Spawn {
                    host: agent.host.clone().unwrap_or_default(),
                    argv,
                    cwd: Some(format!("/var/lib/agent-{}", agent.name)),
                    title: format!("{} (step in)", agent.name),
                    ..Spawn::default()
                }),
                ..ActionReply::default()
            })
        }
        _ => Ok(match control {
            Control::Refuse => ActionReply { status: "refused".into(), message: format!("control disabled: {action} for {} not run", agent.name), ..ActionReply::default() },
            Control::Accept => ActionReply { status: "accepted".into(), message: "ok".into(), ..ActionReply::default() },
            Control::Ask if action == "enqueue_job" => ActionReply {
                status: "accepted".into(),
                message: format!("queued for {}", agent.name),
                job_id: Some(format!("ask-{}-{:08x}", now(), fastrand::u32(..))),
                ..ActionReply::default()
            },
            Control::Ask => ActionReply { status: "refused".into(), message: format!("{action} for {} is not run: only enqueue_job is", agent.name), ..ActionReply::default() },
        }),
    }
}

/// A websocket server on `addr` ("127.0.0.1:0" for a free port).
pub struct FakeFleet {
    pub addr: SocketAddr,
    pub state: FakeState,
    stop: Arc<AtomicBool>,
    /// `wss://` ([`FakeFleet::serve_tls`]).
    tls: bool,
}

impl FakeFleet {
    pub fn serve(addr: &str, state: FakeState) -> std::io::Result<FakeFleet> {
        FakeFleet::listen(addr, state, None)
    }

    /// The same over TLS (`wss://`), with `tls`'s certificate. A client
    /// that refuses the certificate just ends its connection.
    pub fn serve_tls(addr: &str, state: FakeState, tls: Arc<rustls::ServerConfig>) -> std::io::Result<FakeFleet> {
        FakeFleet::listen(addr, state, Some(tls))
    }

    fn listen(addr: &str, state: FakeState, tls: Option<Arc<rustls::ServerConfig>>) -> std::io::Result<FakeFleet> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st, secure) = (state.clone(), stop.clone(), tls.is_some());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if st.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let s = s.clone();
                let tls = tls.clone();
                std::thread::spawn(move || match tls {
                    None => connection(s, stream),
                    Some(cfg) => {
                        if let Some(t) = tls_accept(cfg, stream) {
                            connection(s, t)
                        }
                    }
                });
            }
        });
        Ok(FakeFleet { addr, state, stop, tls: secure })
    }

    pub fn url(&self) -> String {
        let path = match self.state.topic().as_str() {
            "queue" => "desk",
            "deploys" => "deploy",
            "signoz" => "signoz",
            _ => "fleet",
        };
        format!("{}://{}/{path}/socket/websocket", if self.tls { "wss" } else { "ws" }, self.addr)
    }
}

/// The server's TLS handshake, blocking (bounded by 5 s); `None` when the
/// client gave up on it (an untrusted certificate).
fn tls_accept(cfg: Arc<rustls::ServerConfig>, mut tcp: TcpStream) -> Option<rustls::StreamOwned<rustls::ServerConnection, TcpStream>> {
    tcp.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut conn = rustls::ServerConnection::new(cfg).ok()?;
    while conn.is_handshaking() {
        match conn.complete_io(&mut tcp) {
            Ok((0, 0)) | Err(_) => return None,
            Ok(_) => {}
        }
    }
    tcp.set_read_timeout(None).ok()?;
    Some(rustls::StreamOwned::new(conn, tcp))
}

/// A connection's socket, plain or TLS: the poll timeout goes on the TCP
/// socket under it.
trait Conn: Read + Write {
    fn tcp(&self) -> &TcpStream;
}

impl Conn for TcpStream {
    fn tcp(&self) -> &TcpStream {
        self
    }
}

impl Conn for rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
}

impl Drop for FakeFleet {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.state.drop_all();
        let _ = TcpStream::connect(self.addr);
    }
}

fn query_param(uri: &str, key: &str) -> Option<String> {
    let q = uri.split_once('?')?.1;
    q.split('&').find_map(|kv| kv.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| unpercent(v)))
}

fn unpercent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(h) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(h);
            i += 3;
            continue;
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[allow(clippy::result_large_err, reason = "tungstenite's callback signature")]
fn connection(state: FakeState, stream: impl Conn) {
    let want = state.0.lock().unwrap().token.clone();
    let deploys = state.topic() == "deploys";
    let check = |req: &server::Request, resp: server::Response| -> Result<server::Response, server::ErrorResponse> {
        let uri = req.uri().to_string();
        let refuse = |status: u16, why: &str| Err(tungstenite::http::Response::builder().status(status).body(Some(why.into())).unwrap());
        if deploys {
            // As deploy-control: a credential only in the header, never a URL.
            let bearer = req.headers().get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).map(String::from);
            return match (&want, query_param(&uri, "token"), req.headers().contains_key("origin")) {
                (_, Some(_), _) => refuse(400, "credential_in_url"),
                (_, _, true) => refuse(403, "forbidden"),
                (Some(t), _, _) if bearer.as_deref() != Some(t.as_str()) => refuse(401, "invalid_credential"),
                _ => Ok(resp),
            };
        }
        match &want {
            Some(t) if query_param(&uri, "token").as_deref() != Some(t.as_str()) => Err(tungstenite::http::Response::builder().status(403).body(Some("bad token".into())).unwrap()),
            _ => Ok(resp),
        }
    };
    let Ok(mut ws) = tungstenite::accept_hdr(stream, check) else { return };
    let _ = ws.get_ref().tcp().set_read_timeout(Some(Duration::from_millis(20)));
    let pushes = state.register();
    let topic = state.topic();
    let mut joined = false;
    loop {
        match ws.read() {
            Ok(Message::Text(t)) => {
                let Ok(f) = Frame::decode(&t) else { continue };
                if f.topic == topic && f.event == "phx_join" {
                    joined = true;
                }
                for r in state.handle(&f) {
                    if ws.send(Message::Text(r.encode().into())).is_err() {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => return,
        }
        loop {
            match pushes.try_recv() {
                Ok(f) => {
                    if joined && ws.send(Message::Text(f.encode().into())).is_err() {
                        return;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                // drop_all: hang up without a close frame, like a dead server.
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
    }
}

/// Serve the frames as lines on stdin/stdout (the `command=` transport).
pub fn serve_stdio(state: FakeState) {
    use std::io::{BufRead as _, Write as _};
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let pushes = state.register();
    let joined = Arc::new(AtomicBool::new(false));
    let (o, j) = (out.clone(), joined.clone());
    std::thread::spawn(move || {
        for f in pushes {
            if j.load(Ordering::SeqCst) {
                let mut o = o.lock().unwrap();
                let _ = writeln!(o, "{}", f.encode());
                let _ = o.flush();
            }
        }
    });
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(f) = Frame::decode(&line) else { continue };
        let replies = state.handle(&f);
        let mut o = out.lock().unwrap();
        for r in replies {
            let _ = writeln!(o, "{}", r.encode());
        }
        let _ = o.flush();
        if f.topic == state.topic() && f.event == "phx_join" {
            joined.store(true, Ordering::SeqCst);
        }
    }
}

static SEQ: AtomicU64 = AtomicU64::new(1000);

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn agent(name: &str, host: &str, kind: &str, cal: Option<&str>, model: &str) -> Agent {
    Agent {
        id: format!("agent/{name}"),
        name: name.into(),
        host: Some(host.into()),
        trigger: Some(Trigger { kind: kind.into(), on_calendar: cal.map(String::from), ..Trigger::default() }),
        model: Some(model.into()),
        slots: json!(1),
        riglets: vec![json!("portal-o11y"), json!("gh")],
        outputs: vec![json!({"kind": "slack", "name": "#agents"})],
        actions: ["run_now", "enqueue_job", "step_in"].map(String::from).to_vec(),
        ..Agent::default()
    }
}

/// A finished run.
pub fn finished_run(agent: &str, id: &str, outcome: &str, started: u64, secs: u64, reason: Option<&str>) -> Run {
    let failed = matches!(outcome, "failed" | "interrupted");
    Run {
        id: run_path(id),
        run_id: id.into(),
        agent: agent.into(),
        host: Some("netc-man-agents-1".into()),
        outcome: outcome.into(),
        failure_reason: reason.map(String::from),
        started_at: Some(started.into()),
        ended_at: Some((started + secs).into()),
        turns: Some(4),
        cost_usd: Some(0.0123 * secs as f64),
        model: Some("claude-opus-5-5".into()),
        session_id: Some(format!("5e55{id}")),
        attention: failed.then(|| AttentionInfo { reason: outcome.into(), text: reason.unwrap_or(outcome).into(), ..AttentionInfo::default() }),
        ..Run::default()
    }
}

/// The demo fleet: the plan's three agents, a few finished runs (one
/// failed), and one live run with events.
pub fn demo_model() -> Model {
    let t = now();
    let mut m = Model { source: SourceInfo { name: "portal".into(), protocol: 1, ..SourceInfo::default() }, ..Model::default() };
    let host = "netc-man-agents-1";
    for a in [
        agent("o11y-triage", host, "webhook", None, "opus"),
        agent("portal-review-database", host, "manual", None, "sonnet"),
        agent("morning-report", host, "timer", Some("07:00"), "haiku"),
    ] {
        m.upsert_agent(a);
    }
    m.upsert_run(finished_run("morning-report", "a1b2c3d4e5f60718", "succeeded", t - 7200, 185, None));
    m.upsert_run(finished_run("portal-review-database", "b2c3d4e5f6071829", "failed", t - 1800, 600, Some("timeout: deadline passed after 600s")));
    m.upsert_run(finished_run("o11y-triage", "c3d4e5f60718293a", "succeeded", t - 5400, 95, None));
    let live = Run {
        id: "run/d4e5f60718293a4b".into(),
        run_id: "d4e5f60718293a4b".into(),
        agent: "o11y-triage".into(),
        host: Some(host.into()),
        outcome: "running".into(),
        started_at: Some((t - 40).into()),
        deadline_at: Some((t + 560).into()),
        model: Some("claude-opus-5-5".into()),
        session_id: Some("5e55d4e5".into()),
        live: Some(Live { turn: Some(3), tool: Some("Bash".into()), cost_usd: Some(0.18), last_event_at: Some((t - 2).into()), ..Live::default() }),
        ..Run::default()
    };
    m.upsert_run(live);
    let steps = [
        ("init", None, None, "session started"),
        ("turn", Some(1), None, "turn 1"),
        ("tool", Some(1), Some("Read"), "Read"),
        ("tool_done", Some(1), Some("Read"), "Read done"),
        ("turn", Some(2), None, "turn 2"),
        ("tool", Some(2), Some("Grep"), "Grep"),
        ("tool_done", Some(2), Some("Grep"), "Grep done"),
        ("turn", Some(3), None, "turn 3"),
        ("tool", Some(3), Some("Bash"), "Bash"),
    ];
    for (i, (kind, turn, tool, summary)) in steps.into_iter().enumerate() {
        m.add_event(
            "d4e5f60718293a4b",
            Event {
                seq: Some(i as u64 + 1),
                at: Some((t - 40 + i as u64 * 4).into()),
                kind: kind.into(),
                turn,
                tool: tool.map(String::from),
                summary: summary.into(),
                ..Event::default()
            },
        );
    }
    for a in m.agents.clone().into_values() {
        let runs = m.runs_of(&a.name);
        let live_runs = runs.iter().filter(|r| r.is_running()).count() as u64;
        let last = runs.iter().find(|r| !r.is_running()).map(|r| LastRun {
            id: r.id.clone(),
            outcome: r.outcome.clone(),
            started_at: r.started_at.clone(),
            ended_at: r.ended_at.clone(),
            ..LastRun::default()
        });
        m.upsert_agent(Agent { live_runs, last_run: last, ..a });
    }
    // A week of older runs, for `history` (not in the snapshot).
    for h in demo_history(t) {
        m.history.entry(h.path()).or_insert(h);
    }
    m
}

/// The demo agents' week: runs every few hours, ending before the
/// snapshot's runs (so those stay each agent's latest).
pub fn demo_history(now: u64) -> Vec<HistoryRun> {
    let mut rng = fastrand::Rng::with_seed(7);
    let mut out = Vec::new();
    for (name, every_h, like) in [("o11y-triage", 3.0, "o11y-triage"), ("portal-review-database", 2.0, "pr-review-database"), ("morning-report", 24.0, "morning-report")] {
        let s = spec(like).expect("a roster agent");
        let mut t = now as f64 - 7.0 * 86_400.0 + rng.f64() * every_h * 3600.0;
        while t < now as f64 - 4.0 * 3600.0 {
            let mut h = hist_row(&mut rng, s, t, json!("timer"));
            h.agent = name.into();
            if h.ended().is_some_and(|e| e < now as f64 - 3.0 * 3600.0) {
                out.push(h);
            }
            t += every_h * 3600.0 * (0.5 + rng.f64());
        }
    }
    out
}

/// A run of `agent` that starts and, after `after`, is deleted (it took no
/// job): `run`, then `run_removed`, sent twice as the console may. Returns
/// the run id.
pub fn play_removed_run(state: &FakeState, agent: &str, after: Duration) -> String {
    let id = format!("{:016x}", fastrand::u64(..));
    let run = Run {
        id: run_path(&id),
        run_id: id.clone(),
        agent: agent.into(),
        host: Some("netc-man-agents-1".into()),
        outcome: "running".into(),
        started_at: Some(now().into()),
        ..Run::default()
    };
    state.push_run(run);
    std::thread::sleep(after);
    state.remove_run(&id);
    state.remove_run(&id);
    id
}

/// Play one run of `agent` through the fake: begin, events every `step`,
/// then finish with `outcome`. Returns the run id.
pub fn play_run(state: &FakeState, agent: &str, outcome: &str, step: Duration) -> String {
    play_run_as(state, agent, outcome, step, None)
}

/// [`play_run`] for an ask: the run carries `job_id` (and trigger `operator`)
/// from its first push, as the console shows it once the ask unit has begun,
/// and the finished record carries `answer`. Returns the run id.
pub fn play_ask_run(state: &FakeState, agent: &str, job_id: &str, outcome: &str, answer: Option<&str>, step: Duration) -> String {
    play_run_as(state, agent, outcome, step, Some((job_id, answer)))
}

fn play_run_as(state: &FakeState, agent: &str, outcome: &str, step: Duration, ask: Option<(&str, Option<&str>)>) -> String {
    let id = format!("{:016x}", fastrand::u64(..));
    let t = now();
    let mut run = Run {
        id: run_path(&id),
        run_id: id.clone(),
        agent: agent.into(),
        host: Some("netc-man-agents-1".into()),
        outcome: "running".into(),
        started_at: Some(t.into()),
        session_id: Some(format!("5e55{}", &id[..8])),
        model: Some("claude-opus-5-5".into()),
        job_id: ask.map(|(j, _)| j.to_string()),
        trigger_kind: ask.map(|_| "operator".to_string()),
        ..Run::default()
    };
    let agent_rec = state.0.lock().unwrap().model.agents.get(&format!("agent/{agent}")).cloned();
    if let Some(a) = &agent_rec {
        state.push_agent(Agent { live_runs: a.live_runs + 1, ..a.clone() });
    }
    state.push_run(run.clone());
    let script = [
        ("init", 0, None),
        ("turn", 1, None),
        ("tool", 1, Some("Read")),
        ("tool_done", 1, Some("Read")),
        ("turn", 2, None),
        ("tool", 2, Some("Bash")),
        ("tool_done", 2, Some("Bash")),
        ("result", 2, None),
    ];
    let mut cost = 0.0;
    for (kind, turn, tool) in script {
        std::thread::sleep(step);
        cost += 0.04;
        let summary = match (kind, tool) {
            (_, Some(t)) if kind == "tool" => t.to_string(),
            (_, Some(t)) => format!("{t} done"),
            ("turn", _) => format!("turn {turn}"),
            ("init", _) => "session started".into(),
            _ => "result".into(),
        };
        let e = Event {
            seq: Some(SEQ.fetch_add(1, Ordering::SeqCst)),
            at: Some(now().into()),
            kind: kind.into(),
            turn: (turn > 0).then_some(turn),
            tool: tool.map(String::from),
            cost_usd: Some(cost),
            tokens: Some(Tokens { input: 1200 * turn, out: 300 * turn, ..Tokens::default() }),
            summary,
            ..Event::default()
        };
        state.push_event(&id, e);
        run.live = Some(Live {
            turn: (turn > 0).then_some(turn),
            tool: tool.filter(|_| kind == "tool").map(String::from),
            cost_usd: Some(cost),
            last_event_at: Some(now().into()),
            ..Live::default()
        });
        state.push_run(run.clone());
    }
    std::thread::sleep(step);
    let failed = matches!(outcome, "failed" | "interrupted");
    let end = now();
    let done = Run {
        outcome: outcome.into(),
        ended_at: Some(end.into()),
        turns: Some(2),
        cost_usd: Some(cost),
        live: None,
        answer: ask.and_then(|(_, a)| a).map(String::from),
        failure_reason: failed.then(|| "error_max_turns".into()),
        attention: failed.then(|| AttentionInfo { reason: outcome.into(), text: "error_max_turns".into(), ..AttentionInfo::default() }),
        ..run
    };
    state.push_run(done.clone());
    if let Some(a) = agent_rec {
        state.push_agent(Agent {
            live_runs: a.live_runs,
            last_run: Some(LastRun { id: done.id.clone(), outcome: outcome.into(), started_at: done.started_at.clone(), ended_at: done.ended_at.clone(), ..LastRun::default() }),
            ..a
        });
    }
    id
}

// ----- the fleet roster: a week of history and runs that keep coming -----

/// Tools an agent's runs call, by its kind (made up, shaped like the clan's).
pub fn tools_for(agent: &str) -> &'static [&'static str] {
    if agent.starts_with("pr-review") || agent.starts_with("portal-review") {
        &["Read", "Grep", "Glob", "Bash(gh pr diff)", "Bash(git log -p)", "mcp__github__get_pull_request", "mcp__github__get_file_contents"]
    } else if agent.starts_with("o11y") || agent.starts_with("rollout") {
        &["mcp__signoz__search_logs", "mcp__signoz__get_trace", "mcp__signoz__list_alerts", "mcp__signoz__query_metrics", "Bash(journalctl -u)", "Read"]
    } else {
        &["mcp__signoz__query_metrics", "mcp__github__list_pull_requests", "Read", "mcp__slack__post_message"]
    }
}

/// One agent of the roster: name, trigger kind, its detail, model,
/// timeout (s), duration range (minutes), failure rate.
struct Spec {
    name: &'static str,
    trigger: &'static str,
    detail: &'static str,
    model: &'static str,
    timeout: u64,
    dur: (f64, f64),
    fail: f64,
}

const ROSTER: &[Spec] = &[
    Spec { name: "pr-review-backend", trigger: "webhook", detail: "pull_request", model: "claude-opus-5-5", timeout: 1800, dur: (4.0, 20.0), fail: 0.06 },
    Spec { name: "pr-review-database", trigger: "webhook", detail: "pull_request", model: "claude-opus-5-5", timeout: 1800, dur: (3.0, 16.0), fail: 0.05 },
    Spec { name: "pr-review-react", trigger: "webhook", detail: "pull_request", model: "claude-opus-5-5", timeout: 1800, dur: (4.0, 22.0), fail: 0.07 },
    Spec { name: "pr-review-risk", trigger: "webhook", detail: "pull_request", model: "claude-opus-5-5", timeout: 1800, dur: (6.0, 28.0), fail: 0.14 },
    Spec { name: "pr-review-tests", trigger: "webhook", detail: "pull_request", model: "claude-opus-5-5", timeout: 1800, dur: (3.0, 14.0), fail: 0.05 },
    Spec { name: "o11y-observer", trigger: "timer", detail: "every 2h :10", model: "claude-sonnet-5-5", timeout: 1500, dur: (5.0, 14.0), fail: 0.07 },
    Spec { name: "o11y-triage", trigger: "webhook", detail: "signoz-alert", model: "claude-sonnet-5-5", timeout: 1500, dur: (6.0, 24.0), fail: 0.15 },
    Spec { name: "rollout-alert", trigger: "webhook", detail: "signoz-alert", model: "claude-opus-5-5", timeout: 1200, dur: (3.0, 10.0), fail: 0.10 },
    Spec { name: "morning-report", trigger: "timer", detail: "Mon..Fri 08:00", model: "claude-sonnet-5-5", timeout: 900, dur: (3.0, 7.0), fail: 0.05 },
];

const ROSTER_HOST: &str = "netc-man-staging-private-app-1";
const ALERTS: &[&str] = &["HighErrorRate cms-web", "p95 latency checkout", "5xx spike brand-builder", "queue depth sidekiq"];

fn spec(name: &str) -> Option<&'static Spec> {
    ROSTER.iter().find(|s| s.name == name)
}

/// An outcome and duration (s) for one run of `s`, as the mockups plan them.
fn plan(rng: &mut fastrand::Rng, s: &Spec) -> (&'static str, Option<&'static str>, f64) {
    let r = rng.f64();
    let mut dur = (s.dur.0 + rng.f64() * (s.dur.1 - s.dur.0)) * 60.0;
    if r < s.fail * 0.25 {
        ("failed", Some("timeout: deadline passed"), s.timeout as f64)
    } else if r < s.fail {
        dur *= 0.25 + rng.f64() * 0.7;
        ("failed", Some(if rng.bool() { "error_max_turns" } else { "error_during_execution" }), dur)
    } else if r < s.fail + 0.02 {
        dur *= 0.2 + rng.f64() * 0.6;
        ("interrupted", None, dur)
    } else {
        ("succeeded", None, dur)
    }
}

fn hist_row(rng: &mut fastrand::Rng, s: &Spec, start: f64, subject: Value) -> HistoryRun {
    let (outcome, reason, dur) = plan(rng, s);
    let turns = 1 + (dur / 90.0) as u64;
    let rate = if s.model.contains("opus") { 0.012 } else { 0.006 };
    let mut extra = crate::model::Extra::new();
    extra.insert("subjects".into(), json!([subject]));
    HistoryRun {
        run_id: format!("{:016x}", rng.u64(..)),
        agent: s.name.into(),
        outcome: outcome.into(),
        started_at: Some((start as u64).into()),
        ended_at: Some(((start + dur) as u64).into()),
        deadline_at: Some(((start as u64) + s.timeout).into()),
        turns: Some(turns),
        cost_usd: Some(((dur / 60.0) * rate * 10_000.0).round() / 10_000.0 + 0.01),
        failure_reason: reason.map(String::from),
        extra,
    }
}

/// UTC office hours of the mockups (08:00–19:00 PT, weekdays).
fn business(t: f64) -> bool {
    let day = (t / 86_400.0).floor() as i64;
    let h = ((t / 3600.0).floor() as i64).rem_euclid(24);
    let wd_pt = (if h < 8 { day - 1 } else { day } + 4).rem_euclid(7);
    !(2..15).contains(&h) && (1..=5).contains(&wd_pt)
}

/// The runs that would have started between `from` and `to`: the 2-hourly
/// observer, the weekday report, pull requests (all five reviewers) and
/// alerts, at the mockups' rates.
fn schedule(rng: &mut fastrand::Rng, from: f64, to: f64, boost: f64) -> Vec<HistoryRun> {
    let mut out = Vec::new();
    let mut t = (from / 7200.0).floor() * 7200.0 + 600.0;
    while t <= to {
        if t > from {
            out.push(hist_row(rng, spec("o11y-observer").unwrap(), t, json!("timer")));
        }
        t += 7200.0;
    }
    let mut t = (from / 86_400.0).floor() * 86_400.0 + 16.0 * 3600.0;
    while t <= to {
        let wd = ((t / 86_400.0).floor() as i64 + 4).rem_euclid(7);
        if t > from && (1..=5).contains(&wd) {
            out.push(hist_row(rng, spec("morning-report").unwrap(), t, json!("timer")));
        }
        t += 86_400.0;
    }
    let hours = (to - from) / 3600.0;
    let biz = business(to);
    if rng.f64() < (if biz { 0.9 } else { 0.07 }) * hours * boost {
        let pr = 700 + rng.u64(0..90);
        for s in ROSTER.iter().filter(|s| s.name.starts_with("pr-review")) {
            let at = to + rng.f64() * 20.0;
            out.push(hist_row(rng, s, at, json!({"kind": "pr", "repo": "portal", "number": pr})));
        }
    }
    if rng.f64() < (if biz { 0.22 } else { 0.09 }) * hours * boost {
        let alert = ALERTS[rng.usize(..ALERTS.len())];
        out.push(hist_row(rng, spec("o11y-triage").unwrap(), to, json!({"kind": "alert", "name": alert})));
        if rng.f64() < 0.35 {
            out.push(hist_row(rng, spec("rollout-alert").unwrap(), to + 5.0, json!({"kind": "alert", "name": alert})));
        }
    }
    if rng.f64() < 0.03 * hours * boost {
        out.push(hist_row(rng, spec("rollout-alert").unwrap(), to, json!("deploy rollout")));
    }
    out
}

/// A week of runs before `now` for the roster (deterministic for `seed`).
/// Runs that would still be going at `now` are left out (the live ones
/// come from [`play_fleet`]).
pub fn week_of_history(now: u64, seed: u64) -> Vec<HistoryRun> {
    let mut rng = fastrand::Rng::with_seed(seed);
    let now = now as f64;
    let mut out = Vec::new();
    let mut t = now - 7.0 * 86_400.0;
    while t < now {
        out.extend(schedule(&mut rng, t, t + 300.0, 1.0));
        t += 300.0;
    }
    out.retain(|h| h.ended().is_some_and(|e| e < now));
    out
}

/// The roster's agents: the mockups' nine (5 PR reviewers, 3 observability
/// agents, the morning report), with `timeout_secs`.
pub fn roster_agents() -> Vec<Agent> {
    ROSTER
        .iter()
        .map(|s| {
            let mut t = Trigger { kind: s.trigger.into(), ..Trigger::default() };
            if s.trigger == "timer" {
                t.on_calendar = Some(s.detail.into());
            } else {
                t.extra.insert("event".into(), json!(s.detail));
            }
            let mut a = Agent {
                id: format!("agent/{}", s.name),
                name: s.name.into(),
                host: Some(ROSTER_HOST.into()),
                trigger: Some(t),
                model: Some(s.model.into()),
                slots: json!(1),
                riglets: tools_for(s.name)
                    .iter()
                    .filter(|t| t.starts_with("mcp__"))
                    .map(|t| t.split("__").nth(1).unwrap_or(t))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .map(|r| json!(r))
                    .collect(),
                outputs: vec![json!({"kind": "slack", "name": "#agents"})],
                actions: ["run_now", "enqueue_job", "step_in"].map(String::from).to_vec(),
                ..Agent::default()
            };
            a.extra.insert("timeout_sec".into(), json!(s.timeout));
            a.extra.insert("max_turns".into(), json!(40));
            a
        })
        .collect()
}

/// The roster fleet: its agents, a week of history, and the latest finished
/// run of each agent (and a recent failure) as full runs, as a console's
/// snapshot holds them.
pub fn fleet_model(now: u64, seed: u64) -> Model {
    let mut m = Model { source: SourceInfo { name: "portal".into(), protocol: 1, ..SourceInfo::default() }, ..Model::default() };
    for a in roster_agents() {
        m.upsert_agent(a);
    }
    let hist = week_of_history(now, seed);
    for h in &hist {
        m.history.insert(h.path(), h.clone());
    }
    // The snapshot's runs: each agent's latest five finished.
    for a in roster_agents() {
        let mut mine: Vec<&HistoryRun> = hist.iter().filter(|h| h.agent == a.name).collect();
        mine.sort_by(|x, y| y.started().total_cmp(&x.started()));
        for h in mine.into_iter().take(5) {
            let (r, _) = synth_run(&m, h);
            m.upsert_run(r);
        }
    }
    refresh_agents(&mut m);
    m
}

/// Agents' `live_runs` and `last_run` from the runs.
fn refresh_agents(m: &mut Model) {
    for a in m.agents.clone().into_values() {
        let runs = m.runs_of(&a.name);
        let live_runs = runs.iter().filter(|r| r.is_running()).count() as u64;
        let last = runs.iter().find(|r| !r.is_running()).map(|r| LastRun {
            id: r.id.clone(),
            outcome: r.outcome.clone(),
            started_at: r.started_at.clone(),
            ended_at: r.ended_at.clone(),
            ..LastRun::default()
        });
        m.upsert_agent(Agent { live_runs, last_run: last.or(a.last_run.clone()), ..a });
    }
}

fn push_agent_of(state: &FakeState, name: &str) {
    let a = {
        let mut g = state.0.lock().unwrap();
        refresh_agents(&mut g.model);
        g.model.agents.get(&format!("agent/{name}")).cloned()
    };
    if let Some(a) = a {
        state.push_agent(a);
    }
}

/// How a played run goes.
#[derive(Clone, Debug)]
pub struct Play {
    pub outcome: &'static str,
    pub reason: Option<&'static str>,
    /// How long it runs (s, real time).
    pub secs: f64,
    /// Its deadline, from its start (s); a `timeout` runs until it.
    pub deadline: f64,
    pub subject: Value,
}

/// Play one run of `agent` in real time: `run`, events every 0.5–2.5 s
/// (turns, tools, `tool_done`, cumulative tokens and cost), then its end.
/// Blocks until it ends. Returns the run id.
pub fn play_live_run(state: &FakeState, agent: &str, p: Play, seed: u64) -> String {
    let mut rng = fastrand::Rng::with_seed(seed);
    let id = format!("{:016x}", rng.u64(..));
    let host = state.0.lock().unwrap().model.agents.get(&format!("agent/{agent}")).and_then(|a| a.host.clone()).unwrap_or_else(|| "netc-man-agents-1".into());
    let t0 = now();
    let model = spec(agent).map_or("claude-opus-5-5", |s| s.model);
    let mut run = Run {
        id: run_path(&id),
        run_id: id.clone(),
        agent: agent.into(),
        host: Some(host),
        outcome: "running".into(),
        started_at: Some(t0.into()),
        deadline_at: Some((t0 + p.deadline as u64).into()),
        session_id: Some(format!("{}-{:04x}-{:04x}", &id[..8], rng.u16(..), rng.u16(..))),
        model: Some(model.into()),
        subjects: vec![p.subject.clone()],
        live: Some(Live { turn: Some(0), ..Live::default() }),
        ..Run::default()
    };
    state.push_run(run.clone());
    push_agent_of(state, agent);
    let tools = tools_for(agent);
    let (rate_in, rate_out) = if model.contains("opus") { (5e-6, 25e-6) } else { (3e-6, 15e-6) };
    let (mut turn, mut tin, mut tout, mut cost) = (0u64, 0u64, 0u64, 0.0f64);
    let mut tool: Option<&str> = None;
    let started = std::time::Instant::now();
    let emit = |state: &FakeState, run: &mut Run, kind: &str, turn: u64, tool: Option<&str>, summary: String, is_error: Option<bool>, tin: u64, tout: u64, cost: f64| {
        let e = Event {
            seq: Some(SEQ.fetch_add(1, Ordering::SeqCst)),
            at: Some(now().into()),
            kind: kind.into(),
            turn: (turn > 0).then_some(turn),
            tool: tool.map(String::from),
            cost_usd: (cost > 0.0).then(|| (cost * 10_000.0).round() / 10_000.0),
            tokens: (tin > 0).then(|| Tokens { input: tin, out: tout, ..Tokens::default() }),
            summary,
            is_error,
            ..Event::default()
        };
        state.push_event(&run.id, e);
        run.live = Some(Live {
            turn: Some(turn),
            tool: tool.filter(|_| kind == "tool").map(String::from),
            cost_usd: (cost > 0.0).then_some(cost),
            tokens: (tin > 0).then(|| Tokens { input: tin, out: tout, ..Tokens::default() }),
            last_event_at: Some(now().into()),
            ..Live::default()
        });
        state.push_run(run.clone());
    };
    let sid = run.session_id.clone().unwrap_or_default();
    emit(state, &mut run, "init", 0, None, format!("{model} · session {}", &sid[..8.min(sid.len())]), None, 0, 0, 0.0);
    let mut last: &str = "init";
    while started.elapsed().as_secs_f64() < p.secs {
        std::thread::sleep(Duration::from_millis(500 + rng.u64(0..2000)));
        if started.elapsed().as_secs_f64() >= p.secs {
            break;
        }
        if last == "tool" {
            let ok = rng.f64() > 0.08;
            let t = tool.take().unwrap_or("Read");
            emit(state, &mut run, "tool_done", turn, Some(t), if ok { format!("{t} done") } else { format!("{t} error") }, Some(!ok), tin, tout, cost);
            last = "tool_done";
        } else if last == "init" || (last == "tool_done" && rng.f64() < 0.35) {
            turn += 1;
            let (i, o) = (2500 + rng.u64(0..9000), 150 + rng.u64(0..1400));
            tin += i;
            tout += o;
            cost += i as f64 * rate_in + o as f64 * rate_out;
            emit(state, &mut run, "turn", turn, None, format!("turn {turn}"), None, tin, tout, cost);
            last = "turn";
        } else {
            let t = tools[rng.usize(..tools.len())];
            tool = Some(t);
            emit(state, &mut run, "tool", turn, Some(t), t.into(), None, tin, tout, cost);
            last = "tool";
        }
    }
    let ok = p.outcome == "succeeded";
    let summary = if ok { format!("success · {turn} turns") } else { p.reason.unwrap_or(p.outcome).to_string() };
    emit(state, &mut run, if ok { "result" } else { "error" }, turn, None, summary, Some(!ok), tin, tout, cost);
    let failed = matches!(p.outcome, "failed" | "interrupted");
    let done = Run {
        outcome: p.outcome.into(),
        ended_at: Some(now().into()),
        turns: Some(turn),
        cost_usd: Some((cost * 10_000.0).round() / 10_000.0),
        live: None,
        failure_reason: p.reason.map(String::from),
        attention: failed.then(|| AttentionInfo { reason: p.outcome.into(), text: p.reason.unwrap_or(p.outcome).into(), ..AttentionInfo::default() }),
        ..run
    };
    state.push_run(done);
    push_agent_of(state, agent);
    id
}

/// Play the roster forever: a pull request every so often (all five
/// reviewers at once), alerts for the observability agents, the timers;
/// runs of 8–40 s with deadlines of 30–90 s, failures and timeouts
/// sometimes. Each run is a thread of its own; returns at once.
pub fn play_fleet(state: FakeState, seed: u64) {
    std::thread::spawn(move || {
        let mut rng = fastrand::Rng::with_seed(seed);
        let mut k: u64 = 0;
        loop {
            k += 1;
            let mut batch: Vec<(String, Value)> = Vec::new();
            match rng.u32(0..10) {
                0..=3 => {
                    let pr = json!({"kind": "pr", "repo": "portal", "number": 790 + k});
                    for s in ROSTER.iter().filter(|s| s.name.starts_with("pr-review")) {
                        batch.push((s.name.into(), pr.clone()));
                    }
                }
                4..=6 => {
                    let alert = json!({"kind": "alert", "name": ALERTS[rng.usize(..ALERTS.len())]});
                    batch.push(("o11y-triage".into(), alert.clone()));
                    if rng.bool() {
                        batch.push(("rollout-alert".into(), alert));
                    }
                }
                7 => batch.push(("o11y-observer".into(), json!("timer"))),
                8 => batch.push(("morning-report".into(), json!("timer"))),
                _ => batch.push(("rollout-alert".into(), json!("deploy rollout"))),
            }
            for (agent, subject) in batch {
                let Some(s) = spec(&agent) else { continue };
                let r = rng.f64();
                let deadline = 30.0 + rng.f64() * 60.0;
                let p = if r < s.fail * 0.5 {
                    Play { outcome: "failed", reason: Some("timeout: deadline passed"), secs: deadline, deadline, subject }
                } else if r < s.fail * 2.0 {
                    Play { outcome: "failed", reason: Some("error_max_turns"), secs: 6.0 + rng.f64() * 14.0, deadline, subject }
                } else if r < s.fail * 2.0 + 0.03 {
                    Play { outcome: "interrupted", reason: None, secs: 5.0 + rng.f64() * 10.0, deadline, subject }
                } else {
                    Play { outcome: "succeeded", reason: None, secs: (8.0 + rng.f64() * 32.0).min(deadline - 2.0), deadline, subject }
                };
                let (st, sd) = (state.clone(), rng.u64(..));
                std::thread::spawn(move || {
                    let id = play_live_run(&st, &agent, p.clone(), sd);
                    eprintln!("bg-fake-source: run/{id} of {agent} {}", p.outcome);
                });
                std::thread::sleep(Duration::from_millis(300 + rng.u64(0..1500)));
            }
            std::thread::sleep(Duration::from_millis(4_000 + rng.u64(0..8_000)));
        }
    });
}

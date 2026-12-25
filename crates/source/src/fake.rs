//! A fake Fleet Channel source: the protocol's server side, in memory. Tests
//! use it in-process ([`FakeFleet::serve`]); `bg-fake-fleet` runs it on a
//! port or on stdio, optionally playing runs in a loop, for demos without the
//! agent console.
//!
//! It answers as the console is specified to (plan "Fleet Channel protocol
//! v1"): a snapshot on join, `action` replies with Control refusing by
//! default, `step_in` with a spawn spec, `read` with a text view, and
//! `run:<id>` joins.

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use tungstenite::{Message, handshake::server};

use crate::frame::Frame;
use crate::model::{ActionReply, Agent, AttentionInfo, Event, LastRun, Live, Model, Run, Spawn, SourceInfo, Tokens, Trigger, run_path};
use crate::text;

/// What `run_now` and `enqueue_job` do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    /// The console's default: refuse, naming the agent.
    Refuse,
    /// The test Command helper: accept.
    Accept,
}

pub struct Inner {
    pub model: Model,
    pub token: Option<String>,
    pub control: Control,
    /// Answer `read` (else reply `error`, so clients fall back).
    pub read: bool,
    /// Every `action` payload received.
    pub actions: Vec<Value>,
    pub joins: u64,
    conns: Vec<mpsc::Sender<Frame>>,
}

/// The fake's state, shared by its connections.
#[derive(Clone)]
pub struct FakeState(pub Arc<Mutex<Inner>>);

impl FakeState {
    pub fn new(model: Model) -> FakeState {
        FakeState(Arc::new(Mutex::new(Inner { model, token: None, control: Control::Refuse, read: true, actions: Vec::new(), joins: 0, conns: Vec::new() })))
    }

    pub fn with_token(self, t: &str) -> Self {
        self.0.lock().unwrap().token = Some(t.into());
        self
    }

    pub fn set_control(&self, c: Control) {
        self.0.lock().unwrap().control = c;
    }

    pub fn set_read(&self, on: bool) {
        self.0.lock().unwrap().read = on;
    }

    pub fn actions(&self) -> Vec<Value> {
        self.0.lock().unwrap().actions.clone()
    }

    pub fn joins(&self) -> u64 {
        self.0.lock().unwrap().joins
    }

    fn broadcast(&self, event: &str, payload: Value) {
        let f = Frame::new(None, None, "fleet", event, payload);
        self.0.lock().unwrap().conns.retain(|c| c.send(f.clone()).is_ok());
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
        match (f.topic.as_str(), f.event.as_str()) {
            ("phoenix", "heartbeat") => reply("ok", json!({})),
            ("fleet", "phx_join") => {
                g.joins += 1;
                reply("ok", g.model.to_snapshot())
            }
            (_, "phx_leave") => reply("ok", json!({})),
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
                    Ok(r) => reply("ok", json!({ "result": r })),
                    Err(reason) => reply("error", json!({ "reason": reason })),
                }
            }
            (topic, "phx_join") if topic.starts_with("run:") => {
                let path = run_path(&topic["run:".len()..]);
                match g.model.runs.get(&path) {
                    Some(r) => reply("ok", json!({"run": r, "events": g.model.events_of(&path)})),
                    None => reply("error", json!({"reason": "no such run"})),
                }
            }
            _ => reply("error", json!({"reason": format!("unknown event {}", f.event)})),
        }
    }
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
                spawn: Some(Spawn { host: agent.host.clone().unwrap_or_default(), argv, cwd: Some(format!("/var/lib/agent-{}", agent.name)), title: format!("{} (step in)", agent.name), ..Spawn::default() }),
                ..ActionReply::default()
            })
        }
        _ => Ok(match control {
            Control::Refuse => ActionReply { status: "refused".into(), message: format!("control disabled: {action} for {} not run", agent.name), ..ActionReply::default() },
            Control::Accept => ActionReply { status: "accepted".into(), message: "ok".into(), ..ActionReply::default() },
        }),
    }
}

/// A websocket server on `addr` ("127.0.0.1:0" for a free port).
pub struct FakeFleet {
    pub addr: SocketAddr,
    pub state: FakeState,
    stop: Arc<AtomicBool>,
}

impl FakeFleet {
    pub fn serve(addr: &str, state: FakeState) -> std::io::Result<FakeFleet> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (state.clone(), stop.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if st.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(stream) = stream else { continue };
                let s = s.clone();
                std::thread::spawn(move || connection(s, stream));
            }
        });
        Ok(FakeFleet { addr, state, stop })
    }

    pub fn url(&self) -> String {
        format!("ws://{}/fleet/socket/websocket", self.addr)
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

#[allow(clippy::result_large_err)] // tungstenite's callback signature
fn connection(state: FakeState, stream: TcpStream) {
    let want = state.0.lock().unwrap().token.clone();
    let check = |req: &server::Request, resp: server::Response| -> Result<server::Response, server::ErrorResponse> {
        let uri = req.uri().to_string();
        match &want {
            Some(t) if query_param(&uri, "token").as_deref() != Some(t.as_str()) => {
                Err(tungstenite::http::Response::builder().status(403).body(Some("bad token".into())).unwrap())
            }
            _ => Ok(resp),
        }
    };
    let Ok(mut ws) = tungstenite::accept_hdr(stream, check) else { return };
    let _ = ws.get_ref().set_read_timeout(Some(Duration::from_millis(20)));
    let pushes = state.register();
    let mut joined = false;
    loop {
        match ws.read() {
            Ok(Message::Text(t)) => {
                let Ok(f) = Frame::decode(&t) else { continue };
                if f.topic == "fleet" && f.event == "phx_join" {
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
        if f.topic == "fleet" && f.event == "phx_join" {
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
    for a in [agent("o11y-triage", host, "webhook", None, "opus"), agent("portal-review-database", host, "manual", None, "sonnet"), agent("morning-report", host, "timer", Some("07:00"), "haiku")] {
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
    let steps = [("init", None, None, "session started"), ("turn", Some(1), None, "turn 1"), ("tool", Some(1), Some("Read"), "Read"), ("tool_done", Some(1), Some("Read"), "Read done"), ("turn", Some(2), None, "turn 2"), ("tool", Some(2), Some("Grep"), "Grep"), ("tool_done", Some(2), Some("Grep"), "Grep done"), ("turn", Some(3), None, "turn 3"), ("tool", Some(3), Some("Bash"), "Bash")];
    for (i, (kind, turn, tool, summary)) in steps.into_iter().enumerate() {
        m.add_event("d4e5f60718293a4b", Event { seq: Some(i as u64 + 1), at: Some((t - 40 + i as u64 * 4).into()), kind: kind.into(), turn, tool: tool.map(String::from), summary: summary.into(), ..Event::default() });
    }
    for a in m.agents.clone().into_values() {
        let runs = m.runs_of(&a.name);
        let live_runs = runs.iter().filter(|r| r.is_running()).count() as u64;
        let last = runs.iter().find(|r| !r.is_running()).map(|r| LastRun { id: r.id.clone(), outcome: r.outcome.clone(), started_at: r.started_at.clone(), ended_at: r.ended_at.clone(), ..LastRun::default() });
        m.upsert_agent(Agent { live_runs, last_run: last, ..a });
    }
    m
}

/// A run of `agent` that starts and, after `after`, is deleted (it took no
/// job): `run`, then `run_removed`, sent twice as the console may. Returns
/// the run id.
pub fn play_removed_run(state: &FakeState, agent: &str, after: Duration) -> String {
    let id = format!("{:016x}", fastrand::u64(..));
    let run = Run { id: run_path(&id), run_id: id.clone(), agent: agent.into(), host: Some("netc-man-agents-1".into()), outcome: "running".into(), started_at: Some(now().into()), ..Run::default() };
    state.push_run(run);
    std::thread::sleep(after);
    state.remove_run(&id);
    state.remove_run(&id);
    id
}

/// Play one run of `agent` through the fake: begin, events every `step`,
/// then finish with `outcome`. Returns the run id.
pub fn play_run(state: &FakeState, agent: &str, outcome: &str, step: Duration) -> String {
    let id = format!("{:016x}", fastrand::u64(..));
    let t = now();
    let mut run = Run { id: run_path(&id), run_id: id.clone(), agent: agent.into(), host: Some("netc-man-agents-1".into()), outcome: "running".into(), started_at: Some(t.into()), session_id: Some(format!("5e55{}", &id[..8])), model: Some("claude-opus-5-5".into()), ..Run::default() };
    let agent_rec = state.0.lock().unwrap().model.agents.get(&format!("agent/{agent}")).cloned();
    if let Some(a) = &agent_rec {
        state.push_agent(Agent { live_runs: a.live_runs + 1, ..a.clone() });
    }
    state.push_run(run.clone());
    let script = [("init", 0, None), ("turn", 1, None), ("tool", 1, Some("Read")), ("tool_done", 1, Some("Read")), ("turn", 2, None), ("tool", 2, Some("Bash")), ("tool_done", 2, Some("Bash")), ("result", 2, None)];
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
        let e = Event { seq: Some(SEQ.fetch_add(1, Ordering::SeqCst)), at: Some(now().into()), kind: kind.into(), turn: (turn > 0).then_some(turn), tool: tool.map(String::from), cost_usd: Some(cost), tokens: Some(Tokens { input: 1200 * turn, out: 300 * turn, ..Tokens::default() }), summary, ..Event::default() };
        state.push_event(&id, e);
        run.live = Some(Live { turn: (turn > 0).then_some(turn), tool: tool.filter(|_| kind == "tool").map(String::from), cost_usd: Some(cost), last_event_at: Some(now().into()), ..Live::default() });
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
        failure_reason: failed.then(|| "error_max_turns".into()),
        attention: failed.then(|| AttentionInfo { reason: outcome.into(), text: "error_max_turns".into(), ..AttentionInfo::default() }),
        ..run
    };
    state.push_run(done.clone());
    if let Some(a) = agent_rec {
        state.push_agent(Agent { live_runs: a.live_runs, last_run: Some(LastRun { id: done.id.clone(), outcome: outcome.into(), started_at: done.started_at.clone(), ended_at: done.ended_at.clone(), ..LastRun::default() }), ..a });
    }
    id
}

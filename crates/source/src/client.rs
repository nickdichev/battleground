//! The client engine: one thread per source that connects, joins its topic
//! (`fleet`, or agent-desk's `queue`),
//! keeps the [`Model`], tells [`Update`]s, sends heartbeats, and reconnects
//! with backoff. The same engine serves the websocket and the command
//! transport; only the [`Wire`] differs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::frame::Frame;
use crate::model::{ActionReply, Agent, Event, HistoryState, Item, Model, Run, run_path};
use crate::wire::{Endpoint, Tls, Wire};
use crate::{Error, Pending, Source, Status, Update};

const HEARTBEAT: Duration = Duration::from_secs(30);
const HEARTBEAT_DEAD: Duration = Duration::from_secs(60);
/// No `phx_join` reply in this long: reconnect.
pub const JOIN_TIMEOUT: Duration = Duration::from_secs(10);
/// How long dropping a [`Client`] waits for its thread to end.
const STOP_WAIT: Duration = Duration::from_secs(2);

/// Reconnect delays: 250 ms doubling to 30 s, ±20 %, reset after 20 s up
/// (the same numbers as hosts, `transport.md`).
#[derive(Debug)]
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { next: Duration::from_millis(250) }
    }
}

impl Backoff {
    pub fn delay(&mut self) -> Duration {
        let base = self.next;
        self.next = (self.next * 2).min(Duration::from_secs(30));
        base.mul_f64(0.8 + 0.4 * fastrand::f64())
    }

    pub fn connected_for(&mut self, d: Duration) {
        if d >= Duration::from_secs(20) {
            *self = Backoff::default();
        }
    }
}

enum Cmd {
    Action { path: String, action: String, args: Value, tx: async_channel::Sender<Result<ActionReply, Error>> },
    Read { path: String, tx: async_channel::Sender<Result<String, Error>> },
    RunJoin { run_id: String, tx: async_channel::Sender<Result<(Run, Vec<Event>), Error>> },
}

impl Cmd {
    fn fail(self, e: Error) {
        match self {
            Cmd::Action { tx, .. } => drop(tx.try_send(Err(e))),
            Cmd::Read { tx, .. } => drop(tx.try_send(Err(e))),
            Cmd::RunJoin { tx, .. } => drop(tx.try_send(Err(e))),
        }
    }

    /// The caller stopped waiting for the reply (its `Pending` was dropped).
    fn abandoned(&self) -> bool {
        match self {
            Cmd::Action { tx, .. } => tx.is_closed(),
            Cmd::Read { tx, .. } => tx.is_closed(),
            Cmd::RunJoin { tx, .. } => tx.is_closed(),
        }
    }
}

/// A command that came while the source isn't joined: refused at once,
/// never queued (an action sent later would surprise a caller that gave up).
fn not_connected(status: &Status) -> Error {
    Error::Down(format!("source not connected ({})", status.describe()))
}

enum Want {
    Join,
    Action(async_channel::Sender<Result<ActionReply, Error>>),
    Read(async_channel::Sender<Result<String, Error>>),
    RunJoin { topic: String, join_ref: String, tx: async_channel::Sender<Result<(Run, Vec<Event>), Error>> },
    Heartbeat,
    History,
}

/// Closes during a `history` request before the client stops asking.
pub const HISTORY_CLOSES: u32 = 3;
/// How often the engine drops history rows older than [`HISTORY_SPAN`].
const PRUNE_EVERY: Duration = Duration::from_secs(30);

/// How far back the `history` request asks (a week).
pub const HISTORY_SPAN: f64 = 7.0 * 86_400.0;

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// How a source's token was set up, to explain an HTTP 401 or 403: the
/// `token-env` variable's name (never its value) or the `token-file` path
/// (never what is in it), and whether a token was sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenHint {
    /// The `token-env` variable configured for the source.
    pub env: Option<String>,
    /// The `token-file` configured for the source (`~` expanded).
    pub file: Option<String>,
    /// A token was read from it and sent.
    pub sent: bool,
}

impl TokenHint {
    /// `reason` with the hint added when it is a refusal with HTTP 401 or
    /// 403 (the text [`wire`](crate::wire) makes of one); else `reason` as is.
    /// The source's own words stay in it.
    pub fn annotate(&self, reason: &str) -> String {
        if !(reason.starts_with("refused: HTTP 401") || reason.starts_with("refused: HTTP 403")) {
            return reason.to_string();
        }
        let printable = |v: &str| v.chars().filter(|c| !c.is_control()).collect::<String>();
        let env = self.env.as_deref().map(printable);
        let file = self.file.as_deref().map(printable);
        let hint = match (&env, &file, self.sent) {
            (_, Some(f), _) => format!("the token was rejected: check the token in {f}"),
            (Some(v), None, true) => format!("the token was rejected: check ${v}"),
            (Some(v), None, false) => format!("the source wants a token but ${v} is not set or is empty"),
            (None, None, _) => "the source wants a token and none is configured (add token-env= or token-file= to the source)".to_string(),
        };
        format!("{reason}; {hint}")
    }
}

struct Shared {
    name: String,
    endpoint: Endpoint,
    /// The channel topic joined: `fleet` or `queue`.
    topic: String,
    /// How a `wss://` certificate is checked; `None`: the system's roots.
    tls: Option<Tls>,
    /// What to say when the source refuses the token (`None`: no hint).
    token: Option<TokenHint>,
    /// Copy on write: readers get an `Arc` (no copy on the caller's
    /// thread); the engine copies when it changes a model someone holds.
    model: Mutex<Arc<Model>>,
    status: Mutex<Status>,
    last_down: Mutex<Option<String>>,
    subs: Mutex<Vec<async_channel::Sender<Update>>>,
    stop: AtomicBool,
    /// The source answered `history` with "unknown event": never ask again
    /// on this client.
    history_off: AtomicBool,
    /// Channel closes in a row while a `history` request was out: asked
    /// again on each rejoin, given up after [`HISTORY_CLOSES`] (a source
    /// that crashes on it would otherwise loop).
    history_closes: AtomicU32,
}

impl Shared {
    fn edit<R>(&self, f: impl FnOnce(&mut Model) -> R) -> R {
        let mut g = self.model.lock().unwrap();
        f(Arc::make_mut(&mut g))
    }

    fn tell(&self, u: Update) {
        self.subs.lock().unwrap().retain(|s| s.try_send(u.clone()).is_ok());
    }

    fn set_status(&self, s: Status) {
        let s = match (s, &self.token) {
            (Status::Down { reason }, Some(h)) => Status::Down { reason: h.annotate(&reason) },
            (s, _) => s,
        };
        match &s {
            Status::Down { reason } => *self.last_down.lock().unwrap() = Some(reason.clone()),
            Status::Connected => *self.last_down.lock().unwrap() = None,
            Status::Connecting => {}
        }
        let changed = {
            let mut cur = self.status.lock().unwrap();
            let changed = *cur != s;
            *cur = s.clone();
            changed
        };
        if changed {
            self.tell(Update::Status(s));
        }
    }
}

/// A source reached over a websocket or a command: the engine's handle.
/// Dropping it stops the thread (and kills a command source's child),
/// waiting up to 2 s for that.
pub struct Client {
    shared: Arc<Shared>,
    cmds: Mutex<Option<mpsc::Sender<Cmd>>>,
    ended: Mutex<Option<mpsc::Receiver<()>>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Client {
    /// Start connecting in the background. Returns at once.
    pub fn start(name: impl Into<String>, endpoint: Endpoint) -> Client {
        Client::start_with_tls(name, endpoint, None)
    }

    /// [`Client::start`], a `wss://` certificate checked against `tls`
    /// rather than the system's roots (tests use a CA of their own; see
    /// [`Tls::with_roots`]). `None` is the system's roots.
    pub fn start_with_tls(name: impl Into<String>, endpoint: Endpoint, tls: Option<Tls>) -> Client {
        Client::start_on(name, endpoint, "fleet", tls)
    }

    /// Join `topic` rather than `fleet`: `queue` is agent-desk's decision
    /// queue (items, no runs; no `history` request).
    pub fn start_on(name: impl Into<String>, endpoint: Endpoint, topic: &str, tls: Option<Tls>) -> Client {
        Client::start_hinted(name, endpoint, topic, tls, None)
    }

    /// [`Client::start_on`], a refusal with HTTP 401 or 403 explained by `token` (see [`TokenHint`]).
    pub fn start_hinted(name: impl Into<String>, endpoint: Endpoint, topic: &str, tls: Option<Tls>, token: Option<TokenHint>) -> Client {
        let shared = Arc::new(Shared {
            name: name.into(),
            endpoint,
            topic: topic.to_string(),
            tls,
            token,
            model: Mutex::new(Arc::new(Model::default())),
            status: Mutex::new(Status::Connecting),
            last_down: Mutex::new(None),
            subs: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            history_off: AtomicBool::new(false),
            history_closes: AtomicU32::new(0),
        });
        let (tx, rx) = mpsc::channel();
        let (ended_tx, ended) = mpsc::channel();
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name(format!("bg-source-{}", s.name))
            .spawn(move || {
                engine(s, rx);
                let _ = ended_tx.send(());
            })
            .expect("spawn the source thread");
        Client { shared, cmds: Mutex::new(Some(tx)), ended: Mutex::new(Some(ended)), thread: Mutex::new(Some(thread)) }
    }

    fn send(&self, c: Cmd) {
        // Not joined: fail now rather than when the engine gets to it (it
        // may be inside a connect that takes seconds).
        let status = self.status();
        if status != Status::Connected {
            return c.fail(not_connected(&status));
        }
        let cmds = self.cmds.lock().unwrap();
        let Some(tx) = cmds.as_ref() else { return c.fail(Error::Down("the source was stopped".into())) };
        if let Err(mpsc::SendError(c)) = tx.send(c) {
            c.fail(Error::Down("the source's thread ended".into()));
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.cmds.lock().unwrap().take();
        // The thread sees `stop` within a poll (100 ms) and drops its wire,
        // which kills a command's child. A connect in progress can take
        // longer; then the thread is left to finish on its own.
        let ended = self.ended.lock().unwrap().take();
        if ended.is_some_and(|e| e.recv_timeout(STOP_WAIT).is_ok())
            && let Some(t) = self.thread.lock().unwrap().take()
        {
            let _ = t.join();
        }
    }
}

impl Source for Client {
    fn name(&self) -> &str {
        &self.shared.name
    }

    fn describe(&self) -> String {
        self.shared.endpoint.describe()
    }

    fn topic(&self) -> &str {
        &self.shared.topic
    }

    fn status(&self) -> Status {
        self.shared.status.lock().unwrap().clone()
    }

    fn last_down(&self) -> Option<String> {
        self.shared.last_down.lock().unwrap().clone()
    }

    fn model(&self) -> Model {
        (**self.shared.model.lock().unwrap()).clone()
    }

    fn model_arc(&self) -> Arc<Model> {
        self.shared.model.lock().unwrap().clone()
    }

    fn subscribe(&self) -> async_channel::Receiver<Update> {
        let (tx, rx) = async_channel::unbounded();
        self.shared.subs.lock().unwrap().push(tx);
        rx
    }

    fn read(&self, path: &str) -> Pending<String> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Cmd::Read { path: path.into(), tx });
        Pending(rx)
    }

    fn action(&self, path: &str, action: &str, args: Value) -> Pending<ActionReply> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Cmd::Action { path: path.into(), action: action.into(), args, tx });
        Pending(rx)
    }

    fn run(&self, run_id: &str) -> Pending<(Run, Vec<Event>)> {
        let (tx, rx) = async_channel::bounded(1);
        self.send(Cmd::RunJoin { run_id: run_id.trim_start_matches("run/").into(), tx });
        Pending(rx)
    }
}

/// Wait `d`, refusing commands (not connected) and stopping when asked.
fn idle(shared: &Shared, rx: &mpsc::Receiver<Cmd>, d: Duration) -> bool {
    let end = Instant::now() + d;
    while Instant::now() < end {
        if shared.stop.load(Ordering::SeqCst) {
            return false;
        }
        match rx.recv_timeout(Duration::from_millis(50).min(end.saturating_duration_since(Instant::now()))) {
            Ok(c) => c.fail(not_connected(&shared.status.lock().unwrap().clone())),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return false,
        }
    }
    true
}

fn engine(shared: Arc<Shared>, rx: mpsc::Receiver<Cmd>) {
    let mut backoff = Backoff::default();
    let mut next_ref: u64 = 0;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let mut wire = match shared.endpoint.open_with(shared.tls.as_ref()) {
            Ok(w) => w,
            Err(reason) => {
                shared.set_status(Status::Down { reason });
                if !idle(&shared, &rx, backoff.delay()) {
                    return;
                }
                continue;
            }
        };
        // The line is open; the join is next.
        shared.set_status(Status::Connecting);
        let up = Instant::now();
        let reason = session(&shared, &rx, &mut next_ref, wire.as_mut());
        wire.close();
        drop(wire);
        backoff.connected_for(up.elapsed());
        let Some(reason) = reason else { return };
        shared.set_status(Status::Down { reason });
        if !idle(&shared, &rx, backoff.delay()) {
            return;
        }
    }
}

/// One connection. `None`: stop for good; `Some(reason)`: reconnect.
fn session(shared: &Shared, rx: &mpsc::Receiver<Cmd>, next_ref: &mut u64, wire: &mut dyn Wire) -> Option<String> {
    let mut mk_ref = || {
        *next_ref += 1;
        next_ref.to_string()
    };
    let mut pending: HashMap<String, Want> = HashMap::new();
    let topic = shared.topic.as_str();
    let fleet_ref = mk_ref();
    if let Err(e) = wire.send(&Frame::new(Some(&fleet_ref), Some(&fleet_ref), topic, "phx_join", json!({})).encode()) {
        return Some(e);
    }
    pending.insert(fleet_ref.clone(), Want::Join);
    let mut joined = false;
    let join_sent = Instant::now();
    let mut last_beat = Instant::now();
    let mut beat_out: Option<Instant> = None;
    let mut pruned = Instant::now();

    let reason = 'conn: loop {
        if shared.stop.load(Ordering::SeqCst) {
            break 'conn None;
        }
        if joined && pruned.elapsed() >= PRUNE_EVERY {
            pruned = Instant::now();
            let before = now_secs() - HISTORY_SPAN;
            let stale = {
                let m = shared.model.lock().unwrap();
                m.history.values().any(|h| !h.is_running() && h.started() < before) || !m.prunable_runs(before).is_empty()
            };
            if stale {
                shared.edit(|m| m.prune_history(before));
            }
        }
        match wire.recv() {
            Ok(Some(text)) => {
                let Ok(f) = Frame::decode(&text) else { continue };
                if let Some((status, resp)) = f.reply() {
                    let Some(want) = f.r#ref.as_ref().and_then(|r| pending.remove(r)) else { continue };
                    let ok = status == "ok";
                    let why = || resp.get("reason").and_then(Value::as_str).map(String::from).unwrap_or_else(|| format!("{status}: {resp}"));
                    match want {
                        Want::Join if ok => {
                            // `history` is the Fleet feed's; a queue has no runs.
                            let ask = topic == "fleet" && !shared.history_off.load(Ordering::SeqCst) && shared.history_closes.load(Ordering::SeqCst) < HISTORY_CLOSES;
                            {
                                let mut g = shared.model.lock().unwrap();
                                let m = Arc::make_mut(&mut g);
                                let old = std::mem::take(m);
                                *m = Model::from_snapshot(resp);
                                m.carry_over(old);
                                m.prune_history(now_secs() - HISTORY_SPAN);
                                if ask {
                                    m.history_state = HistoryState::Asked;
                                } else if topic == "fleet" && !matches!(m.history_state, HistoryState::Unsupported(_)) {
                                    m.history_state = HistoryState::Unsupported("the channel closed on a history request".into());
                                }
                            }
                            joined = true;
                            shared.set_status(Status::Connected);
                            shared.tell(Update::Snapshot);
                            if ask {
                                // The week's runs, to draw history with (protocol addition).
                                let r = mk_ref();
                                if let Err(e) =
                                    wire.send(&Frame::new(Some(&fleet_ref), Some(&r), topic, "history", json!({"since": (now_secs() - HISTORY_SPAN).floor() as u64})).encode())
                                {
                                    break 'conn Some(e);
                                }
                                pending.insert(r, Want::History);
                            }
                        }
                        Want::History => {
                            {
                                let mut g = shared.model.lock().unwrap();
                                let m = Arc::make_mut(&mut g);
                                shared.history_closes.store(0, Ordering::SeqCst);
                                if ok {
                                    m.merge_history(resp);
                                    m.prune_history(now_secs() - HISTORY_SPAN);
                                } else {
                                    let reason = why();
                                    if reason.contains("unknown event") {
                                        shared.history_off.store(true, Ordering::SeqCst);
                                    }
                                    m.history_state = HistoryState::Unsupported(reason);
                                }
                            }
                            shared.tell(Update::History);
                        }
                        Want::Join => break 'conn Some(format!("join refused: {}", why())),
                        Want::Action(tx) => {
                            let r = if ok {
                                serde_json::from_value::<ActionReply>(resp.get("result").cloned().unwrap_or_default()).map_err(|e| Error::Reply(format!("bad action reply: {e}")))
                            } else {
                                Err(Error::Reply(why()))
                            };
                            let _ = tx.try_send(r);
                        }
                        Want::Read(tx) => {
                            let r = if ok {
                                resp.get("text").and_then(Value::as_str).map(String::from).ok_or_else(|| Error::Reply("no text in the reply".into()))
                            } else {
                                Err(Error::Reply(why()))
                            };
                            let _ = tx.try_send(r);
                        }
                        Want::RunJoin { topic, join_ref, tx } => {
                            let r = if ok {
                                match serde_json::from_value::<Run>(resp.get("run").cloned().unwrap_or_default()) {
                                    Ok(run) => {
                                        let events: Vec<Event> =
                                            resp.get("events").and_then(Value::as_array).into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect();
                                        let mut g = shared.model.lock().unwrap();
                                        let m = Arc::make_mut(&mut g);
                                        m.upsert_run(run.clone());
                                        m.set_backlog(&run.id, events.clone());
                                        Ok((run, events))
                                    }
                                    Err(e) => Err(Error::Reply(format!("bad run reply: {e}"))),
                                }
                            } else {
                                Err(Error::Reply(why()))
                            };
                            let _ = tx.try_send(r);
                            // The fleet feed carries what follows; leave the run's topic.
                            let leave = mk_ref();
                            let _ = wire.send(&Frame::new(Some(&join_ref), Some(&leave), &topic, "phx_leave", json!({})).encode());
                        }
                        Want::Heartbeat => beat_out = None,
                    }
                    continue;
                }
                if f.topic == topic && matches!(f.event.as_str(), "phx_error" | "phx_close") {
                    if pending.values().any(|w| matches!(w, Want::History)) {
                        shared.history_closes.fetch_add(1, Ordering::SeqCst);
                    }
                    // A reason, if it sent one (bg-signoz does: "SigNoz refused the key …").
                    let why = f.payload.get("reason").and_then(Value::as_str).filter(|r| !r.trim().is_empty());
                    break 'conn Some(match why {
                        Some(r) => format!("the source closed the channel ({}): {r}", f.event),
                        None => format!("the source closed the channel ({})", f.event),
                    });
                }
                if f.topic == topic || f.topic.starts_with("run:") || f.topic.starts_with("agent:") {
                    push(shared, &f);
                }
            }
            Ok(None) => {}
            Err(e) => break 'conn Some(e),
        }
        if !joined && join_sent.elapsed() > JOIN_TIMEOUT {
            break 'conn Some(format!("no reply to the join in {} s", JOIN_TIMEOUT.as_secs()));
        }
        // Commands: sent when joined, refused until then; dropped when the
        // caller has stopped waiting.
        while let Ok(c) = rx.try_recv() {
            if c.abandoned() {
                continue;
            }
            if !joined {
                c.fail(not_connected(&Status::Connecting));
                continue;
            }
            {
                let r = mk_ref();
                let (frame, want) = match c {
                    Cmd::Action { path, action, args, tx } => {
                        (Frame::new(Some(&fleet_ref), Some(&r), topic, "action", json!({"node": path, "action": action, "args": args})), Want::Action(tx))
                    }
                    Cmd::Read { path, tx } => (Frame::new(Some(&fleet_ref), Some(&r), topic, "read", json!({"node": path})), Want::Read(tx)),
                    Cmd::RunJoin { run_id, tx } => {
                        let topic = format!("run:{run_id}");
                        (Frame::new(Some(&r), Some(&r), &topic, "phx_join", json!({})), Want::RunJoin { topic, join_ref: r.clone(), tx })
                    }
                };
                if let Err(e) = wire.send(&frame.encode()) {
                    fail(want, Error::Down(e.clone()));
                    break 'conn Some(e);
                }
                pending.insert(r, want);
            }
        }
        if wire.wants_heartbeat() {
            if let Some(t) = beat_out
                && t.elapsed() > HEARTBEAT_DEAD
            {
                break 'conn Some("no heartbeat reply in 60 s".into());
            }
            if last_beat.elapsed() >= HEARTBEAT {
                last_beat = Instant::now();
                let r = mk_ref();
                if let Err(e) = wire.send(&Frame::new(None, Some(&r), "phoenix", "heartbeat", json!({})).encode()) {
                    break 'conn Some(e);
                }
                beat_out.get_or_insert(Instant::now());
                pending.insert(r, Want::Heartbeat);
            }
        }
    };
    // Requests in flight: an action may have happened; a read can be asked again.
    let lost = reason.clone().unwrap_or_else(|| "stopped".into());
    for (_, w) in pending.drain() {
        match w {
            Want::Action(tx) => drop(tx.try_send(Err(Error::MayHaveHappened(lost.clone())))),
            other => fail(other, Error::Down(lost.clone())),
        }
    }
    reason
}

fn fail(w: Want, e: Error) {
    match w {
        Want::Action(tx) => drop(tx.try_send(Err(e))),
        Want::Read(tx) => drop(tx.try_send(Err(e))),
        Want::RunJoin { tx, .. } => drop(tx.try_send(Err(e))),
        Want::Join | Want::Heartbeat | Want::History => {}
    }
}

/// A server push on the source's topic or `run:<id>`.
fn push(shared: &Shared, f: &Frame) {
    let p = &f.payload;
    match f.event.as_str() {
        "target" | "deployment" | "promotion" | "request" => match crate::DeployRecord::from_push(&f.event, p) {
            Some(Ok(r)) => {
                shared.edit(|m| r.clone().apply(m));
                shared.tell(Update::Deploy(Box::new(r)));
            }
            Some(Err(e)) => shared.edit(|m| m.note_parse_failure(&f.event, &e)),
            None => {}
        },
        "fence" => {
            if let Some(fenced) = p.get("fenced").and_then(Value::as_bool) {
                shared.edit(|m| m.fenced = fenced);
                shared.tell(Update::Fence(fenced));
            }
        }
        "alert" => match serde_json::from_value::<crate::Alert>(p.get("alert").cloned().unwrap_or_default()) {
            Ok(a) => {
                shared.edit(|m| m.upsert_alert(a.clone()));
                shared.tell(Update::Alert(Box::new(a)));
            }
            Err(e) => shared.edit(|m| m.note_parse_failure("alert", &e)),
        },
        "item" => match serde_json::from_value::<Item>(p.get("item").cloned().unwrap_or_default()) {
            Ok(i) => {
                shared.edit(|m| m.upsert_item(i.clone()));
                shared.tell(Update::Item(Box::new(i)));
            }
            Err(e) => shared.edit(|m| m.note_parse_failure("item", &e)),
        },
        "agent" => match serde_json::from_value::<Agent>(p.get("agent").cloned().unwrap_or_default()) {
            Ok(a) => {
                shared.edit(|m| m.upsert_agent(a.clone()));
                shared.tell(Update::Agent(a));
            }
            Err(e) => shared.edit(|m| m.note_parse_failure("agent", &e)),
        },
        "run" => match serde_json::from_value::<Run>(p.get("run").cloned().unwrap_or_default()) {
            Ok(r) => {
                shared.edit(|m| m.upsert_run(r.clone()));
                shared.tell(Update::Run(r));
            }
            Err(e) => shared.edit(|m| m.note_parse_failure("run", &e)),
        },
        "run_removed" => {
            let Some(id) = p.get("run_id").and_then(Value::as_str).map(String::from).or_else(|| f.topic.strip_prefix("run:").map(String::from)) else { return };
            if shared.edit(|m| m.remove_run(&id)) {
                shared.tell(Update::RunRemoved(run_path(&id)));
            }
        }
        "event" => {
            let run_id = p.get("run_id").and_then(Value::as_str).map(String::from).or_else(|| f.topic.strip_prefix("run:").map(String::from));
            let Some(run_id) = run_id else { return };
            let e = match serde_json::from_value::<Event>(p.get("event").cloned().unwrap_or_default()) {
                Ok(e) => e,
                Err(e) => {
                    shared.edit(|m| m.note_parse_failure("event", &e));
                    return;
                }
            };
            let new = shared.edit(|m| m.add_event(&run_id, e.clone()));
            if new {
                shared.tell(Update::Event { run: run_path(&run_id), event: e });
            }
        }
        _ => {}
    }
}

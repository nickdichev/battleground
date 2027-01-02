//! Sources: programs that own a namespace of nodes, such as the agent
//! console's Fleet feed (`portal:agent/o11y-triage`, `portal:run/<id>`) and
//! agent-desk's decision queue (`desk:item/<id>`, topic `queue`) and
//! deploy-control's deploys (`deploy:target/<name>`, `deploy:deployment/<id>`,
//! …, topic `deploys`) and SigNoz's alerts through the `bg-signoz` adapter
//! (`signoz:alert/<rule id>`, topic `signoz`).
//! `docs/design/sources.md` is the design; this is the client.
//!
//! ```no_run
//! use battleground_source::{Client, Endpoint, Source};
//! let portal = Client::start("portal", Endpoint::Url { url: "ws://127.0.0.1:4000/fleet/socket/websocket".into(), token: None, bearer: false });
//! portal.wait_connected(std::time::Duration::from_secs(5)).unwrap();
//! let model = portal.model();               // agents, runs, events
//! let updates = portal.subscribe();         // Snapshot, Agent, Run, Event, Status
//! let reply = portal.action("agent/o11y-triage", "enqueue_job", serde_json::json!({"message": "look at X"}))
//!     .wait(std::time::Duration::from_secs(10)).unwrap();
//! # let _ = (model, updates, reply);
//! ```
//!
//! - **No runtime.** [`Client`] runs a thread of its own (blocking
//!   websocket or pipe, polled every 100 ms). Callers await channels:
//!   [`Pending::get`] on gpui's executor, [`Pending::wait`] in `bgr`.
//! - **Two transports, one engine:** [`Endpoint::Url`] (Phoenix Channels v2
//!   frames over a websocket, `ws://` or `wss://` with rustls and the
//!   system's roots; heartbeats every 30 s) and
//!   [`Endpoint::Command`] (the same frames, one per line, on a child's
//!   stdio). Reconnects with [`client::Backoff`]; a rejoin replaces the
//!   model with the new snapshot.
//! - **[`Source`]** is what the app and `bgr` use; [`StaticSource`] is an
//!   in-memory one for tests and screenshot scenes.
//! - Records ([`model`]) keep unknown fields; [`text`] renders the plain
//!   views `bgr read` prints when the source has no `read` of its own.
//! - With the `fake` feature (never in a shipped build): `fake` is a source
//!   server for tests and demos (`bg-fake-source`), and `recording` records a
//!   live source's session, scrubs it and replays it over the command
//!   transport.

pub mod addr;
pub mod client;
pub mod deploys;
#[cfg(feature = "fake")]
pub mod fake;
#[cfg(feature = "fake")]
pub mod fakedeploys;
#[cfg(feature = "fake")]
pub mod fakedesk;
#[cfg(feature = "fake")]
pub mod fakesignoz;
pub mod frame;
pub mod model;
#[cfg(feature = "fake")]
pub mod recording;
pub mod signoz;
pub mod text;
pub mod token;
pub mod viz;
pub mod wire;

#[cfg(test)]
mod proptests;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

pub use addr::{NodeAddr, Parsed};
pub use client::Client;
pub use deploys::{Deployment, Promotion, Request, Step, Target};
pub use model::{ActionReply, Agent, Event, HistoryRun, HistoryState, Item, ItemAnswer, ItemLink, ItemMessage, ItemOption, Model, Run, Spawn, Trace};
pub use signoz::Alert;
pub use token::read_token_file;
pub use wire::{Endpoint, Tls};

/// Where a configured source is. A `token-env` token is read now (a missing
/// variable means no token: the source refuses, and says so); a
/// `token-file` token at every connect, and a file that can't be used
/// keeps the source down rather than connecting without it.
pub fn endpoint(e: &battleground_config::SourceEntry) -> Endpoint {
    match (&e.url, &e.token_file) {
        (Some(url), Some(f)) => Endpoint::UrlTokenFile { url: url.clone(), file: battleground_config::expand_home(f).into(), bearer: e.token_header },
        (Some(url), None) => {
            Endpoint::Url { url: url.clone(), token: e.token_env.as_deref().and_then(|v| std::env::var(v).ok()).filter(|t| !t.is_empty()), bearer: e.token_header }
        }
        (None, _) => Endpoint::Command { argv: e.command.clone() },
    }
}

/// Start a client for a configured source.
pub fn start(e: &battleground_config::SourceEntry) -> Client {
    let endpoint = endpoint(e);
    // Every topic (fleet, queue, deploys) connects here: one wording for a refused token.
    let hint = match &endpoint {
        Endpoint::Url { token, .. } => Some(client::TokenHint { env: e.token_env.clone(), file: None, sent: token.is_some() }),
        // Only a token that was read is ever sent (else the connect fails first).
        Endpoint::UrlTokenFile { file, .. } => Some(client::TokenHint { env: None, file: Some(file.display().to_string()), sent: true }),
        Endpoint::Command { .. } => None,
    };
    Client::start_hinted(e.name.clone(), endpoint, e.topic(), None, hint)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    /// Joined: the model holds a snapshot.
    Connected,
    /// The line is down (and being retried): why.
    Down {
        reason: String,
    },
}

impl Status {
    pub fn describe(&self) -> String {
        match self {
            Status::Connecting => "connecting".into(),
            Status::Connected => "connected".into(),
            Status::Down { reason } => format!("unreachable: {reason}"),
        }
    }
}

/// What changed. Read [`Source::model`] for the whole picture.
#[allow(clippy::large_enum_variant, reason = "`Run` grew with the ask fields; boxing it would change every `Update::Run` match in the app, for an update sent once per run event")]
#[derive(Clone, Debug, PartialEq)]
pub enum Update {
    Status(Status),
    /// A (re)join: the model was replaced.
    Snapshot,
    Agent(Agent),
    Run(Run),
    /// An item changed (`item`), its terminal state included.
    Item(Box<Item>),
    /// A Deploys record changed (`target`, `deployment`, `promotion`,
    /// `request`), its final state included.
    Deploy(Box<DeployRecord>),
    /// A Deploys source's restore fence changed (`fence`).
    Fence(bool),
    /// A SigNoz alert changed (`alert`), its recovery (`inactive`) included.
    Alert(Box<Alert>),
    /// The source deleted a run (`run_removed`: a ledger row for a run that
    /// took no job): its path, `run/<id>`.
    RunRemoved(String),
    /// An event on run `run` (`run/<id>`).
    Event {
        run: String,
        event: Event,
    },
    /// The `history` reply came (or was refused): see `Model::history_state`.
    History,
}

/// One pushed Deploys record.
// Sizes differ by kind; it travels boxed (`Update::Deploy`).
#[allow(clippy::large_enum_variant, reason = "sizes differ by kind; it travels boxed")]
#[derive(Clone, Debug, PartialEq)]
pub enum DeployRecord {
    Target(Target),
    Deployment(Deployment),
    Promotion(Promotion),
    Request(Request),
}

impl DeployRecord {
    /// Its node path.
    pub fn id(&self) -> &str {
        match self {
            DeployRecord::Target(t) => &t.id,
            DeployRecord::Deployment(d) => &d.id,
            DeployRecord::Promotion(p) => &p.id,
            DeployRecord::Request(r) => &r.id,
        }
    }

    /// A push's record: `event` is its kind, `payload` `{"<kind>": record}`.
    /// `None`: not a record push (no such key or kind). `Some(Err)`: the
    /// record didn't parse.
    pub fn from_push(event: &str, payload: &Value) -> Option<Result<DeployRecord, serde_json::Error>> {
        let v = payload.get(event).cloned()?;
        match event {
            "target" => Some(serde_json::from_value(v).map(DeployRecord::Target)),
            "deployment" => Some(serde_json::from_value(v).map(DeployRecord::Deployment)),
            "promotion" => Some(serde_json::from_value(v).map(DeployRecord::Promotion)),
            "request" => Some(serde_json::from_value(v).map(DeployRecord::Request)),
            _ => None,
        }
    }

    /// Into the model, as an upsert.
    pub fn apply(self, m: &mut Model) {
        match self {
            DeployRecord::Target(t) => m.upsert_target(t),
            DeployRecord::Deployment(d) => m.upsert_deployment(d),
            DeployRecord::Promotion(p) => m.upsert_promotion(p),
            DeployRecord::Request(r) => m.upsert_request(r),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not connected, or the line went before a reply: why.
    Down(String),
    /// The source answered `error`: its reason.
    Reply(String),
    /// An action was sent, and the line went before its reply.
    MayHaveHappened(String),
    Timeout,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Down(r) => write!(f, "source unreachable: {r}"),
            Error::Reply(r) => write!(f, "{r}"),
            Error::MayHaveHappened(r) => write!(f, "the line went before the reply ({r}); the action may have happened"),
            Error::Timeout => write!(f, "no reply in time"),
        }
    }
}

impl std::error::Error for Error {}

/// A reply on its way.
pub struct Pending<T>(pub async_channel::Receiver<Result<T, Error>>);

impl<T> Pending<T> {
    pub fn ready(v: Result<T, Error>) -> Pending<T> {
        let (tx, rx) = async_channel::bounded(1);
        let _ = tx.try_send(v);
        Pending(rx)
    }

    /// Await it (any executor).
    pub async fn get(self) -> Result<T, Error> {
        self.0.recv().await.unwrap_or_else(|_| Err(Error::Down("the source's thread ended".into())))
    }

    /// Await it for at most `timeout` (any executor). Giving up drops the
    /// receiver, so a reply that comes later is thrown away.
    pub async fn within(self, timeout: Duration) -> Result<T, Error> {
        futures_lite::future::or(self.get(), async {
            async_io::Timer::after(timeout).await;
            Err(Error::Timeout)
        })
        .await
    }

    /// Block for at most `timeout`.
    pub fn wait(self, timeout: Duration) -> Result<T, Error> {
        futures_lite::future::block_on(self.within(timeout))
    }
}

pub trait Source: Send + Sync {
    /// The config name (`portal`).
    fn name(&self) -> &str;
    /// Where it is, for status lines (never a token).
    fn describe(&self) -> String;
    /// The channel topic: `fleet` (agents and runs), `queue` (items),
    /// `deploys` or `signoz` (alerts).
    fn topic(&self) -> &str {
        "fleet"
    }
    fn status(&self) -> Status;
    /// Why the line last went down, kept while it reconnects (`Connecting`).
    fn last_down(&self) -> Option<String> {
        None
    }
    /// The last snapshot plus the changes since.
    fn model(&self) -> Model;
    /// The same, shared: no copy on the caller's thread when the source
    /// keeps its model in an `Arc` (the client does).
    fn model_arc(&self) -> Arc<Model> {
        Arc::new(self.model())
    }
    /// A new receiver of every change from now on.
    fn subscribe(&self) -> async_channel::Receiver<Update>;
    /// The source's own text view of a node (`read`).
    fn read(&self, path: &str) -> Pending<String>;
    /// Run a node action.
    fn action(&self, path: &str, action: &str, args: Value) -> Pending<ActionReply>;
    /// A run and its events (joins `run:<id>`), also one the snapshot lacks.
    fn run(&self, run_id: &str) -> Pending<(Run, Vec<Event>)>;

    /// Block until connected (the first snapshot is in), or the timeout;
    /// the error says why it isn't.
    fn wait_connected(&self, timeout: Duration) -> Result<(), Error> {
        let updates = self.subscribe();
        let end = Instant::now() + timeout;
        loop {
            match self.status() {
                Status::Connected => return Ok(()),
                s if Instant::now() >= end => {
                    return Err(match s {
                        Status::Down { reason } => Error::Down(reason),
                        _ => self.last_down().map_or(Error::Timeout, Error::Down),
                    });
                }
                _ => {}
            }
            let left = end.saturating_duration_since(Instant::now());
            let _ = futures_lite::future::block_on(futures_lite::future::or(async { updates.recv().await.ok() }, async {
                async_io::Timer::after(left.min(Duration::from_millis(200))).await;
                None
            }));
        }
    }
}

/// The text `bgr read` prints: the source's `read`, else ours from the model
/// (a source that refuses or doesn't answer `read`). `timeout` bounds the
/// whole call, the fallback's run join included.
pub fn read_text(src: &dyn Source, path: &str, timeout: Duration) -> Result<String, Error> {
    let end = Instant::now() + timeout;
    match src.read(path).wait(timeout) {
        Ok(t) => Ok(t),
        Err(Error::Reply(_) | Error::Timeout) => {
            let mut m = src.model();
            let left = end.saturating_duration_since(Instant::now());
            if path.starts_with("run/")
                && m.events_of(path).is_empty()
                && !left.is_zero()
                && let Ok((run, events)) = src.run(path).wait(left)
            {
                m.upsert_run(run.clone());
                m.set_backlog(&run.id, events);
            }
            text::node_text(&m, src.name(), path).ok_or_else(|| Error::Reply(format!("no node {}:{path}", src.name())))
        }
        Err(e) => Err(e),
    }
}

type ActionFn = dyn Fn(&Model, &str, &str, &Value) -> Result<ActionReply, Error> + Send + Sync;

/// An in-memory source: a model changed by [`StaticSource::apply`], actions
/// answered by a function. For tests and screenshot scenes.
pub struct StaticSource {
    name: String,
    topic: String,
    model: Mutex<Model>,
    status: Mutex<Status>,
    subs: Mutex<Vec<async_channel::Sender<Update>>>,
    actions: Arc<ActionFn>,
}

impl StaticSource {
    /// Actions are refused ("control disabled") unless [`Self::with_actions`].
    pub fn new(name: impl Into<String>, model: Model) -> StaticSource {
        StaticSource {
            name: name.into(),
            topic: "fleet".into(),
            model: Mutex::new(model),
            status: Mutex::new(Status::Connected),
            subs: Mutex::new(Vec::new()),
            actions: Arc::new(|_, path, action, _| {
                Ok(ActionReply { status: "refused".into(), message: format!("{action} on {path}: control disabled"), ..ActionReply::default() })
            }),
        }
    }

    /// Speak as a `queue` (Desk) source.
    pub fn with_topic(mut self, topic: &str) -> Self {
        self.topic = topic.into();
        self
    }

    pub fn with_actions(mut self, f: impl Fn(&Model, &str, &str, &Value) -> Result<ActionReply, Error> + Send + Sync + 'static) -> Self {
        self.actions = Arc::new(f);
        self
    }

    /// Change the model as a pushed update would, and tell subscribers.
    pub fn apply(&self, u: Update) {
        {
            let mut m = self.model.lock().unwrap();
            match &u {
                Update::Agent(a) => m.upsert_agent(a.clone()),
                Update::Run(r) => m.upsert_run(r.clone()),
                Update::Item(i) => m.upsert_item((**i).clone()),
                Update::Deploy(r) => (**r).clone().apply(&mut m),
                Update::Fence(f) => m.fenced = *f,
                Update::Alert(a) => m.upsert_alert((**a).clone()),
                Update::RunRemoved(path) => drop(m.remove_run(path)),
                Update::Event { run, event } => {
                    m.add_event(run, event.clone());
                }
                Update::Status(s) => *self.status.lock().unwrap() = s.clone(),
                Update::Snapshot | Update::History => {}
            }
        }
        self.subs.lock().unwrap().retain(|s| s.try_send(u.clone()).is_ok());
    }
}

impl Source for StaticSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn describe(&self) -> String {
        "in memory".into()
    }

    fn topic(&self) -> &str {
        &self.topic
    }

    fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn model(&self) -> Model {
        self.model.lock().unwrap().clone()
    }

    fn subscribe(&self) -> async_channel::Receiver<Update> {
        let (tx, rx) = async_channel::unbounded();
        self.subs.lock().unwrap().push(tx);
        rx
    }

    fn read(&self, path: &str) -> Pending<String> {
        let m = self.model();
        Pending::ready(text::node_text(&m, &self.name, path).ok_or_else(|| Error::Reply(format!("no node {path}"))))
    }

    fn action(&self, path: &str, action: &str, args: Value) -> Pending<ActionReply> {
        let m = self.model();
        Pending::ready((self.actions)(&m, path, action, &args))
    }

    fn run(&self, run_id: &str) -> Pending<(Run, Vec<Event>)> {
        let m = self.model();
        let path = model::run_path(run_id);
        Pending::ready(m.runs.get(&path).map(|r| (r.clone(), m.events_of(&path).into_iter().cloned().collect())).ok_or_else(|| Error::Reply(format!("no run {run_id}"))))
    }
}

//! The public client: calls, attaches and subscriptions over one connection.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use battleground_transport::{Backoff, Connection, Info, Target, Transports};
use serde_json::{Value, json};

use crate::conn::{self, Core, Hook, Route, SubShared};
use crate::terminal::TermShared;
use crate::{
    Addr, CoreInfo, Doc, Ensured, Error, Event, Filter, Listing, Machine, MachineInfo, Reach, Resync, Screen, Spec, Terminal,
    TerminalInfo, Version,
};

/// The oldest hc this client was verified against. Older machines are
/// reported as [`crate::Compat::TooOld`] and nothing is sent to them.
pub const MIN_VERSION: Version = Version(0, 1, 23);

/// Makes a connection: called for the first connect and every reconnect.
pub type Dialer = Arc<dyn Fn() -> Result<Connection, battleground_transport::Error> + Send + Sync>;

/// How to reach the core, and the client's timings.
#[derive(Clone)]
pub struct Options {
    pub dial: Dialer,
    /// How long the far side gets to answer `hello`. The transport can't
    /// tell whether a command reached a core; this does.
    pub hello_timeout: Duration,
    /// How often `machine.list` is polled. hc sends no event when a
    /// machine's line drops, so this bounds how late the client notices (the
    /// in-band banner usually tells it sooner).
    pub poll_interval: Duration,
    /// A poll unanswered this long means the connection is dead: it is
    /// closed and dialled again.
    pub ping_timeout: Duration,
    /// Machines (and the local core) older than this are refused.
    pub min_version: Version,
    pub backoff: Backoff,
}

impl Options {
    /// Any target `crates/transport` can reach. Battleground's default is
    /// [`Options::local`]: one connection to this machine's core, which
    /// reaches the others (`docs/design/transport.md`, option B). A host
    /// that hc can't reach could get its own client the same way.
    pub fn new(transports: Transports, target: Target) -> Self {
        let dial: Dialer = Arc::new(move || transports.connect(&target));
        Self::with_dialer(dial)
    }

    /// This machine's core (`hc connect`).
    pub fn local(transports: Transports) -> Self {
        Self::new(transports, Target::local())
    }

    pub fn with_dialer(dial: Dialer) -> Self {
        Options {
            dial,
            hello_timeout: Duration::from_secs(10),
            poll_interval: Duration::from_millis(500),
            ping_timeout: Duration::from_secs(5),
            min_version: MIN_VERSION,
            backoff: Backoff::new(),
        }
    }
}

/// Closes the client when the last handle (client, terminal or
/// subscription) goes.
pub(crate) struct Keep(Arc<KeepInner>);

impl Clone for Keep {
    fn clone(&self) -> Self {
        Keep(self.0.clone())
    }
}

pub(crate) struct KeepInner(Arc<Core>);

impl Drop for KeepInner {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

/// A herdr-core client. Cheap to clone; the connection closes when the
/// client and every [`Terminal`] and [`Subscription`] from it are dropped, or
/// on [`Client::close`].
#[derive(Clone)]
pub struct Client {
    core: Arc<Core>,
    keep: Keep,
}

impl Client {
    /// Dial, say hello, read the machine list. Fails if the first attempt
    /// does; after that the client reconnects by itself.
    pub async fn connect(opts: Options) -> Result<Client, Error> {
        let core = Core::new(opts);
        let keep = Keep(Arc::new(KeepInner(core.clone())));
        core.start().await?;
        Ok(Client { core, keep })
    }

    /// Close the connection now. Every call, terminal and subscription ends.
    pub fn close(&self) {
        self.core.shutdown();
    }

    /// The local core, as it introduced itself (last connection).
    pub fn core(&self) -> Option<CoreInfo> {
        self.core.lock().core.clone()
    }

    /// The name to show for a machine: what its own core calls itself. Local:
    /// the local core's name; another machine: the `host` it reported.
    /// Never this process's `hostname` (spike-findings §19).
    pub fn host_name(&self, m: &Machine) -> Option<String> {
        let st = self.core.lock();
        match m {
            Machine::Local => st.core.as_ref().map(|c| c.name.clone()),
            Machine::Named(n) => st.machines.get(n).map(|m| m.host.clone()),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.core.lock().live.is_some()
    }

    /// The transport's facts about the current connection (pid, latency).
    pub fn connection(&self) -> Option<Info> {
        self.core.lock().live.as_ref().map(|l| l.handle.info())
    }

    /// Wait until connected (true), or until the client gave up or `timeout`
    /// passed (false).
    pub async fn wait_connected(&self, timeout: Duration) -> bool {
        let until = std::time::Instant::now() + timeout;
        loop {
            let listener = self.core.changed.listen();
            {
                let st = self.core.lock();
                if st.live.is_some() {
                    return true;
                }
                if st.failed.is_some() || self.core.is_closed() {
                    return false;
                }
            }
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            futures_lite::future::or(
                async {
                    listener.await;
                },
                async {
                    async_io::Timer::after(left).await;
                },
            )
            .await;
        }
    }

    async fn call(&self, method: &str, params: Value, on: Option<&str>) -> Result<Value, Error> {
        self.core.call(method, params, on, None).await
    }

    fn check(&self, m: &Machine) -> Result<(), Error> {
        conn::check_machine(&self.core.lock(), m, self.core.opts.min_version)
    }

    // ----- sessions -----

    /// Live terminals here and on every connected machine, and every machine.
    pub async fn list(&self) -> Result<Listing, Error> {
        self.list_with(json!({})).await
    }

    /// Like [`Self::list`], finished terminals included.
    pub async fn list_all(&self) -> Result<Listing, Error> {
        self.list_with(json!({"all": true})).await
    }

    async fn list_with(&self, params: Value) -> Result<Listing, Error> {
        let v = self.call("terminal.list", params, None).await?;
        let machines = conn::machines_of(v.get("machines"), self.core.opts.min_version);
        self.core.lock().apply_machines(machines.clone());
        Ok(Listing { terminals: TerminalInfo::list(v.get("terminals")), machines })
    }

    pub async fn get(&self, addr: &Addr) -> Result<TerminalInfo, Error> {
        self.check(&addr.machine)?;
        let v = self.terminal_call("terminal.get", addr, json!({})).await?;
        TerminalInfo::from_value(&v).ok_or_else(|| Error::Protocol("terminal.get: no record".into()))
    }

    async fn terminal_call(&self, method: &str, addr: &Addr, mut params: Value) -> Result<Value, Error> {
        params["terminal"] = addr.to_string().into();
        self.core.call(method, params, addr.machine.on(), None).await.map_err(|e| match e {
            Error::NotFound { message, .. } => Error::NotFound { what: addr.to_string(), message },
            e => e,
        })
    }

    /// Start a terminal (`terminal.run`), here or on `spec.machine`.
    pub async fn create(&self, spec: &Spec) -> Result<TerminalInfo, Error> {
        self.check(&spec.machine)?;
        let mut p = json!({"argv": spec.argv, "env": spec.env, "labels": spec.labels, "keep": spec.keep, "no_parent": true});
        if let Some(l) = &spec.line {
            p["line"] = l.clone().into();
        }
        if let Some(c) = &spec.cwd {
            p["cwd"] = c.clone().into();
        }
        if let Some(n) = &spec.name {
            p["name"] = n.clone().into();
        }
        if let Some((cols, rows)) = spec.size {
            p["size"] = json!({"cols": cols, "rows": rows});
        }
        if let Some(m) = spec.machine.on() {
            p["on"] = m.into();
        }
        let v = self.call("terminal.run", p, spec.machine.on()).await?;
        TerminalInfo::from_value(&v).ok_or_else(|| Error::Protocol("terminal.run: no record".into()))
    }

    /// End its program (hangup, terminate, kill) and return the record.
    pub async fn kill(&self, addr: &Addr) -> Result<TerminalInfo, Error> {
        self.check(&addr.machine)?;
        let v = self.terminal_call("terminal.kill", addr, json!({})).await?;
        TerminalInfo::from_value(&v).ok_or_else(|| Error::Protocol("terminal.kill: no record".into()))
    }

    /// Forget a finished terminal.
    pub async fn remove(&self, addr: &Addr) -> Result<(), Error> {
        self.check(&addr.machine)?;
        self.terminal_call("terminal.rm", addr, json!({})).await.map(drop)
    }

    /// Set labels; an empty value removes one. Returns the whole set.
    pub async fn label(&self, addr: &Addr, labels: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, Error> {
        self.check(&addr.machine)?;
        let v = self.terminal_call("terminal.label", addr, json!({"labels": labels})).await?;
        Ok(TerminalInfo::from_value(&v).map(|t| t.labels).unwrap_or_default())
    }

    /// The screen plus `history` lines above it, as text.
    pub async fn read(&self, addr: &Addr, history: usize) -> Result<Screen, Error> {
        self.check(&addr.machine)?;
        let v = self.terminal_call("terminal.read", addr, json!({"lines": history})).await?;
        Ok(Screen { text: v["text"].as_str().unwrap_or("").into(), complete: v["complete"].as_bool().unwrap_or(true) })
    }

    /// Paste `text` and press Enter once the program is quiet
    /// (`terminal.send`); `force` types even into a blocked program.
    pub async fn send_text(&self, addr: &Addr, text: &str, force: bool) -> Result<(), Error> {
        self.check(&addr.machine)?;
        self.terminal_call("terminal.send", addr, json!({"text": text, "force": force})).await.map(drop)
    }

    /// Attach at `cols`x`rows`: the stream starts with hc's first paint (the
    /// screen as it is), then live output. The size is kept and used again
    /// after a reconnect.
    pub async fn attach(&self, addr: &Addr, cols: u16, rows: u16) -> Result<Terminal, Error> {
        self.check(&addr.machine)?;
        let shared = {
            let mut st = self.core.lock();
            let key = st.key();
            TermShared::new(key, addr.clone(), (cols, rows))
        };
        let info = shared.attach(&self.core, false).await?;
        Ok(Terminal { shared, core: self.core.clone(), info, _client: self.keep.clone() })
    }

    // ----- documents -----

    /// A document and its version (zero when never written), here or on a
    /// machine.
    pub async fn doc_get(&self, machine: &Machine, name: &str) -> Result<Doc, Error> {
        self.check(machine)?;
        let mut p = json!({"name": name});
        if let Some(m) = machine.on() {
            p["on"] = m.into();
        }
        let v = self.call("doc.get", p, machine.on()).await?;
        Ok(Doc { machine: machine.clone(), name: name.into(), version: v["version"].as_u64().unwrap_or(0), value: v["value"].clone() })
    }

    /// Write it if it is still at `version` (zero for a name never
    /// written). Returns the new version; [`Error::Conflict`] when someone
    /// wrote it first. `Value::Null` deletes the value and keeps the version.
    pub async fn doc_set(&self, machine: &Machine, name: &str, value: &Value, version: u64) -> Result<u64, Error> {
        self.check(machine)?;
        let mut p = json!({"name": name, "value": value, "version": version});
        if let Some(m) = machine.on() {
            p["on"] = m.into();
        }
        match self.call("doc.set", p, machine.on()).await {
            Ok(v) => v["version"].as_u64().ok_or_else(|| Error::Protocol("doc.set: no version".into())),
            Err(Error::Rpc(e)) if e.kind == "conflict" => Err(Error::Conflict { machine: machine.clone(), name: name.into(), message: e.message }),
            Err(e) => Err(e),
        }
    }

    // ----- events -----

    /// Hear about changes. The first event is a [`Event::Resync`] with
    /// [`Resync::Start`] and the snapshot; subscriptions are made again
    /// after a reconnect. See [`Event`] for what can arrive.
    pub async fn subscribe(&self, filter: Filter) -> Result<Subscription, Error> {
        let shared = {
            let mut st = self.core.lock();
            let key = st.key();
            let (tx, rx) = async_channel::unbounded();
            Arc::new(SubShared { key, filter, tx, rx, st: Default::default() })
        };
        let me = shared.clone();
        let hook: Hook = Box::new(move |v, st, epoch| {
            me.started(v, st, epoch, Resync::Start);
            st.subs.insert(me.key, me.clone());
        });
        self.core.call("events.subscribe", shared.filter.params(), None, Some(hook)).await?;
        Ok(Subscription { shared, core: self.core.clone(), _client: self.keep.clone() })
    }

    // ----- machines -----

    /// Every machine the local core added, read now.
    pub async fn machines(&self) -> Result<Vec<MachineInfo>, Error> {
        let epoch = self.core.lock().live_epoch().ok_or(Error::NotConnected)?;
        self.core.poll_machines(epoch).await?;
        Ok(self.core.lock().machines.values().cloned().collect())
    }

    /// The machine as of the last poll (at most `poll_interval` old).
    pub fn machine(&self, name: &str) -> Option<MachineInfo> {
        self.core.lock().machines.get(name).cloned()
    }

    /// Add a machine unless one by that name is there already (then it is
    /// left alone). Errors: [`Error::AlreadyAdded`] when that core is
    /// already here under another name, or hc's own (unreachable,
    /// hc_missing, incompatible) as [`Error::Rpc`].
    pub async fn ensure_machine(&self, name: &str, reach: &Reach, session: Option<&str>) -> Result<Ensured, Error> {
        if let Some(m) = self.machines().await?.into_iter().find(|m| m.name == name) {
            return Ok(Ensured::Existing(m));
        }
        let mut p = json!({"name": name});
        match reach {
            Reach::Ssh(t) => p["target"] = t.clone().into(),
            Reach::Via(c) => p["via"] = c.clone().into(),
        }
        if let Some(s) = session {
            p["session"] = s.into();
        }
        let added = match self.call("machine.add", p, None).await {
            Ok(v) => Some(v),
            // Someone added it meanwhile.
            Err(Error::Rpc(e)) if e.kind == "name_taken" => None,
            Err(Error::Rpc(e)) if e.kind == "already_added" => return Err(Error::AlreadyAdded { machine: name.into(), message: e.message }),
            Err(e) => return Err(e),
        };
        let listed = self.machines().await?.into_iter().find(|m| m.name == name);
        match (added, listed) {
            (Some(_), Some(m)) => Ok(Ensured::Added(m)),
            (None, Some(m)) => Ok(Ensured::Existing(m)),
            (Some(v), None) => MachineInfo::from_value(&v, self.core.opts.min_version)
                .map(Ensured::Added)
                .ok_or_else(|| Error::Protocol("machine.add: no machine".into())),
            (None, None) => Err(Error::MachineUnknown { machine: name.into(), hint: None }),
        }
    }
}

/// A stream of [`Event`]s. Dropping it unsubscribes.
pub struct Subscription {
    shared: Arc<SubShared>,
    core: Arc<Core>,
    _client: Keep,
}

impl Subscription {
    /// The next event; `None` once the client is closed. Events queue
    /// without bound until taken.
    pub async fn recv(&self) -> Option<Event> {
        self.shared.rx.recv().await.ok()
    }

    pub fn try_recv(&self) -> Option<Event> {
        self.shared.rx.try_recv().ok()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut st = self.core.lock();
        st.subs.remove(&self.shared.key);
        let mut s = self.shared.st.lock().unwrap();
        if let Some(ch) = s.channel.take() {
            if let Some(Route::Sub(_)) = st.routes.remove(&ch) {}
            st.send(s.epoch, crate::frame::encode(ch, crate::frame::CLOSE, b""));
        }
        self.shared.tx.close();
    }
}

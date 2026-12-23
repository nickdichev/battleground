//! The connection underneath a [`crate::Client`]: one framed hc connection,
//! the threads that read and write it, and the supervisor that dials it again
//! when it drops.
//!
//! Threads, not tasks, so the client needs no executor: the public API only
//! awaits channels, which works on gpui's executor and under `block_on`.
//! - **conn thread** (one per connection): reads frames and routes them
//!   (replies to their callers, terminal bytes to their [`crate::Terminal`],
//!   events to their [`crate::Subscription`]), and writes what callers queue.
//! - **supervisor** (one per client): polls `machine.list`, notices a dead
//!   connection, and reconnects with [`Backoff`], subscribing and attaching
//!   again.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use battleground_transport::{Backoff, Connection, Handle, Reader, Writer};
use futures_lite::future;
use futures_lite::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use serde_json::{Value, json};

use crate::events::{self, Note};
use crate::frame;
use crate::terminal::{Item, TermShared};
use crate::{CoreInfo, Error, Event, Exit, Link, Machine, MachineInfo, Options, Output, Resync, RpcError, Version};

pub(crate) type Reply = Result<Value, RpcError>;
/// Runs in the conn thread, under the state lock, when a call succeeds and
/// before the next frame is read: an attach or a subscribe registers its
/// channel here, so no byte on it can arrive unrouted.
pub(crate) type Hook = Box<dyn FnOnce(&Value, &mut State, u64) + Send>;

struct Pending {
    tx: Sender<Reply>,
    hook: Option<Hook>,
}

pub(crate) struct Live {
    pub epoch: u64,
    out: Sender<Vec<u8>>,
    pub handle: Handle,
}

pub(crate) enum Route {
    Term(Arc<TermShared>),
    Sub(Arc<SubShared>),
}

/// Everything shared, behind one lock. Lock order: `State`, then a
/// terminal's or subscription's own lock.
#[derive(Default)]
pub(crate) struct State {
    pub live: Option<Live>,
    epoch: u64,
    pub core: Option<CoreInfo>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    pub routes: HashMap<u32, Route>,
    pub terms: HashMap<u64, Arc<TermShared>>,
    pub subs: HashMap<u64, Arc<SubShared>>,
    pub machines: BTreeMap<String, MachineInfo>,
    next_key: u64,
    pub failed: Option<String>,
}

impl State {
    pub fn key(&mut self) -> u64 {
        self.next_key += 1;
        self.next_key
    }

    /// Queue bytes on the connection `epoch`, if it is still the live one.
    pub fn send(&self, epoch: u64, bytes: Vec<u8>) -> bool {
        match &self.live {
            Some(l) if l.epoch == epoch => l.out.try_send(bytes).is_ok(),
            _ => false,
        }
    }

    pub fn live_epoch(&self) -> Option<u64> {
        self.live.as_ref().map(|l| l.epoch)
    }

    fn broadcast(&self, e: Event) {
        for s in self.subs.values() {
            let _ = s.tx.try_send(e.clone());
        }
    }

    /// Take in a fresh `machine.list` (or `terminal.list`'s machines):
    /// tell subscribers what changed, and terminals whose machine's line
    /// went down or came back.
    pub fn apply_machines(&mut self, fresh: Vec<MachineInfo>) {
        let mut next = BTreeMap::new();
        for m in fresh {
            let before = self.machines.get(&m.name);
            let changed = before.is_none_or(|b| !b.link.same_state(&m.link) || b.compat != m.compat || b.version != m.version || b.host != m.host);
            let was_usable = before.is_some_and(MachineInfo::usable);
            if changed {
                self.broadcast(Event::Machine { name: m.name.clone(), after: Some(m.clone()) });
            }
            self.link_changed(&m.name, was_usable, m.usable());
            next.insert(m.name.clone(), m);
        }
        for (name, old) in &self.machines {
            if !next.contains_key(name) {
                self.broadcast(Event::Machine { name: name.clone(), after: None });
                self.link_changed(name, old.usable(), false);
            }
        }
        self.machines = next;
    }

    /// A sign that a machine's line is down before the next poll says so:
    /// hc's banner in a terminal stream, or an `unavailable` reply.
    pub fn mark_unreachable(&mut self, name: &str, why: &str) {
        let Some(m) = self.machines.get(name) else { return };
        if matches!(m.link, Link::Unreachable { .. }) {
            return;
        }
        let mut m = m.clone();
        m.link = Link::Unreachable { since_ms: None, why: Some(why.into()) };
        self.apply_machines(self.machines.values().filter(|o| o.name != name).cloned().chain([m]).collect());
    }

    fn link_changed(&self, machine: &str, was: bool, now: bool) {
        for t in self.terms.values() {
            if t.addr.machine.on() != Some(machine) {
                continue;
            }
            let mut st = t.st.lock().unwrap();
            match (was, now) {
                (true, false) => {
                    let maybe_lost = std::mem::take(&mut st.unconfirmed);
                    let _ = t.tx.try_send(Item::Out(Output::LinkLost { maybe_lost }));
                }
                (false, true) => {
                    st.unconfirmed = 0;
                    let _ = t.tx.try_send(Item::Out(Output::LinkBack));
                }
                // Seen up again: what was typed so far got there.
                (true, true) => st.unconfirmed = 0,
                (false, false) => {}
            }
        }
    }
}

/// A subscription's share of the connection.
pub(crate) struct SubShared {
    pub key: u64,
    pub filter: crate::Filter,
    pub tx: Sender<Event>,
    pub rx: Receiver<Event>,
    pub st: Mutex<SubSt>,
}

#[derive(Default)]
pub(crate) struct SubSt {
    pub epoch: u64,
    pub channel: Option<u32>,
    buf: Vec<u8>,
    /// Events at or below this sequence predate the last snapshot.
    floor: u64,
}

impl SubShared {
    /// The subscribe reply: route its channel here and hand out the snapshot.
    pub fn started(self: &Arc<Self>, v: &Value, st: &mut State, epoch: u64, why: Resync) {
        let mut s = self.st.lock().unwrap();
        if self.tx.is_closed() {
            // Dropped while subscribing again: let hc know.
            if let Some(ch) = v.get("channel").and_then(Value::as_u64) {
                st.send(epoch, frame::encode(ch as u32, frame::CLOSE, b""));
            }
            return;
        }
        if let Some(old) = s.channel.take() {
            st.routes.remove(&old);
        }
        if let Some(ch) = v.get("channel").and_then(Value::as_u64) {
            s.channel = Some(ch as u32);
            st.routes.insert(ch as u32, Route::Sub(self.clone()));
        }
        s.epoch = epoch;
        s.buf.clear();
        s.floor = v.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let _ = self.tx.try_send(Event::Resync { why, terminals: crate::TerminalInfo::list(v.get("terminals")) });
    }

    fn feed(&self, bytes: &[u8]) {
        let mut s = self.st.lock().unwrap();
        s.buf.extend_from_slice(bytes);
        while let Some(i) = s.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = s.buf.drain(..=i).collect();
            let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
            match events::parse(&v) {
                Note::Event { seq, event } => {
                    if seq == 0 || seq > s.floor {
                        let _ = self.tx.try_send(event);
                    }
                }
                Note::Missed { seq, terminals } => {
                    s.floor = seq;
                    let _ = self.tx.try_send(Event::Resync { why: Resync::Missed, terminals });
                }
                Note::Ignore => {}
            }
        }
    }
}

/// What the client shares with its threads.
pub(crate) struct Core {
    pub opts: Options,
    pub state: Mutex<State>,
    closed: AtomicBool,
    /// Closed when the client is: wakes every sleeper.
    shutdown: (Sender<()>, Receiver<()>),
    /// Wakes the poller early (a banner, an `unavailable` reply, a lost
    /// connection).
    kick: (Sender<()>, Receiver<()>),
    /// Fires on every connect and disconnect.
    pub changed: event_listener::Event,
}

/// A connection that has said hello.
struct Session {
    reader: BufReader<Reader>,
    writer: Writer,
    handle: Handle,
    core: CoreInfo,
}

impl Core {
    pub fn new(opts: Options) -> Arc<Self> {
        Arc::new(Core {
            opts,
            state: Mutex::new(State::default()),
            closed: AtomicBool::new(false),
            shutdown: async_channel::bounded(1),
            kick: async_channel::bounded(1),
            changed: event_listener::Event::new(),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub fn kick(&self) {
        let _ = self.kick.0.try_send(());
    }

    /// Dial, say hello, start the conn thread, read the machines. The first
    /// connect, before the client exists.
    pub async fn start(self: &Arc<Self>) -> Result<(), Error> {
        let s = self.establish().await?;
        let epoch = self.install(s);
        self.poll_machines(epoch).await?;
        let me = self.clone();
        std::thread::Builder::new()
            .name("hcclient-supervisor".into())
            .spawn(move || me.supervise(epoch))
            .map_err(|e| Error::Transport { message: format!("couldn't start a thread: {e}"), permanent: false })?;
        Ok(())
    }

    pub fn shutdown(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.shutdown.0.close();
        let mut st = self.lock();
        st.pending.clear();
        if let Some(l) = st.live.take() {
            l.handle.close();
        }
        st.routes.clear();
        for t in st.terms.values() {
            t.tx.close();
        }
        for s in st.subs.values() {
            s.tx.close();
        }
        drop(st);
        self.changed.notify(usize::MAX);
    }

    async fn establish(&self) -> Result<Session, Error> {
        let Connection { reader, mut writer, handle } = (self.opts.dial)()?;
        let mut reader = BufReader::new(reader);
        let hello = json!({"jsonrpc": "2.0", "id": 0, "method": "hello", "params": {"generation": 1, "framed": true}});
        let talk = async {
            writer.write_all(format!("{hello}\n").as_bytes()).await.map_err(|e| Error::Handshake(e.to_string()))?;
            writer.flush().await.map_err(|e| Error::Handshake(e.to_string()))?;
            let mut line = String::new();
            let n = reader.read_line(&mut line).await.map_err(|e| Error::Handshake(e.to_string()))?;
            if n == 0 {
                return Err(Error::Handshake("the connection closed before hello".into()));
            }
            Ok(line)
        };
        let timeout = self.opts.hello_timeout;
        let line = match future::or(async { Some(talk.await) }, async {
            async_io::Timer::after(timeout).await;
            None
        })
        .await
        {
            Some(Ok(l)) => l,
            Some(Err(e)) => {
                handle.close();
                // The transport's own report says more (ssh's message).
                let closed = future::or(async { Some(handle.watch().closed().await) }, async {
                    async_io::Timer::after(Duration::from_millis(500)).await;
                    None
                })
                .await;
                return Err(match closed {
                    Some(c) if !c.stderr.is_empty() || c.code.is_some() => {
                        Error::Transport { message: c.to_string(), permanent: c.is_permanent() }
                    }
                    _ => e,
                });
            }
            None => {
                handle.close();
                return Err(Error::HelloTimeout(timeout));
            }
        };
        let v: Value = serde_json::from_str(&line).map_err(|_| Error::Handshake(format!("not herdr-core: {:?}", line.trim())))?;
        if let Some(e) = v.get("error") {
            handle.close();
            return Err(Error::Handshake(RpcError::from_value(e).to_string()));
        }
        let r = &v["result"];
        let version = r["version"].as_str().unwrap_or("").to_string();
        let core = CoreInfo {
            id: r.pointer("/core/id").and_then(Value::as_str).unwrap_or("").into(),
            name: r.pointer("/core/name").and_then(Value::as_str).unwrap_or("").into(),
            version: version.clone(),
            features: r["features"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default(),
        };
        if r["framed"].as_bool() != Some(true) {
            handle.close();
            return Err(Error::Handshake("the core didn't switch to framed mode".into()));
        }
        if Version::parse(&version).is_none_or(|have| have < self.opts.min_version) {
            handle.close();
            return Err(Error::CoreTooOld { version, minimum: self.opts.min_version });
        }
        Ok(Session { reader, writer, handle, core })
    }

    /// Make `s` the live connection and start its thread. Returns its generation.
    fn install(self: &Arc<Self>, s: Session) -> u64 {
        let (out_tx, out_rx) = async_channel::unbounded::<Vec<u8>>();
        let epoch = {
            let mut st = self.lock();
            st.epoch += 1;
            let epoch = st.epoch;
            st.live = Some(Live { epoch, out: out_tx, handle: s.handle.clone() });
            st.core = Some(s.core);
            st.failed = None;
            epoch
        };
        let me = self.clone();
        let (reader, writer, handle) = (s.reader, s.writer, s.handle);
        let spawned = std::thread::Builder::new().name(format!("hcclient-conn-{epoch}")).spawn(move || me.run_conn(epoch, reader, writer, handle, out_rx));
        if spawned.is_err() {
            // Can't read it: as good as dropped.
            self.lost(epoch, "couldn't start the connection's thread".into());
        }
        self.changed.notify(usize::MAX);
        epoch
    }

    fn run_conn(self: Arc<Self>, epoch: u64, mut reader: BufReader<Reader>, mut writer: Writer, handle: Handle, out: Receiver<Vec<u8>>) {
        let read = async {
            loop {
                match frame::read(&mut reader).await {
                    Ok(Some(f)) => self.dispatch(epoch, f),
                    Ok(None) => return "the core closed the connection".to_string(),
                    Err(e) => return format!("reading from the core: {e}"),
                }
            }
        };
        let write = async {
            while let Ok(mut buf) = out.recv().await {
                while buf.len() < (1 << 20)
                    && let Ok(more) = out.try_recv()
                {
                    buf.extend(more);
                }
                if let Err(e) = writer.write_all(&buf).await {
                    return format!("writing to the core: {e}");
                }
                if let Err(e) = writer.flush().await {
                    return format!("writing to the core: {e}");
                }
            }
            "closed".to_string()
        };
        let why = future::block_on(future::or(read, write));
        // From here nothing can be queued: input and calls fail with
        // NotConnected instead of going into a stream nobody writes.
        out.close();
        // The command probably exited (that's why the stream ended): give it
        // a moment so its own report (exit code, stderr) is the reason.
        let watch = handle.watch();
        let closed = future::block_on(future::or(async { Some(watch.closed().await) }, async {
            async_io::Timer::after(Duration::from_millis(300)).await;
            None
        }));
        handle.close();
        drop((reader, writer, handle));
        let why = match closed {
            Some(c) if !c.by_us => c.to_string(),
            _ => why,
        };
        self.lost(epoch, why);
    }

    fn dispatch(&self, epoch: u64, f: frame::Frame) {
        let mut st = self.lock();
        if f.channel == 0 {
            if f.kind != frame::DATA {
                return;
            }
            let Ok(v) = serde_json::from_slice::<Value>(&f.payload) else { return };
            let Some(id) = v.get("id").and_then(Value::as_u64) else { return };
            let Some(p) = st.pending.remove(&id) else { return };
            let reply = match v.get("error") {
                Some(e) => Err(RpcError::from_value(e)),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
            if let (Ok(r), Some(hook)) = (&reply, p.hook) {
                hook(r, &mut st, epoch);
            }
            let _ = p.tx.try_send(reply);
            return;
        }
        let route = match st.routes.get(&f.channel) {
            Some(Route::Term(t)) => Route::Term(t.clone()),
            Some(Route::Sub(s)) => Route::Sub(s.clone()),
            // A channel we've closed: its last bytes.
            None => return,
        };
        match (route, f.kind) {
            (Route::Term(t), frame::DATA) => {
                let banner = t.saw_banner(&f.payload);
                let _ = t.tx.try_send(Item::Data { epoch, channel: f.channel, bytes: f.payload });
                if let Some(m) = banner {
                    st.mark_unreachable(&m, "the line to it was lost (hc's banner in the terminal stream)");
                    self.kick();
                }
            }
            (Route::Term(t), frame::CLOSE) => {
                st.routes.remove(&f.channel);
                st.terms.remove(&t.key);
                let exit = serde_json::from_slice::<Value>(&f.payload).map(|v| Exit::from_value(&v)).unwrap_or_default();
                t.end(exit);
            }
            (Route::Sub(s), frame::DATA) => {
                st.send(epoch, frame::credit(f.channel, f.payload.len()));
                s.feed(&f.payload);
            }
            (Route::Sub(s), frame::CLOSE) => {
                st.routes.remove(&f.channel);
                s.st.lock().unwrap().channel = None;
            }
            _ => {}
        }
    }

    /// The connection `epoch` is gone: fail its calls, unroute its channels,
    /// and tell everyone.
    fn lost(&self, epoch: u64, why: String) {
        let mut st = self.lock();
        if st.live_epoch() != Some(epoch) {
            return;
        }
        st.live = None;
        // Dropping the senders fails every waiting call with ConnectionLost.
        st.pending.clear();
        st.routes.clear();
        for t in st.terms.values() {
            t.st.lock().unwrap().channel = None;
        }
        for s in st.subs.values() {
            s.st.lock().unwrap().channel = None;
        }
        st.broadcast(Event::Disconnected { why });
        drop(st);
        self.kick();
        self.changed.notify(usize::MAX);
    }

    /// Send a request; the reply comes on the returned channel.
    pub fn request(&self, method: &str, params: Value, hook: Option<Hook>) -> Result<Receiver<Reply>, Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        let mut st = self.lock();
        let Some(epoch) = st.live_epoch() else { return Err(Error::NotConnected) };
        st.next_id += 1;
        let id = st.next_id;
        let (tx, rx) = async_channel::bounded(1);
        st.pending.insert(id, Pending { tx, hook });
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if !st.send(epoch, frame::encode(0, frame::DATA, msg.to_string().as_bytes())) {
            st.pending.remove(&id);
            return Err(Error::NotConnected);
        }
        Ok(rx)
    }

    /// A call and its reply. `on`: the machine it's about, for errors.
    pub async fn call(&self, method: &str, params: Value, on: Option<&str>, hook: Option<Hook>) -> Result<Value, Error> {
        let started = Instant::now();
        let rx = self.request(method, params, hook)?;
        let reply = match rx.recv().await {
            Ok(r) => r,
            Err(_) if self.is_closed() => return Err(Error::Closed),
            Err(_) => return Err(Error::ConnectionLost),
        };
        if let Some(l) = &self.lock().live {
            l.handle.note_round_trip(started.elapsed());
        }
        reply.map_err(|e| {
            let e = Error::from_rpc(e, on, None);
            if let (Error::MachineUnreachable { machine, why }, true) = (&e, on.is_some()) {
                self.lock().mark_unreachable(machine, why.as_deref().unwrap_or("unavailable"));
                self.kick();
            }
            e
        })
    }

    pub async fn poll_machines(&self, epoch: u64) -> Result<(), Error> {
        let v = self.call("machine.list", json!({}), None, None).await?;
        let fresh = machines_of(v.get("machines"), self.opts.min_version);
        let mut st = self.lock();
        if st.live_epoch() == Some(epoch) {
            st.apply_machines(fresh);
        }
        Ok(())
    }

    /// Wait for `d`, or less if kicked or closed.
    fn nap(&self, d: Duration) {
        future::block_on(future::or(
            future::or(
                async {
                    async_io::Timer::after(d).await;
                },
                async {
                    let _ = self.kick.1.recv().await;
                },
            ),
            async {
                let _ = self.shutdown.1.recv().await;
            },
        ));
    }

    fn sleep_unless_closed(&self, d: Duration) {
        future::block_on(future::or(
            async {
                async_io::Timer::after(d).await;
            },
            async {
                let _ = self.shutdown.1.recv().await;
            },
        ));
    }

    fn fail(&self, why: String) {
        let mut st = self.lock();
        st.failed = Some(why.clone());
        st.broadcast(Event::Failed { why });
        drop(st);
        self.changed.notify(usize::MAX);
    }

    /// Poll, notice drops, reconnect: until the client is closed.
    fn supervise(self: Arc<Self>, mut epoch: u64) {
        let mut backoff: Backoff = self.opts.backoff.clone();
        loop {
            let started = Instant::now();
            let closed = self.watch(epoch);
            if self.is_closed() {
                return;
            }
            let lasted = started.elapsed();
            if let Some(c) = closed.filter(|c| c.is_permanent()) {
                self.fail(c.to_string());
                return;
            }
            let mut wait = backoff.next(Some(lasted));
            epoch = loop {
                self.sleep_unless_closed(wait);
                if self.is_closed() {
                    return;
                }
                match future::block_on(self.establish()) {
                    Ok(s) => break self.install(s),
                    Err(e @ (Error::CoreTooOld { .. } | Error::Handshake(_))) => {
                        self.fail(e.to_string());
                        return;
                    }
                    Err(Error::Transport { message, permanent: true }) => {
                        self.fail(message);
                        return;
                    }
                    Err(_) => wait = backoff.next(None),
                }
            };
            future::block_on(self.restore(epoch));
        }
    }

    /// While `epoch` is live: poll machines, attach what's missing, and close
    /// the connection if the core stops answering.
    fn watch(&self, epoch: u64) -> Option<battleground_transport::Closed> {
        let handle = match &self.lock().live {
            Some(l) if l.epoch == epoch => l.handle.clone(),
            _ => return None,
        };
        loop {
            if self.is_closed() || self.lock().live_epoch() != Some(epoch) {
                break;
            }
            let ping = self.opts.ping_timeout;
            let polled = future::block_on(future::or(async { Some(self.poll_machines(epoch).await) }, async {
                async_io::Timer::after(ping).await;
                None
            }));
            match polled {
                None => {
                    // No answer: a hung command or network. Drop it; the
                    // reader then ends and `lost` runs.
                    handle.close();
                    self.wait_lost(epoch);
                    break;
                }
                Some(Err(Error::NotConnected | Error::ConnectionLost | Error::Closed)) => break,
                Some(_) => {}
            }
            future::block_on(self.reattach_missing(epoch));
            self.nap(self.opts.poll_interval);
        }
        self.wait_lost(epoch);
        handle.try_closed()
    }

    fn wait_lost(&self, epoch: u64) {
        while !self.is_closed() && self.lock().live_epoch() == Some(epoch) {
            self.nap(Duration::from_millis(50));
        }
    }

    /// After a reconnect: subscribe and attach again, at the sizes the
    /// terminals had.
    async fn restore(&self, epoch: u64) {
        let _ = self.poll_machines(epoch).await;
        let subs: Vec<Arc<SubShared>> = self.lock().subs.values().cloned().collect();
        for s in subs {
            let me = s.clone();
            let hook: Hook = Box::new(move |v, st, epoch| me.started(v, st, epoch, Resync::Reconnected));
            if let Err(e) = self.call("events.subscribe", s.filter.params(), None, Some(hook)).await {
                // Can't hear changes: say so, and try again on the next connection.
                let _ = s.tx.try_send(Event::Disconnected { why: format!("subscribing again: {e}") });
            }
        }
        self.reattach_missing(epoch).await;
    }

    /// Attach every terminal that has no channel on `epoch` and whose machine
    /// is usable.
    async fn reattach_missing(&self, epoch: u64) {
        let todo: Vec<Arc<TermShared>> = {
            let st = self.lock();
            st.terms
                .values()
                .filter(|t| {
                    let s = t.st.lock().unwrap();
                    !s.ended && (s.channel.is_none() || s.epoch != epoch)
                })
                .filter(|t| t.addr.machine.on().is_none_or(|m| st.machines.get(m).is_none_or(MachineInfo::usable)))
                .cloned()
                .collect()
        };
        for t in todo {
            match t.attach(self, true).await {
                Ok(_) => {}
                Err(Error::NotFound { .. }) => {
                    self.lock().terms.remove(&t.key);
                    t.end(Exit { reason: Some("gone".into()), ..Exit::default() });
                }
                // The machine is down, or the connection went again: next time.
                Err(_) => {}
            }
        }
    }
}

pub(crate) fn machines_of(v: Option<&Value>, min: Version) -> Vec<MachineInfo> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|m| MachineInfo::from_value(m, min)).collect()).unwrap_or_default()
}

/// The machine a call is about must be new enough.
pub(crate) fn check_machine(st: &State, m: &Machine, min: Version) -> Result<(), Error> {
    let Machine::Named(name) = m else { return Ok(()) };
    match st.machines.get(name) {
        Some(mi) if mi.compat != crate::Compat::Ok => {
            Err(Error::MachineTooOld { machine: name.clone(), version: mi.version.clone(), minimum: min })
        }
        _ => Ok(()),
    }
}

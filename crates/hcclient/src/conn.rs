//! The connection underneath a [`crate::Client`]: one framed hc connection,
//! the threads that read and write it, and the supervisor that polls, probes
//! and dials it again when it drops.
//!
//! Threads, not tasks, so the client needs no executor: the public API only
//! awaits channels, which works on gpui's executor and under `block_on`.
//! - **conn thread** (one per connection): reads frames and routes them
//!   (replies to their callers, terminal bytes to their [`crate::Terminal`],
//!   events to their [`crate::Subscription`]), and writes what callers queue.
//!   JSON is parsed outside the shared lock.
//! - **supervisor** (one per client): polls `machine.list`, probes each
//!   connected machine, notices a dead connection, and reconnects with
//!   [`Backoff`], subscribing and attaching again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender, TryRecvError};
use battleground_transport::{Backoff, Connection, Handle, Reader, Writer};
use futures_lite::future;
use futures_lite::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use serde_json::{Value, json};

#[cfg(feature = "failpoints")]
use crate::fail::{Fault, Point};
use crate::frame;
use crate::sub::SubShared;
use crate::terminal::{Item, TermShared};
use crate::{CoreInfo, Error, Event, Exit, Link, Machine, MachineInfo, Options, Output, Resync, RpcError, Version};

pub(crate) type Reply = Result<Value, RpcError>;
/// Runs in the conn thread, under the state lock, when a call succeeds and
/// before the next frame is read: an attach or a subscribe registers its
/// channel here, so no byte on it can arrive unrouted.
pub(crate) type Hook = Box<dyn FnOnce(&Value, &mut State, u64) + Send>;

/// Polls that a banner or an `unavailable` reply asks for come at most this
/// often. A program can print the banner text as often as it likes; it then
/// costs at most ten `machine.list` round trips a second.
const KICK_GAP: Duration = Duration::from_millis(100);

/// The document a probe reads. Reading a name never written creates nothing.
const PROBE_DOC: &str = "hcclient-probe";

/// While a call of this client's to a machine is out, its probe waiting
/// behind the call says nothing: a big reply on a slow line takes long. Up
/// to this long since the machine was last heard, however the calls come
/// and go, so a hung core is still caught. Below hc's own 30 s call
/// timeout, so the verdict lands before hc answers the probe and the calls
/// `unavailable` (which would show the line down and up again).
pub(crate) const BUSY_CAP: Duration = Duration::from_secs(20);

/// Calls that wait on purpose (for a program, a quiet pause, a command):
/// their being out is no sign of traffic on the line.
const WAITS: &[&str] = &["terminal.wait", "terminal.send", "terminal.keys", "terminal.interrupt", "terminal.run", "machine.exec"];

/// The methods hc forwards to the machine their `on` or `terminal` names:
/// only a reply to one of these can have come from that machine. hc
/// answers the rest itself, whatever `on` says, so they never count as
/// heard from it (nor as traffic on its line).
///
/// Measured with hc 0.1.23 against two isolated cores, b added to a with
/// `--via` and its link stopped (SIGSTOP), one call each about b:
/// - these waited for b (no reply in 8 s), including with bad params
///   (`doc.get` with no, empty or numeric `name`, `file.read` with no
///   `path`, `doc.set` with no or a stale `version`, a terminal b doesn't
///   have, an unknown param), except the ones the local core rejects
///   itself with `invalid_params` (below).
/// - answered at once by a: `server.status`, `templates.list`,
///   `machine.list`, `.connect`, `.rename`, `.rm`, `.add`, `rpc.discover`,
///   `events.subscribe`, the between-core `terminal.put_begin`, `_chunk`,
///   `_finish`, `_abort`, and unknown methods (`unknown_method`).
///   `terminal.list` answered after 3 s, from a's view of b. Not sent:
///   `hello` (its own), `server.stop`, `server.restart`.
/// - also answered at once by a, `invalid_params`, though listed: a
///   `terminal.*` call with no or a non-string `terminal`, `terminal.wait`
///   with neither `terminal` nor valid `children`, and `terminal.put` with
///   no `name`, `data` that isn't base64, or over 8 MB. So an
///   `invalid_params` reply never counts as heard.
const FORWARDED: &[&str] = &[
    "doc.get",
    "doc.set",
    "file.read",
    "file.write",
    "file.edit",
    "machine.exec",
    "terminal.run",
    "terminal.get",
    "terminal.read",
    "terminal.label",
    "terminal.keep",
    "terminal.kill",
    "terminal.rm",
    "terminal.send",
    "terminal.wait",
    "terminal.keys",
    "terminal.interrupt",
    "terminal.put",
    "terminal.attach",
];

struct Pending {
    tx: Sender<Reply>,
    hook: Option<Hook>,
    /// The machine it is about.
    about: Option<String>,
    /// hc forwards it to that machine ([`FORWARDED`]): its reply is heard
    /// from it.
    forwarded: bool,
    /// Its being out explains a late probe (forwarded, not a probe, not
    /// one of [`WAITS`]).
    busy: bool,
    /// What its reply meets (tests only: [`crate::fail`]).
    #[cfg(feature = "failpoints")]
    reply_fault: Option<Fault>,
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
/// terminal's or subscription's own lock (a subscription's queue lock is a
/// leaf, taken with nothing else held, or under those).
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
    /// The machines as callers see them: hc's last report, with what the
    /// client learned since (an `unavailable` reply, a silent probe).
    pub machines: BTreeMap<String, MachineInfo>,
    /// hc's last report, as it said it.
    reported: BTreeMap<String, MachineInfo>,
    /// Machines hc calls connected that haven't answered a probe in time:
    /// how long the probe had waited.
    silent: BTreeMap<String, u64>,
    /// When something last came from each machine (any reply to a call hc
    /// forwards to it, any of its terminals' frames, events about it, hc
    /// newly calling it connected): a busy line whose probe waits behind
    /// them is alive.
    heard: HashMap<String, Instant>,
    /// Probes on: input is confirmed by probe answers, not by polls.
    probing: bool,
    next_key: u64,
    pub failed: Option<String>,
    /// Faults armed on this client's calls (tests only: [`crate::fail`]).
    #[cfg(feature = "failpoints")]
    pub faults: crate::fail::Armed,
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

    /// Whether hc itself (its last report, not the probe's verdict) calls
    /// the machine usable: then hc forwards a call to it rather than refuse
    /// it, and an `unavailable` reply means the line went during the call.
    fn hc_calls_usable(&self, machine: &str) -> bool {
        self.reported.get(machine).is_some_and(MachineInfo::usable)
    }

    /// The fault armed for `method` at [`Point::Send`], met before the
    /// request is queued (tests only). Returns the params to send.
    #[cfg(feature = "failpoints")]
    fn meet_send(&mut self, method: &str, mut params: Value) -> (Value, Option<Fault>) {
        let fault = self.faults.take(method, Point::Send);
        match (fault, &self.live) {
            (Some(Fault::PipeClosed), Some(l)) => {
                l.out.close();
            }
            (Some(Fault::Frozen), Some(l)) => l.handle.stop_for_test(),
            (Some(Fault::StaleVersion), _) => {
                if let Some(v) = params.get("version").and_then(Value::as_u64) {
                    params["version"] = v.saturating_add(1_000_000).into();
                }
            }
            _ => {}
        }
        (params, fault)
    }

    /// After request `id` is queued (tests only): the child dies now if
    /// that is its fault, and its reply gets the one armed for it.
    #[cfg(feature = "failpoints")]
    fn after_send(&mut self, method: &str, id: u64, fault: Option<Fault>) {
        if let (Some(Fault::ChildDies), Some(l)) = (fault, &self.live) {
            l.handle.kill_for_test();
        }
        let reply = self.faults.take(method, Point::Reply);
        if let Some(p) = self.pending.get_mut(&id) {
            p.reply_fault = reply;
        }
    }

    fn broadcast(&self, e: Event) {
        for s in self.subs.values() {
            s.push_own(e.clone());
        }
    }

    /// Take in a fresh `machine.list` (or `terminal.list`'s machines).
    pub fn apply_machines(&mut self, fresh: Vec<MachineInfo>) {
        let now = Instant::now();
        for m in &fresh {
            // hc has just (re)made the line: heard now, not when it went.
            if m.link.is_connected() && !self.reported.get(&m.name).is_some_and(|o| o.link.is_connected()) {
                self.heard.insert(m.name.clone(), now);
            }
        }
        self.reported = fresh.into_iter().map(|m| (m.name.clone(), m)).collect();
        // A machine hc no longer calls connected is hc's to report again.
        let reported = &self.reported;
        self.silent.retain(|n, _| reported.get(n).is_some_and(|m| m.link.is_connected()));
        self.heard.retain(|n, _| reported.contains_key(n));
        self.publish(self.effective());
    }

    /// hc's report, with silent machines shown unreachable.
    fn effective(&self) -> Vec<MachineInfo> {
        self.reported
            .values()
            .map(|m| match self.silent.get(&m.name) {
                Some(&for_ms) if m.link.is_connected() => MachineInfo { link: Link::Silent { for_ms }, ..m.clone() },
                _ => m.clone(),
            })
            .collect()
    }

    /// Show `next` to callers: tell subscribers what changed, and terminals
    /// whose machine's line went down or came back.
    fn publish(&mut self, next: Vec<MachineInfo>) {
        let mut map = BTreeMap::new();
        for m in next {
            let before = self.machines.get(&m.name);
            let changed = before.is_none_or(|b| !b.link.same_state(&m.link) || b.compat != m.compat || b.version != m.version || b.host != m.host);
            let was_usable = before.is_some_and(MachineInfo::usable);
            if changed {
                self.broadcast(Event::Machine { name: m.name.clone(), after: Some(m.clone()) });
            }
            self.link_changed(&m.name, was_usable, m.usable());
            map.insert(m.name.clone(), m);
        }
        for (name, old) in &self.machines {
            if !map.contains_key(name) {
                self.broadcast(Event::Machine { name: name.clone(), after: None });
                self.link_changed(name, old.usable(), false);
            }
        }
        self.machines = map;
    }

    /// hc said `unavailable` for a call about this machine: shown
    /// unreachable until the next poll, which has the last word.
    pub fn mark_unreachable(&mut self, name: &str, why: &str) {
        let Some(m) = self.machines.get(name) else {
            return;
        };
        if matches!(m.link, Link::Unreachable { .. }) {
            return;
        }
        let mut m = m.clone();
        m.link = Link::Unreachable { since_ms: None, why: Some(why.into()) };
        self.publish(self.machines.values().filter(|o| o.name != name).cloned().chain([m]).collect());
    }

    /// The probe's verdict on a machine: silent (`Some(ms waited)`) or not.
    fn set_silent(&mut self, name: &str, why: Option<u64>) {
        let changed = match why {
            Some(w) => self.silent.insert(name.into(), w).is_none(),
            None => self.silent.remove(name).is_some(),
        };
        if changed {
            self.publish(self.effective());
        }
    }

    fn heard_from(&mut self, machine: &str, at: Instant) {
        match self.heard.get_mut(machine) {
            Some(t) => *t = (*t).max(at),
            None => {
                self.heard.insert(machine.into(), at);
            }
        }
    }

    fn link_changed(&self, machine: &str, was: bool, now: bool) {
        for t in self.terms.values() {
            if t.addr.machine.on() != Some(machine) {
                continue;
            }
            let mut st = t.st.lock().unwrap();
            match (was, now) {
                (true, false) => {
                    let maybe_lost = st.unconfirmed();
                    {
                        let sent = st.sent;
                        st.confirm(sent)
                    };
                    let _ = t.tx.try_send(Item::Out(Output::LinkLost { maybe_lost }));
                }
                (false, true) => {
                    {
                        let sent = st.sent;
                        st.confirm(sent)
                    };
                    let _ = t.tx.try_send(Item::Out(Output::LinkBack));
                }
                // Seen up again: without probes, what was typed so far is
                // taken to have got there.
                (true, true) if !self.probing => {
                    let sent = st.sent;
                    st.confirm(sent)
                }
                _ => {}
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
    /// `machine.list` polls made, for tests.
    pub polls: AtomicU64,
}

/// A connection that has said hello.
struct Session {
    reader: BufReader<Reader>,
    writer: Writer,
    handle: Handle,
    core: CoreInfo,
}

/// A machine's probe: the one in flight, and when it was sent.
#[derive(Default)]
struct Probe {
    rx: Option<Receiver<Reply>>,
    sent: Option<Instant>,
}

impl Core {
    pub fn new(opts: Options) -> Arc<Self> {
        let probing = opts.probe_timeout.is_some();
        Arc::new(Core {
            opts,
            state: Mutex::new(State { probing, ..State::default() }),
            closed: AtomicBool::new(false),
            shutdown: async_channel::bounded(1),
            kick: async_channel::bounded(1),
            changed: event_listener::Event::new(),
            polls: AtomicU64::new(0),
        })
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Ask for a poll soon (at most one per [`KICK_GAP`]).
    pub fn kick(&self) {
        let _ = self.kick.0.try_send(());
    }

    /// Dial, say hello, start the conn thread, read the machines. The first
    /// connect, before the client exists. A core that says hello and then
    /// doesn't answer `machine.list` within `ping_timeout` fails it with
    /// [`Error::HelloTimeout`]; the connection is closed when the caller
    /// drops the core ([`crate::Client::connect`]'s `Keep`).
    pub async fn start(self: &Arc<Self>) -> Result<(), Error> {
        let s = self.establish().await?;
        let epoch = self.install(s);
        match self.poll_within(epoch).await {
            Some(r) => r?,
            None => return Err(Error::HelloTimeout(self.opts.ping_timeout)),
        }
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
            s.shut();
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
                // The command's own report says more (its stderr).
                let closed = future::or(async { Some(handle.watch().closed().await) }, async {
                    async_io::Timer::after(Duration::from_millis(500)).await;
                    None
                })
                .await;
                return Err(match closed {
                    Some(c) if !c.stderr.is_empty() || c.code.is_some() => Error::Transport { message: c.to_string(), permanent: false },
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
        if f.channel == 0 {
            if f.kind != frame::DATA {
                return;
            }
            // Parsed before taking the lock: a reply can be megabytes.
            let Ok(mut v) = serde_json::from_slice::<Value>(&f.payload) else {
                return;
            };
            let Some(id) = v.get("id").and_then(Value::as_u64) else {
                return;
            };
            let reply = match v.get("error") {
                Some(e) => Err(RpcError::from_value(e)),
                None => Ok(v.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
            };
            let mut st = self.lock();
            let Some(p) = st.pending.remove(&id) else {
                return;
            };
            // Tests only: the reply is lost. The call stays pending (as if
            // it never came) until the connection goes.
            #[cfg(feature = "failpoints")]
            if let Some(f) = p.reply_fault {
                let live = st.live.as_ref().filter(|l| l.epoch == epoch).map(|l| l.handle.clone());
                st.pending.insert(id, Pending { reply_fault: None, ..p });
                if let (Fault::ChildDies, Some(h)) = (f, live) {
                    h.kill_for_test();
                }
                return;
            }
            // A forwarded call's reply came from the machine, unless it is
            // `unavailable` or `invalid_params` (the local core answering:
            // it rejects some bad params itself, before forwarding).
            if let Some(m) = &p.about
                && p.forwarded
                && !matches!(&reply, Err(e) if e.kind == "unavailable" || e.kind == "invalid_params")
            {
                st.heard_from(m, Instant::now());
            }
            if let (Ok(r), Some(hook)) = (&reply, p.hook) {
                hook(r, &mut st, epoch);
            }
            drop(st);
            let _ = p.tx.try_send(reply);
            return;
        }
        let route = {
            let mut st = self.lock();
            let route = match st.routes.get(&f.channel) {
                Some(Route::Term(t)) => Route::Term(t.clone()),
                Some(Route::Sub(s)) => Route::Sub(s.clone()),
                // A channel we've closed: its last bytes.
                None => return,
            };
            if let Route::Term(t) = &route
                && let Some(m) = t.addr.machine.on()
            {
                st.heard_from(m, Instant::now());
            }
            route
        };
        match (route, f.kind) {
            (Route::Term(t), frame::DATA) => {
                // Only a reason to poll now, never a state: a program can
                // print the same text.
                if t.saw_banner(&f.payload).is_some() {
                    self.kick();
                }
                let _ = t.tx.try_send(Item::Data { epoch, channel: f.channel, bytes: f.payload });
            }
            (Route::Term(t), frame::RESIZE) if f.payload.len() >= 4 => {
                let cols = u16::from_le_bytes([f.payload[0], f.payload[1]]);
                let rows = u16::from_le_bytes([f.payload[2], f.payload[3]]);
                let _ = t.tx.try_send(Item::Out(Output::Resize { cols, rows }));
            }
            (Route::Term(t), frame::CLOSE) => {
                let exit = serde_json::from_slice::<Value>(&f.payload).map(|v| Exit::from_value(&v)).unwrap_or_default();
                let mut st = self.lock();
                st.routes.remove(&f.channel);
                st.terms.remove(&t.key);
                drop(st);
                t.end(exit);
            }
            (Route::Sub(s), frame::DATA) => {
                let (now, about) = s.feed(epoch, f.channel, &f.payload);
                let mut st = self.lock();
                let at = Instant::now();
                for m in &about {
                    st.heard_from(m, at);
                }
                if now > 0 {
                    st.send(epoch, frame::credit(f.channel, now));
                }
            }
            (Route::Sub(s), frame::CLOSE) => {
                // hc ended it: the supervisor subscribes again.
                let mut st = self.lock();
                let mut ss = s.st.lock().unwrap();
                if ss.channel == Some(f.channel) && ss.epoch == epoch {
                    ss.channel = None;
                }
                drop(ss);
                st.routes.remove(&f.channel);
                drop(st);
                self.kick();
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

    /// Send a request; the reply comes on the returned channel. Also says
    /// whether hc called the machine `on` usable when it was sent.
    fn request(&self, method: &str, params: Value, hook: Option<Hook>, on: Option<&str>, probe: bool) -> Result<(Receiver<Reply>, bool), Error> {
        if self.is_closed() {
            return Err(Error::Closed);
        }
        let mut st = self.lock();
        let Some(epoch) = st.live_epoch() else {
            return Err(Error::NotConnected);
        };
        let usable = on.is_some_and(|m| st.hc_calls_usable(m));
        st.next_id += 1;
        let id = st.next_id;
        let (tx, rx) = async_channel::bounded(1);
        let forwarded = FORWARDED.contains(&method);
        let busy = forwarded && !probe && !WAITS.contains(&method);
        st.pending.insert(
            id,
            Pending {
                tx,
                hook,
                about: on.map(String::from),
                forwarded,
                busy,
                #[cfg(feature = "failpoints")]
                reply_fault: None,
            },
        );
        #[cfg(feature = "failpoints")]
        let (params, fault) = st.meet_send(method, params);
        #[cfg(feature = "failpoints")]
        if fault == Some(Fault::Lost) {
            return Ok((rx, usable));
        }
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if !st.send(epoch, frame::encode(0, frame::DATA, msg.to_string().as_bytes())) {
            st.pending.remove(&id);
            return Err(Error::NotConnected);
        }
        #[cfg(feature = "failpoints")]
        st.after_send(method, id, fault);
        Ok((rx, usable))
    }

    /// A call and its reply. `on`: the machine it's about, for errors.
    pub async fn call(&self, method: &str, params: Value, on: Option<&str>, hook: Option<Hook>) -> Result<Value, Error> {
        let started = Instant::now();
        let (rx, sent_usable) = self.request(method, params, hook, on, false)?;
        let reply = match rx.recv().await {
            Ok(r) => r,
            Err(_) if self.is_closed() => return Err(Error::Closed),
            Err(_) => return Err(Error::ConnectionLost),
        };
        if let Some(l) = &self.lock().live {
            l.handle.note_round_trip(started.elapsed());
        }
        reply.map_err(|e| {
            let e = Error::from_rpc(e, on, None, sent_usable);
            if let Error::MachineUnreachable { machine, why } | Error::LineLost { machine, why } = &e {
                self.lock().mark_unreachable(machine, why.as_deref().unwrap_or("unavailable"));
                self.kick();
            }
            e
        })
    }

    pub async fn poll_machines(&self, epoch: u64) -> Result<(), Error> {
        let v = self.call("machine.list", json!({}), None, None).await?;
        self.polls.fetch_add(1, Ordering::Relaxed);
        let fresh = machines_of(v.get("machines"), self.opts.min_version);
        let mut st = self.lock();
        if st.live_epoch() == Some(epoch) {
            st.apply_machines(fresh);
        }
        Ok(())
    }

    /// [`Core::poll_machines`], given `ping_timeout` to answer: `None` when
    /// it didn't (nothing changes on a timeout: it is a read).
    async fn poll_within(&self, epoch: u64) -> Option<Result<(), Error>> {
        let ping = self.opts.ping_timeout;
        future::or(async { Some(self.poll_machines(epoch).await) }, async {
            async_io::Timer::after(ping).await;
            None
        })
        .await
    }

    /// Wait until `until`, or less if closed or kicked. True when kicked.
    fn nap_until(&self, until: Instant, kickable: bool) -> bool {
        let d = until.saturating_duration_since(Instant::now());
        future::block_on(future::or(
            future::or(
                async {
                    async_io::Timer::after(d).await;
                    false
                },
                async {
                    if !kickable {
                        future::pending::<()>().await;
                    }
                    self.kick.1.recv().await.is_ok()
                },
            ),
            async {
                let _ = self.shutdown.1.recv().await;
                false
            },
        ))
    }

    fn sleep_unless_closed(&self, d: Duration) {
        self.nap_until(Instant::now() + d, false);
    }

    /// Until the next poll is due: `poll_interval` after the last one
    /// started, or sooner when kicked, but never sooner than [`KICK_GAP`]
    /// after it (unless the connection went).
    fn pace(&self, epoch: u64, last: Instant) {
        let due = last + self.opts.poll_interval;
        if !self.nap_until(due, true) || self.is_closed() || self.lock().live_epoch() != Some(epoch) {
            return;
        }
        self.nap_until((last + KICK_GAP).min(due), false);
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
            self.watch(epoch);
            if self.is_closed() {
                return;
            }
            let lasted = started.elapsed();
            let mut wait = backoff.next(Some(lasted));
            epoch = loop {
                self.sleep_unless_closed(wait);
                if self.is_closed() {
                    return;
                }
                match future::block_on(self.establish()) {
                    Ok(s) => {
                        // Tests only: a held reconnect waits here, its new
                        // child up and not yet installed. The guard is a
                        // temporary, dropped before the wait.
                        #[cfg(feature = "failpoints")]
                        let hold = self.lock().faults.hold.take();
                        #[cfg(feature = "failpoints")]
                        if let Some(h) = hold {
                            h.wait();
                        }
                        break self.install(s);
                    }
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

    /// While `epoch` is live: poll machines, probe them, subscribe and
    /// attach what's missing, and close the connection if the core stops
    /// answering.
    fn watch(&self, epoch: u64) {
        let handle = match &self.lock().live {
            Some(l) if l.epoch == epoch => l.handle.clone(),
            _ => return,
        };
        let mut probes: HashMap<String, Probe> = HashMap::new();
        loop {
            if self.is_closed() || self.lock().live_epoch() != Some(epoch) {
                break;
            }
            let started = Instant::now();
            match future::block_on(self.poll_within(epoch)) {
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
            self.probe(&mut probes);
            future::block_on(self.resubscribe_missing(epoch));
            future::block_on(self.reattach_missing(epoch));
            self.pace(epoch, started);
        }
        self.wait_lost(epoch);
    }

    fn wait_lost(&self, epoch: u64) {
        while !self.is_closed() && self.lock().live_epoch() == Some(epoch) {
            self.nap_until(Instant::now() + Duration::from_millis(50), true);
        }
    }

    /// One round of probes: a cheap call (`doc.get` of [`PROBE_DOC`]) to each
    /// machine hc calls connected, at most one in flight per machine and at
    /// most one per `poll_interval`. A machine whose probe is unanswered for
    /// `probe_timeout`, with nothing else heard from it meanwhile (see
    /// [`silent`] for a call of ours that is out), is shown [`Link::Silent`]
    /// until a probe answers. Never waits.
    fn probe(&self, probes: &mut HashMap<String, Probe>) {
        let Some(limit) = self.opts.probe_timeout else {
            return;
        };
        let now = Instant::now();
        let (connected, heard, busy) = {
            let st = self.lock();
            let connected: Vec<String> = st.reported.values().filter(|m| m.usable()).map(|m| m.name.clone()).collect();
            let heard: HashMap<String, Instant> = connected.iter().filter_map(|n| Some((n.clone(), *st.heard.get(n)?))).collect();
            // The machines with a call of ours out.
            let busy: HashSet<String> = st.pending.values().filter(|p| p.busy).filter_map(|p| p.about.clone()).collect();
            (connected, heard, busy)
        };
        // A line hc calls down (or a machine removed): hc reports it; a new
        // line starts with a fresh probe.
        probes.retain(|n, _| connected.contains(n));
        let mut verdicts: Vec<(String, Option<u64>)> = Vec::new();
        for name in &connected {
            let p = probes.entry(name.clone()).or_default();
            match p.rx.as_ref().map(Receiver::try_recv) {
                // `unavailable` is the local core answering for it (the
                // line is going): the poll says what's next.
                Some(Ok(Err(e))) if e.kind == "unavailable" => {
                    p.rx = None;
                    self.kick();
                }
                // Anything else came from the machine: it is there.
                Some(Ok(_)) => {
                    p.rx = None;
                    // Before the next probe moves the mark.
                    self.confirm_probed(name);
                    verdicts.push((name.clone(), None));
                }
                Some(Err(TryRecvError::Closed)) => p.rx = None,
                Some(Err(TryRecvError::Empty)) => {
                    let waited = p.sent.map_or(Duration::ZERO, |s| now - s);
                    let quiet = heard.get(name).map(|&h| now - h);
                    if silent(waited, quiet, busy.contains(name), limit, self.opts.busy_cap) {
                        verdicts.push((name.clone(), Some(waited.as_millis() as u64)));
                    }
                }
                None => {}
            }
            if p.rx.is_none() && p.sent.is_none_or(|s| now - s >= self.opts.poll_interval) {
                self.mark_probe(name);
                if let Ok((rx, _)) = self.request("doc.get", json!({"name": PROBE_DOC, "on": name}), None, Some(name), true) {
                    p.rx = Some(rx);
                    p.sent = Some(now);
                }
            }
        }
        let mut st = self.lock();
        for (name, why) in verdicts {
            match why {
                Some(w) => {
                    // Still silent: keep the first reason (its wording
                    // would otherwise change every round).
                    if !st.silent.contains_key(&name) {
                        st.set_silent(&name, Some(w));
                    }
                }
                None => {
                    st.heard_from(&name, now);
                    st.set_silent(&name, None);
                }
            }
        }
    }

    /// Before a probe goes: remember how much each of the machine's
    /// terminals has been sent, to confirm when it answers.
    fn mark_probe(&self, machine: &str) {
        let st = self.lock();
        for t in st.terms.values().filter(|t| t.addr.machine.on() == Some(machine)) {
            let mut s = t.st.lock().unwrap();
            s.probe_mark = s.sent;
        }
    }

    /// A probe answered: what was typed before it was sent got there (the
    /// line keeps order).
    fn confirm_probed(&self, machine: &str) {
        let st = self.lock();
        for t in st.terms.values().filter(|t| t.addr.machine.on() == Some(machine)) {
            let mut s = t.st.lock().unwrap();
            let mark = s.probe_mark;
            s.confirm(mark);
        }
    }

    /// After a reconnect: subscribe and attach again, at the sizes the
    /// terminals had.
    async fn restore(&self, epoch: u64) {
        // Timed, so a core that stopped answering can't hold the supervisor
        // here: `watch` then polls again and closes the connection.
        let _ = self.poll_within(epoch).await;
        self.resubscribe_missing(epoch).await;
        self.reattach_missing(epoch).await;
    }

    /// Subscribe again every subscription without a channel on `epoch`:
    /// after a reconnect, or when subscribing again failed or hc closed it.
    async fn resubscribe_missing(&self, epoch: u64) {
        let todo: Vec<Arc<SubShared>> = {
            let st = self.lock();
            st.subs
                .values()
                .filter(|s| {
                    let s = s.st.lock().unwrap();
                    s.channel.is_none() || s.epoch != epoch
                })
                .cloned()
                .collect()
        };
        for s in todo {
            let me = s.clone();
            let hook: Hook = Box::new(move |v, st, epoch| {
                me.started(v, st, epoch, Resync::Reconnected);
            });
            match self.call("events.subscribe", s.filter.params(), None, Some(hook)).await {
                Ok(_) => {}
                Err(Error::NotConnected | Error::ConnectionLost | Error::Closed) => return,
                // Its filter names a terminal or machine that is gone: it
                // can't work again.
                Err(e @ (Error::NotFound { .. } | Error::MachineUnknown { .. })) => {
                    s.push_own(Event::Failed { why: format!("subscribing again: {e}") });
                    s.close(&mut self.lock());
                }
                // Try again next round; say so once.
                Err(e) => {
                    let first = !std::mem::replace(&mut s.st.lock().unwrap().failing, true);
                    if first {
                        s.push_own(Event::Disconnected { why: format!("subscribing again: {e}") });
                    }
                }
            }
        }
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

    /// Counts for tests.
    pub fn stats(&self) -> crate::client::Stats {
        let st = self.lock();
        crate::client::Stats {
            pending: st.pending.len(),
            terminals: st.terms.len(),
            subscriptions: st.subs.len(),
            routes: st.routes.len(),
            polls: self.polls.load(Ordering::Relaxed),
        }
    }
}

/// The probe's verdict: its probe has waited `waited`, nothing came from
/// the machine for `quiet` (`None`: never), and `busy` if a call of ours to
/// it is out. Silent when the probe and the machine are quiet for `limit`,
/// unless a call out explains it, and that only while the machine is quiet
/// for less than `cap` ([`BUSY_CAP`]): counted from the last thing heard,
/// not from any call, so calls that come and go can't renew it.
fn silent(waited: Duration, quiet: Option<Duration>, busy: bool, limit: Duration, cap: Duration) -> bool {
    let explained = busy && quiet.is_some_and(|q| q < cap);
    waited >= limit && quiet.is_none_or(|q| q >= limit) && !explained
}

pub(crate) fn machines_of(v: Option<&Value>, min: Version) -> Vec<MachineInfo> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|m| MachineInfo::from_value(m, min)).collect()).unwrap_or_default()
}

/// The machine a call is about must be new enough.
pub(crate) fn check_machine(st: &State, m: &Machine, min: Version) -> Result<(), Error> {
    let Machine::Named(name) = m else {
        return Ok(());
    };
    match st.machines.get(name) {
        Some(mi) if mi.compat != crate::Compat::Ok => Err(Error::MachineTooOld { machine: name.clone(), version: mi.version.clone(), minimum: min }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, link: Link) -> MachineInfo {
        let v = json!({"name": name, "host": name, "id": name, "version": "0.1.23", "link": {"state": "connected"}, "target": "x"});
        MachineInfo { link, ..MachineInfo::from_value(&v, crate::MIN_VERSION).unwrap() }
    }

    #[test]
    fn a_call_out_holds_off_silence_up_to_the_cap() {
        let s = Duration::from_secs;
        let (limit, cap) = (s(5), BUSY_CAP);
        // Nothing out, nothing heard: silent once the probe waited 5 s.
        assert!(silent(s(6), None, false, limit, cap));
        assert!(silent(s(6), Some(s(6)), false, limit, cap));
        assert!(!silent(s(4), None, false, limit, cap));
        // Heard from lately: alive.
        assert!(!silent(s(6), Some(s(1)), false, limit, cap));
        // A big reply on its way: alive, up to the cap since last heard,
        // however young the call out is (R1-a: calls that come and go).
        assert!(!silent(s(19), Some(s(19)), true, limit, cap));
        assert!(silent(s(21), Some(s(21)), true, limit, cap));
        // Below hc's own 30 s call timeout.
        assert!(BUSY_CAP < s(30));
    }

    /// R2: a call sent while hc calls the machine connected, though the
    /// probe finds it silent, went there: an `unavailable` reply means it may
    /// have happened, whatever hc's wording.
    #[test]
    fn classified_by_hcs_own_view() {
        let mut st = State { probing: true, ..State::default() };
        st.apply_machines(vec![info("b", Link::Connected)]);
        st.set_silent("b", Some(5000));
        assert_eq!(st.machines["b"].link, Link::Silent { for_ms: 5000 });
        assert!(st.hc_calls_usable("b"));
        let e = Error::from_rpc(RpcError { kind: "unavailable".into(), message: "b is unreachable".into(), hint: None }, Some("b"), None, st.hc_calls_usable("b"));
        assert!(matches!(e, Error::LineLost { .. }), "{e:?}");
        // hc's own word that the line is down: refused before it went.
        st.apply_machines(vec![info("b", Link::Unreachable { since_ms: None, why: None })]);
        assert!(!st.hc_calls_usable("b"));
    }

    /// N-a: the same through a real call. hc forwards a write to a machine
    /// it calls connected even while the probe shows it silent, then answers
    /// `unavailable` after its own 30 s, worded without "during the call".
    /// That must say "may have happened": it was seen applied after a thaw.
    #[test]
    fn a_call_to_a_silent_machine_may_have_happened() {
        use battleground_transport::{Target, Transports};
        // A connection nothing reads: the client's frames go to `out`.
        let conn = Transports::new().connect(&Target::new("t", "cat")).unwrap();
        let core = Core::new(Options::with_dialer(Arc::new(|| Err(battleground_transport::Error::Config("unused".into())))));
        let (out, sent) = async_channel::unbounded();
        {
            let mut st = core.lock();
            st.live = Some(Live { epoch: 1, out, handle: conn.handle.clone() });
            st.apply_machines(vec![info("b", Link::Connected)]);
            st.set_silent("b", Some(5000));
            assert!(!st.machines["b"].usable());
        }
        let mut call = Box::pin(core.call("doc.set", json!({"name": "bg-x", "on": "b"}), Some("b"), None));
        assert!(future::block_on(future::poll_once(&mut call)).is_none());
        assert!(sent.try_recv().is_ok(), "the call went");
        let id = core.lock().pending.keys().copied().next().unwrap();
        let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "b didn't answer within 30 s", "data": {"kind": "unavailable"}}});
        core.dispatch(1, frame::Frame { channel: 0, kind: frame::DATA, payload: reply.to_string().into_bytes() });
        let e = future::block_on(call).unwrap_err();
        assert!(matches!(e, Error::LineLost { ref machine, .. } if machine == "b"), "{e:?}");
        assert!(e.may_have_happened());
        conn.handle.close();
    }
}

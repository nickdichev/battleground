//! The public client: calls, attaches and subscriptions over one connection.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use battleground_transport::{Backoff, Connection, Info, Target, Transports};
use serde_json::{Value, json};

use crate::conn::{self, Core, Hook};
use crate::sub::SubShared;
use crate::terminal::TermShared;
use crate::{
    Addr, AttachOptions, CoreInfo, Doc, Ensured, Error, ExecOutput, Filter, Listing, Machine, MachineInfo, PUT_MAX, Parent, Put, Reach, Resync, RpcError, Screen, Spec,
    Subscription, Terminal, TerminalInfo, Version,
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
    /// A connected machine that hasn't answered a probe for this long, and
    /// sent nothing else meanwhile, is shown [`crate::Link::Silent`] until
    /// it answers (`None`: no probes). This bounds how long a silent line
    /// (a frozen network, a sleeping laptop, a `--via` command without
    /// keepalive) goes unnoticed: about this plus `poll_interval`, or up to
    /// 20 s after the machine was last heard while a call of this client's
    /// to it is out. Default 5 s; see the crate docs for why.
    pub probe_timeout: Option<Duration>,
    /// How long a call out holds the probe's verdict off, counted from the
    /// last thing heard from the machine. For this crate's tests; not API.
    #[doc(hidden)]
    pub busy_cap: Duration,
    /// Machines (and the local core) older than this are refused.
    pub min_version: Version,
    pub backoff: Backoff,
}

impl Options {
    /// A `crates/transport` target: this machine's core, or a command in
    /// place of `hc connect` (the tests' isolated cores). Battleground uses
    /// [`Options::local`]: one connection to this machine's core, which
    /// reaches the others (`docs/design/transport.md`).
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
            probe_timeout: Some(Duration::from_secs(5)),
            busy_cap: conn::BUSY_CAP,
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

/// Runs its closure when dropped, unless disarmed: what a cancelled future
/// leaves to undo.
struct Undo<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Undo<F> {
    fn new(f: F) -> Self {
        Undo(Some(f))
    }

    fn disarm(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for Undo<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

/// Counts of what the client holds, for this crate's tests. Not API: public
/// only because integration tests can't see `cfg(test)` items; it may change
/// or go at any time.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// Calls sent and not answered.
    pub pending: usize,
    pub terminals: usize,
    pub subscriptions: usize,
    /// hc channels routed to a terminal or subscription.
    pub routes: usize,
    /// `machine.list` polls so far.
    pub polls: u64,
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

    /// For this crate's tests; not API (see [`Stats`]).
    #[doc(hidden)]
    pub fn stats(&self) -> Stats {
        self.core.stats()
    }

    /// Tests only (the `failpoints` feature, plan item 5.10): the next
    /// `times` calls of `method` meet `fault` at `at` (see [`crate::fail`]).
    /// Arming the same method and point again replaces it.
    #[cfg(feature = "failpoints")]
    pub fn arm(&self, method: &str, at: crate::fail::Point, fault: crate::fail::Fault, times: usize) {
        // Checked before the lock: a panic under it would poison the client.
        assert!(fault.fits(at), "{fault:?} is not a fault at {at:?}");
        self.core.lock().faults.arm(method, at, fault, times);
    }

    /// Tests only (the `failpoints` feature): the client's next reconnect
    /// stops after its new `hc connect` child has said hello and before it
    /// becomes the live connection, until the returned [`crate::fail::Held`]
    /// is released or dropped. The first connect ([`Client::connect`]) is not
    /// a reconnect.
    #[cfg(feature = "failpoints")]
    pub fn hold_next_install(&self) -> crate::fail::Held {
        let (hold, held) = crate::fail::Hold::new();
        self.core.lock().faults.hold = Some(hold);
        held
    }

    /// Tests only (the `failpoints` feature): no more faults.
    #[cfg(feature = "failpoints")]
    pub fn disarm(&self) {
        self.core.lock().faults.disarm();
    }

    /// Tests only (the `failpoints` feature): how many faults calls have
    /// met, so a test knows its point was reached.
    #[cfg(feature = "failpoints")]
    pub fn faults_met(&self) -> usize {
        self.core.lock().faults.fired
    }

    async fn call(&self, method: &str, params: Value, on: Option<&str>) -> Result<Value, Error> {
        self.core.call(method, params, on, None).await
    }

    /// Any hc method this client doesn't wrap (`terminal.wait`,
    /// `terminal.keys`, `terminal.interrupt`, `file.*`, `machine.rm`,
    /// `server.status`, …), with hc's own params (`on` and `terminal`
    /// included; see `hc schema`). `about` is the machine the call concerns,
    /// so the too-old check and typed errors ([`Error::MachineUnreachable`],
    /// [`Error::LineLost`], …) work as for the wrapped calls; other error
    /// kinds come as [`Error::Rpc`]. `about` must be the machine the params
    /// name (`on`, or the machine in `terminal`; neither: [`Machine::Local`]),
    /// or the call is refused (`invalid_params`) before it goes. Not for
    /// `hello`, `terminal.attach` or `events.subscribe`, whose channels need
    /// [`Self::attach`] and [`Self::subscribe`].
    ///
    /// hc answers some methods itself, whatever `on` says: `server.*`,
    /// `machine.*`, `templates.list`, `rpc.discover`, an unknown method
    /// (`unknown_method`), and `terminal.list` (from its own view of each
    /// machine). `server.status` "on b" is the local core's status, not
    /// b's. Such a reply says nothing about the machine, so it isn't heard
    /// from it (see the crate docs, "A silent line"); only the methods hc
    /// forwards are (`doc.*`, `file.*`, `machine.exec`, `terminal.run`, and
    /// the `terminal.*` calls on one of its terminals), and not even those
    /// when the local core rejects the call itself with `invalid_params`
    /// (a `terminal.*` call with no string `terminal`, a `terminal.put`
    /// whose `data` isn't base64): that reply never reached the machine.
    pub async fn call_raw(&self, method: &str, params: Value, about: &Machine) -> Result<Value, Error> {
        let refuse = |message: String, hint: &str| Err(Error::Rpc(RpcError { kind: "invalid_params".into(), message, hint: Some(hint.into()) }));
        if matches!(method, "hello" | "terminal.attach" | "events.subscribe") {
            return refuse(format!("{method} needs the client's own call"), "use Client::attach or Client::subscribe");
        }
        let on = params.get("on").and_then(Value::as_str).map(|m| Machine::from_field(Some(m)));
        let of_terminal = params.get("terminal").and_then(Value::as_str).and_then(Addr::parse).map(|a| a.machine);
        let mut named: Vec<Machine> = [on, of_terminal].into_iter().flatten().collect();
        if named.is_empty() {
            named.push(Machine::Local);
        }
        for named in named {
            if named != *about {
                return refuse(format!("the call is about {about}, but its params name {named}"), "pass the machine the params name as `about`");
            }
        }
        self.check(about)?;
        self.core.call(method, params, about.on(), None).await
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

    /// Start a terminal (`terminal.run`), here or on `spec.machine`, with
    /// the parent [`Spec::parent`] names (none by default).
    pub async fn create(&self, spec: &Spec) -> Result<TerminalInfo, Error> {
        self.check(&spec.machine)?;
        let mut p = json!({"argv": spec.argv, "env": spec.env, "labels": spec.labels, "keep": spec.keep});
        match &spec.parent {
            Parent::None => p["no_parent"] = true.into(),
            Parent::Caller(a) => p["caller"] = a.to_string().into(),
            // hc resolves `parent` on the machine the terminal runs on.
            Parent::Of(a) if a.machine == spec.machine => p["parent"] = a.id.clone().into(),
            Parent::Of(a) => p["parent"] = a.to_string().into(),
        }
        if spec.outlive_parent {
            p["outlive_parent"] = true.into();
        }
        if spec.no_notify {
            p["no_notify"] = true.into();
        }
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
        self.send_text_if(addr, text, force, None).await
    }

    /// [`Self::send_text`], typed only if the program's own status (OSC
    /// 7501) is exactly `if_status` (`idle` or `working`) when hc types,
    /// after its wait for quiet: a program that turned to something else
    /// meanwhile (a dialog) gets nothing, and the call fails with hc's
    /// `status_mismatch` ([`Error::is_status_mismatch`]).
    pub async fn send_text_if(&self, addr: &Addr, text: &str, force: bool, if_status: Option<&str>) -> Result<(), Error> {
        self.check(&addr.machine)?;
        let mut p = json!({"text": text, "force": force});
        if let Some(s) = if_status {
            p["if"] = s.into();
        }
        self.terminal_call("terminal.send", addr, p).await.map(drop)
    }

    /// Attach at `cols`x`rows`: the stream starts with hc's first paint (the
    /// screen as it is), then live output. The size is kept and used again
    /// after a reconnect. This viewer's size becomes the terminal's; to type
    /// into a terminal without resizing it, attach at its own size (from
    /// [`Self::get`]) or use `terminal.send`/`terminal.keys`
    /// ([`Self::send_text`], [`Self::call_raw`]).
    ///
    /// Dropping the future before it finishes (a view closed mid-attach)
    /// leaves nothing behind: hc's stream is closed when its reply comes.
    pub async fn attach(&self, addr: &Addr, cols: u16, rows: u16) -> Result<Terminal, Error> {
        self.attach_with(addr, cols, rows, AttachOptions::default()).await
    }

    /// [`Self::attach`] with options: watch only, scrollback first.
    pub async fn attach_with(&self, addr: &Addr, cols: u16, rows: u16, opts: AttachOptions) -> Result<Terminal, Error> {
        self.check(&addr.machine)?;
        let shared = {
            let mut st = self.core.lock();
            let key = st.key();
            TermShared::new(key, addr.clone(), (cols, rows), opts)
        };
        let cancel = Undo::new(|| shared.detach(&mut self.core.lock()));
        let info = shared.attach(&self.core, false).await?;
        cancel.disarm();
        Ok(Terminal { shared, core: self.core.clone(), info, _client: self.keep.clone() })
    }

    // ----- documents -----

    /// A document and its version (zero when never written), here or on a
    /// machine. At most 1 MiB.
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
    /// hc refuses a value over 1 MiB. Subscribers, this client's included,
    /// get an [`crate::Event::Doc`] for the write.
    ///
    /// **When the outcome is unknown** ([`Error::may_have_happened`]: the
    /// local connection ([`Error::ConnectionLost`]) or the machine's line
    /// ([`Error::LineLost`]) went while the write was out), don't assume
    /// either way. Once the line is back ([`crate::Event::Machine`]
    /// connected, or a [`crate::Event::Resync`]), read it again: at
    /// `version + 1` with your value, it went in; still at `version`, it
    /// didn't (write again); anything else, someone else wrote it (merge as
    /// for a conflict). [`Error::MachineUnreachable`] means it was refused
    /// before it went: it did not happen. hc 0.1.23 never answers a value
    /// nested about 200 deep (it drops the call; the connection stays up),
    /// so put a timeout around this call, as `crates/state` does.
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

    /// Hear about changes. The first event is a [`crate::Event::Resync`] with
    /// [`Resync::Start`] and the snapshot; subscriptions are made again
    /// after a reconnect. See [`crate::Event`] for what can arrive.
    ///
    /// Dropping the future before it finishes leaves nothing behind.
    pub async fn subscribe(&self, filter: Filter) -> Result<Subscription, Error> {
        let shared = {
            let mut st = self.core.lock();
            let key = st.key();
            SubShared::new(key, filter)
        };
        let cancel = Undo::new(|| shared.close(&mut self.core.lock()));
        let me = shared.clone();
        let hook: Hook = Box::new(move |v, st, epoch| {
            me.started(v, st, epoch, Resync::Start);
        });
        self.core.call("events.subscribe", shared.filter.params(), None, Some(hook)).await?;
        cancel.disarm();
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

    /// Run a program on a machine without a terminal (`machine.exec` with
    /// `argv`, run as given: no shell, so a script that needs one passes
    /// `["sh", "-c", script]` and works whatever that machine's login shell
    /// is): its exit code and exactly what it wrote. Everything it started
    /// ends at `timeout_s`; a nonzero exit or a timeout is a result.
    pub async fn exec(&self, machine: &Machine, argv: &[&str], timeout_s: u64) -> Result<ExecOutput, Error> {
        use base64::Engine as _;
        self.check(machine)?;
        let mut p = json!({"argv": argv, "timeout": timeout_s});
        if let Some(on) = machine.on() {
            p["on"] = on.into();
        }
        let v = self.call("machine.exec", p, machine.on()).await?;
        let bytes = |k: &str| {
            base64::engine::general_purpose::STANDARD
                .decode(v.get(k).and_then(Value::as_str).unwrap_or(""))
                .map_err(|e| Error::Protocol(format!("machine.exec: {k} isn't base64: {e}")))
        };
        Ok(ExecOutput {
            code: v.get("code").and_then(Value::as_i64),
            stdout: bytes("stdout")?,
            stderr: bytes("stderr")?,
            timed_out: v.get("timed_out").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Write `data` to a file beside a live terminal, on its machine
    /// (`terminal.put`): for its program to read, a pasted image say. It
    /// lands in a folder of its own that goes with the terminal, under
    /// `name` (hc adds a suffix when that is taken: it never replaces a
    /// file), and nothing is typed. At most [`PUT_MAX`] bytes; more is
    /// refused here and nothing is sent. After an error that
    /// [`Error::may_have_happened`], the file may be there: putting again is
    /// safe and may leave a second copy.
    pub async fn put(&self, addr: &Addr, name: &str, data: &[u8]) -> Result<Put, Error> {
        use base64::Engine as _;
        self.check(&addr.machine)?;
        if data.len() > PUT_MAX {
            return Err(Error::Rpc(RpcError { kind: "invalid_params".into(), message: format!("terminal.put: {} bytes is over the {PUT_MAX} allowed", data.len()), hint: None }));
        }
        let data = base64::engine::general_purpose::STANDARD.encode(data);
        let v = self.terminal_call("terminal.put", addr, json!({"name": name, "data": data})).await?;
        let path = v.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()).ok_or_else(|| Error::Protocol("terminal.put: no path".into()))?;
        Ok(Put { path: path.into(), bytes: v.get("bytes").and_then(Value::as_u64).unwrap_or(0) })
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
            Err(Error::Rpc(e)) if e.kind == "already_added" => {
                return Err(Error::AlreadyAdded { machine: name.into(), message: e.message });
            }
            Err(e) => return Err(e),
        };
        let listed = self.machines().await?.into_iter().find(|m| m.name == name);
        match (added, listed) {
            (Some(_), Some(m)) => Ok(Ensured::Added(m)),
            (None, Some(m)) => Ok(Ensured::Existing(m)),
            (Some(v), None) => MachineInfo::from_value(&v, self.core.opts.min_version).map(Ensured::Added).ok_or_else(|| Error::Protocol("machine.add: no machine".into())),
            (None, None) => Err(Error::MachineUnknown { machine: name.into(), hint: None }),
        }
    }
}

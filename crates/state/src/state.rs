//! The typed API: [`State`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use battleground_harness::{self as harness, State as HState, Status as HStatus};
use battleground_hcclient::{self as hc, Addr, Client, Link, Machine, TerminalInfo};
use serde_json::{Map, Value, json};

use crate::attention::{self, Attention, Facts, Shown, Until, World};
use crate::canvas::{self, Canvas, CardView, RegionView, Snapshot};
use crate::doc::{self, Kind, Rect};
use crate::engine::{Cached, Inner, Shared, now_ms, within};
use crate::keys::{self, CardRef, Cores, NodeRef, RegionKey};
use crate::labels::{self, Decl, Declaration, Hook, Restore};
use crate::ops::{self, CardChange, Created, RegionChange};
use crate::relay;
use crate::syncstore::{self, SyncCopy};
use crate::{Error, resume};

/// A listing that took this long waited for a machine (hc answers at once
/// when every machine did, and waits ~3 s for one that doesn't).
const UNLISTED_AFTER: Duration = Duration::from_millis(2500);

/// A machine whose forwarded call takes this long made a slow listing so.
const SLOW_PROBE: Duration = Duration::from_secs(2);

/// Every future in `fs`, polled together; their outputs in order.
pub(crate) async fn join_all<F: std::future::Future + Unpin>(mut fs: Vec<F>) -> Vec<F::Output> {
    let mut out: Vec<Option<F::Output>> = fs.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut pending = false;
        for (f, o) in fs.iter_mut().zip(out.iter_mut()) {
            if o.is_none() {
                match std::pin::Pin::new(f).poll(cx) {
                    std::task::Poll::Ready(v) => *o = Some(v),
                    std::task::Poll::Pending => pending = true,
                }
            }
        }
        if pending { std::task::Poll::Pending } else { std::task::Poll::Ready(()) }
    })
    .await;
    out.into_iter().flatten().collect()
}

/// Timings. Defaults: a 10 s call timeout, a 5 s conflict budget, 30 s
/// before a write whose outcome stays unknown is given up (`bgr`: 10 s),
/// 60 s of `grace`.
#[derive(Clone, Debug)]
pub struct Options {
    /// Every document call, plus a second per 64 KiB written.
    pub call_timeout: Duration,
    /// Retrying version conflicts, then [`Error::Busy`].
    pub conflict_budget: Duration,
    /// Waiting for the line after a write that may have happened, then
    /// [`Error::MayNotHaveBeenSaved`] (or [`Change::WriteFailed`]).
    pub pending_expiry: Duration,
    /// How long a starting child or a child's end holds its parent.
    pub grace: Duration,
    /// Nudges and resizes are written once quiet this long.
    pub debounce: Duration,
    /// Test hook: refuse every document write after this many
    /// ([`Error::Halted`]), as if the process had died there.
    #[doc(hidden)]
    pub halt_after_writes: Option<usize>,
    /// Test hook: treat the replies to this many successful document
    /// writes as lost (the write went in; the outcome looks unknown).
    #[doc(hidden)]
    pub lose_replies: usize,
    /// Test hook: drop this many document writes before they are sent,
    /// and call their outcome unknown (as if the line went first).
    #[doc(hidden)]
    pub drop_writes: usize,
    /// Run the relay beside the watch loop (`relay.rs`, described in
    /// docs/architecture/state-layer.md): merge every machine's copy of
    /// `bg-sync` and write back what each lacks. Only the app sets it, and
    /// only [`State::watch`] reads it (`bgr` never relays).
    pub relay: bool,
    /// Test hook: the relay, once it has merged and before it writes back,
    /// creates `<path>.at` and waits while `path` exists (at most 60 s),
    /// so a test can race it.
    #[doc(hidden)]
    pub relay_hold: Option<PathBuf>,
    /// Test hook: the relay's clock (ms since 1970), instead of the
    /// system's, for its "away more than 7 days" (`trim.rs`).
    #[doc(hidden)]
    pub relay_clock: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            call_timeout: Duration::from_secs(10),
            conflict_budget: Duration::from_secs(5),
            pending_expiry: Duration::from_secs(30),
            grace: Duration::from_secs(60),
            debounce: Duration::from_millis(300),
            halt_after_writes: None,
            lose_replies: 0,
            drop_writes: 0,
            relay: false,
            relay_hold: None,
            relay_clock: None,
        }
    }
}

/// A change a `watch` client tells.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A machine's index changed (regions made or deleted).
    Regions {
        machine: Machine,
    },
    Region {
        key: RegionKey,
    },
    Cards {
        machine: Machine,
    },
    /// A new message (not on start or resync).
    Mail {
        to: Addr,
        from: Option<Addr>,
        n: u64,
    },
    Mailbox {
        terminal: Addr,
        unread: u32,
    },
    /// Only when the computed value changes.
    Attention {
        terminal: Addr,
        attention: Attention,
    },
    ResumeOffered {
        terminal: Addr,
    },
    /// An offer went: claimed (here or by another client), or the terminal
    /// isn't a bare shell any more, or is gone. The button goes.
    ResumeWithdrawn {
        terminal: Addr,
    },
    Restored {
        terminal: Addr,
        result: Result<(), Error>,
    },
    Terminal {
        addr: Addr,
        change: hc::Change,
    },
    /// `None`: removed.
    Machine {
        name: String,
        link: Option<Link>,
    },
    /// A queued write (layout, cleanup) refused, out of budget, or expired.
    WriteFailed {
        what: String,
        error: Error,
    },
    /// Everything was read again: redraw from [`State::canvas`].
    Resynced,
    /// The client gave up (see `hcclient::Event::Failed`); nothing follows.
    Failed {
        why: String,
    },
    /// The watch thread (`bg-state-watch`) ended by itself: it panicked
    /// (`why` starts "panicked: "), or hc's event stream closed without a
    /// `Failed`. Nothing follows, and nothing keeps this `State` current
    /// any more, but it still works: its lock recovers from a panic, and
    /// writes go straight to hc (they fail, as usual, if hc is gone). Not
    /// sent when the last handle was dropped, nor after [`Change::Failed`].
    Ended {
        why: String,
    },
    /// This computer's `bg-view` changed (its value): `bgr open` asks the
    /// app to show a node there (`"open": {"node", "ms"}`).
    View {
        value: serde_json::Value,
    },
}

/// A `watch` client's changes.
pub struct Events {
    pub(crate) rx: async_channel::Receiver<Change>,
}

impl Events {
    pub async fn recv(&self) -> Option<Change> {
        self.rx.recv().await.ok()
    }

    pub fn try_recv(&self) -> Option<Change> {
        self.rx.try_recv().ok()
    }
}

/// A queued layout change; positions absolute.
#[derive(Clone, Debug, PartialEq)]
pub enum LayoutChange {
    Pos {
        x: f64,
        y: f64,
    },
    Size {
        cols: u16,
        rows: u16,
    },
    Min(bool),
    MinWorkers(bool),
    LockWorkers(bool),
    /// Text size in points; `None` takes it out (the viewer's own size).
    Font(Option<f64>),
    /// A source widget's frame, in world units.
    Extent {
        w: f64,
        h: f64,
    },
    /// A source widget's filter; `None` (or empty) takes it out.
    Filter(Option<String>),
    /// Pin an item of a source widget (by its path) at an offset from the
    /// widget's corner; `None` takes its pin out. Several may be queued for
    /// one widget and are written together.
    ItemAt {
        path: String,
        at: Option<(f64, f64)>,
    },
    /// Take out every pin of a source widget.
    ItemsCleared,
}

impl LayoutChange {
    /// Whether it edits `items` (applied by `ops::node_items`, in order).
    fn is_item(&self) -> bool {
        matches!(self, LayoutChange::ItemAt { .. } | LayoutChange::ItemsCleared)
    }

    /// Whether queueing `self` makes the earlier `old` pointless: the same
    /// kind of change, or for pins the same path (a clear replaces all pins).
    fn replaces(&self, old: &LayoutChange) -> bool {
        match (self, old) {
            (LayoutChange::ItemAt { path: a, .. }, LayoutChange::ItemAt { path: b, .. }) => a == b,
            (LayoutChange::ItemsCleared, o) => o.is_item(),
            (a, b) if a.is_item() || b.is_item() => false,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }
}

/// A region to make.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct NewRegion {
    pub name: String,
    /// `#rrggbb`.
    pub color: Option<String>,
    pub rect: (f64, f64, f64, f64),
    pub meta: BTreeMap<String, String>,
    /// The creating terminal (on the region's machine); `None`: the user.
    pub by: Option<String>,
    /// Retried with the same id and token after an unknown outcome
    /// (`bgr`); `None`: fresh ones.
    pub id: Option<String>,
    pub token: Option<String>,
}

/// A card to add.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct NewCard {
    pub text: String,
    /// `red`, `yellow`, `green` or `blue`.
    pub color: String,
    /// The terminal that wrote it (on the same core).
    pub author: Option<String>,
    pub size: Option<(f64, f64)>,
    /// Pinned to this terminal (on the same core), at this offset.
    pub pin: Option<(String, f64, f64)>,
    /// Or placed in a region (absolute point; `None`: automatic).
    pub region: Option<(RegionKey, Option<(f64, f64)>)>,
    /// A retry's token; `None`: a fresh one.
    pub token: Option<String>,
}

/// Who mail goes to, on the machine it is sent on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// One terminal (`t7`).
    Terminal(String),
    /// One terminal, already resolved to its id, that the sender wrote as a
    /// name: delivered by id, recorded as the name (`(to w)` for the reader).
    Named {
        id: String,
        name: String,
    },
    /// By `bg.name`.
    Name(String),
    Role(String),
    Tag(String),
    /// Everyone but the sender.
    All,
}

impl std::str::FromStr for Address {
    type Err = String;
    /// `t7`, `worker-3`, `role:orchestrator`, `tag:beads`, `all`.
    fn from_str(s: &str) -> Result<Self, String> {
        Ok(match s {
            "" => return Err("empty address".into()),
            "all" | "*" => Address::All,
            s if s.starts_with("role:") => Address::Role(s[5..].into()),
            s if s.starts_with("tag:") => Address::Tag(s[4..].into()),
            s if hc::id_shaped(s) => Address::Terminal(s.into()),
            s => Address::Name(s.into()),
        })
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Address::Terminal(t) | Address::Name(t) | Address::Named { name: t, .. } => f.write_str(t),
            Address::Role(r) => write!(f, "role:{r}"),
            Address::Tag(t) => write!(f, "tag:{t}"),
            Address::All => f.write_str("all"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Delivery {
    /// The mailbox, plus a typed nudge unless hooks report it working.
    #[default]
    Auto,
    Inbox,
    /// Typed in whole (where its harness takes typed mail).
    Inject,
}

impl Delivery {
    fn as_str(self) -> &'static str {
        match self {
            Delivery::Auto => "auto",
            Delivery::Inbox => "inbox",
            Delivery::Inject => "inject",
        }
    }
}

/// One recipient of a send.
#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    pub to: Addr,
    /// The message's number in that mailbox.
    pub result: Result<u64, Error>,
    /// The whole message was typed in (`Delivery::Inject`, taken by hc):
    /// it is marked read. Otherwise it waits in the inbox for `bgr mail
    /// read` or the recipient's next hook (not typed into a blocked or
    /// never-quiet program, nor into a plain one).
    pub typed: bool,
    /// A nudge saying to read it was typed (`Delivery::Auto`).
    pub nudged: bool,
    /// Its harness has neither hooks nor a nudge (a plain shell, or a
    /// program Battleground has no harness for): nothing will tell it of
    /// the mail, which waits until it runs `bgr mail read`; the same for
    /// every `Delivery`. Also an agent that is only the foreground program
    /// of a shell (no hooks) whenever the fixed nudge was not typed: it was
    /// not an idle interactive agent by herdr-core's status, or the mail
    /// was `--via inject` or `inbox`.
    pub inbox_only: bool,
}

/// One message.
#[derive(Clone, Debug, PartialEq)]
pub struct Mail {
    pub to: Addr,
    pub n: u64,
    pub id: String,
    pub from: Option<Addr>,
    pub from_name: String,
    pub address: String,
    pub body: String,
    pub sent_ms: u64,
    pub delivery: String,
    pub read: bool,
}

/// What `read_mail` returns: the messages, also when marking them read
/// failed (`marked`), so they are handed over at least once.
#[derive(Clone, Debug, PartialEq)]
pub struct MailRead {
    pub mail: Vec<Mail>,
    pub marked: Result<(), Error>,
}

/// Battleground's state on herdr-core. Cheap to clone.
#[derive(Clone)]
pub struct State {
    pub(crate) inner: Arc<Inner>,
    _alive: Arc<Alive>,
}

/// Stops the watch loop when the last handle goes.
struct Alive(Arc<Inner>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::SeqCst);
    }
}

/// Untrusted text (names, labels, messages) without control characters
/// and invisible format characters ([`invisible`]), for printing to a
/// terminal (`bgr`).
pub fn clean(s: &str) -> String {
    s.chars().filter(|&c| !c.is_control() && !invisible(c)).collect()
}

/// Characters that change how text around them shows without showing
/// themselves: bidirectional overrides and isolates (U+202A-202E,
/// U+2066-2069, U+061C), zero-width ones and marks (U+200B-200F, U+FEFF),
/// and the line and paragraph separators (U+2028, U+2029). Untrusted text
/// can use them to look like something else ("evil" shown as "live").
pub fn invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{061C}' | '\u{FEFF}' | '\u{2028}' | '\u{2029}')
}

/// How mail may reach a terminal (plan 3.2; the owner's rule for an agent
/// that is only a foreground program: "type only a fixed nudge, only at an
/// idle interactive Claude").
#[derive(Clone, Copy)]
pub(crate) struct MailWay {
    pub(crate) harness: &'static dyn harness::Harness,
    pub(crate) policy: harness::MailPolicy,
    /// The agent is only the foreground program of another root command (a
    /// Claude typed into a shell node): only [`harness::Harness::fixed_nudge_text`]
    /// may be typed, and `policy.nudge` says whether it may be now.
    pub(crate) foreground: bool,
}

/// [`MailWay`] for `t`, from its record alone (pure).
/// - Root command an agent (`bgr spawn`): that harness's policy, as before
///   3.2, whatever runs in the foreground.
/// - Else an agent in the foreground (by `argv[0]` or process name): no
///   hooks, no inject, and the nudge only while herdr-core's own status
///   says that agent (`app`, [`harness::Harness::status_app`]) is `idle`.
///   A `claude -p` or `claude mcp list` has no such status (it does not
///   read the tty, and a line typed into it would wait for the shell).
/// - Else the root's (generic: inbox only).
pub(crate) fn mail_way(t: &TerminalInfo) -> MailWay {
    let root = harness::for_argv(&t.argv);
    if root.name() != harness::Harness::name(&harness::GENERIC) {
        return MailWay { harness: root, policy: root.mail(), foreground: false };
    }
    let Some(h) = t.foreground.as_ref().and_then(|f| harness::for_foreground_program(&f.name, &f.argv)) else {
        return MailWay { harness: root, policy: root.mail(), foreground: false };
    };
    // `done` (a turn ended and nobody has looked yet) is as ready as `idle`,
    // but hc's `send --if` takes only idle or working, so it is sent with
    // no `if` (see `foreground_send_if`). Interim until hc accepts `done`.
    let ready = t.status.as_ref().is_some_and(|s| (s.state == "idle" || s.state == "done") && h.status_app().is_some_and(|app| s.app == app));
    MailWay { harness: h, policy: harness::MailPolicy { inject: false, nudge: ready, hooks: false }, foreground: true }
}

/// A mail body as typed into a program: without control characters but
/// newline and tab (escape sequences, `^C`, carriage returns, a paste's
/// start or end), so it can only arrive as text; nor [`invisible`] ones.
pub(crate) fn typed(s: &str) -> String {
    s.chars().filter(|&c| (!c.is_control() || c == '\n' || c == '\t') && !invisible(c)).collect()
}

/// A terminal's name for labels and mail: `bg.name`, else its program.
/// The program's own status (OSC 7501) when hc is to be asked to still
/// see it when it types (`terminal.send`'s `if`): `idle` only. hc itself
/// refuses a status that says blocked, and types into a `working`
/// program once it is quiet or hc's wait for that ends (Claude queues it),
/// as a Claude without our hooks needs: with `if: working`, a turn that
/// ends in that wait would get nothing, for good. One whose hooks run
/// isn't typed into while it works ([`attention::hook_live`]).
pub fn typing_if(t: &TerminalInfo) -> Option<&'static str> {
    (t.status.as_ref()?.state == "idle").then_some("idle")
}

/// For a foreground Claude's fixed nudge: what to pass as hc's `if`, read
/// from the record just fetched. `Some(Some("idle"))`: idle, hc checks it
/// when it sends. `Some(None)`: hc's status is `done` and hc's `if` cannot
/// say so, so the line goes with no `if`: after our read only hc's refusal
/// of a blocked program guards it (we never pass `force`; scan 31 has the
/// window). `None`: working, blocked or anything else: do
/// not type. Interim until herdr-core's `if` accepts `done`.
pub(crate) fn foreground_send_if(t: &TerminalInfo) -> Option<Option<&'static str>> {
    match t.status.as_ref()?.state.as_str() {
        "idle" => Some(Some("idle")),
        "done" => Some(None),
        _ => None,
    }
}

/// Test hook (`BGR_TEST_HOLD=FILE`, for `crates/cli/tests/cli.rs`):
/// before `send_mail` reads a recipient again to type into it, say so
/// (`FILE.at`) and wait while FILE exists (at most 60 s), so a test can
/// change the recipient in between. Only in debug builds: a release build
/// ignores the variable.
async fn test_hold() {
    #[cfg(debug_assertions)]
    {
        let Some(f) = std::env::var_os("BGR_TEST_HOLD").map(PathBuf::from) else { return };
        let _ = std::fs::write(f.with_extension("at"), "");
        let end = Instant::now() + Duration::from_secs(60);
        while f.exists() && Instant::now() < end {
            async_io::Timer::after(Duration::from_millis(50)).await;
        }
    }
}

pub(crate) fn name_of(t: &TerminalInfo) -> String {
    if let Some(n) = t.labels.get(labels::NAME).filter(|n| !n.is_empty()) {
        return clean(n);
    }
    let p = t.argv.first().map(String::as_str).unwrap_or("terminal");
    clean(p.rsplit('/').next().unwrap_or(p))
}

impl State {
    async fn start(client: Arc<Client>, o: Options, watch: bool) -> Result<(State, Option<async_channel::Receiver<Change>>, Option<async_channel::Receiver<()>>), Error> {
        let client = (*client).clone();
        let core = client.core().ok_or(Error::Client(hc::Error::NotConnected))?;
        let machines = client.machines().await.map_err(Error::Client)?;
        let (tx, rx) = if watch {
            let (tx, rx) = async_channel::unbounded();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        // One wake-up waiting is enough: a round reads every copy.
        let (relay, relay_rx) = if watch && o.relay {
            let (tx, rx) = async_channel::bounded(1);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let inner = Arc::new(Inner {
            client,
            o: o.clone(),
            watch,
            st: Mutex::new(Shared { cores: Cores::new(core.id, machines), ..Shared::default() }),
            tx,
            relay,
            writes: AtomicUsize::new(0),
            lose: AtomicUsize::new(o.lose_replies),
            drop: AtomicUsize::new(o.drop_writes),
            conflicts: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        });
        let state = State { _alive: Arc::new(Alive(inner.clone())), inner };
        Ok((state, rx, relay_rx))
    }

    /// For the app: reads everything, keeps it current from hc's events,
    /// tells [`Change`]s, repairs and cleans up. The loop runs on a thread
    /// of its own (no runtime) until every handle is dropped.
    pub async fn watch(client: Arc<Client>, o: Options) -> Result<(State, Events), Error> {
        let (state, rx, relay) = Self::start(client, o, true).await?;
        crate::watch::start(state.inner.clone()).await?;
        if let Some(relay) = relay {
            crate::relay::start(state.inner.clone(), relay)?;
        }
        Ok((state, Events { rx: rx.expect("watch has events") }))
    }

    /// For `bgr`: reads on demand, never cleans up or repairs. Terminals
    /// are read once here ([`State::refresh`] reads them again).
    pub async fn once(client: Arc<Client>, o: Options) -> Result<State, Error> {
        let (state, _, _) = Self::start(client, o, false).await?;
        state.refresh().await?;
        Ok(state)
    }

    /// Like [`State::once`], but reads no terminals at start: for a call
    /// about one terminal (a hook, `bgr status`), which must not wait on
    /// other machines (hc's listing waits ~3 s for one that doesn't answer).
    /// Calls that need the terminals read them themselves (`send_mail`,
    /// `mark_seen`, `wait`), or call [`State::refresh`] first
    /// ([`State::terminals`], [`State::attention`] and the canvas show only
    /// what was read).
    pub async fn bare(client: Arc<Client>, o: Options) -> Result<State, Error> {
        let (state, _, _) = Self::start(client, o, false).await?;
        Ok(state)
    }

    /// Read the terminals and machines again (`once`). A connected machine
    /// a slow listing shows without terminals, and that is slow itself (a
    /// forwarded call takes 2 s or more), is [`State::unlisted`].
    pub async fn refresh(&self) -> Result<(), Error> {
        let started = Instant::now();
        let l = self.inner.client.list_all().await.map_err(Error::Client)?;
        // hc answers at once when every machine did; it waits ~3 s for one
        // that doesn't, then lists it as connected with no terminals.
        let slow = started.elapsed() >= UNLISTED_AFTER;
        let candidates: Vec<Machine> = {
            let mut st = self.inner.lock();
            crate::watch::set_machines(&self.inner, &mut st, &l.machines);
            // Kept: the records of a machine that isn't usable, and of one
            // listed without any terminals (hc lists a machine that doesn't
            // answer within ~3 s as connected, without its terminals).
            let listed: BTreeSet<Machine> = l.terminals.iter().map(|t| t.addr.machine.clone()).collect();
            let cores = st.cores.clone();
            st.terminals.retain(|a, _| !a.machine.is_local() && (cores.reach(&a.machine) != keys::Reach::Usable || !listed.contains(&a.machine)));
            for t in l.terminals {
                st.terminals.insert(t.addr.clone(), t);
            }
            if slow {
                l.machines.iter().map(|m| Machine::Named(m.name.clone())).filter(|m| cores.reach(m) == keys::Reach::Usable && !listed.contains(m)).collect()
            } else {
                Vec::new()
            }
        };
        // Which of them made the listing slow: a forwarded `doc.get` (hc
        // answers `terminal.list` from its own view) that takes 2 s or
        // more. One that answers sooner has no terminals.
        let probes = candidates.into_iter().map(|m| {
            Box::pin(async move {
                let Machine::Named(n) = &m else { return None };
                let probe = self.inner.client.call_raw("doc.get", json!({"name": keys::INDEX, "on": n}), &m);
                within(SLOW_PROBE, probe).await.is_none().then_some(m)
            })
        });
        let slow_ones = join_all(probes.collect()).await;
        self.inner.lock().unlisted = slow_ones.into_iter().flatten().collect();
        Ok(())
    }

    /// The last [`State::refresh`] couldn't list `m`'s terminals: it was
    /// slow, and `m` (connected) came back with none, as hc lists a machine
    /// that answered after its ~3 s wait. `m` may also have none: either
    /// way, its terminals by name, role or "all" can't be told, so nothing
    /// acts on their absence ([`Error::Unlisted`]). By id they still work.
    pub fn unlisted(&self, m: &Machine) -> bool {
        self.inner.lock().unlisted.contains(m)
    }

    /// Every machine [`State::unlisted`] holds for.
    pub fn unlisted_machines(&self) -> Vec<Machine> {
        self.inner.lock().unlisted.iter().cloned().collect()
    }

    /// `t`'s record read now, when the listing left its machine out (a
    /// `once` client): so attention and typing see it.
    async fn read_unlisted(&self, t: &Addr) -> Result<(), Error> {
        if self.inner.watch || !self.unlisted(&t.machine) || self.inner.lock().terminals.contains_key(t) {
            return Ok(());
        }
        let info = self.inner.term(t, self.inner.client.get(t)).await?;
        self.inner.lock().terminals.insert(t.clone(), info);
        Ok(())
    }

    pub fn client(&self) -> &Client {
        &self.inner.client
    }

    /// This core's id.
    pub fn core_id(&self) -> String {
        self.inner.local_core()
    }

    /// The node key of a terminal (`t/<core id>/t7`).
    pub fn node_of(&self, t: &Addr) -> Option<NodeRef> {
        self.inner.refresh_machine(&t.machine);
        self.inner.lock().cores.node_of(t)
    }

    /// The node key of a card.
    pub fn card_node(&self, c: &CardRef) -> Option<NodeRef> {
        Some(NodeRef::card(self.inner.lock().cores.core_of(&c.machine)?, c.n))
    }

    /// The terminals read, by address.
    pub fn terminals(&self) -> Vec<TerminalInfo> {
        self.inner.lock().terminals.values().cloned().collect()
    }

    /// For this crate's tests: version conflicts met so far.
    #[doc(hidden)]
    pub fn conflicts(&self) -> u64 {
        self.inner.conflicts.load(Ordering::SeqCst)
    }

    // ----- the canvas -----

    /// One entry per node, from the documents read (from this core's
    /// `bg-sync` when it holds what the region documents read hold: the
    /// same canvas).
    pub fn canvas(&self) -> Canvas {
        self.inner.canvas()
    }

    /// Test hook (S4's read switch): the canvas built from the region
    /// documents read, and the one built from this core's `bg-sync` when
    /// [`State::canvas`] reads it from there.
    #[doc(hidden)]
    pub fn canvas_both(&self) -> (Canvas, Option<Canvas>) {
        self.inner.canvas_both()
    }

    /// Read every machine's regions and cards (`once` clients, before a
    /// move or a listing).
    pub async fn load_all(&self) {
        let machines = self.inner.usable_machines();
        for m in machines {
            let _ = self.inner.load_regions(&m).await;
            let _ = self.inner.read(&m, keys::CARDS).await;
        }
        // The canvas is read from it when it holds what those hold.
        let _ = self.inner.read(&Machine::Local, syncstore::NAME).await;
    }

    /// The regions saved on `on` (home included), as the canvas shows them.
    pub async fn regions(&self, on: &Machine) -> Result<Vec<RegionView>, Error> {
        self.inner.gate(on, keys::INDEX)?;
        if self.inner.watch {
            self.inner.load_regions(on).await?;
        } else {
            self.load_all().await;
            self.inner.load_regions(on).await?;
        }
        Ok(self.canvas().regions.into_iter().filter(|r| &r.key.machine == on).collect())
    }

    /// A region on `on` by id or name.
    pub async fn find_region(&self, on: &Machine, name_or_id: &str) -> Result<RegionKey, Error> {
        let all = self.regions(on).await?;
        if let Some(r) = all.iter().find(|r| r.key.id == name_or_id) {
            return Ok(r.key.clone());
        }
        let named: Vec<&RegionView> = all.iter().filter(|r| !r.home && r.name == name_or_id).collect();
        match named.as_slice() {
            [] => Err(Error::NotFound { what: format!("region {name_or_id:?}") }),
            [one] => Ok(one.key.clone()),
            many => Err(Error::Ambiguous { ids: many.iter().map(|r| r.key.id.clone()).collect() }),
        }
    }

    pub async fn create_region(&self, on: &Machine, new: NewRegion) -> Result<RegionKey, Error> {
        if new.name.is_empty() {
            return Err(Error::Invalid("a region needs a name".into()));
        }
        if let Some(c) = &new.color
            && !doc::valid_color(c)
        {
            return Err(Error::Invalid(format!("not a #rrggbb color: {c:?}")));
        }
        let existing = self.regions(on).await?;
        let token = new.token.clone().unwrap_or_else(keys::new_token);
        let (x, y, w, h) = new.rect;
        let rect = Rect { x: doc::clamp_pos(x), y: doc::clamp_pos(y), w: w.clamp(1.0, doc::MAX_SIZE), h: h.clamp(1.0, doc::MAX_SIZE) };
        let mut body = Map::new();
        body.insert("name".into(), new.name.clone().into());
        if let Some(c) = &new.color {
            body.insert("color".into(), c.clone().into());
        }
        body.insert("rect".into(), rect.to_value());
        body.insert("meta".into(), serde_json::to_value(&new.meta).unwrap_or(json!({})));
        let mut created = json!({"ms": now_ms()});
        if let Some(by) = &new.by {
            created["by"] = by.clone().into();
        }
        body.insert("created".into(), created);
        let mut id = new.id.clone().unwrap_or_else(keys::new_region_id);
        if !keys::valid_region_id(&id) || id == keys::HOME {
            return Err(Error::Invalid(format!("not a region id: {id:?}")));
        }
        // A retry of our own create may find its region already there.
        if existing.iter().any(|r| r.name == new.name && !r.home && r.key.id != id) {
            return Err(Error::NameTaken);
        }
        for _ in 0..8 {
            let name = keys::region_doc(&id);
            let got = self.inner.update(on, &name, |c| Ok(ops::region_create(c, &body, &token))).await?;
            match got {
                Created::Ours => {
                    let ms = now_ms();
                    let dead = self.inner.dead_regions(on);
                    self.inner.update(on, keys::INDEX, |c| Ok(ops::index_add(c, &id, ms, &dead))).await?;
                    return Ok(RegionKey::new(on.clone(), id));
                }
                Created::Taken if new.id.is_some() => return Err(Error::NotFound { what: format!("region id {id} (taken)") }),
                Created::Taken => id = keys::new_region_id(),
            }
        }
        Err(Error::Busy)
    }

    pub async fn update_region(&self, r: &RegionKey, c: RegionChange) -> Result<(), Error> {
        if let RegionChange::Name(n) = &c {
            let all = self.regions(&r.machine).await?;
            if all.iter().any(|g| &g.key != r && !g.home && &g.name == n) {
                return Err(Error::NameTaken);
            }
        }
        self.inner.update(&r.machine, &r.doc(), |cur| ops::region_set(cur, r.is_home(), &c)).await
    }

    /// Delete a region (never `home`): every node it shows goes into its
    /// core's `home` at its absolute position, then the region is `null`ed
    /// at the version read, then unlisted.
    pub async fn delete_region(&self, r: &RegionKey) -> Result<(), Error> {
        if r.is_home() {
            return Err(Error::Invalid("home can't be deleted".into()));
        }
        let home = RegionKey::home(r.machine.clone());
        self.inner.precheck(&r.machine, &r.doc()).await?;
        self.inner.precheck(&home.machine, &home.doc()).await?;
        if !self.inner.watch {
            self.load_all().await;
        }
        let now = now_ms();
        let started = Instant::now();
        loop {
            // 1. One write to home, for the nodes R shows now.
            let cur = self.inner.read(&r.machine, &r.doc()).await?;
            if cur.value.is_null() {
                break;
            }
            Inner::check_envelope(Kind::Region, &r.doc(), &cur.value)?;
            let entries = self.inner.home_entries(r, &cur, now);
            if !entries.is_empty() {
                self.inner.update(&home.machine, &home.doc(), |c| Ok(ops::home_put_many(c, &entries))).await?;
            }
            // 2. null at the version read.
            if self.inner.set_at(&r.machine, &r.doc(), &Value::Null, cur.version).await? {
                break;
            }
            if started.elapsed() > self.inner.o.conflict_budget {
                return Err(Error::Busy);
            }
        }
        // 3.
        let id = r.id.clone();
        let dead = self.inner.dead_regions(&r.machine);
        self.inner.update(&r.machine, keys::INDEX, |c| Ok(ops::index_remove(c, &id, &dead))).await
    }

    /// Move a node into a region, at an absolute point (`None`: automatic
    /// placement inside it). Writes the target, then removes the source.
    pub async fn place(&self, n: &NodeRef, into: &RegionKey, at: Option<(f64, f64)>) -> Result<(), Error> {
        if !self.inner.watch {
            self.load_all().await;
        }
        let key = n.key();
        let canvas = self.canvas();
        let shown = canvas.node(n).filter(|v| v.region.is_some()).cloned();
        let source = shown.as_ref().and_then(|v| {
            let r = v.region.clone()?;
            let raw = self.inner.cached(&r.machine, &r.doc())?.value.get("nodes")?.get(&key).cloned();
            Some((r, v.placed, raw))
        });
        let s = source.as_ref().map_or(0, |x| x.1);
        let stamp = now_ms().max(s + 1).min(doc::MAX_STAMP);
        // Both documents are checked before the first write, except an
        // unreachable source when the target is near.
        self.inner.precheck(&into.machine, &into.doc()).await?;
        let (local, t_core) = {
            let st = self.inner.lock();
            (st.cores.local.clone(), st.cores.core_of(&into.machine).map(String::from))
        };
        let t_near = t_core.as_deref().is_some_and(|c| c == local || Some(c) == n.core());
        if let Some((sr, ..)) = source.as_ref().filter(|(sr, ..)| sr != into) {
            match self.inner.precheck(&sr.machine, &sr.doc()).await {
                Ok(()) => {}
                // A too-old machine is unreachable too, for a drag out.
                Err(Error::DidNotHappen { .. } | Error::Client(hc::Error::MachineTooOld { .. })) if t_near => {}
                Err(e) => return Err(e),
            }
        }
        let rect = self.inner.rect_of(into);
        let mut entry = source.as_ref().and_then(|s| s.2.as_ref()).and_then(Value::as_object).cloned().unwrap_or_default();
        entry.remove("placed");
        match at {
            Some((x, y)) => {
                entry.insert("x".into(), doc::clamp_pos(x - rect.x).into());
                entry.insert("y".into(), doc::clamp_pos(y - rect.y).into());
            }
            None => {
                entry.remove("x");
                entry.remove("y");
            }
        }
        if let Some(l) = self.inner.label_for(n) {
            entry.insert("label".into(), l.into());
        }
        if n.is_known() {
            self.inner.update(&into.machine, &into.doc(), |c| ops::node_put(c, into.is_home(), &key, &entry, stamp)).await?;
        } else {
            let mut e = entry.clone();
            e.remove("label");
            self.inner.update(&into.machine, &into.doc(), |c| ops::node_put(c, into.is_home(), &key, &e, stamp)).await?;
        }
        if let Some((sr, s, _)) = source.filter(|(sr, ..)| sr != into) {
            let r = if n.is_known() {
                self.inner.update(&sr.machine, &sr.doc(), |c| Ok(ops::node_drop(c, &key, s))).await
            } else {
                self.inner.update(&sr.machine, &sr.doc(), |c| Ok(ops::node_remove(c, &key))).await
            };
            // Stays pending: repair finishes it.
            if let Err(Error::Halted) = r {
                return Err(Error::Halted);
            }
        }
        Ok(())
    }

    /// Remove a node's entry from one region (`bgr region`, for members it
    /// can't reach): it shows wherever its other entries say, else unplaced.
    pub async fn remove_entry(&self, n: &NodeRef, from: &RegionKey) -> Result<(), Error> {
        let key = n.key();
        self.inner.update(&from.machine, &from.doc(), |c| Ok(ops::node_remove(c, &key))).await
    }

    /// Queue a layout change; written once quiet ([`Options::debounce`]),
    /// coalesced per node, at most one write in flight per document. A
    /// `watch` client writes it by itself; others on [`State::flush`].
    pub fn set_layout(&self, n: &NodeRef, c: LayoutChange) {
        let mut st = self.inner.lock();
        let q = st.layout.entry(n.clone()).or_default();
        q.changes.retain(|o| !c.replaces(o));
        q.changes.push(c);
        q.since = Some(Instant::now());
    }

    /// Write every queued layout change now (`bgr` before exit; the app on
    /// quit). The first error, if any.
    pub async fn flush(&self) -> Result<(), Error> {
        self.inner.flush_layout(true).await
    }

    // ----- cards -----

    /// Edit `on`'s replicated canvas (`bg-sync`, [`syncstore`]): load its
    /// snapshot as that core's peer, run `f`, save, write compare-and-swap,
    /// retried like every write. `f` may run more than once (a lost race,
    /// an unknown outcome), each time on a fresh copy, and must be
    /// idempotent: write only keys that don't already hold its values.
    /// Its `Err` stops the write and is returned.
    pub async fn sync_update<R>(&self, on: &Machine, f: impl FnMut(&loro::LoroDoc) -> Result<R, Error>) -> Result<R, Error> {
        self.inner.update_sync(on, f).await
    }

    /// `on`'s replicated canvas, read now, for reading only (edits to it
    /// are never saved). A newer `v` still loads; another `lib`, bytes that
    /// don't decode, or a document not ours are errors.
    pub async fn sync_doc(&self, on: &Machine) -> Result<loro::LoroDoc, Error> {
        let c = self.inner.read(on, syncstore::NAME).await?;
        let what = syncstore::what(on);
        if doc::envelope(Kind::Sync, &c.value) == doc::Envelope::Unreadable {
            return Err(Error::Unreadable { doc: what });
        }
        syncstore::load(&what, &c.value, self.inner.sync_peer(on)?)
    }

    /// Every machine's `bg-sync` (this one first, then the machines added
    /// here by name), read now without writing: `bgr sync status`. A
    /// machine that can't be read has its error in [`SyncCopy::read`]. The
    /// copies read are merged as the app's relay would, without writing,
    /// to say which it would leave out ([`SyncCopy::merge`]), which are
    /// behind the trim ([`SyncCopy::behind`]), and which are trimmed apart
    /// and lose to a more recent trim ([`SyncCopy::apart`]).
    pub async fn sync_status(&self) -> Vec<SyncCopy> {
        let names: Vec<String> = self.inner.lock().cores.machines().map(|m| m.name.clone()).collect();
        let mut out = Vec::new();
        let mut values = Vec::new();
        for m in std::iter::once(Machine::Local).chain(names.into_iter().map(Machine::Named)) {
            let core = self.inner.lock().cores.core_of(&m).map(String::from);
            let peer = core.as_deref().and_then(syncstore::peer_of);
            let what = syncstore::what(&m);
            let read = match peer {
                None => Err(Error::Unreadable { doc: format!("{what} (its core id isn't known)") }),
                Some(p) => self.inner.read(&m, syncstore::NAME).await.map(|c| {
                    values.push((out.len(), what.clone(), p, c.value.clone()));
                    syncstore::Info::of(&what, c.version, &c.value, p)
                }),
            };
            out.push(SyncCopy { host: self.inner.host_name(&m), machine: m, core, peer, read, merge: None, behind: false, apart: false });
        }
        let inputs: Vec<relay::Input> = values.iter().map(|(_, what, peer, v)| relay::Input { what: what.clone(), peer: *peer, value: v }).collect();
        let merged = relay::merge(&inputs, &relay::Rule::NEVER);
        for ((i, ..), r) in values.iter().zip(merged.copies) {
            let Some(c) = out.get_mut(*i) else { continue };
            match r {
                // Only what the read doesn't say already.
                Err(e @ Error::Unmergeable { .. }) => c.merge = Some(e),
                Ok(relay::Fate::Replace { behind: true }) => c.behind = true,
                Ok(relay::Fate::Drop(_)) => c.apart = true,
                _ => {}
            }
        }
        out
    }

    /// Why the relay (the app's, [`Options::relay`]) left each machine's
    /// copy of `bg-sync` out of its last round, or couldn't write it.
    /// Empty when it doesn't run or all is well.
    pub fn relay_problems(&self) -> BTreeMap<Machine, Error> {
        self.inner.lock().relay.clone()
    }

    pub async fn cards(&self, on: &Machine, archived: bool) -> Result<Vec<CardView>, Error> {
        let c = if self.inner.watch { self.inner.get(on, keys::CARDS).await? } else { self.inner.read(on, keys::CARDS).await? };
        Ok(doc::cards(&c.value)
            .into_iter()
            .filter(|c| archived || !c.archived)
            .map(|d| CardView { card: CardRef { machine: on.clone(), n: d.n }, pinned_to: d.pin.as_ref().map(|p| Addr::on(on.clone(), p.t.clone())), data: d })
            .collect())
    }

    pub async fn add_card(&self, on: &Machine, new: NewCard) -> Result<CardRef, Error> {
        let token = new.token.clone().unwrap_or_else(keys::new_token);
        let mut f = Map::new();
        f.insert("text".into(), new.text.clone().into());
        f.insert("color".into(), if new.color.is_empty() { "yellow".into() } else { new.color.clone().into() });
        if let Some(a) = &new.author {
            f.insert("author".into(), a.clone().into());
        }
        if let Some((w, h)) = new.size {
            f.insert("w".into(), w.clamp(40.0, 4000.0).into());
            f.insert("h".into(), h.clamp(40.0, 4000.0).into());
        }
        f.insert("min".into(), false.into());
        f.insert("archived".into(), false.into());
        if let Some((t, dx, dy)) = &new.pin {
            f.insert("pin".into(), json!({"t": t, "dx": dx, "dy": dy}));
        }
        let now = now_ms();
        let n = self.inner.update(on, keys::CARDS, |c| Ok(ops::card_add(c, &token, &f, now))).await?;
        let card = CardRef { machine: on.clone(), n };
        if let Some((r, at)) = &new.region
            && new.pin.is_none()
        {
            let node = self.card_node(&card).ok_or(Error::NotFound { what: format!("{on}'s core id") })?;
            self.place(&node, r, *at).await?;
        }
        Ok(card)
    }

    pub async fn update_card(&self, c: &CardRef, ch: CardChange) -> Result<(), Error> {
        let now = now_ms();
        self.inner.update(&c.machine, keys::CARDS, |cur| ops::card_set(cur, c.n, &ch, now)).await
    }

    pub async fn remove_card(&self, c: &CardRef) -> Result<(), Error> {
        self.inner.update(&c.machine, keys::CARDS, |cur| Ok(ops::card_remove(cur, c.n))).await
    }

    // ----- mail -----

    /// Send to every match on `on`, one mailbox write each (one failing
    /// reports who got it), then deliver as `d` and the recipient's harness
    /// ask: a typed nudge, or the mail typed in whole. Reading never types.
    pub async fn send_mail(&self, on: &Machine, from: Option<&Addr>, to: &Address, body: &str, d: Delivery) -> Result<Vec<Sent>, Error> {
        if body.len() > ops::MAX_BODY {
            return Err(Error::Invalid(format!("mail bodies are at most {} KiB", ops::MAX_BODY / 1024)));
        }
        if !self.inner.watch {
            self.refresh().await?;
        }
        if let Address::Terminal(id) | Address::Named { id, .. } = to {
            // Not there: as on a listed machine. Other errors: the mail is
            // still sent (by id it needs no listing).
            if let Err(Error::Client(hc::Error::NotFound { .. })) = self.read_unlisted(&Addr::on(on.clone(), id.clone())).await {
                return Err(Error::NotFound { what: format!("anyone at {to} on {on}") });
            }
        }
        let terms: Vec<TerminalInfo> = self.inner.lock().terminals.values().filter(|t| &t.addr.machine == on && t.is_live()).cloned().collect();
        let ours = |t: &TerminalInfo| t.labels.get(labels::BG).is_some_and(|v| v == "1");
        let label = |t: &TerminalInfo, k: &str| t.labels.get(k).cloned().unwrap_or_default();
        let recipients: Vec<&TerminalInfo> = terms
            .iter()
            .filter(|t| matches!(to, Address::Terminal(_) | Address::Named { .. }) || Some(&t.addr) != from)
            .filter(|t| match to {
                Address::Terminal(id) | Address::Named { id, .. } => &t.addr.id == id,
                Address::Name(n) => ours(t) && (&label(t, labels::NAME) == n || t.name.as_deref() == Some(n)),
                Address::Role(r) => ours(t) && &label(t, labels::ROLE) == r,
                Address::Tag(g) => ours(t) && label(t, labels::TAGS).split(',').any(|x| x == g),
                Address::All => ours(t),
            })
            .collect();
        if recipients.is_empty() {
            if self.unlisted(on) {
                return Err(Error::Unlisted { machine: on.clone() });
            }
            return Err(Error::NotFound { what: format!("anyone at {to} on {on}") });
        }
        let from_name = match from.and_then(|f| self.inner.lock().terminals.get(f).cloned()) {
            Some(t) => name_of(&t),
            None if from.is_some() => from.map(|f| f.id.clone()).unwrap_or_default(),
            None => "user".into(),
        };
        let now = now_ms();
        let mut sent = Vec::new();
        for r in &recipients {
            let mut msg = Map::new();
            msg.insert("id".into(), keys::new_token().into());
            if let Some(f) = from {
                // As the recipient's core names the sender.
                let fid = if f.machine == *on { f.id.clone() } else { f.to_string() };
                msg.insert("from".into(), fid.into());
            }
            msg.insert("from_name".into(), from_name.clone().into());
            msg.insert("address".into(), to.to_string().into());
            msg.insert("body".into(), body.into());
            msg.insert("sent_ms".into(), now.into());
            msg.insert("delivery".into(), d.as_str().into());
            msg.insert("read".into(), false.into());
            let name = keys::mailbox_doc(&r.addr.id);
            let rid = r.addr.id.clone();
            let result = self.inner.update(on, &name, |c| ops::mail_add(c, &msg, &rid)).await;
            // An agent only in the foreground: nothing but the nudge tells
            // it, and that is typed below or not at all.
            let way = mail_way(r);
            let inbox_only = way.foreground || (!way.policy.nudge && !way.policy.hooks);
            sent.push(Sent { to: r.addr.clone(), result, typed: false, nudged: false, inbox_only });
        }
        // Delivery: only inside the sender's send.
        for s in &mut sent {
            let Ok(n) = s.result else { continue };
            let Some(t) = recipients.iter().find(|t| t.addr == s.to) else { continue };
            let way = mail_way(t);
            let (h, policy) = (way.harness, way.policy);
            let att = self.attention(&t.addr, now_ms());
            // Working, with hooks that run (whichever of the hook and the
            // program's own status is newer): its next hook (PostToolUse,
            // Stop) hands the mail over, sooner than typing, and never into
            // a dialog it opens while hc waits for quiet (hc sees no hook's
            // status, and the program's own may still say working).
            let hooked_and_busy = policy.hooks && att.state == Shown::Working && attention::hook_live(t);
            let text = match d {
                Delivery::Inject if policy.inject && !hooked_and_busy => Some(h.inject_text(&from_name, &typed(body))),
                // Into a shell-root terminal, no sender-chosen text: if the
                // agent is gone when it lands, the shell runs the line.
                Delivery::Auto if policy.nudge && !hooked_and_busy && way.foreground => Some(h.fixed_nudge_text()),
                Delivery::Auto if policy.nudge && !hooked_and_busy => Some(h.nudge_text(&from_name)),
                _ => None,
            };
            let Some(text) = text else { continue };
            test_hold().await;
            // The record can be stale: read the recipient again, and type
            // only into the same live program, never into a bare shell.
            let Ok(now) = self.inner.term(&t.addr, self.inner.client.get(&t.addr)).await else { continue };
            let again = mail_way(&now);
            if !now.is_live() || attention::is_bare_shell(&now) || again.harness.name() != h.name() || again.foreground != way.foreground {
                continue;
            }
            // An agent only in the foreground: still the same process, still
            // idle by hc's status, and hc types only if it still is.
            let fg_pid = |t: &TerminalInfo| t.foreground.as_ref().map(|f| f.pid);
            // `done` goes with no `if` (hc's cannot say it); `now` was read
            // just above, so that is the status right before sending.
            let send_if = if way.foreground {
                match foreground_send_if(&now) {
                    Some(i) if again.policy.nudge && fg_pid(&now) == fg_pid(t) => i,
                    _ => continue,
                }
            } else {
                typing_if(&now)
            };
            // Never into a blocked recipient, whichever signal says so (the
            // record read before, or now): the Enter would answer its
            // dialog. The mail waits in the inbox; its hooks hand it over.
            if att.state == Shown::Blocked || self.typing_held(&now).is_some() {
                continue;
            }
            // Read again: a turn may have begun since the listing (the hold
            // above looked at the listing's record).
            if policy.hooks && attention::hook_live(&now) && self.attention_of(&now, now_ms()).state == Shown::Working {
                continue;
            }
            // hc types only once the program is quiet. With `if: idle` it types
            // only if the status is still idle; with no `if` (a `done` Claude,
            // scan 31) it re-checks nothing but a blocked program, so the
            // program may have changed during the wait. Refused (or any
            // error): not typed.
            if self.inner.term(&t.addr, self.inner.client.send_text_if(&t.addr, &text, false, send_if)).await.is_err() {
                continue;
            }
            if d == Delivery::Inject && policy.inject {
                s.typed = true;
                let name = keys::mailbox_doc(&t.addr.id);
                let _ = self.inner.update(on, &name, |c| Ok(ops::mail_mark_read(c, &[n]))).await;
            } else {
                s.nudged = true;
                s.inbox_only = false;
            }
        }
        Ok(sent)
    }

    /// `me`'s unread mail (or all of it), marking exactly those read when
    /// asked. They are returned also when marking fails.
    pub async fn read_mail(&self, me: &Addr, all: bool, mark_read: bool) -> Result<MailRead, Error> {
        let name = keys::mailbox_doc(&me.id);
        let c = self.inner.read(&me.machine, &name).await?;
        let mail: Vec<Mail> = doc::mail(&c.value)
            .into_iter()
            .filter(|m| all || !m.read)
            .map(|m| Mail {
                to: me.clone(),
                n: m.n,
                from: m.from.as_deref().and_then(Addr::parse).map(|a| if a.machine == Machine::Local { Addr::on(me.machine.clone(), a.id) } else { a }),
                id: m.id,
                from_name: clean(&m.from_name),
                address: m.address,
                body: m.body,
                sent_ms: m.sent_ms,
                delivery: m.delivery,
                read: m.read,
            })
            .collect();
        let unread: Vec<u64> = mail.iter().filter(|m| !m.read).map(|m| m.n).collect();
        let marked = if mark_read && !unread.is_empty() { self.inner.update(&me.machine, &name, |c| Ok(ops::mail_mark_read(c, &unread))).await } else { Ok(()) };
        Ok(MailRead { mail, marked })
    }

    /// Mark exactly messages `ns` of `me`'s mailbox read (after they were
    /// handed over: [`State::read_mail`] without marking, then this).
    pub async fn mark_read(&self, me: &Addr, ns: &[u64]) -> Result<(), Error> {
        if ns.is_empty() {
            return Ok(());
        }
        let name = keys::mailbox_doc(&me.id);
        self.inner.update(&me.machine, &name, |c| Ok(ops::mail_mark_read(c, ns))).await
    }

    /// Unread messages (`watch`: kept current; `once`: as last read).
    pub fn unread(&self, t: &Addr) -> u32 {
        let st = self.inner.lock();
        if let Some(u) = st.unread.get(t) {
            return *u;
        }
        st.docs.get(&(t.machine.clone(), keys::mailbox_doc(&t.id))).map_or(0, |c| doc::mail(&c.value).iter().filter(|m| !m.read).count() as u32)
    }

    // ----- status -----

    /// Attention, from the terminals read.
    pub fn attention(&self, t: &Addr, now_ms: u64) -> Attention {
        attention::attention(&self.inner.world(), t, now_ms)
    }

    /// Why nothing may be typed into `t` now (`t` as just read): any signal
    /// says it is blocked ([`attention::blocked_signal`]), or its attention
    /// does (a `need-user`, from the terminals read). The typed text, or
    /// its Enter, would answer the dialog. `None`: typing is allowed.
    pub fn typing_held(&self, t: &TerminalInfo) -> Option<String> {
        if let Some(why) = attention::blocked_signal(t) {
            return Some(why.to_string());
        }
        // The record just read is the newest (and a `bare` state may have
        // none yet).
        let a = self.attention_of(t, now_ms());
        (a.state == Shown::Blocked).then(|| match a.kind.as_deref() {
            Some(k) if !k.is_empty() => format!("it shows blocked ({})", clean(k)),
            _ => "it shows blocked".to_string(),
        })
    }

    /// Record a hook's report on `t` (`None` clears it). Writes nothing
    /// when (state, kind, msg) and the pid are unchanged, except that a
    /// turn start (`new_turn`, or `working` after a state other than
    /// `working` or `blocked`) always writes `bg.turn`.
    pub async fn report_hook(&self, t: &Addr, s: Option<HStatus>, new_turn: bool) -> Result<(), Error> {
        let info = self.inner.term(t, self.inner.client.get(t)).await?;
        let pid = info.pid;
        let prev = info.labels.get(labels::HOOK).and_then(|h| Hook::parse(h)).filter(|h| h.pid == pid && pid.is_some());
        let now = now_ms();
        let mut set = BTreeMap::new();
        match s.filter(|s| s.state != HState::Unknown) {
            None => {
                if info.labels.contains_key(labels::HOOK) {
                    set.insert(labels::HOOK.to_string(), String::new());
                }
            }
            Some(s) => {
                if !prev.as_ref().is_some_and(|h| h.same_report(&s)) {
                    set.insert(labels::HOOK.into(), Hook { status: s.clone(), ms: now, pid }.to_label());
                }
                let was_busy = prev.as_ref().is_some_and(|h| matches!(h.status.state, HState::Working | HState::Blocked));
                if new_turn || (s.state == HState::Working && !was_busy) {
                    set.insert(labels::TURN.into(), now.to_string());
                }
            }
        }
        self.write_labels(t, set).await
    }

    async fn write_labels(&self, t: &Addr, set: BTreeMap<String, String>) -> Result<(), Error> {
        if set.is_empty() {
            return Ok(());
        }
        let labels = self.inner.term(t, self.inner.client.label(t, &set)).await?;
        if let Some(rec) = self.inner.lock().terminals.get_mut(t) {
            rec.labels = labels;
        }
        Ok(())
    }

    /// `bgr need-user`, `bgr waiting` (`None`: `--clear`, or the user
    /// dismissing a `need-user` from the node), on `t`.
    pub async fn declare(&self, t: &Addr, d: Option<Declaration>) -> Result<(), Error> {
        let mut set = BTreeMap::new();
        match d {
            None => {
                set.insert(labels::DECL.to_string(), String::new());
            }
            Some(d) => {
                let info = self.inner.term(t, self.inner.client.get(t)).await?;
                let now = now_ms();
                let working = info.status.as_ref().is_some_and(|s| s.state == "working");
                let (want, msg, until_ms) = match d {
                    Declaration::NeedUser { why } => ("user", why, None),
                    Declaration::Waiting { what, until_ms } => ("wait", what, Some(until_ms.clamp(now, now + labels::MAX_WAIT_MS))),
                };
                let decl = Decl { want: want.into(), msg, ms: now, until_ms, pid: info.pid, turn: info.turn + working as u64 };
                set.insert(labels::DECL.to_string(), decl.to_label());
            }
        }
        self.write_labels(t, set).await
    }

    /// `bgr offer`: the files `t`'s program offers the user, with the
    /// terminal's current pid (`None` or no files: take the offer back, or
    /// the app clearing it once fetched or dismissed). Only data: nothing
    /// is read from the files until the user asks for them.
    pub async fn offer(&self, t: &Addr, files: Option<Vec<labels::OfferedFile>>) -> Result<(), Error> {
        let value = match files.filter(|f| !f.is_empty()) {
            None => String::new(),
            Some(files) => {
                let info = self.inner.term(t, self.inner.client.get(t)).await?;
                labels::Offer { files, ms: now_ms(), pid: info.pid }.to_label()
            }
        };
        self.write_labels(t, BTreeMap::from([(labels::OFFER.to_string(), value)])).await
    }

    /// The user saw `t`: when it is a counted `done`, write `bg.seen`.
    pub async fn mark_seen(&self, t: &Addr) -> Result<(), Error> {
        if !self.inner.watch {
            self.refresh().await?;
            self.read_unlisted(t).await?;
        }
        let a = self.attention(t, now_ms());
        if a.state != Shown::Done || !a.needs_user {
            return Ok(());
        }
        self.write_labels(t, BTreeMap::from([(labels::SEEN.to_string(), a.since_ms.to_string())])).await
    }

    /// The resume fallback's command for `t` (`None` removes it), with the
    /// terminal's current pid.
    pub async fn set_restore(&self, t: &Addr, r: Option<(Vec<String>, Option<String>)>) -> Result<(), Error> {
        let value = match r {
            None => String::new(),
            Some((argv, cwd)) => {
                let info = self.inner.term(t, self.inner.client.get(t)).await?;
                Restore { argv, cwd, pid: info.pid }.to_label()
            }
        };
        self.write_labels(t, BTreeMap::from([(labels::RESTORE.to_string(), value)])).await
    }

    /// Whether `t` is offered a resume now.
    pub fn resume_offered(&self, t: &Addr) -> bool {
        let st = self.inner.lock();
        let claims = st.docs.get(&(t.machine.clone(), keys::RESTORE.to_string())).map(|c| doc::claims(&c.value)).unwrap_or_default();
        st.terminals.get(t).and_then(|i| resume::offered(i, claims.get(&t.id))).is_some()
    }

    /// A click on the resume button: claim it (one call wins, also of two
    /// in this app), then type the command (`go`), or type nothing
    /// (dismiss).
    pub async fn resume(&self, t: &Addr, go: bool) -> Result<(), Error> {
        let info = self.inner.term(t, self.inner.client.get(t)).await?;
        let claims = doc::claims(&self.inner.read(&t.machine, keys::RESTORE).await?.value);
        let r = resume::offered(&info, claims.get(&t.id)).ok_or_else(|| Error::NotFound { what: format!("a resume for {t}") })?;
        // Refused before the claim, so the button stays offered.
        if go && let Some(why) = self.typing_held(&info) {
            return Err(Error::Invalid(format!("{t} is blocked ({why}); nothing was typed")));
        }
        let pid = info.pid.unwrap_or(0);
        // Fresh per call: the version-checked claim picks exactly one call
        // (a double click, a click while "resume all" runs), and the same
        // call's retry still finds it won.
        let token = keys::new_token();
        let id = t.id.clone();
        let won = self.inner.update(&t.machine, keys::RESTORE, |c| Ok(ops::restore_claim(c, &id, pid, &token, now_ms()))).await?;
        if !won || !go {
            return Ok(());
        }
        let result = self.type_resume(t, pid, &r).await;
        self.inner.emit(Change::Restored { terminal: t.clone(), result: result.clone() });
        result
    }

    async fn type_resume(&self, t: &Addr, pid: u64, r: &Restore) -> Result<(), Error> {
        // Let output settle, then check it is still the same bare shell.
        let _ = within(Duration::from_secs(7), self.inner.client.call_raw("terminal.wait", json!({"terminal": t.to_string(), "timeout": 5}), &t.machine)).await;
        let again = self.inner.term(t, self.inner.client.get(t)).await?;
        if again.pid != Some(pid) || !attention::is_bare_shell(&again) {
            return Err(Error::NotFound { what: format!("the same bare shell in {t}") });
        }
        if let Some(why) = self.typing_held(&again) {
            return Err(Error::Invalid(format!("{t} is blocked ({why}); nothing was typed")));
        }
        let line = resume::line(&again, r).ok_or_else(|| Error::Invalid("the command can't be typed into this shell".into()))?;
        // Not `force`: hc's own check stays on for a dialog program started
        // while it waits for quiet (a blocked shell is refused above).
        self.inner.term(t, self.inner.client.send_text(t, &line, false)).await
    }

    /// "Resume all" on one machine.
    pub async fn resume_all(&self, on: &Machine) -> Result<Vec<(Addr, Result<(), Error>)>, Error> {
        if !self.inner.watch {
            self.refresh().await?;
            if self.unlisted(on) {
                return Err(Error::Unlisted { machine: on.clone() });
            }
        }
        let claims = doc::claims(&self.inner.read(on, keys::RESTORE).await?.value);
        let offered: Vec<Addr> =
            self.inner.lock().terminals.values().filter(|t| &t.addr.machine == on && resume::offered(t, claims.get(&t.addr.id)).is_some()).map(|t| t.addr.clone()).collect();
        let mut out = Vec::new();
        for t in offered {
            let r = self.resume(&t, true).await;
            out.push((t, r));
        }
        Ok(out)
    }

    /// Until `until` is met for `t` (`bgr wait`; every read is fed to it),
    /// or `timeout`: the attention then, and whether it met `until`. While
    /// any machine is [`State::unlisted`], a `done` or `idle` that meets it
    /// doesn't end the wait (`t`'s children there can't be seen;
    /// [`State::settled`]).
    pub async fn wait(&self, t: &Addr, until: &mut Until, timeout: Duration) -> Result<(Attention, bool), Error> {
        let end = Instant::now() + timeout;
        let sub = self.inner.client.subscribe(hc::Filter::all()).await.map_err(Error::Client)?;
        loop {
            if !self.inner.watch {
                self.refresh().await?;
                self.read_unlisted(t).await?;
            }
            let a = self.attention(t, now_ms());
            let facts = self.inner.lock().terminals.get(t).map(Facts::of);
            let met = until.met(facts.as_ref(), &a);
            if (met && self.settled(t, &a)) || Instant::now() >= end {
                return Ok((a, met));
            }
            let left = end.saturating_duration_since(Instant::now());
            let tick = a.recheck_ms.map(|r| Duration::from_millis(r.saturating_sub(now_ms()))).unwrap_or(left).min(left).min(Duration::from_secs(2));
            let _ = within(tick, sub.recv()).await;
            while sub.try_recv().is_some() {}
        }
    }

    /// Whether `t`'s attention `a` can be trusted for a `wait`: not a
    /// `done` or `idle` while any machine is [`State::unlisted`] (a child
    /// of `t` there that holds it wouldn't be seen; hc keeps a parent on
    /// another machine, so a child can be on any of them).
    pub fn settled(&self, _t: &Addr, a: &Attention) -> bool {
        !(matches!(a.state, Shown::Done | Shown::Idle) && !self.inner.lock().unlisted.is_empty())
    }

    /// Attention for `t` as just read (`once`: the record is taken in
    /// first, so a terminal the listing left out has one).
    pub fn attention_of(&self, t: &TerminalInfo, now_ms: u64) -> Attention {
        if !self.inner.watch {
            self.inner.lock().terminals.insert(t.addr.clone(), t.clone());
        }
        self.attention(&t.addr, now_ms)
    }

    // ----- view -----

    /// This computer's `bg-view`: minimap, sidebar, camera.
    pub async fn view(&self) -> Result<Value, Error> {
        Ok(self.inner.get(&Machine::Local, keys::VIEW).await?.value)
    }

    /// Set one `bg-view` field (the app: at most once a second, and on quit).
    pub async fn set_view(&self, key: &str, v: Value) -> Result<(), Error> {
        self.inner.update(&Machine::Local, keys::VIEW, |c| Ok(ops::view_set(c, key, &v))).await
    }
}

impl Inner {
    /// Listed regions whose document was read as `null` (deleted): dropped
    /// by the next index write.
    pub(crate) fn dead_regions(&self, m: &Machine) -> Vec<String> {
        let st = self.lock();
        let ix = st.docs.get(&(m.clone(), keys::INDEX.to_string())).map(|c| doc::index_entries(&c.value)).unwrap_or_default();
        ix.into_iter().map(|(id, _)| id).filter(|id| st.docs.get(&(m.clone(), keys::region_doc(id))).is_some_and(|c| c.value.is_null() && c.version > 0)).collect()
    }

    /// A terminal call, inside the call timeout.
    pub(crate) async fn term<T>(&self, t: &Addr, f: impl std::future::Future<Output = Result<T, hc::Error>>) -> Result<T, Error> {
        match within(self.o.call_timeout, f).await {
            Some(r) => r.map_err(|e| self.client_error(&t.machine, e)),
            None => Err(Error::MayNotHaveBeenSaved { what: format!("a call to {t}") }),
        }
    }

    pub(crate) fn usable_machines(&self) -> Vec<Machine> {
        let st = self.lock();
        let mut out = vec![Machine::Local];
        out.extend(st.cores.machines().map(|m| Machine::Named(m.name.clone())).filter(|m| st.cores.reach(m) == keys::Reach::Usable));
        out
    }

    /// Read a machine's index, its `home` and every listed region.
    pub(crate) async fn load_regions(&self, m: &Machine) -> Result<(), Error> {
        let ix = self.read(m, keys::INDEX).await?;
        let _ = self.read(m, &keys::region_doc(keys::HOME)).await;
        if doc::envelope(Kind::Regions, &ix.value) == doc::Envelope::Unreadable {
            return Ok(());
        }
        for (id, _) in doc::index_entries(&ix.value) {
            if id != keys::HOME {
                let _ = self.read(m, &keys::region_doc(&id)).await;
            }
        }
        Ok(())
    }

    /// The canvas from what was read: from this core's `bg-sync` when it
    /// holds what the region documents read hold ([`crate::import`]), else
    /// from those documents.
    pub(crate) fn canvas(&self) -> Canvas {
        let model = crate::import::sync_model(self);
        let st = self.lock();
        let old = crate::import::old(&st);
        let snap = Snapshot { cores: st.cores.clone(), regions: old.srcs.iter().collect(), terminals: st.terminals.values().collect(), cards: old.cards };
        if let Some(m) = &model
            && let Some(only) = crate::import::fresh(m, &snap, &old.docs)
        {
            return crate::syncmodel::view(m, &snap, Some(&only));
        }
        canvas::build(&snap)
    }

    /// The canvas from the region documents, and from this core's
    /// `bg-sync` when [`Self::canvas`] would read it from there.
    pub(crate) fn canvas_both(&self) -> (Canvas, Option<Canvas>) {
        let model = crate::import::sync_model(self);
        let st = self.lock();
        let old = crate::import::old(&st);
        let snap = Snapshot { cores: st.cores.clone(), regions: old.srcs.iter().collect(), terminals: st.terminals.values().collect(), cards: old.cards };
        let new = model.as_deref().and_then(|m| Some(crate::syncmodel::view(m, &snap, Some(&crate::import::fresh(m, &snap, &old.docs)?))));
        (canvas::build(&snap), new)
    }

    pub(crate) fn rect_of(&self, r: &RegionKey) -> Rect {
        if r.is_home() {
            return Rect::HOME;
        }
        self.cached(&r.machine, &r.doc()).and_then(|c| c.value.get("rect").and_then(Rect::parse)).unwrap_or(Rect { x: 0.0, y: 0.0, w: 1000.0, h: 640.0 })
    }

    /// A node entry's `label`: `bg.name` or the program, then the machine.
    pub(crate) fn label_for(&self, n: &NodeRef) -> Option<String> {
        if let NodeRef::Source { source, path } = n {
            // `o11y-triage · portal`; the block: `fleet · portal`.
            let what = if path.starts_with("widget/") { "widget" } else { path.rsplit('/').next().unwrap_or(path) };
            let l = clean(&format!("{what} · {source}"));
            return Some(l.chars().take(doc::MAX_LABEL).collect());
        }
        let (what, m) = {
            let st = self.lock();
            let m = st.cores.machine_of(n.core()?)?;
            let what = match n {
                NodeRef::Terminal { id, .. } => name_of(st.terminals.get(&Addr::on(m.clone(), id.clone()))?),
                NodeRef::Card { .. } => "card".into(),
                NodeRef::Source { .. } | NodeRef::Other(_) => return None,
            };
            (what, m)
        };
        let l = format!("{what} · {}", clean(&self.host_name(&m)));
        Some(l.chars().take(doc::MAX_LABEL).collect())
    }

    /// A delete's step 1: each node `r` shows, at its absolute position,
    /// with a fresh stamp; unknown kinds whole.
    pub(crate) fn home_entries(&self, r: &RegionKey, cur: &Cached, now: u64) -> Vec<(String, Map<String, Value>)> {
        let canvas = self.canvas();
        let rect = cur.value.get("rect").and_then(Rect::parse).unwrap_or(Rect::HOME);
        let shown: BTreeSet<String> = canvas.region(r).map(|v| v.nodes.iter().map(|n| n.r.key()).collect()).unwrap_or_default();
        let mut out = Vec::new();
        for (key, raw) in cur.value.get("nodes").and_then(Value::as_object).into_iter().flatten() {
            let Some(e) = raw.as_object() else { continue };
            let node = NodeRef::parse(key);
            if node.is_known() && !shown.contains(key) {
                continue;
            }
            let mut e = e.clone();
            if let (Some(x), Some(y)) = (e.get("x").and_then(Value::as_f64), e.get("y").and_then(Value::as_f64)) {
                e.insert("x".into(), doc::clamp_pos(rect.x + x).into());
                e.insert("y".into(), doc::clamp_pos(rect.y + y).into());
            }
            if node.is_known() {
                let s = e.get("placed").and_then(Value::as_u64).unwrap_or(0);
                e.insert("placed".into(), now.max(s + 1).min(doc::MAX_STAMP).into());
            }
            out.push((key.clone(), e));
        }
        out
    }

    /// The world attention is computed over.
    pub(crate) fn world(&self) -> World {
        let st = self.lock();
        let mut w = World { grace_ms: self.o.grace.as_millis() as u64, saw_end: st.saw_end.clone(), ..World::default() };
        for t in st.terminals.values() {
            w.insert(Facts::of(t));
        }
        for m in st.cores.machines() {
            if !m.usable() {
                w.down.insert(Machine::Named(m.name.clone()));
            }
        }
        w
    }

    /// Write queued layout changes that are due (all, with `force`).
    pub(crate) async fn flush_layout(&self, force: bool) -> Result<(), Error> {
        let due: Vec<(NodeRef, Vec<LayoutChange>)> = {
            let mut st = self.lock();
            let keys: Vec<NodeRef> = st.layout.iter().filter(|(_, q)| force || q.since.is_some_and(|s| s.elapsed() >= self.o.debounce)).map(|(k, _)| k.clone()).collect();
            keys.into_iter().filter_map(|k| st.layout.remove(&k).map(|q| (k, q.changes))).collect()
        };
        let mut first = Ok(());
        for (n, changes) in due {
            if let Err(e) = self.write_layout(&n, &changes).await {
                self.emit(Change::WriteFailed { what: format!("layout of {n}"), error: e.clone() });
                if first.is_ok() {
                    first = Err(e);
                }
            }
        }
        first
    }

    async fn write_layout(&self, n: &NodeRef, changes: &[LayoutChange]) -> Result<(), Error> {
        let canvas = self.canvas();
        let shown = canvas.node(n).and_then(|v| v.region.clone());
        let (region, unplaced) = match shown {
            Some(r) => (r, false),
            None => {
                // A source's node has no machine: this computer's home.
                let m = match n {
                    NodeRef::Source { .. } => Machine::Local,
                    _ => n.core().and_then(|c| self.lock().cores.machine_of(c)).ok_or(Error::NotFound { what: format!("the machine of {n}") })?,
                };
                (RegionKey::home(m), true)
            }
        };
        let rect = self.rect_of(&region);
        let mut set = Map::new();
        for c in changes {
            match c {
                LayoutChange::Pos { x, y } => {
                    set.insert("x".into(), doc::clamp_pos(x - rect.x).into());
                    set.insert("y".into(), doc::clamp_pos(y - rect.y).into());
                }
                LayoutChange::Size { cols, rows } => {
                    set.insert("cols".into(), (*cols).clamp(2, 1000).into());
                    set.insert("rows".into(), (*rows).clamp(2, 500).into());
                }
                LayoutChange::Min(b) => {
                    set.insert("min".into(), (*b).into());
                }
                LayoutChange::MinWorkers(b) => {
                    set.insert("min_workers".into(), (*b).into());
                }
                LayoutChange::LockWorkers(b) => {
                    set.insert("lock_workers".into(), (*b).into());
                }
                LayoutChange::Font(f) => {
                    set.insert("font".into(), f.map(|f| f.clamp(4.0, 72.0)).map(Value::from).unwrap_or(Value::Null));
                }
                LayoutChange::Extent { w, h } => {
                    let dim = |v: f64| if v.is_finite() { v.round().clamp(1.0, doc::MAX_SIZE) } else { 1.0 };
                    set.insert("w".into(), dim(*w).into());
                    set.insert("h".into(), dim(*h).into());
                }
                LayoutChange::Filter(f) => {
                    let f: Option<String> = f.as_deref().map(str::trim).filter(|f| !f.is_empty()).map(|f| f.chars().take(doc::MAX_FILTER).collect());
                    set.insert("filter".into(), f.map(Value::from).unwrap_or(Value::Null));
                }
                // Written below, all in one edit.
                LayoutChange::ItemAt { .. } | LayoutChange::ItemsCleared => {}
            }
        }
        let key = n.key();
        if unplaced {
            if let Some(l) = self.label_for(n) {
                set.insert("label".into(), l.into());
            }
            self.update(&region.machine, &region.doc(), |c| ops::node_put_if_absent(c, true, &key, &set)).await?;
        }
        let items: Vec<LayoutChange> = changes.iter().filter(|c| c.is_item()).cloned().collect();
        if !set.is_empty() || items.is_empty() {
            self.update(&region.machine, &region.doc(), |c| Ok(ops::node_layout(c, &key, &set))).await?;
        }
        if !items.is_empty() {
            // The time is read once, here: a retry after a conflict runs the edit again with the same one.
            let ms = crate::engine::now_ms();
            self.update(&region.machine, &region.doc(), |c| Ok(ops::node_items(c, &key, &items, ms))).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_hcclient::{Foreground, Status};

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    fn term(root: &[&str], fg: (&str, &[&str]), status: Option<(&str, &str)>) -> TerminalInfo {
        TerminalInfo {
            addr: Addr::parse("t1").unwrap(),
            name: None,
            labels: Default::default(),
            argv: v(root),
            cwd: "/".into(),
            state: "live".into(),
            cols: 80,
            rows: 24,
            pid: Some(5),
            title: String::new(),
            status: status.map(|(app, state)| Status { state: state.into(), app: app.into(), ..Default::default() }),
            status_ms: status.map(|_| 1),
            foreground: Some(Foreground { pid: 6, name: fg.0.into(), argv: v(fg.1), cwd: "/".into() }),
            exit_code: None,
            signal: None,
            reason: None,
            keep: true,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: status.is_some(),
            raw: Value::Null,
        }
    }

    /// Plan 3.2, the owner's rule: into a Claude typed into a shell, type
    /// only a fixed nudge, and only while herdr-core's status says it is an
    /// idle `claude-code`. Never an inject; no hooks. A `bgr spawn`-ed
    /// Claude (root command `claude`) is as before.
    #[test]
    fn mail_types_only_a_fixed_nudge_only_at_an_idle_claude_in_a_shell() {
        let sh = ["/bin/sh", "-i"];
        let way = |t: &TerminalInfo| {
            let w = mail_way(t);
            (w.harness.name(), w.foreground, w.policy)
        };
        let pol = |inject, nudge, hooks| harness::MailPolicy { inject, nudge, hooks };
        let claude = ("claude", &["claude"][..]);
        // An idle interactive Claude at a shell's prompt: the nudge only.
        assert_eq!(way(&term(&sh, claude, Some(("claude-code", "idle")))), ("claude", true, pol(false, true, false)));
        // A turn that ended and nobody has looked at (`done`): the same line,
        // but with no hc `if` (it cannot say `done`).
        let done = term(&sh, claude, Some(("claude-code", "done")));
        assert_eq!(way(&done), ("claude", true, pol(false, true, false)));
        assert_eq!(foreground_send_if(&done), Some(None));
        assert_eq!(foreground_send_if(&term(&sh, claude, Some(("claude-code", "idle")))), Some(Some("idle")));
        // Not idle or done, not claude-code, or no status at all (`claude -p`,
        // a stand-in): nothing is typed, and hc gets no send.
        for status in [Some(("claude-code", "working")), Some(("claude-code", "blocked")), Some(("x", "idle")), Some(("", "idle")), None] {
            assert_eq!(way(&term(&sh, claude, status)), ("claude", true, pol(false, false, false)), "{status:?}");
        }
        for state in ["working", "blocked", "unknown"] {
            assert_eq!(foreground_send_if(&term(&sh, claude, Some(("claude-code", state)))), None, "{state}");
        }
        assert_eq!(foreground_send_if(&term(&sh, claude, None)), None);
        // typing_if (spawn --type, a bgr-spawned recipient) stays idle only.
        for (state, want) in [("idle", Some("idle")), ("done", None), ("working", None), ("blocked", None)] {
            assert_eq!(typing_if(&term(&sh, claude, Some(("claude-code", state)))), want, "{state}");
        }
        // By argv[0] (hc's name for a Nix wrapper is `.claude-wrapped`).
        assert_eq!(way(&term(&sh, (".claude-wrapped", &["/nix/store/x/bin/claude", "-p", "hi"]), None)), ("claude", true, pol(false, false, false)));
        // The shell, or another program, in the foreground: generic.
        assert_eq!(way(&term(&sh, ("sh", &sh), Some(("claude-code", "idle")))), ("generic", false, pol(false, false, false)));
        assert_eq!(way(&term(&sh, ("vim", &["vim"]), None)), ("generic", false, pol(false, false, false)));
        // Root command `claude`: its own policy, whatever the status or
        // the foreground (hooks; an inject; the nudge with the sender).
        let root = ["claude", "--settings", "{}"];
        for status in [None, Some(("claude-code", "working")), Some(("claude-code", "idle"))] {
            assert_eq!(way(&term(&root, claude, status)), ("claude", false, pol(true, true, true)));
            assert_eq!(way(&term(&root, ("vim", &["vim"]), status)), ("claude", false, pol(true, true, true)));
        }
    }
}

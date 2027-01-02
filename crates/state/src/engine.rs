//! How one operation reaches a document: gate, read, apply, write at the
//! version read, and retry. See `docs/design/state.md`, "Racing writers".

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use battleground_hcclient::{self as hc, Addr, Client, Machine, MachineInfo, TerminalInfo};
use loro::LoroDoc;
use serde_json::Value;

use crate::attention::Attention;
use crate::doc::{self, Envelope, Kind};
use crate::keys::{Cores, NodeRef, Reach};
use crate::ops::{Cur, Edit};
use crate::syncstore;
use crate::{Change, Error, LayoutChange, Options};

/// A document as last read or written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cached {
    pub version: u64,
    pub value: Value,
}

/// Layout changes waiting to be written (debounced).
#[derive(Clone, Debug, Default)]
pub(crate) struct Queued {
    pub changes: Vec<LayoutChange>,
    pub since: Option<Instant>,
}

/// What [`crate::import::sync_model`] keeps a parse by: the copy's version,
/// and the versions of each machine's old documents read.
pub(crate) type SyncKey = (u64, BTreeMap<Machine, BTreeMap<String, u64>>);

#[derive(Default)]
pub(crate) struct Shared {
    pub cores: Cores,
    /// Every document read, by (machine, name).
    pub docs: BTreeMap<(Machine, String), Cached>,
    pub terminals: BTreeMap<Addr, TerminalInfo>,
    /// When this client first saw each terminal end, by the end's time.
    pub saw_end: BTreeMap<Addr, (u64, u64)>,
    /// The attention last told (watch).
    pub told: BTreeMap<Addr, Attention>,
    pub offered: BTreeSet<Addr>,
    pub unread: BTreeMap<Addr, u32>,
    /// Message keys seen per mailbox (watch), so only new ones are told.
    pub mail_seen: BTreeMap<Addr, BTreeSet<u64>>,
    pub layout: BTreeMap<NodeRef, Queued>,
    /// Card numbers per machine as the watch loop last saw them, so a card
    /// removed (by anyone, this client included) loses its entries.
    pub cards_seen: BTreeMap<Machine, BTreeSet<u64>>,
    /// Repair and cleanup run once documents have been quiet this long.
    pub look_due: Option<Instant>,
    /// The next look also asks about terminals that may be gone: one heard
    /// removed while its machine couldn't say, or a machine back.
    pub look_gone: bool,
    /// Documents whose change was heard but whose read failed (watch): read
    /// again from this time, once their machine is usable.
    pub dirty: BTreeMap<(Machine, String), Instant>,
    /// Connected machines the last `refresh` listed without terminals
    /// although the listing was slow: hc waits ~3 s for each machine, then
    /// lists a slower one as connected with none ([`crate::State::unlisted`]).
    pub unlisted: BTreeSet<Machine>,
    /// Why the relay left each copy of `bg-sync` out of its last round, or
    /// couldn't write it ([`crate::relay`]). Empty when it doesn't run.
    pub relay: BTreeMap<Machine, Error>,
    /// This core's `bg-sync` as last parsed for the canvas, by its version
    /// and the old documents read, whose import is applied in memory
    /// (`None`: it doesn't load): [`crate::import::sync_model`].
    pub sync_model: Option<(SyncKey, Option<std::sync::Arc<crate::syncmodel::Model>>)>,
    /// The app's import's last failure, if its last try failed ([`crate::import`]).
    pub import: Option<Error>,
    /// Each machine's core id as last seen, kept when the machine goes, so
    /// a name that comes back pointing at another core is noticed
    /// ([`Shared::set_machine`]).
    pub core_ids: BTreeMap<String, String>,
    /// Mailboxes the watch loop still has to count (watch): queued when a
    /// machine's documents are read, read a batch at a time by the loop,
    /// from this time (later after a failed read).
    pub mail_due: BTreeMap<Addr, Instant>,
}

impl Shared {
    /// Take in what is known of machine `name` now. A core id other than
    /// the one seen before means the name points at another core: what was
    /// read from the old one (documents, terminal records, counts) is
    /// forgotten, so the old core's documents, whose versions are likely
    /// higher, are never served for the new core's. True if so.
    pub fn set_machine(&mut self, name: &str, info: Option<MachineInfo>) -> bool {
        let changed = match &info {
            Some(i) if !i.id.is_empty() => self.core_ids.insert(name.to_string(), i.id.clone()).is_some_and(|was| was != i.id),
            _ => false,
        };
        self.cores.set_machine(name, info);
        if changed {
            self.forget(&Machine::Named(name.to_string()));
        }
        changed
    }

    /// The local core is `id` now: after a reconnect to a core with
    /// another id, what was read from the old one is forgotten. True if so.
    pub fn set_local(&mut self, id: &str) -> bool {
        if id.is_empty() || id == self.cores.local {
            return false;
        }
        self.cores.local = id.to_string();
        self.forget(&Machine::Local);
        true
    }

    /// Forget everything read from `m`. Only this client's memory: nothing
    /// is written, and nothing is cleaned up for it.
    fn forget(&mut self, m: &Machine) {
        self.docs.retain(|(on, _), _| on != m);
        self.dirty.retain(|(on, _), _| on != m);
        self.terminals.retain(|a, _| &a.machine != m);
        self.saw_end.retain(|a, _| &a.machine != m);
        self.told.retain(|a, _| &a.machine != m);
        self.offered.retain(|a| &a.machine != m);
        self.unread.retain(|a, _| &a.machine != m);
        self.mail_seen.retain(|a, _| &a.machine != m);
        self.mail_due.retain(|a, _| &a.machine != m);
        self.cards_seen.remove(m);
        self.unlisted.remove(m);
        self.relay.remove(m);
        // A parse keyed by versions, which the new core reuses.
        self.sync_model = None;
    }
}

pub(crate) struct Inner {
    pub client: Client,
    pub o: Options,
    pub watch: bool,
    pub st: Mutex<Shared>,
    pub tx: Option<async_channel::Sender<Change>>,
    /// Wakes the relay thread (`bg-state-relay`): a copy of `bg-sync`
    /// changed, or a machine came back. `None`: this client doesn't relay.
    pub relay: Option<async_channel::Sender<()>>,
    pub writes: AtomicUsize,
    /// Test hook (`Options::lose_replies`).
    pub lose: AtomicUsize,
    /// Test hook (`Options::drop_writes`).
    pub drop: AtomicUsize,
    pub conflicts: AtomicU64,
    pub closed: AtomicBool,
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(crate) async fn sleep(d: Duration) {
    async_io::Timer::after(d).await;
}

/// `f`, or `None` after `d`.
pub(crate) async fn within<T>(d: Duration, f: impl Future<Output = T>) -> Option<T> {
    futures_lite::future::or(async { Some(f.await) }, async {
        sleep(d).await;
        None
    })
    .await
}

/// Why a write's outcome is unknown.
enum Outcome {
    Done,
    Conflict,
    Unknown,
    Refused(Error),
}

impl Inner {
    /// The shared state, even after a panic while it was held (say, in the
    /// watch thread): what a panic left half-done is at worst stale, and
    /// the app keeps its `State` after `Change::Ended`.
    pub fn lock(&self) -> MutexGuard<'_, Shared> {
        recover(&self.st)
    }

    pub fn emit(&self, c: Change) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(c);
        }
    }

    /// Wake the relay, if this client runs one.
    pub fn wake_relay(&self) {
        if let Some(r) = &self.relay {
            // Full: a wake-up is already waiting, and a round reads every copy.
            let _ = r.try_send(());
        }
    }

    pub fn local_core(&self) -> String {
        self.lock().cores.local.clone()
    }

    /// Refresh what this client knows of a machine from hcclient (polled
    /// every 500 ms there). The local core's id comes from the hello, so
    /// after a reconnect to another core under the same socket, the old
    /// core is forgotten before any read or write (through [`Self::gate`])
    /// goes to the new one: no write is built from the old core's copy.
    pub fn refresh_machine(&self, m: &Machine) {
        match m {
            Machine::Named(n) => {
                let info = self.client.machine(n);
                self.lock().set_machine(n, info);
            }
            Machine::Local => {
                if let Some(core) = self.client.core() {
                    self.lock().set_local(&core.id);
                }
            }
        }
    }

    /// hc's listing of every machine, inside `list_timeout`. One that
    /// doesn't come in time changed nothing and says nothing of who is
    /// there: "not answering" (nothing was sent that changes anything),
    /// never an empty listing.
    pub async fn list_all(&self) -> Result<hc::Listing, Error> {
        match within(self.o.list_timeout, self.client.list_all()).await {
            Some(r) => r.map_err(Error::Client),
            None => Err(Error::DidNotHappen { machine: Machine::Local, silent: true }),
        }
    }

    /// 1. Gate: refuse at once unless the machine is connected.
    pub fn gate(&self, m: &Machine, doc: &str) -> Result<(), Error> {
        self.refresh_machine(m);
        if !self.client.is_connected() {
            return Err(Error::DidNotHappen { machine: m.clone(), silent: false });
        }
        match self.lock().cores.reach(m) {
            Reach::Usable => Ok(()),
            Reach::Unreachable { silent } => Err(Error::DidNotHappen { machine: m.clone(), silent }),
            Reach::TooOld => {
                let info = m.on().and_then(|n| self.client.machine(n));
                Err(Error::Client(hc::Error::MachineTooOld { machine: m.to_string(), version: info.map(|i| i.version).unwrap_or_default(), minimum: hc::MIN_VERSION }))
            }
            Reach::NotAdded => Err(Error::Client(hc::Error::MachineUnknown { machine: m.to_string(), hint: None })),
            Reach::DuplicateCoreId => Err(Error::Unreadable { doc: format!("{doc} on {m} (its core id isn't unique here)") }),
        }
    }

    /// The timeout for a call carrying `bytes`: the setting, plus a second
    /// per 64 KiB (a 768 KiB document on a slow line).
    fn timeout_for(&self, bytes: usize) -> Duration {
        self.o.call_timeout + Duration::from_secs((bytes / 65_536) as u64)
    }

    pub fn cached(&self, m: &Machine, name: &str) -> Option<Cached> {
        self.lock().docs.get(&(m.clone(), name.to_string())).cloned()
    }

    /// Keep a copy, unless one at least as new is there.
    pub fn store(&self, m: &Machine, name: &str, version: u64, value: Value) -> bool {
        let mut st = self.lock();
        let k = (m.clone(), name.to_string());
        if st.docs.get(&k).is_some_and(|c| c.version >= version) {
            return false;
        }
        st.docs.insert(k, Cached { version, value });
        true
    }

    /// Read a document now (and keep it).
    pub async fn read(&self, m: &Machine, name: &str) -> Result<Cached, Error> {
        self.gate(m, name)?;
        let r = within(self.timeout_for(0), self.client.doc_get(m, name)).await;
        match r {
            Some(Ok(d)) => {
                self.store(m, name, d.version, d.value.clone());
                Ok(self.cached(m, name).filter(|c| c.version >= d.version).unwrap_or(Cached { version: d.version, value: d.value }))
            }
            Some(Err(e)) => Err(self.client_error(m, e)),
            // A read that times out changed nothing: the machine isn't answering.
            None => Err(Error::DidNotHappen { machine: m.clone(), silent: true }),
        }
    }

    /// The cached copy, else a read.
    pub async fn get(&self, m: &Machine, name: &str) -> Result<Cached, Error> {
        match self.cached(m, name) {
            Some(c) => Ok(c),
            None => self.read(m, name).await,
        }
    }

    /// An hcclient error as a state error: refused before sending is
    /// "did not happen".
    pub fn client_error(&self, m: &Machine, e: hc::Error) -> Error {
        match e {
            hc::Error::MachineUnreachable { .. } | hc::Error::NotConnected => Error::DidNotHappen { machine: m.clone(), silent: false },
            hc::Error::MachineSilent { .. } => Error::DidNotHappen { machine: m.clone(), silent: true },
            e => Error::Client(e),
        }
    }

    pub fn check_envelope(kind: Kind, name: &str, v: &Value) -> Result<(), Error> {
        match doc::envelope(kind, v) {
            Envelope::Newer(v) => Err(Error::ReadOnly { doc: name.into(), v }),
            Envelope::Unreadable => Err(Error::Unreadable { doc: name.into() }),
            Envelope::Ok | Envelope::Absent => Ok(()),
        }
    }

    /// The test hook: stop as if the process died here.
    fn halt(&self) -> Result<(), Error> {
        match self.o.halt_after_writes {
            Some(n) if self.writes.load(Ordering::SeqCst) >= n => Err(Error::Halted),
            _ => Ok(()),
        }
    }

    async fn set(&self, m: &Machine, name: &str, v: &Value, version: u64) -> Outcome {
        if let Err(e) = self.halt() {
            return Outcome::Refused(e);
        }
        if self.drop.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            return Outcome::Unknown;
        }
        let d = self.timeout_for(doc::size_of(v));
        match within(d, self.client.doc_set(m, name, v, version)).await {
            Some(Ok(_)) if self.lose.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                Outcome::Unknown
            }
            Some(Ok(nv)) => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                self.store(m, name, nv, v.clone());
                Outcome::Done
            }
            Some(Err(hc::Error::Conflict { .. })) => Outcome::Conflict,
            Some(Err(e)) if e.may_have_happened() => Outcome::Unknown,
            Some(Err(e)) => Outcome::Refused(self.client_error(m, e)),
            None => Outcome::Unknown,
        }
    }

    /// Wait for the machine's line (and the local connection) until
    /// `until`; true when it is back.
    async fn wait_line(&self, m: &Machine, until: Instant) -> bool {
        loop {
            if self.gate(m, "").is_ok() {
                return true;
            }
            if Instant::now() >= until || self.closed.load(Ordering::SeqCst) {
                return false;
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// Apply one operation to one document: read (the cache, if there is
    /// one), apply, write at the version read. A conflict reads again and
    /// applies again, backing off (5 ms doubling to 200 ms, with jitter)
    /// within `conflict_budget`; an unknown outcome waits for the line
    /// (or not at all, after a timeout with the line still up), reads and
    /// applies again, until `pending_expiry`.
    pub async fn update<R>(&self, m: &Machine, name: &str, f: impl FnMut(Cur) -> Result<Edit<R>, Error>) -> Result<R, Error> {
        self.update_from(m, name, None, f).await
    }

    /// [`Self::update`] whose first attempt applies to `first` (a copy read
    /// earlier, so the first write is at its version) instead of the
    /// cached copy. Every later attempt reads again, as usual.
    pub async fn update_from<R>(&self, m: &Machine, name: &str, mut first: Option<Cached>, mut f: impl FnMut(Cur) -> Result<Edit<R>, Error>) -> Result<R, Error> {
        let kind = Kind::of_name(name).unwrap_or(Kind::Region);
        self.gate(m, name)?;
        let started = Instant::now();
        let mut backoff = Duration::from_millis(5);
        let mut unknown_since: Option<Instant> = None;
        let mut fresh = false;
        loop {
            let read = match first.take() {
                Some(c) => Ok(c),
                None if fresh => self.read(m, name).await,
                None => self.get(m, name).await,
            };
            let cur = match read {
                Ok(c) => c,
                // While the outcome is unknown, a refused read is the line
                // still down: keep waiting.
                Err(e) if unknown_since.is_some() && (e.did_not_happen() || matches!(e, Error::MayNotHaveBeenSaved { .. })) => {
                    // A read that times out leaves the line "up" (hcclient
                    // holds `Silent` off while a call is out), so the wait
                    // returns at once: the expiry is checked here too.
                    let since = unknown_since.expect("checked");
                    if since.elapsed() >= self.o.pending_expiry || !self.wait_line(m, since + self.o.pending_expiry).await {
                        return Err(Error::MayNotHaveBeenSaved { what: format!("{name} on {m}") });
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            // After an unknown outcome the first write may have landed, so
            // a refusal now is not "nothing was sent": on `bg-sync`, any
            // refusal, whether of the copy (another library, bad bytes, a
            // newer `v`) or of the operation (the caller's closure: a region
            // deleted since, a name taken since). The closure sees the copy
            // as it is after our write may have gone in, so it can't tell
            // whether that write did: every operation on `bg-sync` is
            // idempotent, so one that went in comes back `Keep`, and an
            // error means the copy changed under it. Errors that depend only
            // on the input come on the first attempt, before anything is
            // sent. The older documents' case is in docs/scan-2026-12-31.md.
            let unsure = |e: Error| {
                if kind == Kind::Sync && unknown_since.is_some() && !matches!(e, Error::MayNotHaveBeenSaved { .. }) {
                    Error::MayNotHaveBeenSaved { what: format!("{name} on {m}") }
                } else {
                    e
                }
            };
            Self::check_envelope(kind, name, &cur.value).map_err(unsure)?;
            let (new, r) = match f(Cur::new(cur.version, &cur.value)).map_err(unsure)? {
                Edit::Keep(r) => return Ok(r),
                Edit::Write(v, r) => (v, r),
            };
            if new == cur.value {
                return Ok(r);
            }
            match self.set(m, name, &new, cur.version).await {
                Outcome::Done => return Ok(r),
                Outcome::Conflict => {
                    self.conflicts.fetch_add(1, Ordering::SeqCst);
                    if started.elapsed() >= self.o.conflict_budget {
                        return Err(Error::Busy);
                    }
                    let jitter = fastrand::u64(0..=backoff.as_millis() as u64);
                    sleep(Duration::from_millis(jitter)).await;
                    backoff = (backoff * 2).min(Duration::from_millis(200));
                    fresh = true;
                }
                Outcome::Unknown => {
                    let since = *unknown_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= self.o.pending_expiry {
                        return Err(Error::MayNotHaveBeenSaved { what: format!("{name} on {m}") });
                    }
                    // Reads again at once if the line is still up (a
                    // timeout); else when it is back.
                    if !self.wait_line(m, since + self.o.pending_expiry).await {
                        return Err(Error::MayNotHaveBeenSaved { what: format!("{name} on {m}") });
                    }
                    fresh = true;
                }
                Outcome::Refused(e) if unknown_since.is_some() && e.did_not_happen() => {
                    fresh = true;
                    let since = unknown_since.expect("checked");
                    if since.elapsed() >= self.o.pending_expiry || !self.wait_line(m, since + self.o.pending_expiry).await {
                        return Err(Error::MayNotHaveBeenSaved { what: format!("{name} on {m}") });
                    }
                }
                Outcome::Refused(e) => return Err(e),
            }
        }
    }

    /// The Loro peer id for edits on `m`'s `bg-sync`: from that core's id
    /// (not this client's core: a write forwarded to `box` edits as
    /// `box`).
    pub fn sync_peer(&self, m: &Machine) -> Result<u64, Error> {
        let core = self.lock().cores.core_of(m).map(String::from);
        core.as_deref().and_then(syncstore::peer_of).ok_or_else(|| Error::Unreadable { doc: format!("{} (its core id isn't known)", syncstore::what(m)) })
    }

    /// Load-apply-save on `m`'s `bg-sync`, inside [`Self::update`]: read,
    /// load the snapshot as the core's peer, run `f`, save a snapshot,
    /// write at the version read. A lost race starts again from a fresh
    /// read, and so does an unknown outcome: there `f` runs on what is
    /// stored now and, being idempotent, changes nothing when its edit
    /// went in (decided by content, not by the version vector, which one
    /// peer id per core makes ambiguous: docs/design/sync.md §5). Each
    /// attempt loads a fresh `LoroDoc` and drops it, so nothing from a lost
    /// attempt survives.
    pub async fn update_sync<R>(&self, m: &Machine, f: impl FnMut(&LoroDoc) -> Result<R, Error>) -> Result<R, Error> {
        self.update_sync_from(m, None, f).await
    }

    /// [`Self::update_sync`] whose first attempt applies to `first` (the
    /// relay writes each copy at the version it merged).
    pub async fn update_sync_from<R>(&self, m: &Machine, first: Option<Cached>, mut f: impl FnMut(&LoroDoc) -> Result<R, Error>) -> Result<R, Error> {
        self.gate(m, syncstore::NAME)?;
        let peer = self.sync_peer(m)?;
        let what = syncstore::what(m);
        self.update_from(m, syncstore::NAME, first, |cur| syncstore::apply(&what, cur.value, peer, &mut f)).await
    }

    /// Write `value` at exactly `version` (a delete's `null`), with the same
    /// handling of unknown outcomes as [`Self::update`]. `Ok(false)`: a
    /// conflict.
    pub async fn set_at(&self, m: &Machine, name: &str, value: &Value, version: u64) -> Result<bool, Error> {
        self.gate(m, name)?;
        let since = Instant::now();
        loop {
            match self.set(m, name, value, version).await {
                Outcome::Done => return Ok(true),
                Outcome::Conflict => {
                    self.conflicts.fetch_add(1, Ordering::SeqCst);
                    return Ok(false);
                }
                Outcome::Refused(e) => return Err(e),
                Outcome::Unknown => {
                    // It went in if the document is now at version + 1 with
                    // our value; at `version` it didn't (write again). A
                    // read that fails leaves it unknown: read again once
                    // the line is back, until the expiry.
                    let c = loop {
                        if since.elapsed() >= self.o.pending_expiry || !self.wait_line(m, since + self.o.pending_expiry).await {
                            return Err(Error::MayNotHaveBeenSaved { what: format!("{name} on {m}") });
                        }
                        match self.read(m, name).await {
                            Ok(c) => break c,
                            Err(e) if e.did_not_happen() => {}
                            Err(e) => return Err(e),
                        }
                    };
                    if c.version == version + 1 && &c.value == value {
                        return Ok(true);
                    }
                    if c.version != version {
                        return Ok(false);
                    }
                }
            }
        }
    }

    pub fn host_name(&self, m: &Machine) -> String {
        self.client.host_name(m).filter(|h| !h.is_empty()).unwrap_or_else(|| m.to_string())
    }
}

/// Take `m`, whether or not a panic poisoned it.
fn recover<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::recover;
    use std::sync::Mutex;

    /// A panic while the state's lock is held (the watch thread's, caught
    /// as `Change::Ended`) does not make the next caller panic.
    #[test]
    fn the_lock_is_taken_after_a_panic_poisoned_it() {
        let m = Mutex::new(1);
        let poisoned = std::panic::catch_unwind(|| {
            let _g = recover(&m);
            panic!("while held");
        });
        assert!(poisoned.is_err() && m.is_poisoned());
        *recover(&m) += 1;
        assert_eq!(*recover(&m), 2);
    }

    /// Plan 6.5: a machine name that points at another core forgets what
    /// was read from the old one, and only that; the same core, a removal,
    /// or a first sighting forgets nothing. Removed and added again under
    /// another id: forgotten too.
    #[test]
    fn a_new_core_id_forgets_what_the_old_core_said() {
        use super::{Addr, Cached, Machine, Shared};
        use crate::keys::test_machine;
        use serde_json::json;
        let (b, c) = (Machine::named("b"), Machine::named("c"));
        let mut st = Shared::default();
        for (name, id) in [("b", "core-b"), ("c", "core-c")] {
            assert!(!st.set_machine(name, Some(test_machine(name, id))), "a first sighting");
        }
        let fill = |st: &mut Shared| {
            for m in [&b, &c, &Machine::Local] {
                st.docs.insert((m.clone(), "bg-cards".into()), Cached { version: 7, value: json!({"bg": "cards", "v": 1}) });
                st.unread.insert(Addr::on(m.clone(), "t1"), 2);
                st.mail_due.insert(Addr::on(m.clone(), "t1"), std::time::Instant::now());
                st.cards_seen.insert(m.clone(), [1, 2].into());
            }
        };
        let has =
            |st: &Shared, m: &Machine| st.docs.contains_key(&(m.clone(), "bg-cards".into())) && st.unread.contains_key(&Addr::on(m.clone(), "t1")) && st.cards_seen.contains_key(m);
        fill(&mut st);
        assert!(!st.set_machine("b", Some(test_machine("b", "core-b"))), "the same core");
        assert!(!st.set_machine("b", None), "removed");
        assert!(has(&st, &b) && has(&st, &c));
        // Added again under its name, another core.
        assert!(st.set_machine("b", Some(test_machine("b", "core-b2"))));
        assert!(!has(&st, &b) && !st.mail_due.contains_key(&Addr::on(b.clone(), "t1")));
        assert!(has(&st, &c) && has(&st, &Machine::Local), "only b's");
        assert_eq!(st.cores.core_of(&b), Some("core-b2"));
        // An id hc doesn't report says nothing.
        fill(&mut st);
        assert!(!st.set_machine("b", Some(test_machine("b", ""))));
        assert!(has(&st, &b));
        // The local core, after a reconnect to another.
        st.cores.local = "core-a".into();
        assert!(!st.set_local("core-a") && !st.set_local(""));
        assert!(st.set_local("core-a2"));
        assert!(!has(&st, &Machine::Local) && has(&st, &c));
        assert_eq!(st.cores.local, "core-a2");
    }
}

//! A `watch` client's loop: hc's events in, [`Change`]s out, plus the
//! writes only a watching client makes (cleanup of what is gone, repair of
//! interrupted moves, debounced layout, automatic placement of a new
//! child). It runs on a thread of its own under `block_on`, so it needs no
//! runtime, and ends when every [`crate::State`] handle is dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use battleground_hcclient::{self as hc, Addr, Event, Filter, Machine, Subscription, TerminalInfo};
use serde_json::{Map, Value};

use crate::attention::{self, Facts};
use crate::doc::{self, Entry, Kind, RegionData};
use crate::engine::{Inner, now_ms, within};
use crate::keys::{self, NodeRef, Reach, RegionKey};
use crate::labels;
use crate::ops;
use crate::rank::{self, Cand};
use crate::syncstore;
use crate::{Change, Error, resume};

const TICK: Duration = Duration::from_millis(100);
/// Repair and cleanup wait for documents to be quiet this long.
const LOOK_AFTER: Duration = Duration::from_millis(500);
/// A document whose read failed is tried again after this.
const DIRTY_AFTER: Duration = Duration::from_secs(2);

pub(crate) async fn start(inner: Arc<Inner>) -> Result<(), Error> {
    let sub = inner.client.subscribe(Filter::all()).await.map_err(Error::Client)?;
    match within(inner.o.call_timeout, sub.recv()).await.flatten() {
        Some(Event::Resync { .. }) => {}
        Some(Event::Failed { why }) => return Err(Error::Client(hc::Error::Protocol(why))),
        _ => return Err(Error::Client(hc::Error::Protocol("no first resync".into()))),
    }
    resync(&inner, false).await;
    std::thread::Builder::new()
        .name("bg-state-watch".into())
        .spawn(move || {
            let tell = inner.clone();
            if let Some(why) = ended(|| futures_lite::future::block_on(run(inner, sub))) {
                // Not if it was asked to end meanwhile (a panic after that).
                if !tell.closed.load(Ordering::SeqCst) {
                    tell.emit(Change::Ended { why });
                }
            }
        })
        .map_err(|e| Error::Client(hc::Error::Protocol(format!("thread: {e}"))))?;
    Ok(())
}

/// The region id in a `bg-r-<id>` document name.
fn region_id(name: &str) -> &str {
    name.strip_prefix("bg-r-").unwrap_or(name)
}

/// Run the watch loop; why it ended by itself, if it did without telling
/// ([`Change::Ended`]). A panic is caught here (the panic hook, where one
/// is installed, has logged it already). `AssertUnwindSafe`: the `State`
/// stays in use after it, under `Inner::lock`, which recovers from
/// poisoning; what the panic left half-done is at worst stale.
fn ended(run: impl FnOnce() -> Option<String>) -> Option<String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(why) => why,
        Err(p) => {
            let what = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned());
            Some(format!("panicked: {}", what.as_deref().unwrap_or("(no message)")))
        }
    }
}

/// The loop. `None` when it was asked to end (the last handle went) or
/// has told why ([`Change::Failed`]); otherwise why it ended.
async fn run(inner: Arc<Inner>, sub: Subscription) -> Option<String> {
    let mut next_recheck: Option<u64> = None;
    while !inner.closed.load(Ordering::SeqCst) {
        match within(TICK, sub.recv()).await {
            Some(Some(Event::Failed { why })) => {
                inner.emit(Change::Failed { why });
                return None;
            }
            Some(Some(e)) => {
                handle(&inner, e).await;
                // Take what else is queued before recomputing.
                while let Some(e) = sub.try_recv() {
                    if let Event::Failed { why } = e {
                        inner.emit(Change::Failed { why });
                        return None;
                    }
                    handle(&inner, e).await;
                }
                next_recheck = recompute(&inner, true);
            }
            Some(None) if !inner.closed.load(Ordering::SeqCst) => return Some("hc's event stream closed".into()),
            Some(None) => return None,
            None => {}
        }
        let _ = inner.flush_layout(false).await;
        if reread_dirty(&inner).await {
            next_recheck = recompute(&inner, true);
        }
        if next_recheck.is_some_and(|r| now_ms() >= r) {
            next_recheck = recompute(&inner, true);
        }
        let due = inner.lock().look_due.is_some_and(|d| Instant::now() >= d);
        if due {
            let gone_too = {
                let mut st = inner.lock();
                st.look_due = None;
                std::mem::take(&mut st.look_gone)
            };
            look(&inner, gone_too).await;
        }
    }
    None
}

/// Read again the documents whose change was heard but whose read failed,
/// when due and their machine is usable. True if any was read.
async fn reread_dirty(inner: &Inner) -> bool {
    let due: Vec<(Machine, String)> = {
        let st = inner.lock();
        let now = Instant::now();
        st.dirty.iter().filter(|((m, _), at)| **at <= now && st.cores.reach(m) == Reach::Usable).map(|(k, _)| k.clone()).collect()
    };
    let mut any = false;
    for (m, name) in due {
        if inner.closed.load(Ordering::SeqCst) {
            break;
        }
        match inner.read(&m, &name).await {
            Ok(_) => {
                inner.lock().dirty.remove(&(m.clone(), name.clone()));
                on_doc(inner, &m, &name).await;
                any = true;
            }
            Err(_) => {
                inner.lock().dirty.insert((m, name), Instant::now() + DIRTY_AFTER);
            }
        }
    }
    any
}

fn look_soon(inner: &Inner) {
    let mut st = inner.lock();
    st.look_due = Some(Instant::now() + LOOK_AFTER);
}

/// Read everything again: terminals, then every usable machine's
/// documents, then (`clean`) what is gone.
async fn resync(inner: &Inner, tell: bool) {
    if let Ok(l) = inner.client.list_all().await {
        let mut st = inner.lock();
        set_machines(inner, &mut st, &l.machines);
        // A record missing from the listing is kept: hc lists a machine
        // that doesn't answer within ~3 s as connected, without its
        // terminals. `look` asks `terminal.get` about each.
        for t in l.terminals {
            st.terminals.insert(t.addr.clone(), t);
        }
    }
    // Mail isn't told on start or resync, only counts.
    for m in inner.usable_machines() {
        load_machine(inner, &m, false).await;
    }
    recompute(inner, tell);
    inner.emit(Change::Resynced);
    inner.wake_relay();
    look(inner, true).await;
}

/// Take in a listing's machines with their effective link (hcclient's
/// `Silent` verdict included), not hc's own report.
pub(crate) fn set_machines(inner: &Inner, st: &mut crate::engine::Shared, listed: &[hc::MachineInfo]) {
    for m in listed {
        let info = inner.client.machine(&m.name).unwrap_or_else(|| m.clone());
        st.cores.set_machine(&m.name, Some(info));
    }
    let names: BTreeSet<&str> = listed.iter().map(|m| m.name.as_str()).collect();
    let gone: Vec<String> = st.cores.machines().map(|m| m.name.clone()).filter(|n| !names.contains(n.as_str())).collect();
    for g in gone {
        st.cores.set_machine(&g, None);
    }
}

/// Read one machine's documents: regions, cards, claims, mailboxes.
async fn load_machine(inner: &Inner, m: &Machine, tell: bool) {
    let _ = inner.load_regions(m).await;
    if let Ok(c) = inner.read(m, keys::CARDS).await
        && doc::envelope(Kind::Cards, &c.value) == doc::Envelope::Ok
    {
        let ns = doc::cards(&c.value).iter().map(|c| c.n).collect();
        inner.lock().cards_seen.insert(m.clone(), ns);
    }
    let _ = inner.read(m, keys::RESTORE).await;
    if m.is_local() {
        let _ = inner.read(m, keys::VIEW).await;
    }
    // The relay's copy: fresh, so a machine back is merged with what it
    // did while away. This core's: the canvas is read from it when it
    // holds what the region documents hold (`import.rs`).
    if inner.relay.is_some() || m.is_local() {
        let _ = inner.read(m, syncstore::NAME).await;
    }
    let ids: Vec<String> = inner.lock().terminals.keys().filter(|a| &a.machine == m).map(|a| a.id.clone()).collect();
    for id in ids {
        mailbox(inner, m, &id, tell, true).await;
    }
}

/// Read a mailbox; tell its unread count if it changed, and (`tell`) each
/// new message.
async fn mailbox(inner: &Inner, m: &Machine, id: &str, tell: bool, read: bool) {
    let name = keys::mailbox_doc(id);
    let c = if read { inner.read(m, &name).await.ok() } else { inner.cached(m, &name) };
    let Some(c) = c else { return };
    let to = Addr::on(m.clone(), id);
    let mail = doc::mail(&c.value);
    let unread = mail.iter().filter(|x| !x.read).count() as u32;
    let keys: BTreeSet<u64> = mail.iter().map(|x| x.n).collect();
    let (changed, new) = {
        let mut st = inner.lock();
        let changed = st.unread.insert(to.clone(), unread) != Some(unread);
        let seen = st.mail_seen.insert(to.clone(), keys.clone()).unwrap_or_default();
        let new: Vec<_> = mail.iter().filter(|x| !x.read && !seen.contains(&x.n)).cloned().collect();
        (changed, new)
    };
    if changed {
        inner.emit(Change::Mailbox { terminal: to.clone(), unread });
    }
    if tell {
        for x in new {
            let from = x.from.as_deref().and_then(Addr::parse).map(|a| if a.machine == Machine::Local { Addr::on(m.clone(), a.id) } else { a });
            inner.emit(Change::Mail { to: to.clone(), from, n: x.n });
        }
    }
}

async fn handle(inner: &Inner, e: Event) {
    match e {
        Event::Doc { machine, name, version } => {
            // Our own write (or one already read) is in the cache at that
            // version: not read again, but still told. A read that fails is
            // tried again (`reread_dirty`), so the change isn't lost.
            let key = (machine.clone(), name.clone());
            if !inner.cached(&machine, &name).is_some_and(|c| c.version >= version) && inner.read(&machine, &name).await.is_err() {
                inner.lock().dirty.insert(key, Instant::now() + DIRTY_AFTER);
                return;
            }
            inner.lock().dirty.remove(&key);
            on_doc(inner, &machine, &name).await;
        }
        Event::Terminal { addr, change } => {
            on_terminal(inner, &addr, &change).await;
            inner.emit(Change::Terminal { addr, change });
        }
        Event::Machine { name, after } => {
            let usable = after.as_ref().is_some_and(|m| m.usable());
            let link = after.as_ref().map(|m| m.link.clone());
            inner.lock().cores.set_machine(&name, after);
            inner.emit(Change::Machine { name: name.clone(), link });
            if usable {
                let m = Machine::Named(name);
                // Its records may be missing (it was frozen when listed).
                if let Ok(l) = inner.client.list_all().await {
                    let mut st = inner.lock();
                    for t in l.terminals.into_iter().filter(|t| t.addr.machine == m) {
                        st.terminals.insert(t.addr.clone(), t);
                    }
                }
                load_machine(inner, &m, false).await;
                inner.wake_relay();
                // A terminal removed while it was silent is asked about now.
                inner.lock().look_gone = true;
                look_soon(inner);
            }
        }
        Event::Resync { .. } => resync(inner, true).await,
        Event::Disconnected { .. } | Event::Failed { .. } => {}
    }
}

async fn on_doc(inner: &Inner, m: &Machine, name: &str) {
    match Kind::of_name(name) {
        Some(Kind::Regions) => {
            let ix = inner.cached(m, name).map(|c| doc::index_entries(&c.value)).unwrap_or_default();
            for (id, _) in ix {
                let d = keys::region_doc(&id);
                if inner.cached(m, &d).is_none() {
                    let _ = inner.read(m, &d).await;
                }
            }
            inner.emit(Change::Regions { machine: m.clone() });
            // The app imports it again (`import.rs`).
            inner.wake_relay();
            look_soon(inner);
        }
        Some(Kind::Region) => {
            let id = region_id(name);
            inner.emit(Change::Region { key: RegionKey::new(m.clone(), id) });
            inner.wake_relay();
            look_soon(inner);
        }
        Some(Kind::Cards) => {
            inner.emit(Change::Cards { machine: m.clone() });
            // Only a bg-cards of our schema lists the cards; another (newer,
            // not ours) says nothing about which are gone.
            let Some(c) = inner.cached(m, name).filter(|c| doc::envelope(Kind::Cards, &c.value) == doc::Envelope::Ok) else { return };
            let now: BTreeSet<u64> = doc::cards(&c.value).iter().map(|c| c.n).collect();
            let was = inner.lock().cards_seen.insert(m.clone(), now.clone()).unwrap_or_default();
            let core = inner.lock().cores.core_of(m).map(String::from);
            if let Some(core) = core {
                for n in was.difference(&now) {
                    remove_entries(inner, &NodeRef::card(core.clone(), *n)).await;
                }
            }
        }
        Some(Kind::Mail) => {
            let id = name.strip_prefix("bg-mail-").unwrap_or(name).to_string();
            mailbox(inner, m, &id, true, false).await;
        }
        Some(Kind::Sync) => {
            inner.wake_relay();
            // The canvas may be read from this core's copy now.
            if m.is_local() {
                inner.emit(Change::Regions { machine: Machine::Local });
            }
        }
        Some(Kind::View) if m.is_local() => {
            if let Some(c) = inner.cached(m, name) {
                inner.emit(Change::View { value: c.value.clone() });
            }
        }
        _ => {}
    }
}

async fn on_terminal(inner: &Inner, addr: &Addr, change: &hc::Change) {
    match change {
        hc::Change::Created(t) | hc::Change::Restarted(t) => {
            let created = matches!(change, hc::Change::Created(_));
            inner.lock().terminals.insert(addr.clone(), (**t).clone());
            if created {
                place_child(inner, t).await;
            }
        }
        hc::Change::Removed => {
            // hc also says `removed` for every terminal of a machine taken
            // off with `hc machine rm`: clean up only when the machine is
            // still here and says it has no such terminal. Until then the
            // record is kept, and the next look asks again (the machine may
            // be silent now; it says so when it answers again).
            match gone(inner, addr).await {
                Some(true) => {
                    inner.lock().terminals.remove(addr);
                    cleanup_terminal(inner, addr).await;
                }
                Some(false) => {}
                None => {
                    let mut st = inner.lock();
                    let known = addr.machine.is_local() || st.cores.info(addr.machine.on().unwrap_or_default()).is_some();
                    if known {
                        st.look_gone = true;
                        drop(st);
                        look_soon(inner);
                    } else {
                        // A machine removed: nothing to ask.
                        st.terminals.remove(addr);
                    }
                }
            }
        }
        hc::Change::Labels(l) => {
            if let Some(t) = inner.lock().terminals.get_mut(addr) {
                t.labels = l.clone();
            }
        }
        hc::Change::Size { cols, rows } => {
            if let Some(t) = inner.lock().terminals.get_mut(addr) {
                (t.cols, t.rows) = (*cols, *rows);
            }
        }
        hc::Change::Title(s) => {
            if let Some(t) = inner.lock().terminals.get_mut(addr) {
                t.title = s.clone();
            }
        }
        // Status, foreground, turn, an exit: read the record again.
        _ => {
            if let Ok(t) = inner.term(addr, inner.client.get(addr)).await {
                inner.lock().terminals.insert(addr.clone(), t);
            }
        }
    }
}

/// A child whose `Created` this client hears goes into its parent's
/// region, else its machine's `home`, as an automatic entry (any real move
/// beats it). A child found later stays unplaced.
async fn place_child(inner: &Inner, t: &TerminalInfo) {
    if t.labels.get(labels::BG).is_none_or(|v| v != "1") {
        return;
    }
    let Some(parent) = t.parent.as_deref().and_then(Addr::parse) else { return };
    let (pn, cn) = {
        let st = inner.lock();
        (st.cores.node_of(&parent), st.cores.node_of(&t.addr))
    };
    let (Some(pn), Some(cn)) = (pn, cn) else { return };
    let canvas = inner.canvas();
    let r = match canvas.node(&pn).and_then(|v| v.region.clone()).filter(|r| !r.is_home()) {
        Some(r) => r,
        None => RegionKey::home(t.addr.machine.clone()),
    };
    let mut e = Map::new();
    if let Some(l) = inner.label_for(&cn) {
        e.insert("label".into(), l.into());
    }
    let key = cn.key();
    let home = r.is_home();
    let _ = inner.update(&r.machine, &r.doc(), |c| ops::node_put_if_absent(c, home, &key, &e)).await;
}

/// Every cached region document holding a usable entry for `n` on a
/// machine this client can write, with that entry's stamp.
fn entries_of(inner: &Inner, n: &NodeRef) -> Vec<(Machine, String, u64)> {
    let key = n.key();
    let st = inner.lock();
    st.docs
        .iter()
        .filter(|((m, name), _)| name.starts_with("bg-r-") && st.cores.reach(m) == Reach::Usable)
        .filter_map(|((m, name), c)| Some((m.clone(), name.clone(), Entry::parse(c.value.get("nodes")?.get(&key)?)?.placed)))
        .collect()
}

async fn remove_entries(inner: &Inner, n: &NodeRef) {
    let key = n.key();
    for (m, name, _) in entries_of(inner, n) {
        if let Err(e) = inner.update(&m, &name, |c| Ok(ops::node_remove(c, &key))).await {
            inner.emit(Change::WriteFailed { what: format!("cleanup of {n} in {name} on {m}"), error: e });
        }
    }
}

/// A terminal that is gone: its entries, mailbox, claim and pinned cards.
async fn cleanup_terminal(inner: &Inner, addr: &Addr) {
    let node = inner.lock().cores.node_of(addr);
    if let Some(n) = node {
        remove_entries(inner, &n).await;
    }
    let m = &addr.machine;
    let id = addr.id.clone();
    let _ = inner.update(m, &keys::mailbox_doc(&id), |c| Ok(ops::mailbox_clear(c))).await;
    let _ = inner.update(m, keys::RESTORE, |c| Ok(ops::restore_unclaim(c, &id))).await;
    let pinned: Vec<u64> =
        inner.cached(m, keys::CARDS).map(|c| doc::cards(&c.value).into_iter().filter(|c| c.pin.as_ref().is_some_and(|p| p.t == id)).map(|c| c.n).collect()).unwrap_or_default();
    for n in pinned {
        let _ = inner.update(m, keys::CARDS, |c| Ok(ops::card_remove(c, n))).await;
    }
    let mut st = inner.lock();
    st.unread.remove(addr);
    st.mail_seen.remove(addr);
    st.told.remove(addr);
    st.saw_end.remove(addr);
}

/// Whether `a` is gone: `Some(true)` only when its machine is usable now
/// (the effective link) and `terminal.get` says `not_found` (addresses are
/// never reused). `Some(false)`: it is there (its record is refreshed).
/// `None`: unknown (the machine isn't usable, or didn't answer).
async fn gone(inner: &Inner, a: &Addr) -> Option<bool> {
    inner.refresh_machine(&a.machine);
    if inner.lock().cores.reach(&a.machine) != Reach::Usable {
        return None;
    }
    match inner.term(a, inner.client.get(a)).await {
        Ok(t) => {
            inner.lock().terminals.insert(a.clone(), t);
            Some(false)
        }
        Err(Error::Client(hc::Error::NotFound { .. })) => Some(true),
        Err(_) => None,
    }
}

/// Repair, and (`gone`) cleanup of terminals and free cards that are gone.
/// Nothing is cleaned up because it is missing from a listing: hc lists a
/// machine that doesn't answer within ~3 s as connected, without its
/// terminals. A listing only picks whom to ask; `terminal.get` decides.
async fn look(inner: &Inner, gone_too: bool) {
    if gone_too {
        if let Ok(l) = inner.client.list_all().await {
            let listed: BTreeSet<Addr> = l.terminals.iter().map(|t| t.addr.clone()).collect();
            let mut ask: BTreeSet<Addr> = {
                let st = inner.lock();
                st.terminals.keys().cloned().collect()
            };
            for n in all_nodes(inner) {
                if let Some(a) = inner.lock().cores.addr_of(&n) {
                    ask.insert(a);
                }
            }
            // One machine that doesn't answer isn't asked again this round.
            let mut quiet: BTreeSet<Machine> = BTreeSet::new();
            for a in ask.into_iter().filter(|a| !listed.contains(a)) {
                if quiet.contains(&a.machine) {
                    continue;
                }
                match gone(inner, &a).await {
                    Some(true) => {
                        inner.lock().terminals.remove(&a);
                        cleanup_terminal(inner, &a).await;
                    }
                    Some(false) => {}
                    None => {
                        quiet.insert(a.machine.clone());
                    }
                }
            }
        }
        // Free cards whose card is gone from its machine's bg-cards. The
        // cached copy only picks whom to check (it can be older than the
        // entry: a card made on b and placed in a local region, with the
        // local event first); a fresh read of our schema decides (card
        // numbers are never reused). One of a newer `v`, or not ours, says
        // nothing.
        let mut by_machine: BTreeMap<Machine, Vec<(NodeRef, u64)>> = BTreeMap::new();
        for n in all_nodes(inner) {
            let NodeRef::Card { core, n: num } = &n else { continue };
            let st = inner.lock();
            let Some(m) = st.cores.machine_of(core) else { continue };
            let missing = st.cores.reach(&m) == Reach::Usable
                && st
                    .docs
                    .get(&(m.clone(), keys::CARDS.to_string()))
                    .is_some_and(|c| doc::envelope(Kind::Cards, &c.value) == doc::Envelope::Ok && !doc::cards(&c.value).iter().any(|c| c.n == *num));
            if missing {
                let num = *num;
                drop(st);
                by_machine.entry(m).or_default().push((n, num));
            }
        }
        for (m, cands) in by_machine {
            let Ok(c) = inner.read(&m, keys::CARDS).await else { continue };
            if doc::envelope(Kind::Cards, &c.value) != doc::Envelope::Ok {
                continue;
            }
            let there: BTreeSet<u64> = doc::cards(&c.value).iter().map(|c| c.n).collect();
            for (n, num) in cands {
                if !there.contains(&num) {
                    remove_entries(inner, &n).await;
                }
            }
        }
    }
    repair(inner).await;
}

fn all_nodes(inner: &Inner) -> BTreeSet<NodeRef> {
    let st = inner.lock();
    st.docs
        .iter()
        .filter(|((_, name), _)| name.starts_with("bg-r-"))
        .flat_map(|(_, c)| c.value.get("nodes").and_then(Value::as_object).into_iter().flatten().map(|(k, _)| NodeRef::parse(k)))
        .filter(NodeRef::is_known)
        .collect()
}

/// Drop hidden entries that are older than the shown one, in documents
/// this client can write, unless far and on another core than the shown
/// entry. Nothing else repairs.
async fn repair(inner: &Inner) {
    struct E {
        m: Machine,
        name: String,
        core: String,
        home: bool,
        placed: u64,
        writable: bool,
    }
    let (local, by_node) = {
        let st = inner.lock();
        let mut by_node: BTreeMap<NodeRef, Vec<E>> = BTreeMap::new();
        for ((m, name), c) in &st.docs {
            if !name.starts_with("bg-r-") || c.value.is_null() {
                continue;
            }
            let Some(core) = st.cores.core_of(m) else { continue };
            let env = doc::envelope(Kind::Region, &c.value);
            if env == doc::Envelope::Unreadable {
                continue;
            }
            let listed = name == "bg-r-home"
                || st.docs.get(&(m.clone(), keys::INDEX.to_string())).is_some_and(|ix| doc::index_entries(&ix.value).iter().any(|(id, _)| keys::region_doc(id) == *name));
            if !listed {
                continue;
            }
            let writable = env == doc::Envelope::Ok && st.cores.reach(m) == Reach::Usable;
            for (key, e) in RegionData::parse(&c.value).nodes {
                let n = NodeRef::parse(&key);
                let Some(e) = e.filter(|_| n.is_known()) else { continue };
                by_node.entry(n).or_default().push(E { m: m.clone(), name: name.clone(), core: core.to_string(), home: name == "bg-r-home", placed: e.placed, writable });
            }
        }
        (st.cores.local.clone(), by_node)
    };
    for (n, es) in by_node {
        if es.len() < 2 {
            continue;
        }
        let cands: Vec<Cand> = es.iter().map(|e| Cand { core: &e.core, doc: &e.name, home: e.home, placed: e.placed }).collect();
        let drops = rank::repairs(&local, n.core().unwrap_or(""), &cands, |i| es[i].writable);
        let key = n.key();
        for i in drops {
            let e = &es[i];
            let _ = inner.update(&e.m, &e.name, |c| Ok(ops::node_drop(c, &key, e.placed))).await;
        }
    }
}

/// Recompute attention and resume offers; tell what changed. Returns when
/// to recompute next, if a rule asked.
fn recompute(inner: &Inner, tell: bool) -> Option<u64> {
    let now = now_ms();
    {
        let mut st = inner.lock();
        let ends: Vec<(Addr, u64)> = st.terminals.values().filter_map(|t| Some((t.addr.clone(), attention::ended_at(&Facts::of(t))?))).collect();
        for (a, e) in ends {
            if st.saw_end.get(&a).is_none_or(|(at, _)| *at != e) {
                st.saw_end.insert(a, (e, now));
            }
        }
    }
    let world = inner.world();
    let mut next: Option<u64> = None;
    let mut changes = Vec::new();
    {
        let mut st = inner.lock();
        let addrs: Vec<Addr> = st.terminals.keys().cloned().collect();
        for a in addrs {
            let att = attention::attention(&world, &a, now);
            if let Some(r) = att.recheck_ms {
                next = Some(next.map_or(r, |n: u64| n.min(r)));
            }
            if st.told.get(&a) != Some(&att) {
                st.told.insert(a.clone(), att.clone());
                changes.push(Change::Attention { terminal: a, attention: att });
            }
        }
        let gone: Vec<Addr> = st.told.keys().filter(|a| !st.terminals.contains_key(a)).cloned().collect();
        for g in gone {
            st.told.remove(&g);
        }
        // Resume offers.
        let claims: BTreeMap<Machine, BTreeMap<String, doc::Claim>> =
            st.docs.iter().filter(|((_, n), _)| n == keys::RESTORE).map(|((m, _), c)| (m.clone(), doc::claims(&c.value))).collect();
        let offered: BTreeSet<Addr> =
            st.terminals.values().filter(|t| resume::offered(t, claims.get(&t.addr.machine).and_then(|c| c.get(&t.addr.id))).is_some()).map(|t| t.addr.clone()).collect();
        for a in offered.difference(&st.offered) {
            changes.push(Change::ResumeOffered { terminal: a.clone() });
        }
        for a in st.offered.difference(&offered) {
            changes.push(Change::ResumeWithdrawn { terminal: a.clone() });
        }
        st.offered = offered;
    }
    if tell {
        for c in changes {
            inner.emit(c);
        }
    }
    next
}

#[cfg(test)]
mod tests {
    use super::{ended, region_id};

    #[test]
    fn a_region_id_loses_the_prefix_once() {
        assert_eq!(region_id("bg-r-k3f9"), "k3f9");
        assert_eq!(region_id("bg-r-bg-r-k3f9"), "bg-r-k3f9");
    }

    #[test]
    fn the_loops_end_is_told_unless_asked_or_told_already() {
        assert_eq!(ended(|| None), None);
        assert_eq!(ended(|| Some("hc's event stream closed".into())).as_deref(), Some("hc's event stream closed"));
        assert_eq!(ended(|| panic!("boom")).as_deref(), Some("panicked: boom"));
        assert_eq!(ended(|| panic!("boom {}", 7)).as_deref(), Some("panicked: boom 7"));
        assert_eq!(ended(|| std::panic::panic_any(7_u8)).as_deref(), Some("panicked: (no message)"));
    }
}

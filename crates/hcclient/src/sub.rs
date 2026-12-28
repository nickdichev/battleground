//! A subscription: its `events.subscribe` channel, the queue the caller
//! reads, and the credit that keeps that queue bounded.
//!
//! hc sends an events channel at most 256 KiB ahead of the credit it got
//! back. Credit goes back as the caller **takes** events, not as they
//! arrive, so a slow reader holds at most that much here; hc keeps the rest
//! and, when its own buffer overflows, drops it and sends `missed` (verified
//! against 0.1.23: a stalled subscriber doesn't hold up calls, and `missed`
//! came after some 40 000 queued events). Events the client makes itself
//! carry no credit; they are coalesced instead (see [`SubShared::push_own`]).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::conn::{Core, Route, State};
use crate::events::{self, Note};
use crate::{Event, Filter, Resync, TerminalInfo, frame};

/// A line still incomplete after this many bytes gets its credit early, so
/// one line bigger than hc's window (a `missed` snapshot of many terminals)
/// can't stall its own channel.
const LONG_LINE: usize = 64 << 10;

/// Credit is returned in pieces of at least this, or when the queue empties.
const CREDIT_BATCH: usize = 8 << 10;

pub(crate) struct SubShared {
    pub key: u64,
    pub filter: Filter,
    pub st: Mutex<SubSt>,
    /// A leaf lock: nothing else is taken while it is held.
    q: Mutex<Queue>,
    ready: event_listener::Event,
}

#[derive(Default)]
pub(crate) struct SubSt {
    pub epoch: u64,
    pub channel: Option<u32>,
    buf: Vec<u8>,
    /// Bytes at the start of `buf` (a long partial line) already credited.
    ahead: usize,
    /// Events at or below this sequence predate the last snapshot.
    floor: u64,
    /// Credit for taken events not sent yet.
    owed: usize,
    /// Subscribing again failed on this connection, and the caller was told.
    pub failing: bool,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Queued>,
    closed: bool,
}

struct Queued {
    event: Event,
    /// hc's bytes this event came in, credited when it is taken. `None`:
    /// made by the client.
    credit: Option<Credit>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Credit {
    epoch: u64,
    channel: u32,
    bytes: usize,
}

impl SubShared {
    pub fn new(key: u64, filter: Filter) -> Arc<Self> {
        Arc::new(SubShared { key, filter, st: Mutex::default(), q: Mutex::default(), ready: event_listener::Event::new() })
    }

    pub fn is_closed(&self) -> bool {
        self.q.lock().unwrap().closed
    }

    /// No more events: the caller's `recv` returns what is queued, then
    /// `None`.
    pub fn shut(&self) {
        self.q.lock().unwrap().closed = true;
        self.ready.notify(usize::MAX);
    }

    /// The subscription is dropped (or its subscribe was cancelled): forget
    /// it, close hc's channel, end the queue. Under the state lock.
    pub fn close(&self, st: &mut State) {
        st.subs.remove(&self.key);
        let mut s = self.st.lock().unwrap();
        if let Some(ch) = s.channel.take()
            && st.live_epoch() == Some(s.epoch)
        {
            st.routes.remove(&ch);
            st.send(s.epoch, frame::encode(ch, frame::CLOSE, b""));
        }
        drop(s);
        self.shut();
    }

    /// The subscribe reply (conn thread, under the state lock): route its
    /// channel here and queue the snapshot. False, and hc's channel closed,
    /// when the subscription was dropped or cancelled meanwhile.
    pub fn started(self: &Arc<Self>, v: &Value, st: &mut State, epoch: u64, why: Resync) -> bool {
        let ch = v.get("channel").and_then(Value::as_u64).map(|c| c as u32);
        if self.is_closed() {
            if let Some(ch) = ch {
                st.send(epoch, frame::encode(ch, frame::CLOSE, b""));
            }
            return false;
        }
        let mut s = self.st.lock().unwrap();
        // Subscribed twice on one connection (a subscribe racing a
        // restore): the older channel goes, at hc too.
        if let Some(old) = s.channel.take()
            && s.epoch == epoch
        {
            st.routes.remove(&old);
            st.send(epoch, frame::encode(old, frame::CLOSE, b""));
        }
        if let Some(ch) = ch {
            s.channel = Some(ch);
            st.routes.insert(ch, Route::Sub(self.clone()));
        }
        s.epoch = epoch;
        s.buf.clear();
        s.ahead = 0;
        s.owed = 0;
        s.failing = false;
        s.floor = v.get("seq").and_then(Value::as_u64).unwrap_or(0);
        drop(s);
        self.push_own(Event::Resync { why, terminals: TerminalInfo::list(v.get("terminals")) });
        st.subs.insert(self.key, self.clone());
        true
    }

    /// Bytes from its channel, parsed outside the state lock (conn thread).
    /// Returns the bytes to credit at once: lines that give the caller
    /// nothing (heartbeats, events older than the snapshot), and the early
    /// part of a very long line.
    pub fn feed(&self, epoch: u64, channel: u32, bytes: &[u8]) -> (usize, Vec<String>) {
        let mut s = self.st.lock().unwrap();
        if s.channel != Some(channel) || s.epoch != epoch {
            // Closed meanwhile: hc gets no more credit for it.
            return (0, Vec::new());
        }
        s.buf.extend_from_slice(bytes);
        let mut now = 0;
        let mut about = Vec::new();
        let mut from = 0;
        while let Some(i) = s.buf[from..].iter().position(|&b| b == b'\n') {
            let end = from + i + 1;
            let owed = (end - from).saturating_sub(std::mem::take(&mut s.ahead));
            let credit = Some(Credit { epoch, channel, bytes: owed });
            match serde_json::from_slice::<Value>(&s.buf[from..end]).map(|v| events::parse(&v)) {
                Ok(Note::Event { seq, event }) if seq == 0 || seq > s.floor => {
                    if let Some(m) = event.remote_machine()
                        && !about.iter().any(|a| a == m)
                    {
                        about.push(m.to_string());
                    }
                    self.push(*event, credit)
                }
                Ok(Note::Missed { seq, terminals }) => {
                    s.floor = seq;
                    self.push(Event::Resync { why: Resync::Missed, terminals }, credit);
                }
                _ => now += owed,
            }
            from = end;
        }
        s.buf.drain(..from);
        if s.buf.len() >= s.ahead + LONG_LINE {
            now += s.buf.len() - s.ahead;
            s.ahead = s.buf.len();
        }
        (now, about)
    }

    fn push(&self, event: Event, credit: Option<Credit>) {
        let mut q = self.q.lock().unwrap();
        if q.closed {
            return;
        }
        q.items.push_back(Queued { event, credit });
        drop(q);
        self.ready.notify(usize::MAX);
    }

    /// An event the client made (machines, its own connection): no credit
    /// bounds these, so a newer one replaces a waiting one of the same kind
    /// (the latest `Machine` per name, one `Disconnected`, one
    /// `Resync { Reconnected }`), and the queue can't grow from them.
    pub fn push_own(&self, e: Event) {
        let mut q = self.q.lock().unwrap();
        if q.closed {
            return;
        }
        let replaces = |o: &Queued| {
            o.credit.is_none()
                && match (&o.event, &e) {
                    (Event::Machine { name: a, .. }, Event::Machine { name: b, .. }) => a == b,
                    (Event::Disconnected { .. }, Event::Disconnected { .. }) => true,
                    (Event::Resync { why: Resync::Reconnected, .. }, Event::Resync { why: Resync::Reconnected, .. }) => true,
                    _ => false,
                }
        };
        q.items.retain(|o| !replaces(o));
        q.items.push_back(Queued { event: e, credit: None });
        drop(q);
        self.ready.notify(usize::MAX);
    }

    fn pop(&self) -> Option<(Event, Option<Credit>, bool)> {
        let mut q = self.q.lock().unwrap();
        let item = q.items.pop_front()?;
        Some((item.event, item.credit, q.items.is_empty()))
    }

    fn len(&self) -> usize {
        self.q.lock().unwrap().items.len()
    }
}

/// A stream of [`Event`]s. Dropping it unsubscribes.
///
/// Events wait here until taken, at most hc's 256 KiB window of them plus a
/// few the client makes itself and up to one large `missed` snapshot (a
/// line over 64 KiB is credited before it is whole, so it can't stall its
/// own channel): a reader that stops makes hc hold the rest, and a reader
/// that falls far behind gets `Resync { Missed }`.
pub struct Subscription {
    pub(crate) shared: Arc<SubShared>,
    pub(crate) core: Arc<Core>,
    pub(crate) _client: crate::client::Keep,
}

impl Subscription {
    /// The next event; `None` once the client is closed (or, after
    /// [`Event::Failed`], this subscription).
    pub async fn recv(&self) -> Option<Event> {
        loop {
            let listener = self.shared.ready.listen();
            if let Some(e) = self.try_recv() {
                return Some(e);
            }
            if self.shared.is_closed() {
                return None;
            }
            listener.await;
        }
    }

    pub fn try_recv(&self) -> Option<Event> {
        let (event, credit, empty) = self.shared.pop()?;
        if let Some(c) = credit {
            let st = self.core.lock();
            let mut s = self.shared.st.lock().unwrap();
            if s.channel == Some(c.channel) && s.epoch == c.epoch {
                s.owed += c.bytes;
                if s.owed >= CREDIT_BATCH || empty {
                    st.send(c.epoch, frame::credit(c.channel, std::mem::take(&mut s.owed)));
                }
            }
        }
        Some(event)
    }

    /// How many events are waiting.
    pub fn queued(&self) -> usize {
        self.shared.len()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.shared.close(&mut self.core.lock());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Machine;

    fn routed(epoch: u64, channel: u32) -> Arc<SubShared> {
        let s = SubShared::new(1, Filter::all());
        {
            let mut st = s.st.lock().unwrap();
            st.epoch = epoch;
            st.channel = Some(channel);
        }
        s
    }

    fn items(s: &SubShared) -> Vec<(Event, Option<Credit>)> {
        std::iter::from_fn(|| s.pop().map(|(e, c, _)| (e, c))).collect()
    }

    #[test]
    fn credit_follows_the_lines_that_carry_events() {
        let s = routed(3, 7);
        let doc = br#"{"jsonrpc":"2.0","method":"event","params":{"data":{"name":"d","version":1},"machine":"b","seq":9,"type":"doc"}}"#;
        let beat = br#"{"jsonrpc":"2.0","method":"heartbeat","params":{"seq":9}}"#;
        let mut bytes = doc.to_vec();
        bytes.push(b'\n');
        bytes.extend_from_slice(beat);
        bytes.push(b'\n');
        // Split inside the first line: nothing is lost or counted twice.
        let (first, none) = s.feed(3, 7, &bytes[..20]);
        let (rest, about) = s.feed(3, 7, &bytes[20..]);
        assert_eq!(first + rest, beat.len() + 1, "the heartbeat is credited at once");
        // An event about b: heard from b.
        assert!(none.is_empty());
        assert_eq!(about, ["b"]);
        let got = items(&s);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, Some(Credit { epoch: 3, channel: 7, bytes: doc.len() + 1 }));
        // Another connection's bytes, or a closed channel: ignored.
        assert_eq!(s.feed(4, 7, &bytes).0, 0);
        assert!(items(&s).is_empty());
    }

    #[test]
    fn a_long_line_is_credited_before_it_ends() {
        let s = routed(1, 2);
        let head = br#"{"jsonrpc":"2.0","method":"missed","params":{"seq":5,"terminals":[],"pad":""#;
        let mut line = head.to_vec();
        line.extend(std::iter::repeat_n(b'x', LONG_LINE + 10));
        let (early, _) = s.feed(1, 2, &line);
        assert_eq!(early, line.len(), "the partial line is credited once it's long");
        let (late, _) = s.feed(1, 2, b"\"}}\n");
        assert_eq!(late, 0);
        let got = items(&s);
        assert!(matches!(got[0], (Event::Resync { why: Resync::Missed, .. }, Some(Credit { bytes: 4, .. }))), "{:?}", got[0].1);
    }

    #[test]
    fn events_the_client_makes_are_coalesced() {
        let s = SubShared::new(1, Filter::all());
        let m = |n: &str| Event::Machine { name: n.into(), after: None };
        for _ in 0..1000 {
            s.push_own(m("b"));
            s.push_own(Event::Disconnected { why: "x".into() });
            s.push_own(Event::Resync { why: Resync::Reconnected, terminals: vec![] });
        }
        s.push_own(m("c"));
        s.push(Event::Doc { machine: Machine::Local, name: "d".into(), version: 1 }, Some(Credit { epoch: 1, channel: 1, bytes: 9 }));
        s.push_own(m("b"));
        let kinds: Vec<String> = items(&s)
            .into_iter()
            .map(|(e, _)| match e {
                Event::Machine { name, .. } => format!("m:{name}"),
                Event::Disconnected { .. } => "disc".into(),
                Event::Resync { .. } => "resync".into(),
                Event::Doc { .. } => "doc".into(),
                e => format!("{e:?}"),
            })
            .collect();
        assert_eq!(kinds, ["disc", "resync", "m:c", "doc", "m:b"]);
        s.shut();
        s.push_own(m("b"));
        assert_eq!(s.len(), 0);
    }
}

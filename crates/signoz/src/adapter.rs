//! The source protocol on stdio, for SigNoz (`docs/architecture/sources.md`,
//! Wire protocol; topic `signoz`).
//!
//! Two threads share one [`Adapter`]: the main one reads the client's frames
//! ([`Adapter::handle`]), a poller hands in each poll ([`Adapter::polled`]).
//! Every write to stdout happens under the one lock, so a push can't come
//! before the join's reply, and frames never interleave.
//!
//! - **The join** waits for the first poll (up to [`JOIN_WAIT`]). If it
//!   worked, the reply is the snapshot; if not, the join is refused with
//!   SigNoz's reason, which `bgr source list` and the app show. The client
//!   then restarts the adapter with its usual backoff.
//! - **Pushes** are the records [`Tracker::update`] returns, after the join.
//! - **Ending with a reason:** a refused key at once, or [`FAILS`] failed
//!   polls in a row, ends the session with `phx_error` and the reason, so a
//!   connected source is never showing stale alerts.
//! - `read` and `action` are refused: `bgr read` falls back to
//!   Battleground's own text, and there are no actions yet.

use std::io::Write;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use battleground_source::frame::Frame;
use serde_json::{Value, json};

use crate::api::Failure;
use crate::rules::Rule;
use crate::track::Tracker;

pub const TOPIC: &str = "signoz";
/// How long a join waits for the first poll (the client gives up at 10 s).
pub const JOIN_WAIT: Duration = Duration::from_secs(8);
/// Failed polls in a row that end a session.
pub const FAILS: u32 = 3;

struct Inner<W> {
    out: W,
    tracker: Tracker,
    /// The last poll: `None` before the first.
    last: Option<Result<(), Failure>>,
    /// Failed polls in a row.
    failures: u32,
    /// The join's ref while a session is on.
    joined: Option<String>,
}

pub struct Adapter<W: Write> {
    inner: Mutex<Inner<W>>,
    polled: Condvar,
    /// SigNoz's address, reported in the snapshot's `source`.
    base: String,
}

impl<W: Write> Adapter<W> {
    pub fn new(out: W, base: &str) -> Adapter<W> {
        Adapter {
            inner: Mutex::new(Inner { out, tracker: Tracker::new(base), last: None, failures: 0, joined: None }),
            polled: Condvar::new(),
            base: base.trim_end_matches('/').to_string(),
        }
    }

    fn send(inner: &mut Inner<W>, f: &Frame) {
        // A write that fails means the client is gone; stdin's end follows.
        let _ = writeln!(inner.out, "{}", f.encode()).and_then(|()| inner.out.flush());
    }

    /// One poll's outcome, at `now` (unix seconds).
    pub fn polled(&self, r: Result<Vec<Rule>, Failure>, now: u64) {
        let mut g = self.inner.lock().unwrap();
        match r {
            Ok(rules) => {
                let changes = g.tracker.update(rules, now);
                g.failures = 0;
                g.last = Some(Ok(()));
                if let Some(join_ref) = g.joined.clone() {
                    for a in changes {
                        Self::send(&mut g, &Frame::new(Some(&join_ref), None, TOPIC, "alert", json!({ "alert": a })));
                    }
                }
            }
            Err(f) => {
                g.failures = g.failures.saturating_add(1);
                let end = match &f {
                    Failure::Refused(why) => Some(why.clone()),
                    Failure::Other(why) if g.failures >= FAILS => Some(format!("SigNoz failed {} polls in a row; the last: {why}", g.failures)),
                    Failure::Other(_) => None,
                };
                g.last = Some(Err(f));
                if let (Some(why), Some(join_ref)) = (end, g.joined.clone()) {
                    g.joined = None;
                    Self::send(&mut g, &Frame::new(Some(&join_ref), Some(&join_ref), TOPIC, "phx_error", json!({ "reason": why })));
                }
            }
        }
        drop(g);
        self.polled.notify_all();
    }

    /// One line from the client.
    pub fn handle(&self, line: &str) {
        let Ok(f) = Frame::decode(line) else { return };
        let reply = |status: &str, v: Value| Frame::reply_to(&f, status, v);
        let out = match (f.topic.as_str(), f.event.as_str()) {
            ("phoenix", "heartbeat") | (_, "phx_leave") => reply("ok", json!({})),
            (TOPIC, "phx_join") => return self.join(&f),
            (TOPIC, "action") => reply("error", json!({"reason": "SigNoz nodes take no actions"})),
            (_, event) => reply("error", json!({"reason": format!("unknown event {event:?}")})),
        };
        Self::send(&mut self.inner.lock().unwrap(), &out);
    }

    fn join(&self, f: &Frame) {
        let g = self.inner.lock().unwrap();
        // Lock order: the condvar wait takes and gives back this one lock only.
        let (mut g, _) = self.polled.wait_timeout_while(g, JOIN_WAIT, |i| i.last.is_none()).unwrap();
        let out = match &g.last {
            Some(Ok(())) => {
                g.joined = f.join_ref.clone().or_else(|| f.r#ref.clone());
                Frame::reply_to(f, "ok", json!({ "source": {"name": "signoz", "protocol": 1, "signoz": self.base}, "alerts": g.tracker.active() }))
            }
            Some(Err(why)) => Frame::reply_to(f, "error", json!({ "reason": why.text() })),
            None => Frame::reply_to(f, "error", json!({ "reason": format!("SigNoz didn't answer within {} s", JOIN_WAIT.as_secs()) })),
        };
        Self::send(&mut g, &out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, state: &str) -> Rule {
        Rule { id: id.into(), name: format!("rule {id}"), state: state.into(), ..Rule::default() }
    }

    fn frames(a: &Adapter<Vec<u8>>) -> Vec<Frame> {
        let mut g = a.inner.lock().unwrap();
        let text = String::from_utf8(std::mem::take(&mut g.out)).unwrap();
        text.lines().map(|l| Frame::decode(l).unwrap()).collect()
    }

    const JOIN: &str = r#"["1","1","signoz","phx_join",{}]"#;

    #[test]
    fn a_join_after_a_good_poll_is_the_snapshot_then_changes_are_pushed() {
        let a = Adapter::new(Vec::new(), "https://x.us2.signoz.cloud");
        a.polled(Ok(vec![rule("r1", "firing"), rule("r2", "inactive")]), 100);
        assert!(frames(&a).is_empty(), "nothing is pushed before the join");
        a.handle(JOIN);
        let out = frames(&a);
        let (status, resp) = out[0].reply().unwrap();
        assert_eq!(status, "ok");
        assert_eq!(resp["source"]["signoz"], "https://x.us2.signoz.cloud");
        assert_eq!(resp["alerts"].as_array().unwrap().len(), 1);
        assert_eq!(resp["alerts"][0]["id"], "alert/r1");

        a.polled(Ok(vec![]), 130);
        let out = frames(&a);
        assert_eq!((out[0].event.as_str(), out[0].join_ref.as_deref()), ("alert", Some("1")));
        assert_eq!(out[0].payload["alert"]["state"], "inactive");
    }

    #[test]
    fn a_join_after_a_refusal_is_refused_with_the_reason() {
        let a = Adapter::new(Vec::new(), "https://x");
        a.polled(Err(Failure::Refused("SigNoz refused the key (HTTP 401): check $K".into())), 1);
        a.handle(JOIN);
        let out = frames(&a);
        assert_eq!(out[0].reply().unwrap(), ("error", &json!({"reason": "SigNoz refused the key (HTTP 401): check $K"})));
    }

    #[test]
    fn failures_end_the_session_with_a_reason_after_three_or_a_refusal_at_once() {
        let a = Adapter::new(Vec::new(), "https://x");
        a.polled(Ok(vec![rule("r1", "firing")]), 1);
        a.handle(JOIN);
        frames(&a);
        a.polled(Err(Failure::Other("SigNoz answered HTTP 503: busy".into())), 2);
        a.polled(Err(Failure::Other("SigNoz answered HTTP 503: busy".into())), 3);
        assert!(frames(&a).is_empty(), "two failures: still on");
        a.polled(Ok(vec![rule("r1", "firing")]), 4);
        a.polled(Err(Failure::Other("x".into())), 5);
        a.polled(Err(Failure::Other("x".into())), 6);
        assert!(frames(&a).is_empty(), "a good poll resets the count");
        a.polled(Err(Failure::Other("SigNoz is unreachable: timed out".into())), 7);
        let out = frames(&a);
        assert_eq!(out[0].event, "phx_error");
        assert_eq!(out[0].payload["reason"], "SigNoz failed 3 polls in a row; the last: SigNoz is unreachable: timed out");
        // Nothing more goes to a session that ended.
        a.polled(Ok(vec![]), 8);
        assert!(frames(&a).is_empty());

        let b = Adapter::new(Vec::new(), "https://x");
        b.polled(Ok(vec![]), 1);
        b.handle(JOIN);
        frames(&b);
        b.polled(Err(Failure::Refused("SigNoz refused the key (HTTP 403): check $K".into())), 2);
        assert_eq!(frames(&b)[0].payload["reason"], "SigNoz refused the key (HTTP 403): check $K");
    }

    #[test]
    fn other_events() {
        let a = Adapter::new(Vec::new(), "https://x");
        a.handle(r#"[null,"2","phoenix","heartbeat",{}]"#);
        a.handle(r#"["1","3","signoz","read",{"node":"alert/r1"}]"#);
        a.handle(r#"["1","4","signoz","action",{"node":"alert/r1","action":"silence"}]"#);
        a.handle("not a frame");
        let out = frames(&a);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].reply().unwrap().0, "ok");
        assert_eq!(out[1].reply().unwrap().1["reason"], "unknown event \"read\"");
        assert_eq!(out[2].reply().unwrap().1["reason"], "SigNoz nodes take no actions");
    }

    #[test]
    fn a_join_with_no_poll_yet_waits_then_answers() {
        let a = std::sync::Arc::new(Adapter::new(Vec::new(), "https://x"));
        let b = a.clone();
        let t = std::thread::spawn(move || b.handle(JOIN));
        std::thread::sleep(Duration::from_millis(100));
        a.polled(Ok(vec![rule("r1", "pending")]), 1);
        t.join().unwrap();
        assert_eq!(frames(&a)[0].reply().unwrap().1["alerts"][0]["state"], "pending");
    }
}

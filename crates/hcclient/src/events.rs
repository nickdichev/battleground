//! Change events: hc's `events.subscribe`, plus what this client learns by
//! itself (machine lines, its own reconnects).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::{Addr, Exit, Foreground, Machine, MachineInfo, Status, TerminalInfo};

/// What to hear about (`events.subscribe`). The default hears everything:
/// every terminal and every document, here and on every connected machine.
/// Naming documents narrows: documents alone hear only them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    /// Document names; a name ending in `*` is a prefix. Names match on
    /// every machine (`bg-*` hears `bg-cards` here and on `box`).
    pub docs: Vec<String>,
    pub terminal: Option<Addr>,
    pub labels: BTreeMap<String, String>,
    pub children_of: Option<Addr>,
}

impl Filter {
    pub fn all() -> Self {
        Filter::default()
    }

    pub fn docs<S: Into<String>>(names: impl IntoIterator<Item = S>) -> Self {
        Filter { docs: names.into_iter().map(Into::into).collect(), ..Filter::default() }
    }

    pub(crate) fn params(&self) -> Value {
        let mut p = serde_json::Map::new();
        if !self.docs.is_empty() {
            p.insert("docs".into(), self.docs.clone().into());
        }
        if let Some(t) = &self.terminal {
            p.insert("terminal".into(), t.to_string().into());
        }
        if !self.labels.is_empty() {
            p.insert("labels".into(), serde_json::to_value(&self.labels).unwrap());
        }
        if let Some(t) = &self.children_of {
            p.insert("children_of".into(), t.to_string().into());
        }
        Value::Object(p)
    }
}

/// Why everything has to be read again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resync {
    /// The subscription just started: `terminals` is the first snapshot.
    Start,
    /// hc's `missed`: this subscriber fell behind, or a machine's line came
    /// back. **Changes made meanwhile are not replayed**, documents
    /// included, on any machine: re-read every document you keep.
    Missed,
    /// This client lost its connection to the local core and has made a new
    /// one. Same as `Missed`.
    Reconnected,
}

/// One change.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Re-read everything: terminals from `terminals` (a fresh snapshot of
    /// what the filter matches), documents with `doc_get` on each machine.
    Resync {
        why: Resync,
        terminals: Vec<TerminalInfo>,
    },
    Terminal {
        addr: Addr,
        change: Change,
    },
    /// A document was written; read it with `doc_get(machine, name)`.
    Doc {
        machine: Machine,
        name: String,
        version: u64,
    },
    /// A machine's line changed (from polling `machine.list`, which hc sends
    /// no event for, or from the client's own probe finding it silent), or
    /// it was added or removed. `after: None`: removed. Only the latest one
    /// per machine waits in a subscription's queue.
    Machine {
        name: String,
        after: Option<MachineInfo>,
    },
    /// The connection to the local core dropped. The client reconnects by
    /// itself, and a `Resync { why: Reconnected }` follows once it's back.
    Disconnected {
        why: String,
    },
    /// The client gave up reconnecting (the transport says retrying is
    /// pointless, or the core is too old), or this subscription can't be
    /// made again (its filter names a terminal or machine that is gone).
    /// Nothing more follows.
    Failed {
        why: String,
    },
}

impl Event {
    /// The other machine an event of hc's came from, if any.
    pub(crate) fn remote_machine(&self) -> Option<&str> {
        match self {
            Event::Terminal { addr, .. } => addr.machine.on(),
            Event::Doc { machine, .. } => machine.on(),
            _ => None,
        }
    }
}

/// What changed about a terminal.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Created(Box<TerminalInfo>),
    /// A kept terminal came back after loss (new program). Reattach.
    Restarted(Box<TerminalInfo>),
    Finished(Exit),
    Removed,
    /// Its program was lost (holder gone, crash). A kept one restarts.
    Lost(Value),
    Size {
        cols: u16,
        rows: u16,
    },
    /// The whole label set after the change.
    Labels(BTreeMap<String, String>),
    Title(String),
    Status(Option<Status>),
    Foreground(Option<Foreground>),
    /// keep, turn, and kinds this client doesn't type.
    Other {
        kind: String,
        data: Value,
    },
}

/// One line from an events channel. The event is boxed: it is much bigger
/// than the other variants (an `Event::Machine` carries a whole record).
pub(crate) enum Note {
    Event { seq: u64, event: Box<Event> },
    Missed { seq: u64, terminals: Vec<TerminalInfo> },
    Ignore,
}

pub(crate) fn parse(v: &Value) -> Note {
    let params = &v["params"];
    match v.get("method").and_then(Value::as_str) {
        Some("missed") => {
            return Note::Missed { seq: params["seq"].as_u64().unwrap_or(0), terminals: TerminalInfo::list(params.get("terminals")) };
        }
        Some("event") => {}
        _ => return Note::Ignore,
    }
    let seq = params["seq"].as_u64().unwrap_or(0);
    let kind = params["type"].as_str().unwrap_or("");
    let data = &params["data"];
    if kind == "doc" {
        let Some(name) = data["name"].as_str() else {
            return Note::Ignore;
        };
        let machine = Machine::from_field(params.get("machine").and_then(Value::as_str));
        return Note::Event { seq, event: Box::new(Event::Doc { machine, name: name.into(), version: data["version"].as_u64().unwrap_or(0) }) };
    }
    let Some(addr) = params["terminal"].as_str().and_then(Addr::parse) else {
        return Note::Ignore;
    };
    let record = || TerminalInfo::from_value(data).map(Box::new);
    let change = match kind {
        "created" => match record() {
            Some(r) => Change::Created(r),
            None => Change::Other { kind: kind.into(), data: data.clone() },
        },
        "restarted" => match record() {
            Some(r) => Change::Restarted(r),
            None => Change::Other { kind: kind.into(), data: data.clone() },
        },
        "finished" => Change::Finished(Exit::from_value(data)),
        "removed" => Change::Removed,
        "lost" => Change::Lost(data.clone()),
        "size" => Change::Size { cols: data["cols"].as_u64().unwrap_or(0) as u16, rows: data["rows"].as_u64().unwrap_or(0) as u16 },
        "labels" => Change::Labels(
            data["labels"].as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.into()))).collect()).unwrap_or_default(),
        ),
        "title" => Change::Title(data["title"].as_str().unwrap_or("").into()),
        "status" => Change::Status(data.get("status").filter(|s| s.is_object()).and_then(|s| serde_json::from_value(s.clone()).ok())),
        "foreground" => Change::Foreground(Some(data).filter(|d| d.is_object()).and_then(|d| serde_json::from_value(d.clone()).ok())),
        _ => Change::Other { kind: kind.into(), data: data.clone() },
    };
    Note::Event { seq, event: Box::new(Event::Terminal { addr, change }) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(line: &str) -> Event {
        match parse(&serde_json::from_str(line).unwrap()) {
            Note::Event { event, .. } => *event,
            _ => panic!("not an event: {line}"),
        }
    }

    /// Lines as hc 0.1.23 sent them.
    #[test]
    fn hc_events_are_typed() {
        assert_eq!(
            event(r#"{"jsonrpc":"2.0","method":"event","params":{"data":{"name":"d","version":1},"machine":"b","seq":9,"type":"doc"}}"#),
            Event::Doc { machine: Machine::named("b"), name: "d".into(), version: 1 }
        );
        assert_eq!(
            event(r#"{"jsonrpc":"2.0","method":"event","params":{"data":{"name":"x","version":1},"seq":6,"type":"doc"}}"#),
            Event::Doc { machine: Machine::Local, name: "x".into(), version: 1 }
        );
        assert_eq!(
            event(
                r#"{"jsonrpc":"2.0","method":"event","params":{"data":{"exit_code":3,"finished_ms":17,"reason":"exited","signal":null},"seq":5,"terminal":"b/t1","type":"finished"}}"#
            ),
            Event::Terminal {
                addr: Addr::on(Machine::named("b"), "t1"),
                change: Change::Finished(Exit { exit_code: Some(3), signal: None, reason: Some("exited".into()), finished_ms: Some(17) })
            }
        );
        assert_eq!(
            event(r#"{"jsonrpc":"2.0","method":"event","params":{"data":{"labels":{"j":"2"}},"seq":4,"terminal":"t2","type":"labels"}}"#),
            Event::Terminal { addr: Addr::local("t2"), change: Change::Labels([("j".to_string(), "2".to_string())].into()) }
        );
        assert_eq!(
            event(r#"{"jsonrpc":"2.0","method":"event","params":{"data":{"cols":100,"rows":30},"seq":4,"terminal":"t1","type":"size"}}"#),
            Event::Terminal { addr: Addr::local("t1"), change: Change::Size { cols: 100, rows: 30 } }
        );
        let Event::Terminal { change: Change::Status(Some(s)), .. } = event(
            r#"{"jsonrpc":"2.0","method":"event","params":{"data":{"records":{},"reported":true,"status":{"state":"working"},"status_ms":1},"seq":2,"terminal":"t2","type":"status"}}"#,
        ) else {
            panic!()
        };
        assert_eq!(s.state, "working");
        let missed = json!({"jsonrpc":"2.0","method":"missed","params":{"seq":6,"terminals":[{"address":"b/t1","state":"live","labels":{},"argv":["cat"],"cwd":"/","cols":80,"rows":24,"created_ms":1,"screen":"exact"}]}});
        let Note::Missed { seq: 6, terminals } = parse(&missed) else { panic!() };
        assert_eq!(terminals[0].addr.to_string(), "b/t1");
        assert!(matches!(parse(&json!({"jsonrpc":"2.0","method":"heartbeat","params":{}})), Note::Ignore));
    }

    #[test]
    fn filters_become_params() {
        assert_eq!(Filter::all().params(), json!({}));
        assert_eq!(Filter::docs(["bg-*"]).params(), json!({"docs": ["bg-*"]}));
    }
}

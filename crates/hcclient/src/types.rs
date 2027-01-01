//! What herdr-core reports, typed. Field names follow `hc schema` (0.1.23).

use std::collections::BTreeMap;
use std::fmt;

use serde::Deserialize;
use serde_json::Value;

use crate::{Addr, Machine};

/// An hc version, `major.minor.patch`. A suffix (`-dev`) is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let core = s.trim().trim_start_matches('v').split(['-', '+']).next()?;
        let mut parts = core.split('.').map(|p| p.parse::<u64>().ok());
        let v = Version(parts.next()??, parts.next().unwrap_or(Some(0))?, parts.next().unwrap_or(Some(0))?);
        parts.next().is_none().then_some(v)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The local core, from its `hello`.
#[derive(Clone, Debug, PartialEq)]
pub struct CoreInfo {
    /// Permanent random id.
    pub id: String,
    /// What the core calls itself: its machine's host name by default. This
    /// is the name to show for this machine (not the client's `hostname`).
    pub name: String,
    pub version: String,
    pub features: Vec<String>,
}

/// A program's own word for what it is doing (OSC 7501). Nothing is
/// translated.
#[derive(Clone, Debug, PartialEq, Deserialize, Default)]
pub struct Status {
    /// idle, working, done, blocked or error.
    pub state: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub msg: String,
    #[serde(default)]
    pub progress: Option<u64>,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub title: String,
}

/// What runs in a terminal right now.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Foreground {
    pub pid: u64,
    pub name: String,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: String,
}

/// One terminal, live or finished (hc's `Terminal`).
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalInfo {
    pub addr: Addr,
    pub name: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub argv: Vec<String>,
    /// The folder it was started in; [`Foreground::cwd`] is where it is now.
    pub cwd: String,
    /// `live` or `finished`.
    pub state: String,
    pub cols: u16,
    pub rows: u16,
    pub pid: Option<u64>,
    pub title: String,
    pub status: Option<Status>,
    pub status_ms: Option<u64>,
    pub foreground: Option<Foreground>,
    pub exit_code: Option<i64>,
    pub signal: Option<i64>,
    /// Why it ended or is pending: exited, killed, server_stop, ….
    pub reason: Option<String>,
    pub keep: bool,
    pub created_ms: u64,
    pub finished_ms: Option<u64>,
    /// The terminal that started it, set once at start and never changed
    /// (labels can't): as hc writes it relative to this reader, `t3`,
    /// `box/t3`, or `<core id>/t3` for a core this one hasn't added.
    /// Parse it with [`Addr::parse`]; a 32-hex machine part is a core id.
    pub parent: Option<String>,
    /// Started with `--die-with-parent`.
    pub die_with_parent: bool,
    /// Goes up each time the program's OSC 7501 root status leaves
    /// `working` (a permission prompt included). Labels and hooks don't
    /// move it.
    pub turn: u64,
    /// The program has sent an OSC 7501 report at some point.
    pub reported: bool,
    /// The whole record, for fields not typed here.
    pub raw: Value,
}

impl TerminalInfo {
    pub fn is_live(&self) -> bool {
        self.state == "live"
    }

    pub(crate) fn from_value(v: &Value) -> Option<Self> {
        let addr = Addr::parse(v.get("address")?.as_str()?)?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let u = |k: &str| v.get(k).and_then(Value::as_u64);
        let i = |k: &str| v.get(k).and_then(Value::as_i64);
        let labels = v.get("labels").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
        Some(TerminalInfo {
            addr,
            name: v.get("name").and_then(Value::as_str).map(String::from),
            labels,
            argv: v.get("argv").and_then(Value::as_array).map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default(),
            cwd: s("cwd"),
            state: s("state"),
            cols: u("cols").unwrap_or(0) as u16,
            rows: u("rows").unwrap_or(0) as u16,
            pid: u("pid"),
            title: s("title"),
            status: v.get("status").filter(|s| s.is_object()).and_then(|s| serde_json::from_value(s.clone()).ok()),
            status_ms: u("status_ms"),
            foreground: v.get("foreground").filter(|s| s.is_object()).and_then(|s| serde_json::from_value(s.clone()).ok()),
            exit_code: i("exit_code"),
            signal: i("signal"),
            reason: v.get("reason").and_then(Value::as_str).map(String::from),
            keep: v.get("keep").and_then(Value::as_bool).unwrap_or(false),
            created_ms: u("created_ms").unwrap_or(0),
            finished_ms: u("finished_ms"),
            parent: v.get("parent").and_then(Value::as_str).filter(|p| !p.is_empty()).map(String::from),
            die_with_parent: v.get("die_with_parent").and_then(Value::as_bool).unwrap_or(false),
            turn: u("turn").unwrap_or(0),
            reported: v.get("reported").and_then(Value::as_bool).unwrap_or(false),
            raw: v.clone(),
        })
    }

    pub(crate) fn list(v: Option<&Value>) -> Vec<Self> {
        v.and_then(Value::as_array).map(|a| a.iter().filter_map(Self::from_value).collect()).unwrap_or_default()
    }
}

/// How a terminal's program ended (`finished` events, and the CLOSE that
/// ends an attached stream).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Exit {
    pub exit_code: Option<i64>,
    pub signal: Option<i64>,
    /// exited, killed, server_stop, holder_lost, …; `None` when hc didn't say
    /// (a stream we closed ourselves).
    pub reason: Option<String>,
    pub finished_ms: Option<u64>,
}

impl Exit {
    pub(crate) fn from_value(v: &Value) -> Self {
        Exit {
            exit_code: v.get("exit_code").and_then(Value::as_i64),
            signal: v.get("signal").and_then(Value::as_i64),
            reason: v.get("reason").and_then(Value::as_str).map(String::from),
            finished_ms: v.get("finished_ms").and_then(Value::as_u64),
        }
    }
}

/// The local core's line to a machine, as `machine.list` reports it, or as
/// the client's probe found it ([`Link::Silent`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Connected,
    /// Its ssh login needs a person (`hc machine login NAME`).
    NeedsLogin {
        why: Option<String>,
    },
    /// hc's own word: the line is down (or a call just failed `unavailable`).
    Unreachable {
        since_ms: Option<u64>,
        why: Option<String>,
    },
    /// The client's word, not hc's: hc still calls it connected, but nothing
    /// came from it for `for_ms` (the probe's wait when it gave up). Most
    /// likely a line gone quiet; possibly a very slow one (see the crate
    /// docs, "A silent line"). Gated like a dropped line.
    Silent {
        for_ms: u64,
    },
    /// A state this client doesn't know (a newer hc).
    Other(String),
}

impl Link {
    pub fn is_connected(&self) -> bool {
        matches!(self, Link::Connected)
    }

    pub(crate) fn from_value(v: &Value) -> Self {
        let why = v.get("why").and_then(Value::as_str).map(String::from);
        match v.get("state").and_then(Value::as_str).unwrap_or("") {
            "connecting" => Link::Connecting,
            "connected" => Link::Connected,
            "needs_login" => Link::NeedsLogin { why },
            "unreachable" => Link::Unreachable { since_ms: v.get("since_ms").and_then(Value::as_u64), why },
            other => Link::Other(other.into()),
        }
    }

    /// Same state, ignoring the details that change while it stays there.
    pub(crate) fn same_state(&self, o: &Link) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(o)
    }
}

/// A machine's hc against the minimum this client needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compat {
    Ok,
    /// Older than `minimum`: this client sends nothing to it.
    TooOld {
        minimum: crate::Version,
    },
    /// The version isn't a version (treated like too old).
    Unknown,
}

/// A machine the local core added (`machine.list`).
#[derive(Clone, Debug, PartialEq)]
pub struct MachineInfo {
    /// What the local core calls it: `box` in `box/t7`.
    pub name: String,
    /// What that machine's core calls itself (its host name). This is the
    /// machine's own name, not this one's.
    pub host: String,
    /// That core's permanent id.
    pub id: String,
    /// Its hc version when last seen.
    pub version: String,
    pub compat: Compat,
    pub link: Link,
    /// An ssh target, or (`via`) a command.
    pub target: String,
    pub via: bool,
    pub session: Option<String>,
    pub temporary: bool,
}

impl MachineInfo {
    pub(crate) fn from_value(v: &Value, minimum: crate::Version) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let version = s("version");
        let compat = match Version::parse(&version) {
            Some(have) if have >= minimum => Compat::Ok,
            Some(_) => Compat::TooOld { minimum },
            None => Compat::Unknown,
        };
        Some(MachineInfo {
            name: v.get("name")?.as_str()?.to_string(),
            host: s("host"),
            id: s("id"),
            version,
            compat,
            link: Link::from_value(v),
            target: s("target"),
            via: v.get("via").and_then(Value::as_bool).unwrap_or(false),
            session: v.get("session").and_then(Value::as_str).map(String::from),
            temporary: v.get("temporary").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Connected and new enough: calls and input go through.
    pub fn usable(&self) -> bool {
        self.link.is_connected() && self.compat == Compat::Ok
    }
}

/// How the local core reaches a machine it adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// `vps`, `me@10.0.0.7:2222`, a Host from ~/.ssh/config.
    Ssh(String),
    /// A command given the remote shell line as its last argument, like ssh.
    Via(String),
}

/// What [`crate::Client::ensure_machine`] did.
#[derive(Clone, Debug, PartialEq)]
pub enum Ensured {
    Added(MachineInfo),
    /// A machine by that name was already there. It is left as it is, even
    /// if it is reached another way.
    Existing(MachineInfo),
}

impl Ensured {
    pub fn machine(&self) -> &MachineInfo {
        match self {
            Ensured::Added(m) | Ensured::Existing(m) => m,
        }
    }
}

/// A new terminal (`terminal.run`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spec {
    pub machine: Machine,
    /// Program and arguments. With neither this nor `line`: the machine's shell.
    pub argv: Vec<String>,
    /// A shell line instead of `argv`.
    pub line: Option<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    /// Unique among live terminals: 1-32 of a-z 0-9 - _ .
    pub name: Option<String>,
    /// Size before the program starts (hc's default is 200x120).
    pub size: Option<(u16, u16)>,
    /// Come back as a shell (or its OSC 7577 resume command) after loss.
    pub keep: bool,
    /// Its hc parent (default: none, hc's `no_parent`).
    pub parent: Parent,
    /// Keep running when the parent's program ends (hc's `outlive_parent`;
    /// by default a child ends with its parent).
    pub outlive_parent: bool,
    /// Don't type notes about it into its parent (hc's `no_notify`).
    pub no_notify: bool,
}

/// Who a new terminal's parent is. hc sets it once, at start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Parent {
    /// No parent (`no_parent`): the app's own terminals.
    #[default]
    None,
    /// The terminal that is calling (`caller`: `$HC_TERMINAL_ID` inside a
    /// terminal), as `hc run` from that terminal would.
    Caller(Addr),
    /// This terminal (`parent`). hc resolves it on the machine the new
    /// terminal runs on, so one on that same machine is sent as its bare id.
    Of(Addr),
}

/// A terminal listing (`terminal.list`).
#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    /// This machine's terminals, then each connected machine's.
    pub terminals: Vec<TerminalInfo>,
    /// Every machine added here, connected or not.
    pub machines: Vec<MachineInfo>,
}

/// A document and its version (zero when never written).
#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    pub machine: Machine,
    pub name: String,
    pub version: u64,
    /// `Null` when never written or deleted.
    pub value: Value,
}

/// A terminal's screen as text (`terminal.read`).
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub text: String,
    /// False when part of what was asked for may be missing.
    pub complete: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert_eq!(Version::parse("0.1.23"), Some(Version(0, 1, 23)));
        assert_eq!(Version::parse("v1.2"), Some(Version(1, 2, 0)));
        assert_eq!(Version::parse("0.1.24-dev"), Some(Version(0, 1, 24)));
        assert!(Version::parse("0.1.5") < Version::parse("0.1.23"));
        assert!(Version::parse("0.2.0") > Version::parse("0.1.23"));
        for bad in ["", "x", "1.2.3.4", "1..2"] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn machines_are_checked_against_the_minimum() {
        let v = serde_json::json!({"name": "b", "host": "rohan", "id": "x", "version": "0.1.5", "state": "unreachable", "since_ms": 5, "why": "gone"});
        let m = MachineInfo::from_value(&v, Version(0, 1, 23)).unwrap();
        assert_eq!(m.compat, Compat::TooOld { minimum: Version(0, 1, 23) });
        assert_eq!(m.link, Link::Unreachable { since_ms: Some(5), why: Some("gone".into()) });
        assert_eq!(m.host, "rohan");
        assert!(!m.usable());
    }

    #[test]
    fn terminals_carry_parent_turn_and_reported() {
        let v = serde_json::json!({"address": "box/t2", "state": "live", "parent": "box/t1", "die_with_parent": true, "turn": 3, "reported": true});
        let t = TerminalInfo::from_value(&v).unwrap();
        assert_eq!((t.parent.as_deref(), t.die_with_parent, t.turn, t.reported), (Some("box/t1"), true, 3, true));
        let t = TerminalInfo::from_value(&serde_json::json!({"address": "t2", "parent": null})).unwrap();
        assert_eq!((t.parent, t.die_with_parent, t.turn, t.reported), (None, false, 0, false));
    }
}

/// The most bytes [`crate::Client::put`] sends (hc's own limit).
pub const PUT_MAX: usize = 8 << 20;

/// Where [`crate::Client::put`]'s file landed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Put {
    /// Its path as the terminal's machine sees it. From that machine:
    /// clean it before showing or typing it.
    pub path: String,
    pub bytes: u64,
}

/// What `machine.exec` reports ([`crate::Client::exec`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExecOutput {
    /// `None` when a signal ended it.
    pub code: Option<i64>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

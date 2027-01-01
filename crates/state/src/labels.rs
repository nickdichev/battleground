//! The `bg.*` labels on terminals: what they hold, parsed and written.
//! Labels are merged per key by hc, last writer wins, no compare-and-swap;
//! a key set to `""` is removed.

use battleground_harness::{State as HState, Status as HStatus};
use serde_json::{Value, json};

pub const BG: &str = "bg";
pub const NAME: &str = "bg.name";
pub const ROLE: &str = "bg.role";
pub const TAGS: &str = "bg.tags";
pub const HOOK: &str = "bg.hook";
pub const TURN: &str = "bg.turn";
pub const SEEN: &str = "bg.seen";
pub const DECL: &str = "bg.decl";
pub const RESTORE: &str = "bg.restore";
/// `bg.project`: the project whose canvas shows the terminal ([`Project`]);
/// absent in the Inbox. The app keeps it, on the terminal's own core, so
/// an agent on a machine that can't read the project's core knows it.
pub const PROJECT: &str = "bg.project";

/// `bg.hook`: what the hooks last said. `ms` is when (state, kind, msg)
/// last changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Hook {
    pub status: HStatus,
    pub ms: u64,
    pub pid: Option<u64>,
}

fn state_word(s: HState) -> &'static str {
    s.as_str()
}

fn parse_state(s: &str) -> Option<HState> {
    Some(match s {
        "working" => HState::Working,
        "blocked" => HState::Blocked,
        "done" => HState::Done,
        "idle" => HState::Idle,
        "unknown" => HState::Unknown,
        _ => return None,
    })
}

impl Hook {
    pub fn parse(s: &str) -> Option<Hook> {
        let v: Value = serde_json::from_str(s).ok()?;
        let state = parse_state(v.get("state")?.as_str()?)?;
        let text = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
        Some(Hook {
            status: HStatus { state, kind: text("kind"), message: text("msg") },
            ms: v.get("ms").and_then(Value::as_u64).unwrap_or(0),
            pid: v.get("pid").and_then(Value::as_u64),
        })
    }

    pub fn to_label(&self) -> String {
        let mut v = json!({"v": 1, "state": state_word(self.status.state), "ms": self.ms});
        if let Some(k) = &self.status.kind {
            v["kind"] = k.clone().into();
        }
        if let Some(m) = &self.status.message {
            v["msg"] = m.clone().into();
        }
        if let Some(p) = self.pid {
            v["pid"] = p.into();
        }
        v.to_string()
    }

    /// Same (state, kind, msg).
    pub fn same_report(&self, s: &HStatus) -> bool {
        self.status.state == s.state && self.status.kind == s.kind && self.status.message == s.message
    }
}

/// What an agent declared (`bgr need-user`, `bgr waiting`).
#[derive(Clone, Debug, PartialEq)]
pub enum Declaration {
    /// I need the user, even while my workers run or I keep working.
    NeedUser { why: String },
    /// My turn ends, but I'm not done: waiting on `what` until `until_ms`
    /// (at most 24 h from now; always written).
    Waiting { what: String, until_ms: u64 },
}

/// The longest a declared wait counts.
pub const MAX_WAIT_MS: u64 = 24 * 60 * 60 * 1000;

/// `bg.decl`, parsed.
#[derive(Clone, Debug, PartialEq)]
pub struct Decl {
    /// `user` or `wait` (or a word a newer client knows; it never counts).
    pub want: String,
    pub msg: String,
    pub ms: u64,
    pub until_ms: Option<u64>,
    pub pid: Option<u64>,
    /// hc's `turn` when written, plus 1 if hc said `working` then: the
    /// turn after which it stops counting.
    pub turn: u64,
}

impl Decl {
    pub fn parse(s: &str) -> Option<Decl> {
        let v: Value = serde_json::from_str(s).ok()?;
        Some(Decl {
            want: v.get("want")?.as_str()?.into(),
            msg: v.get("msg").and_then(Value::as_str).unwrap_or("").into(),
            ms: v.get("ms")?.as_u64()?,
            until_ms: v.get("until_ms").and_then(Value::as_u64),
            pid: v.get("pid").and_then(Value::as_u64),
            turn: v.get("turn").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    pub fn to_label(&self) -> String {
        let mut v = json!({"v": 1, "want": self.want, "msg": self.msg, "ms": self.ms, "turn": self.turn});
        if let Some(u) = self.until_ms {
            v["until_ms"] = u.into();
        }
        if let Some(p) = self.pid {
            v["pid"] = p.into();
        }
        v.to_string()
    }
}

/// `bg.restore`: the resume fallback's command.
#[derive(Clone, Debug, PartialEq)]
pub struct Restore {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    /// `Terminal.pid` of the program that wrote it.
    pub pid: Option<u64>,
}

impl Restore {
    pub fn parse(s: &str) -> Option<Restore> {
        let v: Value = serde_json::from_str(s).ok()?;
        let argv: Vec<String> = v.get("argv")?.as_array()?.iter().map(|a| a.as_str().map(String::from)).collect::<Option<_>>()?;
        if argv.is_empty() {
            return None;
        }
        Some(Restore { argv, cwd: v.get("cwd").and_then(Value::as_str).filter(|c| !c.is_empty()).map(String::from), pid: v.get("pid").and_then(Value::as_u64) })
    }

    pub fn to_label(&self) -> String {
        let mut v = json!({"v": 1, "argv": self.argv});
        if let Some(c) = &self.cwd {
            v["cwd"] = c.clone().into();
        }
        if let Some(p) = self.pid {
            v["pid"] = p.into();
        }
        v.to_string()
    }
}

/// `bg.project`: a project as the app that owns it saw it. `core` is the
/// id of the core the project is stored on (the app computer's): only an
/// app on that core writes or clears the label, so two app computers don't
/// undo each other.
#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub id: String,
    pub core: String,
    pub name: String,
}

impl Project {
    pub fn parse(s: &str) -> Option<Project> {
        let v: Value = serde_json::from_str(s).ok()?;
        let text = |k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
        Some(Project { id: text("id")?, core: text("core")?, name: v.get("name").and_then(Value::as_str).unwrap_or("").into() })
    }

    pub fn to_label(&self) -> String {
        json!({"v": 1, "id": self.id, "core": self.core, "name": self.name}).to_string()
    }
}

/// A label holding a number of ms (`bg.turn`, `bg.seen`).
pub fn ms(s: &str) -> Option<u64> {
    s.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_round_trip() {
        let h = Hook { status: HStatus::blocked("permission", "Bash curl"), ms: 5, pid: Some(9) };
        assert_eq!(Hook::parse(&h.to_label()), Some(h.clone()));
        assert!(h.same_report(&HStatus::blocked("permission", "Bash curl")));
        assert!(!h.same_report(&HStatus::new(HState::Working)));
        let d = Decl { want: "wait".into(), msg: "CI".into(), ms: 3, until_ms: Some(9), pid: Some(1), turn: 2 };
        assert_eq!(Decl::parse(&d.to_label()), Some(d));
        let r = Restore { argv: vec!["claude".into(), "--resume".into(), "x".into()], cwd: Some("/src".into()), pid: Some(4) };
        assert_eq!(Restore::parse(&r.to_label()), Some(r));
        for bad in ["", "{", "[]", r#"{"state":"thinking"}"#] {
            assert_eq!(Hook::parse(bad), None, "{bad}");
        }
        assert_eq!(Restore::parse(r#"{"argv":[]}"#), None);
        assert_eq!(Restore::parse(r#"{"argv":[1]}"#), None);
        assert_eq!(ms(" 12 "), Some(12));
        let p = Project { id: "ab12cd34".into(), core: "core-1".into(), name: "alpha".into() };
        assert_eq!(Project::parse(&p.to_label()), Some(p));
        for bad in ["", "ab12cd34", r#"{"id":"x"}"#, r#"{"core":"c"}"#, r#"{"id":"","core":"c"}"#] {
            assert_eq!(Project::parse(bad), None, "{bad}");
        }
    }
}

pub const OFFER: &str = "bg.offer";

/// The most files one offer holds.
pub const MAX_OFFER_FILES: usize = 8;

/// One file a terminal offers: where it is on the terminal's machine, and
/// how big it was when offered. Both are that machine's word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferedFile {
    pub path: String,
    pub bytes: u64,
}

/// `bg.offer`: files a terminal's program offers the user (`bgr offer`).
/// Data only: the app shows it, and fetches nothing until the user clicks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub files: Vec<OfferedFile>,
    pub ms: u64,
    /// `Terminal.pid` of the program that wrote it: it counts only while
    /// that is the terminal's pid.
    pub pid: Option<u64>,
}

impl Offer {
    /// `None` unless it holds at least one usable file. A file whose path
    /// isn't absolute or has a control character in it is left out; so are
    /// files past [`MAX_OFFER_FILES`].
    pub fn parse(s: &str) -> Option<Offer> {
        let v: Value = serde_json::from_str(s).ok()?;
        let files: Vec<OfferedFile> = v
            .get("files")?
            .as_object()?
            .values()
            .filter_map(|f| {
                let path = f.get("path")?.as_str()?;
                let ok = path.starts_with('/') && !path.ends_with('/') && !path.chars().any(char::is_control);
                ok.then(|| OfferedFile { path: path.into(), bytes: f.get("bytes").and_then(Value::as_u64).unwrap_or(0) })
            })
            .take(MAX_OFFER_FILES)
            .collect();
        if files.is_empty() {
            return None;
        }
        Some(Offer { files, ms: v.get("ms").and_then(Value::as_u64).unwrap_or(0), pid: v.get("pid").and_then(Value::as_u64) })
    }

    pub fn to_label(&self) -> String {
        let files: serde_json::Map<String, Value> = self.files.iter().enumerate().map(|(i, f)| (i.to_string(), json!({"path": f.path, "bytes": f.bytes}))).collect();
        let mut v = json!({"v": 1, "files": files, "ms": self.ms});
        if let Some(p) = self.pid {
            v["pid"] = p.into();
        }
        v.to_string()
    }

    /// The offer in `labels` that counts for a terminal whose program's pid
    /// is `pid`: written by that program (an offer with no pid never counts).
    pub fn current(labels: &std::collections::BTreeMap<String, String>, pid: Option<u64>) -> Option<Offer> {
        let o = Offer::parse(labels.get(OFFER)?)?;
        (o.pid.is_some() && o.pid == pid).then_some(o)
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().fold(0u64, |n, f| n.saturating_add(f.bytes))
    }
}

#[cfg(test)]
mod offer_tests {
    use super::*;

    #[test]
    fn an_offer_round_trips_and_counts_only_for_its_program() {
        let o = Offer {
            files: vec![OfferedFile { path: "/srv/out/build.tar.gz".into(), bytes: 1234 }, OfferedFile { path: "/srv/out/a b.log".into(), bytes: 5 }],
            ms: 7,
            pid: Some(42),
        };
        let label = o.to_label();
        assert_eq!(Offer::parse(&label), Some(o.clone()));
        assert_eq!(o.total_bytes(), 1239);
        let labels = std::collections::BTreeMap::from([(OFFER.to_string(), label)]);
        assert_eq!(Offer::current(&labels, Some(42)), Some(o));
        assert_eq!(Offer::current(&labels, Some(43)), None, "another program's offer");
        assert_eq!(Offer::current(&labels, None), None);
    }

    #[test]
    fn bad_files_are_left_out() {
        let parse = |files: Value| Offer::parse(&json!({"v": 1, "files": files, "ms": 1, "pid": 1}).to_string());
        assert_eq!(parse(json!({})), None);
        assert_eq!(parse(json!({"0": {"path": "relative.txt", "bytes": 1}})), None);
        assert_eq!(parse(json!({"0": {"path": "/a\nrm -rf", "bytes": 1}})), None);
        assert_eq!(parse(json!({"0": {"path": "/dir/", "bytes": 1}})), None);
        assert_eq!(parse(json!({"0": {"path": 5}, "1": {"path": "/ok", "bytes": "x"}})).unwrap().files, vec![OfferedFile { path: "/ok".into(), bytes: 0 }]);
        let many: serde_json::Map<String, Value> = (0..20).map(|i| (i.to_string(), json!({"path": format!("/f{i}"), "bytes": u64::MAX}))).collect();
        let o = parse(Value::Object(many)).unwrap();
        assert_eq!(o.files.len(), MAX_OFFER_FILES);
        assert_eq!(o.total_bytes(), u64::MAX, "the sum saturates");
        assert_eq!(Offer::parse("not json"), None);
        assert_eq!(Offer::parse("[]"), None);
    }
}

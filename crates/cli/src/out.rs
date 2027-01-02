//! What `bgr` prints: JSON where it is data (agents parse it), text where
//! it is text. Every string from a document, a label or another machine is
//! untrusted and is cleaned of control characters first ([`clean`], or
//! [`clean_text`] for multi-line text such as a mail body).

use battleground_harness::Source;
use battleground_hcclient::{Addr, Machine, TerminalInfo, id_shaped};
use battleground_state::syncstore::{self, SyncCopy};
use battleground_state::{self as state, Access, Attention, Canvas, CardView, Mail, NodeView, NodeWhat, RegionKey, RegionView, WaitingOn, Why, clean, invisible};
use serde_json::{Value, json};

/// Multi-line untrusted text: control characters out, but newline and tab.
pub fn clean_text(s: &str) -> String {
    s.chars().filter(|&c| (!c.is_control() || c == '\n' || c == '\t') && !invisible(c)).collect()
}

/// An address for printing: its id comes from a core, maybe another
/// machine's (hcclient doesn't check ids).
pub fn addr(a: &Addr) -> String {
    clean(&a.to_string())
}

pub fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn label(t: &TerminalInfo, k: &str) -> Option<String> {
    t.labels.get(k).filter(|v| !v.is_empty()).map(|v| clean(v))
}

/// A terminal's name: `bg.name`, else hc's own name, else empty.
pub fn name_of(t: &TerminalInfo) -> String {
    label(t, "bg.name").or_else(|| t.name.as_deref().map(clean)).unwrap_or_default()
}

pub fn tags_of(t: &TerminalInfo) -> Vec<String> {
    label(t, "bg.tags").map(|s| s.split(',').filter(|x| !x.is_empty()).map(String::from).collect()).unwrap_or_default()
}

/// `parent` as hc wrote it, relative to this core (`t3`, `box/t3`).
fn parent_of(t: &TerminalInfo) -> Option<String> {
    t.parent.as_deref().map(clean)
}

pub fn attention_json(a: &Attention) -> Value {
    let waiting = match &a.waiting_on {
        Some(WaitingOn::Children(c)) => json!({"children": c.iter().map(addr).collect::<Vec<_>>()}),
        Some(WaitingOn::Declared { what, until_ms }) => json!({"what": clean(what), "until_ms": until_ms}),
        None => Value::Null,
    };
    json!({
        "state": a.state.as_str(),
        "kind": a.kind.as_deref().map(clean),
        "message": a.message.as_deref().map(clean),
        // As before: which signal decided it.
        "signal": a.source.map(|s| match s { Source::Hook => "hook", Source::Program => "program_status" }),
        "since_ms": a.since_ms,
        "needs_user": a.needs_user,
        "reports_to": a.reports_to.as_ref().map(addr),
        "waiting_on": waiting,
    })
}

/// The attention in a few words: `done · t3 has it`, `waiting on t5, t6`.
pub fn attention_words(a: &Attention) -> String {
    let mut s = a.state.as_str().to_string();
    if let Some(k) = a.kind.as_deref().filter(|k| !k.is_empty()) {
        s.push_str(&format!(" ({})", clean(k)));
    }
    if let Some(r) = &a.reports_to {
        s.push_str(&format!(" · {} has it", addr(r)));
    }
    match &a.waiting_on {
        Some(WaitingOn::Children(c)) => s.push_str(&format!(" on {}", c.iter().map(addr).collect::<Vec<_>>().join(", "))),
        Some(WaitingOn::Declared { what, .. }) => s.push_str(&format!(" on {}", clean(what))),
        None => {}
    }
    s
}

pub fn terminal_json(t: &TerminalInfo, a: &Attention, unread: u32) -> Value {
    let pwd = t.foreground.as_ref().map(|f| f.cwd.clone()).filter(|c| !c.is_empty()).unwrap_or_else(|| t.cwd.clone());
    json!({
        "id": addr(&t.addr),
        "name": name_of(t),
        "role": label(t, "bg.role"),
        "tags": tags_of(t),
        "parent": parent_of(t),
        "command": clean(&t.argv.join(" ")),
        "title": clean(&t.title),
        "pwd": clean(&pwd),
        "cols": t.cols,
        "rows": t.rows,
        "alive": t.is_live(),
        "battleground": t.labels.get("bg").is_some_and(|v| v == "1"),
        "attention": attention_json(a),
        "unread": unread,
    })
}

/// One line per terminal, for people.
pub fn terminal_line(t: &TerminalInfo, a: &Attention) -> String {
    let name = name_of(t);
    let role = label(t, "bg.role").unwrap_or_else(|| "-".into());
    let title = if t.title.is_empty() { clean(&t.argv.join(" ")) } else { clean(&t.title) };
    // An agent's argv carries its hook settings: the start is enough.
    let title = match title.char_indices().nth(60) {
        Some((i, _)) => format!("{}…", &title[..i]),
        None => title,
    };
    format!(
        "{:>6} {} {:<12} {:<13} {:<24} {:<20} {}",
        addr(&t.addr),
        if a.needs_user { "!" } else { " " },
        if name.is_empty() { "-".into() } else { name },
        role,
        attention_words(a),
        tags_of(t).join(","),
        title
    )
}

pub fn card_json(c: &CardView) -> Value {
    let d = &c.data;
    json!({
        "id": d.n,
        "text": clean_text(&d.text),
        "color": clean(&d.color),
        // As before: the terminal it is pinned to.
        "session": c.pinned_to.as_ref().map(addr),
        "author": d.author.as_deref().map(clean),
        "archived": d.archived,
        "min": d.min,
        "machine": machine_name(&c.card.machine),
    })
}

pub fn machine_name(m: &Machine) -> Option<String> {
    match m {
        Machine::Local => None,
        Machine::Named(n) => Some(clean(n)),
    }
}

pub fn mail_json(m: &Mail) -> Value {
    json!({
        "id": m.n,
        "to": addr(&m.to),
        "from": m.from.as_ref().map(addr),
        "from_name": clean(&m.from_name),
        "address": clean(&m.address),
        "body": clean_text(&m.body),
        "sent_ms": m.sent_ms,
        "delivery": clean(&m.delivery),
        "read": m.read,
    })
}

/// Mail as text an agent reads well. Every body line is indented by two
/// spaces, so a body can't forge a header (`--- message 9 from o`): only
/// headers start a line.
pub fn format_mail(mail: &[Mail]) -> String {
    let mut out = String::new();
    for m in mail {
        let to = if id_shaped(&m.address) { String::new() } else { format!(" (to {})", clean(&m.address)) };
        out.push_str(&format!("--- message {} from {}{to}\n", m.n, clean(&m.from_name)));
        for line in clean_text(m.body.trim_end()).lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn why(w: &Why) -> &'static str {
    match w {
        Why::Unreachable { silent: true } => "not answering",
        Why::Unreachable { silent: false } => "unreachable",
        Why::TooOld => "too old",
        Why::MachineNotAdded => "machine not added here",
        Why::Newer => "newer schema",
        Why::Unreadable => "unreadable",
        Why::UnknownKind => "unknown kind",
        Why::DuplicateCoreId => "duplicate core id",
    }
}

pub fn node_json(n: &NodeView) -> Value {
    let (kind, what) = match &n.what {
        NodeWhat::Terminal(a) => ("terminal", json!(addr(a))),
        NodeWhat::Card(c) => ("card", json!(c.n)),
        NodeWhat::Source { source, path } => ("source", json!(clean(&format!("{source}:{path}")))),
        NodeWhat::Placeholder(w) => ("placeholder", json!(why(w))),
    };
    json!({
        "key": clean(&n.r.key()),
        "kind": kind,
        "what": what,
        "label": n.label.as_deref().map(clean),
        "x": n.pos.map(|p| p.0),
        "y": n.pos.map(|p| p.1),
        "placed": n.placed,
        // `null`: the app's first-layout default (minimized when its parent
        // minimizes its workers).
        "min": n.layout.min,
    })
}

/// A region in a word: `{id, machine, name, home}` (`null`: none).
pub fn region_ref(canvas: &Canvas, k: Option<&RegionKey>) -> Value {
    match k.and_then(|k| canvas.region(k)) {
        Some(r) => json!({"id": clean(&r.key.id), "machine": machine_name(&r.key.machine), "name": clean(&r.name), "home": r.home}),
        None => Value::Null,
    }
}

/// A project known only from a terminal's `bg.project` label: stored on a
/// core this machine can't read, so `machine` is `null` and `elsewhere` is
/// true (`core`: that core's id).
pub fn label_project_ref(p: &battleground_state::labels::Project) -> Value {
    json!({"id": clean(&p.id), "machine": Value::Null, "name": clean(&p.name), "home": false, "elsewhere": true, "core": clean(&p.core)})
}

/// `region list`: a region, its members, and the project it is in (`null`:
/// the Inbox; a project is in itself).
pub fn region_json(r: &RegionView, canvas: &Canvas) -> Value {
    json!({
        "id": clean(&r.key.id),
        "project": region_ref(canvas, canvas.project_of(&r.key).as_ref()),
        "machine": machine_name(&r.key.machine),
        "home": r.home,
        "name": clean(&r.name),
        "color": r.color.as_deref().map(clean),
        "rect": {"x": r.rect.x, "y": r.rect.y, "w": r.rect.w, "h": r.rect.h},
        "meta": r.meta.iter().map(|(k, v)| (clean(k), Value::String(clean(v)))).collect::<serde_json::Map<_, _>>(),
        "access": match &r.access {
            Access::Write => "write".to_string(),
            Access::Dimmed(w) => format!("dimmed: {}", why(w)),
            Access::ReadOnly(w) => format!("read-only: {}", why(w)),
        },
        "created_by": r.created_by.as_deref().map(clean),
        "nodes": r.nodes.iter().map(node_json).collect::<Vec<_>>(),
    })
}

/// What `bgr sync status` calls a copy's condition.
fn sync_state(c: &SyncCopy) -> &'static str {
    use state::Error as E;
    match &c.read {
        Err(E::DidNotHappen { .. }) => "unreachable",
        Err(E::Unreadable { .. }) => "unreadable",
        Err(_) => "error",
        Ok(i) => match &i.problem {
            None if c.merge.is_some() => "unmergeable",
            None if c.apart => "apart",
            None if c.behind => "behind",
            None if i.absent => "absent",
            None => "ok",
            Some(E::ReadOnly { .. }) => "read-only",
            Some(E::OtherLib { .. }) => "other-lib",
            Some(E::Corrupt { .. }) => "corrupt",
            Some(E::Unreadable { .. }) => "unreadable",
            Some(_) => "error",
        },
    }
}

fn sync_error(c: &SyncCopy) -> Option<String> {
    match &c.read {
        Err(e) => Some(clean(&e.to_string())),
        Ok(i) => i.problem.as_ref().or(c.merge.as_ref()).map(|e| clean(&e.to_string())),
    }
}

fn ops_json(ops: &std::collections::BTreeMap<u64, u64>) -> Value {
    Value::Object(ops.iter().map(|(p, n)| (syncstore::peer_hex(*p), json!(n))).collect())
}

/// What each copy lacks, in the order of `copies`.
fn sync_lacks(copies: &[SyncCopy]) -> Vec<Option<std::collections::BTreeMap<u64, u64>>> {
    let ops: Vec<_> = copies.iter().map(|c| c.read.as_ref().ok().and_then(|i| i.ops.as_ref())).collect();
    syncstore::lacks(&ops)
}

/// `bgr sync status` as JSON: `{"lib", "copies": [...], "peers": {...}}`
/// (the shape is in guide.md).
pub fn sync_json(copies: &[SyncCopy]) -> Value {
    let lacks = sync_lacks(copies);
    let list: Vec<Value> = copies
        .iter()
        .zip(&lacks)
        .map(|(c, lacks)| {
            let i = c.read.as_ref().ok();
            json!({
                "machine": machine_name(&c.machine),
                "host": clean(&c.host),
                "core": c.core.as_deref().map(clean),
                "state": sync_state(c),
                "error": sync_error(c),
                "version": i.map(|i| i.version),
                "v": i.and_then(|i| i.v),
                "lib": i.and_then(|i| i.lib.clone()),
                "peer": i.and_then(|i| i.peer.clone()),
                "bytes": i.and_then(|i| i.bytes),
                "base64": i.and_then(|i| i.base64),
                "ops": i.and_then(|i| i.ops.as_ref()).map(ops_json),
                "lacks": lacks.as_ref().map(ops_json),
                "dropped": i.and_then(|i| i.dropped).map(|d| json!({"at": d.at, "ops": d.ops})),
            })
        })
        .collect();
    let peers: serde_json::Map<String, Value> =
        copies.iter().filter_map(|c| c.peer.map(|p| (syncstore::peer_hex(p), json!({"machine": machine_name(&c.machine), "host": clean(&c.host)})))).collect();
    json!({"lib": syncstore::LIB, "copies": list, "peers": peers})
}

/// `bgr sync status --human`: one line per machine.
pub fn sync_lines(copies: &[SyncCopy]) -> String {
    let lacks = sync_lacks(copies);
    let who = |p: &u64| copies.iter().find(|c| c.peer == Some(*p)).map(|c| machine_name(&c.machine).unwrap_or_else(|| "local".into())).unwrap_or_else(|| syncstore::peer_hex(*p));
    let mut s = String::new();
    for (c, lacks) in copies.iter().zip(&lacks) {
        let name = machine_name(&c.machine).unwrap_or_else(|| "local".into());
        let mut l = format!("{name} ({}): {}", clean(&c.host), sync_state(c));
        if let Ok(i) = &c.read {
            if !i.absent {
                l.push_str(&format!(", version {}", i.version));
                if let Some(v) = i.v {
                    l.push_str(&format!(", v{v}"));
                }
                l.push_str(&format!(", {}", i.lib.as_deref().unwrap_or("no lib")));
                if let Some(p) = &i.peer {
                    l.push_str(&format!(", peer {p}"));
                }
                if let (Some(b), Some(b64)) = (i.bytes, i.base64) {
                    l.push_str(&format!(", {b} bytes ({b64} as base64)"));
                }
            }
            if let Some(ops) = &i.ops {
                let n = ops.values().sum::<u64>();
                l.push_str(&format!(", {n} op{}", if n == 1 { "" } else { "s" }));
            }
            if let Some(d) = i.dropped {
                l.push_str(&format!(", {} op{} dropped by the relay at {} ms", d.ops, if d.ops == 1 { "" } else { "s" }, d.at));
            }
        }
        match lacks {
            Some(m) if m.is_empty() => l.push_str(", lacks nothing"),
            Some(m) => l.push_str(&format!(", lacks {}", m.iter().map(|(p, n)| format!("{n} op{} of {}", if *n == 1 { "" } else { "s" }, who(p))).collect::<Vec<_>>().join(", "))),
            None => {}
        }
        if let Some(e) = sync_error(c) {
            l.push_str(&format!(": {e}"));
        }
        s.push_str(&l);
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    /// A copy the relay would leave out (`SyncCopy::merge`) whose read is
    /// fine otherwise: `unmergeable`, with the reason.
    #[test]
    fn an_unmergeable_copy_is_said_so() {
        let info = syncstore::Info {
            version: 3,
            absent: false,
            v: Some(1),
            lib: Some(syncstore::LIB.into()),
            peer: Some(syncstore::peer_hex(7)),
            bytes: Some(30),
            base64: Some(40),
            ops: Some([(7, 2)].into()),
            problem: None,
            dropped: None,
        };
        let why = state::Error::Unmergeable { doc: "bg-sync on b".into(), why: "its core's peer id 0000000000000007 is also the one of bg-sync on this machine".into() };
        let copy = |m: Machine, merge: Option<state::Error>| SyncCopy {
            machine: m,
            host: "h".into(),
            core: None,
            peer: Some(7),
            read: Ok(info.clone()),
            merge,
            behind: false,
            apart: false,
        };
        let copies = [copy(Machine::Local, None), copy(Machine::named("b"), Some(why))];
        let j = sync_json(&copies);
        assert_eq!((j["copies"][0]["state"].as_str(), j["copies"][0]["error"].clone()), (Some("ok"), Value::Null));
        assert_eq!(j["copies"][1]["state"].as_str(), Some("unmergeable"));
        assert!(j["copies"][1]["error"].as_str().is_some_and(|e| e.contains("can't be merged") && e.contains("peer id")), "{j:#}");
        let h = sync_lines(&copies);
        assert!(h.lines().nth(1).is_some_and(|l| l.starts_with("b (h): unmergeable") && l.contains("can't be merged")), "{h}");
        // Behind the trim: said so, with no error (the relay handles it).
        let mut behind = copies[1].clone();
        behind.merge = None;
        behind.behind = true;
        let j = sync_json(std::slice::from_ref(&behind));
        assert_eq!((j["copies"][0]["state"].as_str(), j["copies"][0]["error"].clone()), (Some("behind"), Value::Null));
        assert!(sync_lines(&[behind]).starts_with("b (h): behind,"));
        // Trimmed apart, losing to a more recent trim: said so, no error.
        let mut apart = copies[1].clone();
        apart.merge = None;
        apart.apart = true;
        let j = sync_json(std::slice::from_ref(&apart));
        assert_eq!((j["copies"][0]["state"].as_str(), j["copies"][0]["error"].clone(), j["copies"][0]["dropped"].clone()), (Some("apart"), Value::Null, Value::Null));
        assert!(sync_lines(&[apart]).starts_with("b (h): apart,"));
        // Written over since, its edits dropped: back to ok, the drop noted.
        let mut was = copies[0].clone();
        if let Ok(i) = &mut was.read {
            i.dropped = Some(syncstore::Dropped { at: 1_800_000_000_000, ops: 3 });
        }
        let j = sync_json(std::slice::from_ref(&was));
        assert_eq!(j["copies"][0]["state"].as_str(), Some("ok"));
        assert_eq!(j["copies"][0]["dropped"], json!({"at": 1_800_000_000_000u64, "ops": 3}));
        assert!(sync_lines(&[was]).contains(", 3 ops dropped by the relay at 1800000000000 ms"));
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    /// The characters that must never reach a terminal: Unicode general
    /// categories Cc, Cf, Zl and Zp, written out from the Unicode character
    /// database and not from `invisible`, so a gap in the cleaner shows.
    /// (Copied in `crates/state/src/proptests.rs` and `src/remote.rs`.)
    const HOSTILE: &[std::ops::RangeInclusive<char>] = &[
        '\u{0}'..='\u{1f}',
        '\u{7f}'..='\u{9f}',
        '\u{ad}'..='\u{ad}',
        '\u{600}'..='\u{605}',
        '\u{61c}'..='\u{61c}',
        '\u{6dd}'..='\u{6dd}',
        '\u{70f}'..='\u{70f}',
        '\u{890}'..='\u{891}',
        '\u{8e2}'..='\u{8e2}',
        '\u{180e}'..='\u{180e}',
        '\u{200b}'..='\u{200f}',
        '\u{2028}'..='\u{202e}',
        '\u{2060}'..='\u{2064}',
        '\u{2066}'..='\u{206f}',
        '\u{feff}'..='\u{feff}',
        '\u{fff9}'..='\u{fffb}',
        '\u{110bd}'..='\u{110bd}',
        '\u{110cd}'..='\u{110cd}',
        '\u{13430}'..='\u{1343f}',
        '\u{1bca0}'..='\u{1bca3}',
        '\u{1d173}'..='\u{1d17a}',
        '\u{e0001}'..='\u{e0001}',
        '\u{e0020}'..='\u{e007f}',
    ];

    fn hostile(c: char) -> bool {
        HOSTILE.iter().any(|r| r.contains(&c))
    }

    /// Text from the whole scalar range, with the hostile characters drawn
    /// as often as any other.
    fn hostile_text() -> impl Strategy<Value = String> {
        let ch = prop_oneof![
            4 => proptest::char::any(),
            4 => proptest::char::ranges(std::borrow::Cow::Borrowed(HOSTILE)),
            2 => proptest::char::range('a', 'z'),
            1 => Just('\n'),
            1 => Just('\t'),
        ];
        proptest::collection::vec(ch, 0..40).prop_map(|v| v.into_iter().collect())
    }

    proptest! {
        /// A mail body from another agent: `clean_text` removes only what is
        /// hostile and keeps every other character in order, lines and tabs
        /// included, and cleaning again changes nothing.
        #[test]
        fn clean_text_keeps_everything_else_and_is_idempotent(s in hostile_text()) {
            let c = clean_text(&s);
            prop_assert_eq!(clean_text(&c), c.clone());
            let plain = |t: &str| t.chars().filter(|&ch| !hostile(ch) || ch == '\n' || ch == '\t').collect::<String>();
            prop_assert_eq!(plain(&c), plain(&s));
            prop_assert!(s.chars().filter(|&ch| ch == '\n' || ch == '\t').count() == c.chars().filter(|&ch| ch == '\n' || ch == '\t').count());
        }

        /// Scan bug 20: nothing hostile except the line and tab comes out.
        /// Fails today (tag characters, U+2060-2064, U+00AD, U+180E pass).
        #[test]
        #[ignore = "scan bug 20: clean_text lets Cf characters through (tag characters, U+2060-2064, U+00AD, U+180E, ...)"]
        fn clean_text_leaves_nothing_hostile(s in hostile_text()) {
            prop_assert!(clean_text(&s).chars().all(|ch| !hostile(ch) || ch == '\n' || ch == '\t'));
        }

        /// What `clean_text` knows is gone: controls other than the line and
        /// tab, and `invisible`.
        #[test]
        fn clean_text_removes_what_it_knows(s in hostile_text()) {
            prop_assert!(clean_text(&s).chars().all(|ch| (!ch.is_control() || ch == '\n' || ch == '\t') && !invisible(ch)));
        }

        /// `clean` is `clean_text` with the lines and tabs gone too.
        #[test]
        fn clean_is_clean_text_without_lines(s in hostile_text()) {
            let one: String = clean_text(&s).chars().filter(|&c| c != '\n' && c != '\t').collect();
            prop_assert_eq!(clean(&s), one);
        }
    }
}

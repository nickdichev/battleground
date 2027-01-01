//! What `bgr` prints: JSON where it is data (agents parse it), text where
//! it is text. Every string from a document, a label or another machine is
//! untrusted and is cleaned of control characters first ([`clean`], or
//! [`clean_text`] for multi-line text such as a mail body).

use battleground_harness::Source;
use battleground_hcclient::{Addr, Machine, TerminalInfo, id_shaped};
use battleground_state::{Access, Attention, Canvas, CardView, Mail, NodeView, NodeWhat, RegionKey, RegionView, WaitingOn, Why, clean, invisible};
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

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// A mail body from another agent keeps its lines and tabs and
        /// nothing else that acts on a terminal.
        #[test]
        fn clean_text_keeps_only_newline_and_tab_of_the_controls(s in "\\PC{0,30}|[\\x00-\\x1f\\x7f-\\x9f\\u{200b}-\\u{200f}\\u{202a}-\\u{202e}\\u{2066}-\\u{2069}a-z \\n\\t]{0,30}") {
            let c = clean_text(&s);
            prop_assert!(c.chars().all(|ch| (!ch.is_control() || ch == '\n' || ch == '\t') && !invisible(ch)));
            prop_assert_eq!(clean_text(&c), c.clone());
        }

        /// `clean` is `clean_text` with the lines and tabs gone too.
        #[test]
        fn clean_is_clean_text_without_lines(s in "\\PC{0,30}|[a-z \\n\\t\\x1b]{0,30}") {
            let one: String = clean_text(&s).chars().filter(|&c| c != '\n' && c != '\t').collect();
            prop_assert_eq!(clean(&s), one);
        }
    }
}

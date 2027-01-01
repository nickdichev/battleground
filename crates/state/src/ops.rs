//! The fixed list of operations: pure functions from a fresh copy of one
//! document (its version and value) to what to write, each safe to apply
//! again to its own result. The engine (`engine.rs`) reads, applies,
//! writes at the version read, and on a conflict reads and applies again.
//!
//! Every operation edits the JSON in place and touches only the fields it
//! owns, so unknown fields, unknown entries and entries that don't parse
//! survive.

use serde_json::{Map, Value, json};

use std::collections::BTreeSet;

use crate::doc::{self, Entry, Kind, Rect};
use crate::{Error, LayoutChange};

/// A document as read: `version` 0 and `Null` when never written; `Null`
/// at a later version when deleted.
#[derive(Clone, Copy, Debug)]
pub struct Cur<'a> {
    pub version: u64,
    pub value: &'a Value,
}

impl<'a> Cur<'a> {
    pub fn new(version: u64, value: &'a Value) -> Self {
        Cur { version, value }
    }

    fn deleted(&self) -> bool {
        self.value.is_null() && self.version > 0
    }
}

/// What an operation decided.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit<R> {
    /// Nothing to write (already done, or nothing to do).
    Keep(R),
    Write(Value, R),
}

impl<R> Edit<R> {
    pub fn out(&self) -> &R {
        match self {
            Edit::Keep(r) | Edit::Write(_, r) => r,
        }
    }
}

/// What a write would cross before archived cards or read mail are pruned
/// (768 KiB), well under hc's 1 MiB.
pub const SOFT_LIMIT: usize = 768 * 1024;
pub const KEEP_ARCHIVED: usize = 500;
pub const KEEP_READ_MAIL: usize = 50;
pub const KEEP_ITEM_TOKENS: usize = 16;
pub const MAX_BODY: usize = 64 * 1024;

fn write<R>(m: Map<String, Value>, r: R) -> Edit<R> {
    Edit::Write(Value::Object(m), r)
}

fn nodes(m: &mut Map<String, Value>) -> &mut Map<String, Value> {
    doc::obj(m, "nodes")
}

// ----- regions -----

/// What `region.create` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Created {
    /// Written now, or already there from an earlier try of ours.
    Ours,
    /// The id is taken (another region, or one deleted since).
    Taken,
}

/// `region.create(id, props, op)`: writes the document at version 0, so it
/// can't overwrite anything, `null` included. Seen again, a live region
/// with our `created.op` is ours.
pub fn region_create(cur: Cur, body: &Map<String, Value>, op: &str) -> Edit<Created> {
    if cur.version == 0 && cur.value.is_null() {
        let mut m = doc::begin(Kind::Region, &Value::Null);
        m.extend(body.clone());
        doc::obj(&mut m, "created").insert("op".into(), op.into());
        nodes(&mut m);
        return write(m, Created::Ours);
    }
    let ours = doc::envelope(Kind::Region, cur.value) != doc::Envelope::Absent && cur.value.pointer("/created/op").and_then(Value::as_str) == Some(op);
    Edit::Keep(if ours { Created::Ours } else { Created::Taken })
}

/// `index.add(id)`: one key of `bg-regions`. `dead` are ids known to be
/// `null`, dropped on the way.
pub fn index_add(cur: Cur, id: &str, ms: u64, dead: &[String]) -> Edit<()> {
    let mut m = doc::begin(Kind::Regions, cur.value);
    let r = doc::obj(&mut m, "regions");
    for d in dead {
        r.remove(d);
    }
    if !r.contains_key(id) {
        r.insert(id.into(), json!({ "ms": ms }));
    }
    write(m, ())
}

/// `index.remove(id)`.
pub fn index_remove(cur: Cur, id: &str, dead: &[String]) -> Edit<()> {
    if cur.value.is_null() {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Regions, cur.value);
    let r = doc::obj(&mut m, "regions");
    r.remove(id);
    for d in dead {
        r.remove(d);
    }
    write(m, ())
}

/// A change to a region's own fields.
#[derive(Clone, Debug, PartialEq)]
pub enum RegionChange {
    Name(String),
    /// `#rrggbb`.
    Color(String),
    Rect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    /// A new rect whose members stay where they are on the canvas: every
    /// placed entry's spot shifts by how far the corner moved (a workspace
    /// growing to the left or up around what is in it).
    Frame {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    /// One `meta` key; `None` removes it.
    Meta(String, Option<String>),
}

fn gone(cur: Cur, what: &str) -> Error {
    if cur.deleted() { Error::RegionDeleted } else { Error::NotFound { what: what.into() } }
}

/// `region.set(field)`.
pub fn region_set(cur: Cur, home: bool, c: &RegionChange) -> Result<Edit<()>, Error> {
    if cur.value.is_null() {
        return Err(gone(cur, "region"));
    }
    let mut m = doc::begin(Kind::Region, cur.value);
    match c {
        RegionChange::Name(_) | RegionChange::Rect { .. } | RegionChange::Frame { .. } if home => return Err(Error::Invalid("home has no name or frame".into())),
        RegionChange::Name(n) => {
            m.insert("name".into(), n.clone().into());
        }
        RegionChange::Color(c) if !doc::valid_color(c) => return Err(Error::Invalid(format!("not a #rrggbb color: {c:?}"))),
        RegionChange::Color(c) => {
            m.insert("color".into(), c.clone().into());
        }
        RegionChange::Rect { x, y, w, h } => {
            let r = Rect { x: doc::clamp_pos(*x), y: doc::clamp_pos(*y), w: w.clamp(1.0, doc::MAX_SIZE), h: h.clamp(1.0, doc::MAX_SIZE) };
            if ![x, y, w, h].iter().all(|v| v.is_finite()) {
                return Err(Error::Invalid("not a finite rect".into()));
            }
            m.insert("rect".into(), r.to_value());
        }
        RegionChange::Frame { x, y, w, h } => {
            if ![x, y, w, h].iter().all(|v| v.is_finite()) {
                return Err(Error::Invalid("not a finite rect".into()));
            }
            let old = m.get("rect").and_then(Rect::parse).unwrap_or(Rect { x: 0.0, y: 0.0, w: 1000.0, h: 640.0 });
            let r = Rect { x: doc::clamp_pos(*x), y: doc::clamp_pos(*y), w: w.clamp(1.0, doc::MAX_SIZE), h: h.clamp(1.0, doc::MAX_SIZE) };
            let (dx, dy) = (old.x - r.x, old.y - r.y);
            m.insert("rect".into(), r.to_value());
            if dx != 0.0 || dy != 0.0 {
                for e in doc::obj(&mut m, "nodes").values_mut().filter_map(Value::as_object_mut) {
                    // Only well-formed placed spots move; the rest is kept as it is.
                    if let (Some(ex), Some(ey)) = (e.get("x").and_then(Value::as_f64), e.get("y").and_then(Value::as_f64)) {
                        e.insert("x".into(), json!(doc::clamp_pos(ex + dx)));
                        e.insert("y".into(), json!(doc::clamp_pos(ey + dy)));
                    }
                }
            }
        }
        RegionChange::Meta(k, v) => {
            let meta = doc::obj(&mut m, "meta");
            match v {
                Some(v) => meta.insert(k.clone(), v.clone().into()),
                None => meta.remove(k),
            };
        }
    }
    Ok(write(m, ()))
}

/// A fresh `home` region.
pub fn new_home() -> Map<String, Value> {
    let mut m = doc::begin(Kind::Region, &Value::Null);
    m.insert("rect".into(), Rect::HOME.to_value());
    m.insert("nodes".into(), Value::Object(Map::new()));
    m
}

/// The region to write into: what is there, or (for `home` only) a fresh
/// one over `null`.
fn region_target(cur: Cur, home: bool) -> Result<Map<String, Value>, Error> {
    if cur.value.is_null() {
        return if home { Ok(new_home()) } else { Err(gone(cur, "region")) };
    }
    Ok(doc::begin(Kind::Region, cur.value))
}

fn usable_placed(m: &Map<String, Value>, key: &str) -> Option<u64> {
    m.get("nodes")?.get(key).and_then(Entry::parse).map(|e| e.placed)
}

/// `node.put(N, T, entry, stamp)` (a move's step 2): `entry` is the
/// source's entry, whole, with its new `x`, `y` and `label`. If T already
/// has a usable entry for N with `placed ≥ stamp`, it stops.
pub fn node_put(cur: Cur, home: bool, key: &str, entry: &Map<String, Value>, stamp: u64) -> Result<Edit<()>, Error> {
    let mut m = region_target(cur, home)?;
    if usable_placed(&m, key).is_some_and(|p| p >= stamp) {
        return Ok(Edit::Keep(()));
    }
    let mut e = entry.clone();
    e.insert("placed".into(), stamp.min(doc::MAX_STAMP).into());
    nodes(&mut m).insert(key.into(), Value::Object(e));
    Ok(write(m, ()))
}

/// `node.drop(N, S, s)` (a move's step 3, and repair): removes N's entry
/// **if** its `placed` is `s`.
pub fn node_drop(cur: Cur, key: &str, s: u64) -> Edit<()> {
    let placed = cur.value.get("nodes").and_then(|n| n.get(key)).and_then(|e| e.get("placed")).and_then(Value::as_u64);
    if placed != Some(s) {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Region, cur.value);
    nodes(&mut m).remove(key);
    write(m, ())
}

/// `node.layout(N, R, fields)`: sets `x`, `y`, `cols`, `rows`, flags,
/// `label` (a `null` removes one). N absent from R: nothing.
pub fn node_layout(cur: Cur, key: &str, set: &Map<String, Value>) -> Edit<()> {
    if !cur.value.get("nodes").and_then(|n| n.get(key)).is_some_and(Value::is_object) {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Region, cur.value);
    let e = nodes(&mut m).get_mut(key).and_then(Value::as_object_mut).expect("checked");
    for (k, v) in set {
        if v.is_null() {
            e.remove(k);
        } else {
            e.insert(k.clone(), v.clone());
        }
    }
    write(m, ())
}

/// `node.items(N, R, edits, ms)`: a source widget's pins. Applies the
/// `ItemAt` and `ItemsCleared` in `edits`, in order (others are ignored),
/// to the entry's `items`, and nothing else. A pin is `{x, y, at: ms}`:
/// `ms` comes from the caller, so applying it again gives the same result.
/// Past [`doc::MAX_ITEMS`] the oldest pins (by `at`, then by path) go, but
/// never one this call pinned. A path with an empty segment is skipped.
/// Fields a newer client wrote, on the entry and inside a pin, stay.
/// N absent from R: nothing.
pub fn node_items(cur: Cur, key: &str, edits: &[LayoutChange], ms: u64) -> Edit<()> {
    if !cur.value.get("nodes").and_then(|n| n.get(key)).is_some_and(Value::is_object) {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Region, cur.value);
    let e = nodes(&mut m).get_mut(key).and_then(Value::as_object_mut).expect("checked");
    let before = e.get("items").cloned();
    let mut mine: BTreeSet<&str> = BTreeSet::new();
    for c in edits {
        match c {
            LayoutChange::ItemsCleared => {
                e.remove("items");
                mine.clear();
            }
            LayoutChange::ItemAt { path, at: Some((x, y)) } if doc::valid_item_path(path) && x.is_finite() && y.is_finite() => {
                let items = doc::obj(e, "items");
                let pin = items.entry(path.clone()).or_insert_with(|| Value::Object(Map::new()));
                if !pin.is_object() {
                    *pin = Value::Object(Map::new());
                }
                let p = pin.as_object_mut().expect("just made");
                p.insert("x".into(), doc::clamp_pos(*x).into());
                p.insert("y".into(), doc::clamp_pos(*y).into());
                p.insert("at".into(), ms.min(doc::MAX_STAMP).into());
                mine.insert(path);
            }
            LayoutChange::ItemAt { path, at: None } if doc::valid_item_path(path) => {
                if let Some(items) = e.get_mut("items").and_then(Value::as_object_mut) {
                    items.remove(path);
                }
                mine.remove(path.as_str());
            }
            _ => {}
        }
    }
    if let Some(items) = e.get_mut("items").and_then(Value::as_object_mut) {
        let over = items.len().saturating_sub(doc::MAX_ITEMS);
        if over > 0 {
            let mut old: Vec<(u64, String)> =
                items.iter().filter(|(k, _)| !mine.contains(k.as_str())).map(|(k, v)| (v.get("at").and_then(Value::as_u64).unwrap_or(0), k.clone())).collect();
            old.sort();
            for (_, k) in old.into_iter().take(over) {
                items.remove(&k);
            }
        }
        if items.is_empty() {
            e.remove("items");
        }
    }
    if e.get("items") == before.as_ref() {
        return Edit::Keep(());
    }
    write(m, ())
}

/// `node.put_if_absent(N, R, entry)`: an automatic entry (`placed: 0`)
/// unless R has any entry for N.
pub fn node_put_if_absent(cur: Cur, home: bool, key: &str, entry: &Map<String, Value>) -> Result<Edit<()>, Error> {
    let mut m = region_target(cur, home)?;
    if m.get("nodes").and_then(|n| n.get(key)).is_some() {
        return Ok(Edit::Keep(()));
    }
    let mut e = entry.clone();
    e.insert("placed".into(), 0.into());
    nodes(&mut m).insert(key.into(), Value::Object(e));
    Ok(write(m, ()))
}

/// `node.remove(N, R)` (cleanup).
pub fn node_remove(cur: Cur, key: &str) -> Edit<()> {
    if cur.value.get("nodes").and_then(|n| n.get(key)).is_none() {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Region, cur.value);
    nodes(&mut m).remove(key);
    write(m, ())
}

/// A delete's step 1: each node a region shows, into its core's `home`, as
/// `node.put` would (`placed` already in each entry); unknown kinds whole,
/// unless home has the key already.
pub fn home_put_many(cur: Cur, entries: &[(String, Map<String, Value>)]) -> Edit<()> {
    let mut m = region_target(cur, true).expect("home is always writable");
    for (key, e) in entries {
        let stamp = e.get("placed").and_then(Value::as_u64);
        let skip = match stamp {
            Some(stamp) if crate::NodeRef::parse(key).is_known() => usable_placed(&m, key).is_some_and(|p| p >= stamp),
            _ => m.get("nodes").and_then(|n| n.get(key)).is_some(),
        };
        if !skip {
            nodes(&mut m).insert(key.clone(), Value::Object(e.clone()));
        }
    }
    write(m, ())
}

/// A delete's step 2: `null` at the version read.
pub fn region_null(cur: Cur) -> Edit<()> {
    if cur.value.is_null() { Edit::Keep(()) } else { Edit::Write(Value::Null, ()) }
}

// ----- cards -----

fn next_key(m: &Map<String, Value>, coll: &str) -> u64 {
    let max = m.get(coll).and_then(Value::as_object).into_iter().flatten().filter_map(|(k, _)| k.parse::<u64>().ok()).max().unwrap_or(0);
    m.get("next").and_then(Value::as_u64).unwrap_or(1).max(max + 1).max(1)
}

/// `card.add(token, fields)`: card `next`, and `next` bumped. The token
/// found: that card's number.
pub fn card_add(cur: Cur, token: &str, fields: &Map<String, Value>, now: u64) -> Edit<u64> {
    let found = cur.value.get("cards").and_then(Value::as_object).into_iter().flatten().find(|(_, c)| c.get("op").and_then(Value::as_str) == Some(token));
    if let Some(n) = found.and_then(|(k, _)| k.parse().ok()) {
        return Edit::Keep(n);
    }
    let mut m = doc::begin(Kind::Cards, cur.value);
    let n = next_key(&m, "cards");
    let mut c = fields.clone();
    c.insert("op".into(), token.into());
    c.insert("ms".into(), now.into());
    doc::obj(&mut m, "cards").insert(n.to_string(), Value::Object(c));
    m.insert("next".into(), (n + 1).into());
    prune_archived(&mut m);
    write(m, n)
}

/// Archived cards past the newest 500 go when the document would cross
/// 768 KiB.
fn prune_archived(m: &mut Map<String, Value>) {
    if doc::size_of(&Value::Object(m.clone())) <= SOFT_LIMIT {
        return;
    }
    let cards = doc::obj(m, "cards");
    let mut archived: Vec<(u64, String)> = cards
        .iter()
        .filter(|(_, c)| c.get("archived").and_then(Value::as_bool) == Some(true))
        .map(|(k, c)| (c.get("ms").and_then(Value::as_u64).unwrap_or(0), k.clone()))
        .collect();
    archived.sort_by(|a, b| b.cmp(a));
    for (_, k) in archived.into_iter().skip(KEEP_ARCHIVED) {
        cards.remove(&k);
    }
}

/// A change to one card.
#[derive(Clone, Debug, PartialEq)]
pub enum CardChange {
    Text(String),
    /// `red`, `yellow`, `green`, `blue` (or a word a newer client knows).
    Color(String),
    Size {
        w: f64,
        h: f64,
    },
    Min(bool),
    Archived(bool),
    /// Where a pinned card sits from its terminal.
    PinOffset {
        dx: f64,
        dy: f64,
    },
    /// Its text size, clamped to 4 to 72; `None` takes it out (the
    /// configured font size again).
    Font(Option<f64>),
    /// Check or uncheck the `k`-th line (0-based) whose item text is `text`.
    Tick {
        text: String,
        k: usize,
        done: bool,
    },
    /// Append `[ ] text`.
    AddItem {
        text: String,
        token: String,
    },
    /// The `k`-th line (0-based) whose item text is `text`: new words for
    /// it (its box kept), or with `None` taken out.
    EditItem {
        text: String,
        k: usize,
        new: Option<String>,
    },
}

fn card_mut(m: &mut Map<String, Value>, n: u64) -> Result<&mut Map<String, Value>, Error> {
    m.get_mut("cards").and_then(Value::as_object_mut).and_then(|c| c.get_mut(&n.to_string())).and_then(Value::as_object_mut).ok_or(Error::NotFound { what: format!("card {n}") })
}

/// `card.set`, `card.tick`, `card.add_item`.
pub fn card_set(cur: Cur, n: u64, ch: &CardChange, now: u64) -> Result<Edit<()>, Error> {
    if cur.value.is_null() {
        return Err(Error::NotFound { what: format!("card {n}") });
    }
    let mut m = doc::begin(Kind::Cards, cur.value);
    let c = card_mut(&mut m, n)?;
    match ch {
        CardChange::Text(t) => {
            c.insert("text".into(), t.clone().into());
        }
        CardChange::Color(col) => {
            c.insert("color".into(), col.clone().into());
        }
        CardChange::Size { w, h } => {
            // A non-finite side is ignored and the old value kept (unlike a font, which is cleared), never stored: NaN would become null.
            for (k, v) in [("w", w), ("h", h)] {
                if v.is_finite() {
                    c.insert(k.into(), v.clamp(40.0, 4000.0).into());
                }
            }
        }
        CardChange::Min(b) => {
            c.insert("min".into(), (*b).into());
        }
        CardChange::Archived(b) => {
            c.insert("archived".into(), (*b).into());
        }
        CardChange::Font(f) => match f.filter(|f| f.is_finite()) {
            Some(f) => {
                c.insert("font".into(), f.clamp(4.0, 72.0).into());
            }
            None => {
                c.remove("font");
            }
        },
        CardChange::PinOffset { dx, dy } => {
            let pin = c.get_mut("pin").and_then(Value::as_object_mut).ok_or(Error::NotFound { what: format!("card {n}'s pin") })?;
            pin.insert("dx".into(), doc::clamp_pos(*dx).into());
            pin.insert("dy".into(), doc::clamp_pos(*dy).into());
        }
        CardChange::Tick { text, k, done } => {
            let body = c.get("text").and_then(Value::as_str).unwrap_or("");
            let new = tick(body, text, *k, *done).ok_or(Error::ItemGone)?;
            c.insert("text".into(), new.into());
        }
        CardChange::EditItem { text, k, new } => {
            if new.as_deref().is_some_and(|w| w.trim().is_empty()) {
                return Err(Error::Invalid("an item needs words".into()));
            }
            let body = c.get("text").and_then(Value::as_str).unwrap_or("");
            let changed = edit_item(body, text, *k, new.as_deref()).ok_or(Error::ItemGone)?;
            c.insert("text".into(), changed.into());
        }
        CardChange::AddItem { text, token } => {
            let ops = c.get("ops").and_then(Value::as_object);
            if ops.is_some_and(|o| o.contains_key(token)) {
                return Ok(Edit::Keep(()));
            }
            let body = c.get("text").and_then(Value::as_str).unwrap_or("");
            let line = format!("[ ] {}", text.trim());
            let new = if body.trim().is_empty() { line } else { format!("{}\n{line}", body.trim_end_matches('\n')) };
            c.insert("text".into(), new.into());
            let ops = doc::obj(c, "ops");
            ops.insert(token.clone(), now.into());
            let mut by_age: Vec<(u64, String)> = ops.iter().map(|(k, v)| (v.as_u64().unwrap_or(0), k.clone())).collect();
            by_age.sort_by(|a, b| b.cmp(a));
            for (_, k) in by_age.into_iter().skip(KEEP_ITEM_TOKENS) {
                ops.remove(&k);
            }
        }
    }
    Ok(write(m, ()))
}

/// `card.remove(id)`.
pub fn card_remove(cur: Cur, n: u64) -> Edit<()> {
    if cur.value.get("cards").and_then(|c| c.get(n.to_string())).is_none() {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Cards, cur.value);
    doc::obj(&mut m, "cards").remove(&n.to_string());
    write(m, ())
}

/// A line's item: its text without `- ` and the box marker, and whether
/// it is checked. Empty lines aren't items.
fn item(line: &str) -> Option<(bool, &str)> {
    let l = line.trim();
    if l.is_empty() {
        return None;
    }
    let l = l.strip_prefix("- ").unwrap_or(l);
    for (prefix, done) in [("[x]", true), ("[X]", true), ("☑", true), ("✓", true), ("[ ]", false), ("☐", false)] {
        if let Some(rest) = l.strip_prefix(prefix) {
            return Some((done, rest.trim_start()));
        }
    }
    Some((false, l))
}

/// The items of a card's text, in order.
pub fn items(text: &str) -> Vec<(bool, &str)> {
    text.lines().filter_map(item).collect()
}

/// What "item `i`" (0-based) is, as `card.tick` names it: its text, and
/// which line with that text it is.
pub fn item_ref(text: &str, i: usize) -> Option<(String, usize)> {
    let all = items(text);
    let (_, t) = all.get(i)?;
    let k = all[..i].iter().filter(|(_, o)| o == t).count();
    Some((t.to_string(), k))
}

/// `text` with the `k`-th line whose item is `item` set to `done`: a set,
/// never a toggle.
fn tick(text: &str, want: &str, k: usize, done: bool) -> Option<String> {
    let mut seen = 0;
    let mut hit = false;
    let lines: Vec<String> = text
        .lines()
        .map(|line| match item(line) {
            Some((_, t)) if t == want && !hit => {
                if seen == k {
                    hit = true;
                    return format!("[{}] {t}", if done { "x" } else { " " });
                }
                seen += 1;
                line.to_string()
            }
            _ => line.to_string(),
        })
        .collect();
    hit.then(|| lines.join("\n"))
}

/// `text` with the `k`-th line whose item is `want` given new words
/// (its box kept as it is) or, with `None`, taken out.
fn edit_item(text: &str, want: &str, k: usize, new: Option<&str>) -> Option<String> {
    let mut seen = 0;
    let mut hit = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        match item(line) {
            Some((done, t)) if t == want && !hit => {
                if seen == k {
                    hit = true;
                    if let Some(words) = new {
                        lines.push(format!("[{}] {}", if done { "x" } else { " " }, words.trim()));
                    }
                    continue;
                }
                seen += 1;
                lines.push(line.to_string());
            }
            _ => lines.push(line.to_string()),
        }
    }
    hit.then(|| lines.join("\n"))
}

// ----- mail -----

/// `mail.add(token, msg)` on one mailbox: message `next`; read mail past
/// the newest 50 pruned; an absent mailbox is made, a `null` (removed
/// terminal) one refused.
pub fn mail_add(cur: Cur, msg: &Map<String, Value>, to: &str) -> Result<Edit<u64>, Error> {
    if cur.deleted() {
        return Err(Error::NotFound { what: format!("{to}'s mailbox") });
    }
    let token = msg.get("id").and_then(Value::as_str).unwrap_or("");
    let found = cur.value.get("mail").and_then(Value::as_object).into_iter().flatten().find(|(_, m)| m.get("id").and_then(Value::as_str) == Some(token));
    if let Some(n) = found.and_then(|(k, _)| k.parse().ok()) {
        return Ok(Edit::Keep(n));
    }
    let mut m = doc::begin(Kind::Mail, cur.value);
    let n = next_key(&m, "mail");
    let mail = doc::obj(&mut m, "mail");
    mail.insert(n.to_string(), Value::Object(msg.clone()));
    let mut read: Vec<u64> = mail.iter().filter(|(_, v)| v.get("read").and_then(Value::as_bool) == Some(true)).filter_map(|(k, _)| k.parse().ok()).collect();
    read.sort_unstable_by(|a, b| b.cmp(a));
    for k in read.into_iter().skip(KEEP_READ_MAIL) {
        mail.remove(&k.to_string());
    }
    m.insert("next".into(), (n + 1).into());
    let out = Value::Object(m);
    if doc::size_of(&out) > SOFT_LIMIT {
        return Err(Error::MailboxFull { to: to.into() });
    }
    Ok(Edit::Write(out, n))
}

/// `mail.mark_read(ns)`: `read: true` on exactly those keys.
pub fn mail_mark_read(cur: Cur, ns: &[u64]) -> Edit<()> {
    if cur.value.is_null() {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Mail, cur.value);
    let mail = doc::obj(&mut m, "mail");
    for n in ns {
        if let Some(e) = mail.get_mut(&n.to_string()).and_then(Value::as_object_mut) {
            e.insert("read".into(), true.into());
        }
    }
    write(m, ())
}

/// `mailbox.clear`: `null` (the terminal was removed; addresses are never
/// reused).
pub fn mailbox_clear(cur: Cur) -> Edit<()> {
    region_null(cur)
}

// ----- restore, view, import -----

/// `restore.claim(addr, pid, token)`: `true` when we won.
pub fn restore_claim(cur: Cur, addr: &str, pid: u64, token: &str, now: u64) -> Edit<bool> {
    if let Some(c) = doc::claims(cur.value).get(addr).filter(|c| c.pid == pid) {
        return Edit::Keep(c.by == token);
    }
    let mut m = doc::begin(Kind::Restore, cur.value);
    doc::obj(&mut m, "claims").insert(addr.into(), json!({"pid": pid, "by": token, "ms": now}));
    write(m, true)
}

/// `restore.unclaim(addr)` (the terminal is gone).
pub fn restore_unclaim(cur: Cur, addr: &str) -> Edit<()> {
    if cur.value.get("claims").and_then(|c| c.get(addr)).is_none() {
        return Edit::Keep(());
    }
    let mut m = doc::begin(Kind::Restore, cur.value);
    doc::obj(&mut m, "claims").remove(addr);
    write(m, ())
}

/// `view.set(field)`.
pub fn view_set(cur: Cur, key: &str, v: &Value) -> Edit<()> {
    let mut m = doc::begin(Kind::View, cur.value);
    m.insert(key.into(), v.clone());
    write(m, ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val<R>(e: Edit<R>) -> Value {
        match e {
            Edit::Write(v, _) => v,
            Edit::Keep(_) => panic!("kept"),
        }
    }

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn edit_and_remove_items() {
        let t = "plan\n[x] a\n- [ ] b\n[ ] a";
        // The second "a": new words, box kept; the first "a" (checked) keeps its box too.
        assert_eq!(edit_item(t, "a", 1, Some(" c ")).as_deref(), Some("plan\n[x] a\n- [ ] b\n[ ] c"));
        assert_eq!(edit_item(t, "a", 0, Some("z")).as_deref(), Some("plan\n[x] z\n- [ ] b\n[ ] a"));
        assert_eq!(edit_item(t, "b", 0, None).as_deref(), Some("plan\n[x] a\n[ ] a"));
        assert_eq!(edit_item(t, "b", 1, None), None);
        assert_eq!(edit_item(t, "nope", 0, None), None);
        let cards = json!({"bg": "cards", "v": 1, "cards": {"3": {"text": t, "color": "blue"}}});
        let v = val(card_set(Cur::new(1, &cards), 3, &CardChange::EditItem { text: "b".into(), k: 0, new: None }, 9).unwrap());
        assert_eq!(v["cards"]["3"]["text"], "plan\n[x] a\n[ ] a");
        assert!(matches!(card_set(Cur::new(1, &v), 3, &CardChange::EditItem { text: "b".into(), k: 0, new: None }, 9), Err(Error::ItemGone)));
        assert!(card_set(Cur::new(1, &cards), 3, &CardChange::EditItem { text: "b".into(), k: 0, new: Some("  ".into()) }, 9).is_err());
    }

    /// Re-applying an operation to its own result writes nothing new.
    fn again<R: PartialEq + std::fmt::Debug>(v: &Value, f: impl Fn(Cur) -> Edit<R>) {
        match f(Cur::new(5, v)) {
            Edit::Keep(_) => {}
            Edit::Write(w, _) => assert_eq!(&w, v, "re-applying changed it"),
        }
    }

    /// A region with fields and entries this client doesn't know.
    fn region() -> Value {
        json!({"bg": "region", "v": 1, "name": "r", "rect": {"x": 10, "y": 20, "w": 100, "h": 100}, "future": {"a": 1},
               "nodes": {"t/a/t1": {"x": 1, "y": 2, "placed": 5, "glow": true},
                         "t/a/t2": {"x": "bad", "y": 2, "placed": 5},
                         "unit/7": {"x": 3, "y": 3, "shape": "hex"}}})
    }

    fn keeps_unknown(v: &Value) {
        assert_eq!(v["future"], json!({"a": 1}), "{v}");
        assert_eq!(v["nodes"]["t/a/t2"], json!({"x": "bad", "y": 2, "placed": 5}));
        assert_eq!(v["nodes"]["unit/7"], json!({"x": 3, "y": 3, "shape": "hex"}));
    }

    #[test]
    fn frame_keeps_members_in_place() {
        // Grow 5 left and 8 up: spots shift by (5, 8), so they stay put on the canvas.
        let c = RegionChange::Frame { x: 5.0, y: 12.0, w: 120.0, h: 130.0 };
        let v = val(region_set(Cur::new(3, &region()), false, &c).unwrap());
        assert_eq!(v["rect"], json!({"x": 5.0, "y": 12.0, "w": 120.0, "h": 130.0}));
        assert_eq!(v["nodes"]["t/a/t1"], json!({"x": 6.0, "y": 10.0, "placed": 5, "glow": true}));
        assert_eq!(v["nodes"]["unit/7"], json!({"x": 8.0, "y": 11.0, "shape": "hex"}));
        // Not a usable spot: left as it is.
        assert_eq!(v["nodes"]["t/a/t2"], json!({"x": "bad", "y": 2, "placed": 5}));
        assert_eq!(v["future"], json!({"a": 1}));
        assert!(region_set(Cur::new(3, &region()), true, &c).is_err());
    }

    #[test]
    fn region_ops_keep_what_they_dont_own() {
        let r = region();
        for c in [
            RegionChange::Name("n".into()),
            RegionChange::Color("#aabbcc".into()),
            RegionChange::Rect { x: 1.0, y: 2.0, w: 3.0, h: 4.0 },
            RegionChange::Meta("k".into(), Some("v".into())),
        ] {
            let v = val(region_set(Cur::new(3, &r), false, &c).unwrap());
            keeps_unknown(&v);
            again(&v, |c2| region_set(c2, false, &c).unwrap());
        }
        let e = map(json!({"x": 9, "y": 9, "label": "zsh · laptop", "glow": true}));
        let v = val(node_put(Cur::new(3, &r), false, "t/b/t9", &e, 100).unwrap());
        keeps_unknown(&v);
        assert_eq!(v["nodes"]["t/b/t9"]["placed"], 100);
        assert_eq!(v["nodes"]["t/b/t9"]["glow"], true);
        again(&v, |c| node_put(c, false, "t/b/t9", &e, 100).unwrap());
        // An older stamp stops; a newer one writes.
        assert!(matches!(node_put(Cur::new(4, &v), false, "t/b/t9", &e, 99).unwrap(), Edit::Keep(())));
        assert!(matches!(node_put(Cur::new(4, &v), false, "t/b/t9", &e, 101).unwrap(), Edit::Write(..)));

        let v = val(node_layout(Cur::new(3, &r), "t/a/t1", &map(json!({"x": 7, "cols": 90}))));
        keeps_unknown(&v);
        assert_eq!(v["nodes"]["t/a/t1"], json!({"x": 7, "y": 2, "placed": 5, "glow": true, "cols": 90}));
        assert!(matches!(node_layout(Cur::new(3, &r), "t/a/t9", &map(json!({"x": 7}))), Edit::Keep(())));

        // Pins: in place, twice-safe, everything else kept.
        let w = json!({"bg": "region", "v": 1, "future": 1, "nodes": {"s/p/widget/a": {"x": 1, "y": 2, "placed": 5, "glow": true,
            "items": {"agent/k": {"x": 1, "y": 1, "at": 3, "shape": "hex"}}}}});
        let at = |p: &str, xy: Option<(f64, f64)>| LayoutChange::ItemAt { path: p.into(), at: xy };
        let two = [at("agent/k", Some((9.0, 8.0))), at("item/7", Some((1.0, 2.0)))];
        let v = val(node_items(Cur::new(3, &w), "s/p/widget/a", &two, 50));
        assert_eq!(v["nodes"]["s/p/widget/a"]["items"]["agent/k"], json!({"x": 9.0, "y": 8.0, "at": 50, "shape": "hex"}));
        assert_eq!(v["nodes"]["s/p/widget/a"]["items"]["item/7"], json!({"x": 1.0, "y": 2.0, "at": 50}));
        assert_eq!((v["future"].clone(), v["nodes"]["s/p/widget/a"]["glow"].clone()), (json!(1), json!(true)));
        again(&v, |c| node_items(c, "s/p/widget/a", &two, 50));
        // Unpin: the other pin stays; twice is the same.
        let u = val(node_items(Cur::new(3, &v), "s/p/widget/a", &[at("agent/k", None)], 60));
        assert!(u["nodes"]["s/p/widget/a"]["items"].get("agent/k").is_none() && u["nodes"]["s/p/widget/a"]["items"].get("item/7").is_some());
        again(&u, |c| node_items(c, "s/p/widget/a", &[at("agent/k", None)], 60));
        // Empty segments and non-numbers are refused; an unknown widget is left alone.
        for bad in ["", "a//b", "/a", "a/"] {
            assert!(matches!(node_items(Cur::new(3, &w), "s/p/widget/a", &[at(bad, Some((1.0, 1.0)))], 5), Edit::Keep(())), "{bad:?}");
        }
        assert!(matches!(node_items(Cur::new(3, &w), "s/p/widget/a", &[at("a/b", Some((f64::NAN, 1.0)))], 5), Edit::Keep(())));
        assert!(matches!(node_items(Cur::new(3, &w), "s/p/widget/zz", &[at("a/b", Some((1.0, 1.0)))], 5), Edit::Keep(())));
        // Cleared: `items` gone, the rest kept; a pin after it in the same write stays.
        let c = val(node_items(Cur::new(3, &w), "s/p/widget/a", &[LayoutChange::ItemsCleared], 5));
        assert_eq!(c["nodes"]["s/p/widget/a"], json!({"x": 1, "y": 2, "placed": 5, "glow": true}));
        again(&c, |c| node_items(c, "s/p/widget/a", &[LayoutChange::ItemsCleared], 5));
        let c = val(node_items(Cur::new(3, &w), "s/p/widget/a", &[LayoutChange::ItemsCleared, at("n/1", Some((0.0, 0.0)))], 5));
        assert_eq!(c["nodes"]["s/p/widget/a"]["items"], json!({"n/1": {"x": 0.0, "y": 0.0, "at": 5}}));
        // The cap: the oldest by `at` goes, ties by path; never one written now.
        let mut full = Map::new();
        for i in 0..doc::MAX_ITEMS {
            full.insert(format!("a/{i:03}"), json!({"x": 0, "y": 0, "at": 100 + (i as u64 % 2)}));
        }
        let f = json!({"bg": "region", "v": 1, "nodes": {"w": {"placed": 1, "items": full}}});
        let v = val(node_items(Cur::new(3, &f), "w", &[at("new/1", Some((1.0, 1.0)))], 1));
        let items = v["nodes"]["w"]["items"].as_object().unwrap();
        assert_eq!(items.len(), doc::MAX_ITEMS);
        assert!(items.contains_key("new/1"), "the new pin is kept although it is the oldest");
        assert!(!items.contains_key("a/000") && items.contains_key("a/001"), "at 100 before 101, then by path");
        again(&v, |c| node_items(c, "w", &[at("new/1", Some((1.0, 1.0)))], 1));
        // Several in one write, all kept.
        let batch: Vec<LayoutChange> = (0..3).map(|i| at(&format!("b/{i}"), Some((i as f64, 0.0)))).collect();
        let v = val(node_items(Cur::new(3, &f), "w", &batch, 1));
        let items = v["nodes"]["w"]["items"].as_object().unwrap();
        assert!(items.len() == doc::MAX_ITEMS && (0..3).all(|i| items.contains_key(&format!("b/{i}"))));

        // Drop is conditional on the stamp.
        assert!(matches!(node_drop(Cur::new(3, &r), "t/a/t1", 4), Edit::Keep(())));
        let v = val(node_drop(Cur::new(3, &r), "t/a/t1", 5));
        keeps_unknown(&v);
        assert!(v["nodes"].get("t/a/t1").is_none());
        again(&v, |c| node_drop(c, "t/a/t1", 5));

        let v = val(node_put_if_absent(Cur::new(3, &r), false, "t/a/t5", &map(json!({"label": "x"}))).unwrap());
        assert_eq!(v["nodes"]["t/a/t5"], json!({"label": "x", "placed": 0}));
        keeps_unknown(&v);
        assert!(matches!(node_put_if_absent(Cur::new(3, &r), false, "t/a/t2", &Map::new()).unwrap(), Edit::Keep(())));

        let v = val(node_remove(Cur::new(3, &r), "t/a/t1"));
        keeps_unknown(&v);
        again(&v, |c| node_remove(c, "t/a/t1"));
    }

    #[test]
    fn regions_deleted_and_home() {
        let null = Value::Null;
        assert_eq!(region_set(Cur::new(4, &null), false, &RegionChange::Name("x".into())), Err(Error::RegionDeleted));
        assert!(matches!(region_set(Cur::new(0, &null), false, &RegionChange::Name("x".into())), Err(Error::NotFound { .. })));
        assert!(matches!(region_set(Cur::new(2, &region()), true, &RegionChange::Name("x".into())), Err(Error::Invalid(_))));
        assert!(region_set(Cur::new(2, &region()), true, &RegionChange::Color("#000000".into())).is_ok());
        assert_eq!(node_put(Cur::new(4, &null), false, "t/a/t1", &Map::new(), 5), Err(Error::RegionDeleted));
        // A null home is written over.
        let v = val(node_put(Cur::new(4, &null), true, "t/a/t1", &Map::new(), 5).unwrap());
        assert_eq!(v["rect"], json!({"x": 0.0, "y": 0.0, "w": 1.0, "h": 1.0}));
        assert_eq!(v["nodes"]["t/a/t1"]["placed"], 5);
        assert!(matches!(region_null(Cur::new(4, &null)), Edit::Keep(())));
        assert_eq!(region_null(Cur::new(4, &region())), Edit::Write(Value::Null, ()));
    }

    #[test]
    fn create_at_version_zero() {
        let body = map(json!({"name": "run", "rect": {"x": 0, "y": 0, "w": 9, "h": 9}, "created": {"ms": 1}}));
        let v = val(region_create(Cur::new(0, &Value::Null), &body, "op1"));
        assert_eq!(v["created"], json!({"ms": 1, "op": "op1"}));
        assert_eq!(v["nodes"], json!({}));
        assert_eq!(region_create(Cur::new(1, &v), &body, "op1"), Edit::Keep(Created::Ours));
        assert_eq!(region_create(Cur::new(1, &v), &body, "op2"), Edit::Keep(Created::Taken));
        // Deleted since: taken.
        assert_eq!(region_create(Cur::new(2, &Value::Null), &body, "op1"), Edit::Keep(Created::Taken));
    }

    #[test]
    fn index_keys() {
        let ix = json!({"bg": "regions", "v": 1, "regions": {"aaaaaaaa": {"ms": 1, "x": 1}, "dddddddd": {"ms": 2}}, "z": 1});
        let v = val(index_add(Cur::new(1, &ix), "bbbbbbbb", 5, &["dddddddd".into()]));
        assert_eq!(v, json!({"bg": "regions", "v": 1, "regions": {"aaaaaaaa": {"ms": 1, "x": 1}, "bbbbbbbb": {"ms": 5}}, "z": 1}));
        again(&v, |c| index_add(c, "bbbbbbbb", 9, &[]));
        let v = val(index_remove(Cur::new(1, &v), "bbbbbbbb", &[]));
        assert!(v["regions"].get("bbbbbbbb").is_none());
        assert_eq!(val(index_add(Cur::new(0, &Value::Null), "home", 3, &[])), json!({"bg": "regions", "v": 1, "regions": {"home": {"ms": 3}}}));
    }

    #[test]
    fn delete_moves_nodes_home() {
        let home = json!({"bg": "region", "v": 1, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}, "nodes": {"t/a/t1": {"placed": 50}}, "q": 1});
        let entries = vec![
            ("t/a/t1".to_string(), map(json!({"x": 1, "y": 1, "placed": 40}))),
            ("t/a/t2".to_string(), map(json!({"x": 1, "y": 1, "placed": 40, "glow": 1}))),
            ("unit/7".to_string(), map(json!({"shape": "hex"}))),
        ];
        let v = val(home_put_many(Cur::new(2, &home), &entries));
        assert_eq!(v["q"], 1);
        assert_eq!(v["nodes"]["t/a/t1"], json!({"placed": 50}), "a newer home entry stays");
        assert_eq!(v["nodes"]["t/a/t2"]["glow"], 1);
        assert_eq!(v["nodes"]["unit/7"], json!({"shape": "hex"}));
        again(&v, |c| home_put_many(c, &entries));
    }

    #[test]
    fn a_cards_text_size() {
        let cards = json!({"bg": "cards", "v": 1, "next": 3, "cards": {"1": {"text": "a", "glow": 1}, "2": {"text": "b", "font": 20}}});
        let set = |v: &Value, n: u64, f: Option<f64>| val(card_set(Cur::new(2, v), n, &CardChange::Font(f), 1).unwrap());
        // Set, on a card without the field; other fields and cards stay.
        let v = set(&cards, 1, Some(16.0));
        assert_eq!(v["cards"]["1"], json!({"text": "a", "glow": 1, "font": 16.0}));
        assert_eq!(v["cards"]["2"], cards["cards"]["2"]);
        again(&v, |cur| card_set(cur, 1, &CardChange::Font(Some(16.0)), 1).unwrap());
        // Clamped to 4–72, as a terminal's `font` is.
        assert_eq!(set(&cards, 1, Some(500.0))["cards"]["1"]["font"], json!(72.0));
        assert_eq!(set(&cards, 1, Some(0.5))["cards"]["1"]["font"], json!(4.0));
        // Cleared: the field goes (not a null left behind).
        let v = set(&cards, 2, None);
        assert_eq!(v["cards"]["2"], json!({"text": "b"}));
        again(&v, |cur| card_set(cur, 2, &CardChange::Font(None), 1).unwrap());
        // Clearing a card that has none changes nothing; not a number clears.
        assert_eq!(set(&cards, 1, None)["cards"]["1"], cards["cards"]["1"]);
        assert_eq!(set(&cards, 2, Some(f64::NAN))["cards"]["2"], json!({"text": "b"}));
        // Read back.
        let read = doc::cards(&set(&cards, 1, Some(16.0)));
        assert_eq!(read.iter().map(|c| (c.n, c.font)).collect::<Vec<_>>(), vec![(1, Some(16.0)), (2, Some(20.0))]);
    }

    #[test]
    fn cards() {
        let cards = json!({"bg": "cards", "v": 1, "next": 4, "x": 2, "cards": {"3": {"text": "[ ] a\n[ ] b\n[ ] a", "pin": {"t": "t7", "dx": 1, "dy": 2, "z": 1}, "glow": 1}, "bad": {"text": 7}}});
        let add = card_add(Cur::new(1, &cards), "tok", &map(json!({"text": "new"})), 9);
        assert_eq!(*add.out(), 4);
        let v = val(add);
        assert_eq!((v["next"].clone(), v["x"].clone(), v["cards"]["bad"].clone()), (json!(5), json!(2), json!({"text": 7})));
        assert_eq!(card_add(Cur::new(2, &v), "tok", &Map::new(), 10), Edit::Keep(4));
        // From nothing.
        let fresh = val(card_add(Cur::new(0, &Value::Null), "t", &Map::new(), 1));
        assert_eq!((fresh["bg"].clone(), fresh["next"].clone()), (json!("cards"), json!(2)));
        assert!(fresh["cards"].get("1").is_some());

        let ch = [
            CardChange::Text("t".into()),
            CardChange::Color("blue".into()),
            CardChange::Size { w: 1.0, h: 9999.0 },
            CardChange::Min(true),
            CardChange::Archived(true),
            CardChange::Font(Some(15.0)),
            CardChange::Font(None),
            CardChange::PinOffset { dx: 5.0, dy: 6.0 },
            CardChange::AddItem { text: "c".into(), token: "i1".into() },
        ];
        for c in &ch {
            let v = val(card_set(Cur::new(2, &cards), 3, c, 1).unwrap());
            assert_eq!(v["cards"]["3"]["glow"], 1);
            assert_eq!(v["cards"]["bad"], json!({"text": 7}));
            again(&v, |cur| card_set(cur, 3, c, 1).unwrap());
        }
        let v = val(card_set(Cur::new(2, &cards), 3, &CardChange::PinOffset { dx: 5.0, dy: 6.0 }, 1).unwrap());
        assert_eq!(v["cards"]["3"]["pin"], json!({"t": "t7", "dx": 5.0, "dy": 6.0, "z": 1}));
        assert!(matches!(card_set(Cur::new(2, &cards), 9, &CardChange::Min(true), 1), Err(Error::NotFound { .. })));

        // Tick by text and occurrence: the second "a".
        let t = CardChange::Tick { text: "a".into(), k: 1, done: true };
        let v = val(card_set(Cur::new(2, &cards), 3, &t, 1).unwrap());
        assert_eq!(v["cards"]["3"]["text"], "[ ] a\n[ ] b\n[x] a");
        again(&v, |c| card_set(c, 3, &t, 1).unwrap());
        assert_eq!(card_set(Cur::new(2, &cards), 3, &CardChange::Tick { text: "zz".into(), k: 0, done: true }, 1), Err(Error::ItemGone));
        assert_eq!(item_ref("[ ] a\n[ ] b\n[ ] a", 2), Some(("a".into(), 1)));
        // An item added before the one ticked: the tick still finds it.
        let added = val(card_set(Cur::new(2, &cards), 3, &CardChange::Text("[ ] new\n[ ] a\n[ ] b\n[ ] a".into()), 1).unwrap());
        let v = val(card_set(Cur::new(3, &added), 3, &t, 1).unwrap());
        assert_eq!(v["cards"]["3"]["text"], "[ ] new\n[ ] a\n[ ] b\n[x] a");

        let v = val(card_remove(Cur::new(2, &cards), 3));
        assert!(v["cards"].get("3").is_none());
        again(&v, |c| card_remove(c, 3));
    }

    #[test]
    fn a_non_finite_card_size_side_is_ignored_and_the_old_value_kept() {
        let cards = json!({"bg": "cards", "v": 1, "next": 4, "cards": {"3": {"text": "t", "w": 100.0, "h": 200.0}}});
        let set = |w: f64, h: f64| val(card_set(Cur::new(2, &cards), 3, &CardChange::Size { w, h }, 1).unwrap())["cards"]["3"].clone();
        let v = set(f64::NAN, f64::INFINITY);
        assert_eq!((v["w"].clone(), v["h"].clone()), (json!(100.0), json!(200.0)));
        let v = set(f64::NAN, 300.0);
        assert_eq!((v["w"].clone(), v["h"].clone()), (json!(100.0), json!(300.0)));
    }

    #[test]
    fn archived_cards_are_pruned_past_the_soft_limit() {
        let mut cards = Map::new();
        let big = "x".repeat(2000);
        for i in 1..=600u64 {
            cards.insert(i.to_string(), json!({"text": big, "archived": true, "ms": i}));
        }
        let doc = json!({"bg": "cards", "v": 1, "next": 601, "cards": cards});
        let v = val(card_add(Cur::new(1, &doc), "t", &map(json!({"text": "live"})), 1000));
        let left = v["cards"].as_object().unwrap();
        assert_eq!(left.len(), 501, "the newest 500 archived stay, the new one goes in");
        assert!(left.contains_key("601") && !left.contains_key("1") && left.contains_key("600"));
    }

    #[test]
    fn mailboxes() {
        let msg = |id: &str| map(json!({"id": id, "from": "t3", "body": "hi", "read": false}));
        let v = val(mail_add(Cur::new(0, &Value::Null), &msg("a"), "t7").unwrap());
        assert_eq!((v["bg"].clone(), v["next"].clone()), (json!("mail"), json!(2)));
        assert_eq!(mail_add(Cur::new(1, &v), &msg("a"), "t7").unwrap(), Edit::Keep(1));
        assert!(matches!(mail_add(Cur::new(3, &Value::Null), &msg("a"), "t7"), Err(Error::NotFound { .. })));
        // Read mail past 50 goes.
        let mut box_ = json!({"bg": "mail", "v": 1, "next": 61, "mail": {}, "x": 1});
        for i in 1..=60u64 {
            box_["mail"][i.to_string()] = json!({"id": format!("m{i}"), "read": i <= 55});
        }
        let v = val(mail_add(Cur::new(1, &box_), &msg("new"), "t7").unwrap());
        let m = v["mail"].as_object().unwrap();
        assert_eq!(m.len(), 50 + 5 + 1);
        assert!(!m.contains_key("5") && m.contains_key("6") && m.contains_key("61"));
        assert_eq!(v["x"], 1);
        // Full.
        let huge = json!({"bg": "mail", "v": 1, "mail": {"1": {"id": "x", "body": "y".repeat(SOFT_LIMIT), "read": false}}});
        assert!(matches!(mail_add(Cur::new(1, &huge), &msg("z"), "t7"), Err(Error::MailboxFull { .. })));

        let v = val(mail_mark_read(Cur::new(1, &box_), &[56, 99]));
        assert_eq!(v["mail"]["56"]["read"], true);
        assert_eq!(v["mail"]["57"]["read"], false);
        again(&v, |c| mail_mark_read(c, &[56, 99]));
        assert_eq!(mailbox_clear(Cur::new(1, &box_)), Edit::Write(Value::Null, ()));
    }

    #[test]
    fn claims_and_view() {
        let r = json!({"bg": "restore", "v": 1, "claims": {"t1": {"pid": 5, "by": "other", "ms": 1}}, "x": 1});
        assert_eq!(restore_claim(Cur::new(1, &r), "t1", 5, "me", 2), Edit::Keep(false));
        let won = restore_claim(Cur::new(1, &r), "t1", 6, "me", 2);
        assert!(*won.out());
        let v = val(won);
        assert_eq!(v["x"], 1);
        assert_eq!(restore_claim(Cur::new(2, &v), "t1", 6, "me", 3), Edit::Keep(true));
        let v = val(restore_unclaim(Cur::new(2, &v), "t1"));
        again(&v, |c| restore_unclaim(c, "t1"));

        let v = json!({"bg": "view", "v": 1, "minimap": false, "sidebar": true});
        let v2 = val(view_set(Cur::new(1, &v), "camera", &json!({"x": 1})));
        assert_eq!(v2["minimap"], false);
    }
}

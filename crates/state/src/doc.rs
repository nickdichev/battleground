//! The common shape of every document, and typed views of their contents.
//!
//! Views are for reading only. Writes edit the JSON in place (see
//! `ops.rs`), touching only the fields an operation owns, so fields and
//! entries this client doesn't know survive every write. Entries are parsed
//! one by one: one that doesn't parse is kept verbatim and isn't used.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

/// The schema version this client writes.
pub const V: u64 = 1;

/// The `v` the old region documents (`bg-regions`, `bg-r-<id>`) are
/// frozen at once the app has imported them into `bg-sync` (S5 of
/// docs/plans/sync-engine.md): a client that still writes them (older
/// than S5) then fails loudly ([`crate::Error::ReadOnly`]) instead of
/// writing where nobody reads.
pub const FROZEN: u64 = 2;

/// Numbers are clamped when used.
pub const MAX_POS: f64 = 1e7;
pub const MAX_SIZE: f64 = 1e6;
/// What is used of a document; the rest is ignored, kept, and logged.
pub const MAX_REGIONS: usize = 1_000;
pub const MAX_NODES: usize = 5_000;
pub const MAX_CARDS: usize = 10_000;
pub const MAX_MAIL: usize = 1_000;
/// `placed` saturates here: the largest integer a double holds exactly.
pub const MAX_STAMP: u64 = 1 << 53;
/// A node entry's `label`, in characters.
pub const MAX_LABEL: usize = 64;

/// What a document says it is (`"bg"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Regions,
    Region,
    Cards,
    Mail,
    Restore,
    View,
    /// `bg-sync`: the replicated canvas (`syncstore`).
    Sync,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Regions => "regions",
            Kind::Region => "region",
            Kind::Cards => "cards",
            Kind::Mail => "mail",
            Kind::Restore => "restore",
            Kind::View => "view",
            Kind::Sync => "sync",
        }
    }

    /// The kind a document of this name must be, if it is one of ours.
    pub fn of_name(name: &str) -> Option<Kind> {
        Some(match name {
            "bg-regions" => Kind::Regions,
            "bg-cards" => Kind::Cards,
            "bg-restore" => Kind::Restore,
            "bg-view" => Kind::View,
            "bg-sync" => Kind::Sync,
            n if n.starts_with("bg-r-") => Kind::Region,
            n if n.starts_with("bg-mail-") => Kind::Mail,
            _ => return None,
        })
    }
}

/// Whether a document can be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Envelope {
    /// `null`: never written, or deleted.
    Absent,
    /// This version or an older one (upgraded when written).
    Ok,
    /// A newer schema: read what can be read, write nothing.
    Newer(u64),
    /// Not an object, another `bg`, or a `v` that isn't a number: shown,
    /// never written.
    Unreadable,
}

pub fn envelope(kind: Kind, v: &Value) -> Envelope {
    let Some(o) = v.as_object() else {
        return if v.is_null() { Envelope::Absent } else { Envelope::Unreadable };
    };
    if o.get("bg").and_then(Value::as_str) != Some(kind.as_str()) {
        return Envelope::Unreadable;
    }
    match o.get("v").and_then(Value::as_f64) {
        Some(n) if n.is_finite() && n > V as f64 => Envelope::Newer(n.min(u64::MAX as f64) as u64),
        Some(n) if n.is_finite() => Envelope::Ok,
        _ => Envelope::Unreadable,
    }
}

/// The document to write: what was read (upgraded to this version), or a
/// fresh one when there was none.
pub fn begin(kind: Kind, cur: &Value) -> Map<String, Value> {
    let mut m = cur.as_object().cloned().unwrap_or_default();
    m.insert("bg".into(), kind.as_str().into());
    m.insert("v".into(), V.into());
    m
}

/// A sub-object, made if absent or not an object.
pub fn obj<'a>(m: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !m.get(key).is_some_and(Value::is_object) {
        m.insert(key.into(), Value::Object(Map::new()));
    }
    m.get_mut(key).and_then(Value::as_object_mut).expect("just made")
}

pub fn clamp_pos(v: f64) -> f64 {
    v.clamp(-MAX_POS, MAX_POS)
}

/// A finite number, else `None`.
fn num(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

/// `Some(None)` when absent, `Some(Some(x))` when a value of the right
/// type, `None` when present with the wrong type.
fn field<T>(o: &Map<String, Value>, k: &str, f: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    match o.get(k) {
        None | Some(Value::Null) => Some(None),
        Some(v) => f(v).map(Some),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    /// `home`'s fixed rect: its entries' positions are absolute.
    pub const HOME: Rect = Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };

    pub fn parse(v: &Value) -> Option<Rect> {
        let o = v.as_object()?;
        let g = |k: &str| o.get(k).and_then(num);
        Some(Rect { x: clamp_pos(g("x")?), y: clamp_pos(g("y")?), w: g("w")?.clamp(1.0, MAX_SIZE), h: g("h")?.clamp(1.0, MAX_SIZE) })
    }

    pub fn to_value(self) -> Value {
        serde_json::json!({"x": self.x, "y": self.y, "w": self.w, "h": self.h})
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

/// One node's entry in a region document, parsed.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Entry {
    /// Relative to the region's corner; `None`: automatic placement.
    pub pos: Option<(f64, f64)>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub min: Option<bool>,
    pub min_workers: Option<bool>,
    pub lock_workers: Option<bool>,
    /// Its text size in points (4 to 72); `None`: the viewer's own.
    pub font: Option<f64>,
    /// When the move that put it here was made; `0`: an automatic entry.
    pub placed: u64,
    pub label: Option<String>,
    /// A source widget's frame in world units (`s/<source>/widget/<id>`,
    /// `s/<source>/fleet`); `None`: its own size.
    pub w: Option<f64>,
    pub h: Option<f64>,
    /// A source widget's filter (untrusted text); `None`: everything.
    pub filter: Option<String>,
    /// A source widget's pinned items, by item path: where each one sits,
    /// as an offset from the widget's corner. At most [`MAX_ITEMS`].
    pub items: BTreeMap<String, ItemPin>,
}

/// Where a widget keeps one item (`items/<path>` on its entry).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemPin {
    pub x: f64,
    pub y: f64,
    /// When it was pinned (ms); the oldest goes first past the limit.
    pub at: u64,
}

/// The longest widget filter kept.
pub const MAX_FILTER: usize = 200;

/// The most pins a widget keeps.
pub const MAX_ITEMS: usize = 200;

/// The longest item path kept.
pub const MAX_ITEM_PATH: usize = 512;

/// Whether an item path can be a key in `items`: not empty, not too long,
/// and no empty segment (`a//b`, `/a`, `a/`).
pub fn valid_item_path(p: &str) -> bool {
    !p.is_empty() && p.len() <= MAX_ITEM_PATH && p.split('/').all(|s| !s.is_empty())
}

impl ItemPin {
    /// `None` when unusable: not an object, a missing or non-finite `x` or
    /// `y`, or an `at` that isn't an integer in [0, 2^53].
    pub fn parse(v: &Value) -> Option<ItemPin> {
        let o = v.as_object()?;
        Some(ItemPin { x: clamp_pos(num(o.get("x")?)?), y: clamp_pos(num(o.get("y")?)?), at: o.get("at")?.as_u64().filter(|&a| a <= MAX_STAMP)? })
    }
}

impl Entry {
    /// `None` when unusable: a known field of the wrong type, a
    /// non-finite number, only one of `x`/`y`, or a `placed` that isn't an
    /// integer in [0, 2^53].
    pub fn parse(v: &Value) -> Option<Entry> {
        let o = v.as_object()?;
        let x = field(o, "x", num)?;
        let y = field(o, "y", num)?;
        let pos = match (x, y) {
            (Some(x), Some(y)) => Some((clamp_pos(x), clamp_pos(y))),
            (None, None) => None,
            _ => return None,
        };
        let placed = o.get("placed")?.as_u64().filter(|&p| p <= MAX_STAMP)?;
        let dim = |lo: u64, hi: u64| move |v: &Value| v.as_u64().map(|n| n.clamp(lo, hi) as u16);
        Some(Entry {
            pos,
            cols: field(o, "cols", dim(2, 1000))?,
            rows: field(o, "rows", dim(2, 500))?,
            min: field(o, "min", Value::as_bool)?,
            min_workers: field(o, "min_workers", Value::as_bool)?,
            lock_workers: field(o, "lock_workers", Value::as_bool)?,
            font: field(o, "font", |v| v.as_f64().filter(|f| f.is_finite()).map(|f| f.clamp(4.0, 72.0)))?,
            placed,
            label: field(o, "label", |v| v.as_str().map(|s| s.chars().take(MAX_LABEL).collect()))?,
            w: field(o, "w", |v| num(v).map(|n| n.clamp(1.0, MAX_SIZE)))?,
            h: field(o, "h", |v| num(v).map(|n| n.clamp(1.0, MAX_SIZE)))?,
            filter: field(o, "filter", |v| v.as_str().map(|s| s.chars().take(MAX_FILTER).collect()))?,
            // Not `field`: a bad `items`, or a bad pin in it, costs only the pins.
            items: o
                .get("items")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter(|(k, _)| valid_item_path(k))
                .filter_map(|(k, v)| Some((k.clone(), ItemPin::parse(v)?)))
                .take(MAX_ITEMS)
                .collect(),
        })
    }
}

/// Who made a region.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Created {
    pub ms: u64,
    /// The creating terminal; absent for the user.
    pub by: Option<String>,
    /// The creating operation's token.
    pub op: Option<String>,
}

/// A region document, parsed.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RegionData {
    pub name: String,
    pub color: Option<String>,
    /// `None` when absent or unusable (a home region uses [`Rect::HOME`]).
    pub rect: Option<Rect>,
    pub meta: BTreeMap<String, String>,
    pub created: Created,
    /// Every node key, with its entry if usable (unknown kinds included).
    /// At most [`MAX_NODES`], in key order.
    pub nodes: Vec<(String, Option<Entry>)>,
    /// Entries past the limit, ignored.
    pub ignored: usize,
}

impl RegionData {
    pub fn parse(v: &Value) -> RegionData {
        let Some(o) = v.as_object() else { return RegionData::default() };
        let s = |k: &str| o.get(k).and_then(Value::as_str).map(String::from);
        let meta = o.get("meta").and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()).unwrap_or_default();
        let created = o
            .get("created")
            .and_then(Value::as_object)
            .map(|c| Created {
                ms: c.get("ms").and_then(Value::as_u64).unwrap_or(0),
                by: c.get("by").and_then(Value::as_str).map(String::from),
                op: c.get("op").and_then(Value::as_str).map(String::from),
            })
            .unwrap_or_default();
        let all = o.get("nodes").and_then(Value::as_object);
        let nodes: Vec<_> = all.into_iter().flatten().take(MAX_NODES).map(|(k, v)| (k.clone(), Entry::parse(v))).collect();
        let ignored = all.map_or(0, |a| a.len().saturating_sub(MAX_NODES));
        RegionData { name: s("name").unwrap_or_default(), color: s("color").filter(|c| valid_color(c)), rect: o.get("rect").and_then(Rect::parse), meta, created, nodes, ignored }
    }
}

/// `#rrggbb`.
pub fn valid_color(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// `bg-regions`, parsed: ids and when each was made, oldest first (the
/// drawing order). Only valid ids; at most [`MAX_REGIONS`].
pub fn index_entries(v: &Value) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = v
        .get("regions")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(id, _)| crate::keys::valid_region_id(id))
        .map(|(id, e)| (id.clone(), e.get("ms").and_then(Value::as_u64).unwrap_or(0)))
        .collect();
    out.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
    out.truncate(MAX_REGIONS);
    out
}

/// Where a pinned card sits: on a terminal of the same core.
#[derive(Clone, Debug, PartialEq)]
pub struct Pin {
    pub t: String,
    pub dx: f64,
    pub dy: f64,
}

/// A card, parsed.
#[derive(Clone, Debug, PartialEq)]
pub struct CardData {
    pub n: u64,
    pub text: String,
    pub color: String,
    pub author: Option<String>,
    pub w: Option<f64>,
    pub h: Option<f64>,
    pub min: bool,
    pub archived: bool,
    pub pin: Option<Pin>,
    /// Its text size, 4 to 72 (`None`: the configured font size).
    pub font: Option<f64>,
    pub op: Option<String>,
    pub ms: u64,
}

impl CardData {
    pub fn parse(n: u64, v: &Value) -> Option<CardData> {
        let o = v.as_object()?;
        let size = |v: &Value| num(v).map(|n| n.clamp(40.0, 4000.0));
        let pin = match o.get("pin") {
            None | Some(Value::Null) => None,
            Some(p) => {
                let p = p.as_object()?;
                Some(Pin { t: p.get("t")?.as_str()?.into(), dx: clamp_pos(field(p, "dx", num)?.unwrap_or(0.0)), dy: clamp_pos(field(p, "dy", num)?.unwrap_or(0.0)) })
            }
        };
        Some(CardData {
            n,
            text: field(o, "text", |v| v.as_str().map(String::from))?.unwrap_or_default(),
            color: field(o, "color", |v| v.as_str().map(String::from))?.unwrap_or_else(|| "yellow".into()),
            author: field(o, "author", |v| v.as_str().map(String::from))?,
            w: field(o, "w", size)?,
            h: field(o, "h", size)?,
            min: field(o, "min", Value::as_bool)?.unwrap_or(false),
            archived: field(o, "archived", Value::as_bool)?.unwrap_or(false),
            pin,
            font: field(o, "font", |v| num(v).map(|f| f.clamp(4.0, 72.0)))?,
            op: field(o, "op", |v| v.as_str().map(String::from))?,
            ms: field(o, "ms", Value::as_u64)?.unwrap_or(0),
        })
    }
}

/// Every usable card, by number. At most [`MAX_CARDS`].
pub fn cards(v: &Value) -> Vec<CardData> {
    v.get("cards").and_then(Value::as_object).into_iter().flatten().filter_map(|(k, v)| CardData::parse(crate::keys::canonical_number(k)?, v)).take(MAX_CARDS).collect()
}

/// One message, parsed.
#[derive(Clone, Debug, PartialEq)]
pub struct MailData {
    /// The key: the number `bgr mail read` shows.
    pub n: u64,
    /// The send's token.
    pub id: String,
    pub from: Option<String>,
    pub from_name: String,
    pub address: String,
    pub body: String,
    pub sent_ms: u64,
    pub delivery: String,
    pub read: bool,
}

impl MailData {
    pub fn parse(n: u64, v: &Value) -> Option<MailData> {
        let o = v.as_object()?;
        let s = |k: &str| field(o, k, |v| v.as_str().map(String::from));
        Some(MailData {
            n,
            id: s("id")?.unwrap_or_default(),
            from: s("from")?,
            from_name: s("from_name")?.unwrap_or_default(),
            address: s("address")?.unwrap_or_default(),
            body: s("body")?.unwrap_or_default(),
            sent_ms: field(o, "sent_ms", Value::as_u64)?.unwrap_or(0),
            delivery: s("delivery")?.unwrap_or_else(|| "auto".into()),
            read: field(o, "read", Value::as_bool)?.unwrap_or(false),
        })
    }
}

/// Every usable message, oldest first. At most the newest [`MAX_MAIL`].
pub fn mail(v: &Value) -> Vec<MailData> {
    let mut all: Vec<MailData> =
        v.get("mail").and_then(Value::as_object).into_iter().flatten().filter_map(|(k, v)| MailData::parse(crate::keys::canonical_number(k)?, v)).collect();
    all.sort_by_key(|m| m.n);
    let skip = all.len().saturating_sub(MAX_MAIL);
    all.drain(..skip);
    all
}

/// A resume-fallback claim.
#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub pid: u64,
    pub by: String,
    pub ms: u64,
}

pub fn claims(v: &Value) -> BTreeMap<String, Claim> {
    v.get("claims")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(k, c)| Some((k.clone(), Claim { pid: c.get("pid")?.as_u64()?, by: c.get("by")?.as_str()?.into(), ms: c.get("ms").and_then(Value::as_u64).unwrap_or(0) })))
        .collect()
}

/// Serialized size, as hc counts it.
pub fn size_of(v: &Value) -> usize {
    serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn envelopes() {
        assert_eq!(envelope(Kind::Region, &Value::Null), Envelope::Absent);
        assert_eq!(envelope(Kind::Region, &json!({"bg": "region", "v": 1})), Envelope::Ok);
        assert_eq!(envelope(Kind::Region, &json!({"bg": "region", "v": 0})), Envelope::Ok);
        assert_eq!(envelope(Kind::Region, &json!({"bg": "region", "v": 2})), Envelope::Newer(2));
        assert_eq!(envelope(Kind::Region, &json!({"bg": "region", "v": 1.5})), Envelope::Newer(1));
        for bad in [json!([1]), json!("x"), json!({"bg": "cards", "v": 1}), json!({"bg": "region"}), json!({"bg": "region", "v": "1"}), json!({"v": 1})] {
            assert_eq!(envelope(Kind::Region, &bad), Envelope::Unreadable, "{bad}");
        }
        let m = begin(Kind::Cards, &json!({"bg": "cards", "v": 0, "x": 1}));
        assert_eq!(Value::Object(m), json!({"bg": "cards", "v": 1, "x": 1}));
        assert_eq!(Kind::of_name("bg-r-home"), Some(Kind::Region));
        assert_eq!(Kind::of_name("bg-mail-t7"), Some(Kind::Mail));
        assert_eq!(Kind::of_name("bg-sync"), Some(Kind::Sync));
        assert_eq!(Kind::of_name("other"), None);
    }

    #[test]
    fn a_cards_text_size() {
        // Clamped to 4–72; a card without one has none (the configured
        // size); not a number makes the card unusable, as `w` and `h` do.
        let card = |v: Value| CardData::parse(1, &v);
        assert_eq!(card(json!({"text": "a", "font": 100})).unwrap().font, Some(72.0));
        assert_eq!(card(json!({"text": "a", "font": 1})).unwrap().font, Some(4.0));
        assert_eq!(card(json!({"text": "a", "font": 15.5})).unwrap().font, Some(15.5));
        assert_eq!(card(json!({"text": "a"})).unwrap().font, None);
        assert_eq!(card(json!({"text": "a", "font": null})).unwrap().font, None);
        assert_eq!(card(json!({"text": "a", "font": "big"})), None);
    }

    #[test]
    fn entries_parse_one_by_one() {
        let ok = Entry::parse(&json!({"x": 1, "y": 2.5, "cols": 5000, "rows": 1, "placed": 7, "label": "x".repeat(100), "new": [1]})).unwrap();
        assert_eq!((ok.pos, ok.cols, ok.rows, ok.placed, ok.label.unwrap().len()), (Some((1.0, 2.5)), Some(1000), Some(2), 7, MAX_LABEL));
        assert_eq!(Entry::parse(&json!({"placed": 0})).unwrap().pos, None);
        // A text size: clamped to 4–72; not a number makes the entry unusable.
        assert_eq!(Entry::parse(&json!({"placed": 1, "font": 100})).unwrap().font, Some(72.0));
        assert_eq!(Entry::parse(&json!({"placed": 1, "font": 15.5})).unwrap().font, Some(15.5));
        assert_eq!(Entry::parse(&json!({"placed": 1})).unwrap().font, None);
        assert_eq!(Entry::parse(&json!({"placed": 1, "font": "big"})), None);
        assert_eq!(Entry::parse(&json!({"x": 1e300, "y": -1e300, "placed": 0})).unwrap().pos, Some((MAX_POS, -MAX_POS)));
        assert_eq!(Entry::parse(&json!({"placed": MAX_STAMP})).unwrap().placed, MAX_STAMP);
        // A widget's frame and filter.
        let w = Entry::parse(&json!({"placed": 1, "w": 900, "h": 0, "filter": "x".repeat(300)})).unwrap();
        assert_eq!((w.w, w.h, w.filter.map(|f| f.len())), (Some(900.0), Some(1.0), Some(MAX_FILTER)));
        assert_eq!(Entry::parse(&json!({"placed": 1, "w": "wide"})), None);
        assert_eq!(Entry::parse(&json!({"placed": 1, "filter": 3})), None);
        // Pins: a bad one is skipped, the rest kept; positions clamped.
        let e = Entry::parse(&json!({"placed": 1, "items": {
            "agent/a": {"x": 5, "y": -6.5, "at": 9, "later": 1},
            "agent/far": {"x": 1e99, "y": 0, "at": 1},
            "agent/noat": {"x": 1, "y": 1},
            "agent/str": {"x": "1", "y": 1, "at": 1},
            "agent//b": {"x": 1, "y": 1, "at": 1},
            "agent/null": null}}))
        .unwrap();
        assert_eq!(e.items.keys().collect::<Vec<_>>(), ["agent/a", "agent/far"]);
        assert_eq!(e.items["agent/a"], ItemPin { x: 5.0, y: -6.5, at: 9 });
        assert_eq!(e.items["agent/far"].x, MAX_POS);
        // Not an object: no pins, and the entry is still usable.
        assert!(Entry::parse(&json!({"placed": 1, "items": [1]})).unwrap().items.is_empty());
        // At most 200.
        let many: Map<String, Value> = (0..250).map(|i| (format!("a/{i:03}"), json!({"x": 0, "y": 0, "at": i}))).collect();
        assert_eq!(Entry::parse(&json!({"placed": 1, "items": many})).unwrap().items.len(), MAX_ITEMS);
        for bad in [
            json!({"x": 1, "placed": 1}),
            json!({"x": "1", "y": 1, "placed": 1}),
            json!({"placed": -1}),
            json!({"placed": 1.5}),
            json!({"placed": MAX_STAMP + 1}),
            json!({}),
            json!({"placed": 1, "min": "yes"}),
            json!({"placed": 1, "label": 3}),
            json!({"placed": 1, "cols": -3}),
            json!(7),
        ] {
            assert_eq!(Entry::parse(&bad), None, "{bad}");
        }
        let r = RegionData::parse(&json!({"name": "n", "color": "red", "rect": {"x": 0, "y": 0, "w": 0, "h": 1e9},
            "nodes": {"t/a/t1": {"placed": 1}, "t/a/t2": {"placed": "x"}}}));
        assert_eq!(r.color, None);
        assert_eq!(r.rect, Some(Rect { x: 0.0, y: 0.0, w: 1.0, h: MAX_SIZE }));
        assert_eq!(r.nodes.len(), 2);
        assert!(r.nodes[0].1.is_some() && r.nodes[1].1.is_none());
    }

    #[test]
    fn index_cards_and_mail() {
        let ix = index_entries(&json!({"regions": {"bbbbbbbb": {"ms": 2}, "home": {"ms": 1}, "BAD": {"ms": 0}, "aaaaaaaa": {"ms": 2}}}));
        assert_eq!(ix, vec![("home".into(), 1), ("aaaaaaaa".into(), 2), ("bbbbbbbb".into(), 2)]);
        let c = cards(&json!({"cards": {"3": {"text": "a", "pin": {"t": "t7", "dx": 1}}, "4": {"text": 1}, "05": {}, "x": {}}}));
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].pin, Some(Pin { t: "t7".into(), dx: 1.0, dy: 0.0 }));
        let m = mail(&json!({"mail": {"10": {"body": "b"}, "9": {"body": "a", "read": true}, "11": {"read": "no"}}}));
        assert_eq!(m.iter().map(|m| m.n).collect::<Vec<_>>(), vec![9, 10]);
    }
}

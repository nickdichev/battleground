//! The canvas document (`docs/plans/sync-engine.md`, item S1): projects,
//! workspaces and where every node sits, as one Loro document of which
//! every core keeps a copy. Pure: functions on a [`LoroDoc`], no herdr-core.
//! S2 stores the document (`bg-sync`) and runs these operations in its
//! load-apply-save loop; S3 relays it between cores; S4 builds the canvas
//! from it with [`canvas()`]; S5 writes through these operations.
//!
//! # The document
//!
//! Six root maps. Keys are flat and values are plain values, never nested
//! containers, so a value is always replaced whole and two copies merge key
//! by key (the library's rule decides between two writes of one key).
//!
//! ```text
//! projects  <id>/name | color | rect | created | by | core | op | deleted | meta/<k>
//! regions   <id>/name | color | rect | project | created | by | core | op | deleted | meta/<k>
//! place     <node>           -> {r?, x?, y?, at, h?}
//! layout    <field>/<node>   -> value    cols rows min min_workers lock_workers font w h filter label
//! pins      ["<node>","<path>"] -> {x, y, at}
//! imported  <core>           -> {docs: {<name>: <version>}, by, partial?, home?: {color?, meta}}
//! ```
//!
//! - `<id>` is a region id (8 of `[a-z0-9]`), `<node>` a [`NodeRef`] key,
//!   which holds core ids, never a machine name. A project and a workspace
//!   never share an id. `core` is the core it was made on; it owns nothing
//!   (every machine may change it, decision 1 of the plan).
//! - `rect` is `{x, y, w, h}`, the frame; a workspace's may also hold
//!   `ox`, `oy`, the origin its nodes are measured from when that isn't
//!   the frame's corner (a frame grown to the left or up around its
//!   members moves the corner, not the origin: one write of one key). A
//!   project's is only listed: its nodes are placed absolutely.
//! - **A node's placement is one value**, `place[node]`: its region `r`
//!   (absent: the Inbox), its spot `x`, `y` relative to that region's
//!   origin (absent: automatic), and `at`, when the move was made (`0`: an
//!   automatic placement). A move is one write of one key, so a node is
//!   never in two regions.
//! - Each layout field is a key of its own, field first (a node key may
//!   hold `/`). A source widget's pins are keyed by `[node, path]` as JSON.
//! - `imported` and `h` are the import's (`import.rs`): what it read of
//!   each core's old documents (their versions, the core that imported
//!   them, whether any of it couldn't be, and that core's `home`), and, on
//!   a placement it wrote into the Inbox, the core whose `home` held the
//!   node (`h`). A move drops `h`.
//! - Deleting a project or a workspace sets its `deleted`, and nothing
//!   else: its keys stay, so a rename racing the delete doesn't bring it
//!   back, and its nodes keep their placement, which then reads as the
//!   Inbox at the same spot (so a move into it racing the delete, or
//!   replayed after a trim, lands there too).
//! - Every operation writes only the keys, and inside a value only the
//!   fields, that it owns: keys and fields a newer client wrote survive.
//!   Operations commit their own change and are idempotent: applied again
//!   to their own result, they record nothing.
//!
//! # Reading
//!
//! [`read`] parses the document into a [`Model`], one key at a time: a key
//! or value this client can't use is skipped and kept. Strings are
//! untrusted and treated as today's region documents treat them (labels
//! and filters cut to their limits, colors checked, numbers clamped);
//! callers clean them before printing. Only a value's own fields are read,
//! never recursively, so a deeply nested value from a hostile copy costs
//! nothing. [`canvas()`] builds today's [`Canvas`] from a [`Model`]: a
//! reference to a deleted or unknown project or region resolves as it does
//! today (a workspace in a deleted project is on the Inbox; a node placed
//! in an unknown region is as if it had no entry, so unplaced). A node
//! placed in a deleted project or workspace is in the Inbox at its spot,
//! as `bgr region delete` says. Every project and workspace is shown,
//! whatever core made it, as this computer's: it is in every copy.
//!
//! # Failure
//!
//! An operation that returns an error may have written part of its change
//! into the open transaction without committing it. The caller throws the
//! copy away, as S2's loop does for any error.

use std::collections::{BTreeMap, BTreeSet};

use battleground_hcclient::{Addr, Machine, TerminalInfo};
use loro::{LoroDoc, LoroMap, LoroMapValue, LoroValue, ValueOrContainer};

use crate::canvas::{self, Access, Canvas, KIND_PROJECT, Layout, META_KIND, META_PROJECT, NodeView, NodeWhat, RegionView, Snapshot, Why};
use crate::doc::{self, ItemPin, Rect};
use crate::keys::{self, NodeRef, Reach, RegionKey};
use crate::ops::{Created, RegionChange};
use crate::{Error, LayoutChange, NewRegion};

/// The herdr-core document that stores this one (S2), for errors.
const DOC: &str = "bg-sync";

pub const PROJECTS: &str = "projects";
pub const REGIONS: &str = "regions";
pub const PLACE: &str = "place";
pub const LAYOUT: &str = "layout";
pub const PINS: &str = "pins";
pub const IMPORTED: &str = "imported";

/// The layout fields, each `layout[<field>/<node>]`.
pub const LAYOUT_FIELDS: [&str; 10] = ["cols", "rows", "min", "min_workers", "lock_workers", "font", "w", "h", "filter", "label"];

/// A workspace with no usable `rect`, as today.
pub(crate) const DEFAULT_RECT: Rect = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 640.0 };

// ----- reading -----

/// A project or a workspace, as read.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Area {
    /// Untrusted text.
    pub name: String,
    pub color: Option<String>,
    /// The frame; `None` when absent or unusable. A workspace's nodes are
    /// measured from its [`Area::origin`]; a project's are placed
    /// absolutely, and its frame is only what is listed.
    pub rect: Option<Rect>,
    /// Where a workspace's nodes are measured from, when it isn't the
    /// frame's corner (`rect`'s `ox`, `oy`): a frame change that keeps the
    /// members where they are moves the corner, not the origin, so it is
    /// one write of one key.
    pub origin: Option<(f64, f64)>,
    /// A workspace's project: an id, or a name (as `meta.project` today).
    pub project: Option<String>,
    /// Other `meta` keys (untrusted).
    pub meta: BTreeMap<String, String>,
    /// When it was made (ms); `None`: never made here (stray keys only).
    pub created: Option<u64>,
    /// The terminal that made it.
    pub by: Option<String>,
    /// The core it was made on (or imported from).
    pub core: Option<String>,
    /// The creating operation's token.
    pub op: Option<String>,
    pub deleted: bool,
}

impl Area {
    /// Where its nodes are measured from: a project's are absolute; a
    /// workspace's from its origin (its frame's corner unless moved apart).
    pub fn origin_rect(&self, project: bool) -> Rect {
        if project {
            return Rect::HOME;
        }
        let r = self.rect.unwrap_or(DEFAULT_RECT);
        match self.origin {
            Some((x, y)) => Rect { x, y, ..r },
            None => r,
        }
    }

    pub fn live(&self) -> bool {
        self.created.is_some() && !self.deleted
    }

    /// Whether its id is taken: made here, or deleted since.
    fn taken(&self) -> bool {
        self.created.is_some() || self.deleted
    }
}

/// A node's placement, as read.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// Its project or workspace; `None`: the Inbox.
    pub r: Option<String>,
    /// Relative to the region's corner; `None`: automatic.
    pub pos: Option<(f64, f64)>,
    /// When the move was made (ms); `0`: an automatic placement.
    pub at: u64,
    /// In the Inbox: the core whose `home` held it in the old documents
    /// (`h`, written by the import); `None`: its own machine's.
    pub home: Option<String>,
}

/// What the import read of one core's old documents.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Imported {
    /// The versions of the documents it imported, by name (`bg-regions`,
    /// `bg-r-<id>`): the regions it shows are those named here.
    pub docs: BTreeMap<String, u64>,
    /// The core whose client imported them (the rank it used is that
    /// core's: [`crate::rank`]).
    pub by: Option<String>,
    /// Something of them couldn't be imported (a region id another core
    /// has, a region whose kind changed): read the old documents.
    pub partial: bool,
    /// That core's `home`, if its document was there.
    pub home: Option<Home>,
}

/// A core's `home` as its old document had it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Home {
    pub color: Option<String>,
    /// Untrusted text.
    pub meta: BTreeMap<String, String>,
}

/// A node's layout fields and label, as read.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Fields {
    pub layout: Layout,
    /// Untrusted text, at most [`doc::MAX_LABEL`] characters.
    pub label: Option<String>,
}

/// The whole document, parsed.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Model {
    pub projects: BTreeMap<String, Area>,
    pub regions: BTreeMap<String, Area>,
    /// Every node with a `place` key, by node key: its placement, if usable.
    pub place: BTreeMap<String, Option<Place>>,
    /// By node key.
    pub fields: BTreeMap<String, Fields>,
    /// By core id (S4's import).
    pub imported: BTreeMap<String, Imported>,
}

impl Model {
    /// A live project or workspace, and whether it is a project.
    pub fn area(&self, id: &str) -> Option<(&Area, bool)> {
        self.projects.get(id).filter(|a| a.live()).map(|a| (a, true)).or_else(|| self.regions.get(id).filter(|a| a.live()).map(|a| (a, false)))
    }

    /// Where a live region's nodes are measured from (`None`: not live).
    fn origin(&self, r: Option<&str>) -> Option<Rect> {
        match r {
            None => Some(Rect::HOME),
            Some(id) => self.area(id).map(|(a, project)| a.origin_rect(project)),
        }
    }

    /// A project or workspace made and deleted since, with where its nodes
    /// were measured from: they read as in the Inbox at that spot.
    fn deleted(&self, id: &str) -> Option<Rect> {
        let gone = |a: &&Area| a.deleted && a.created.is_some();
        let p = self.projects.get(id).filter(gone).map(|a| a.origin_rect(true));
        p.or_else(|| self.regions.get(id).filter(gone).map(|a| a.origin_rect(false)))
    }
}

/// A value, unless the key holds a container (never written by this
/// model; a hostile or newer copy could).
pub(crate) fn get(m: &LoroMap, key: &str) -> Option<LoroValue> {
    match m.get(key)? {
        ValueOrContainer::Value(v) => Some(v),
        ValueOrContainer::Container(_) => None,
    }
}

fn num(v: &LoroValue) -> Option<f64> {
    match v {
        LoroValue::Double(d) => Some(*d),
        LoroValue::I64(i) => Some(*i as f64),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

/// A stamp: an integer in [0, 2^53].
fn stamp(v: &LoroValue) -> Option<u64> {
    match v {
        LoroValue::I64(i) => u64::try_from(*i).ok().filter(|&n| n <= doc::MAX_STAMP),
        _ => None,
    }
}

fn text(v: &LoroValue) -> Option<&str> {
    match v {
        LoroValue::String(s) => Some(s.as_str()),
        _ => None,
    }
}

fn boolean(v: &LoroValue) -> Option<bool> {
    match v {
        LoroValue::Bool(b) => Some(*b),
        _ => None,
    }
}

pub(crate) fn as_map(v: &LoroValue) -> Option<&LoroMapValue> {
    match v {
        LoroValue::Map(m) => Some(m),
        _ => None,
    }
}

fn parse_rect(v: &LoroValue) -> Option<Rect> {
    let m = as_map(v)?;
    let g = |k: &str| m.get(k).and_then(num);
    Some(Rect { x: doc::clamp_pos(g("x")?), y: doc::clamp_pos(g("y")?), w: g("w")?.clamp(1.0, doc::MAX_SIZE), h: g("h")?.clamp(1.0, doc::MAX_SIZE) })
}

pub(crate) fn rect_value(r: Rect) -> LoroValue {
    rect_with_origin(r, None)
}

/// A frame, with the origin its nodes are measured from when that isn't
/// its corner.
fn rect_with_origin(r: Rect, origin: Option<(f64, f64)>) -> LoroValue {
    let mut v = vec![("x".to_string(), r.x.into()), ("y".to_string(), r.y.into()), ("w".to_string(), r.w.into()), ("h".to_string(), r.h.into())];
    if let Some((ox, oy)) = origin.filter(|o| *o != (r.x, r.y)) {
        v.push(("ox".to_string(), ox.into()));
        v.push(("oy".to_string(), oy.into()));
    }
    LoroValue::Map(LoroMapValue::from(v))
}

/// A frame's origin (`ox`, `oy`), when it has a usable one.
fn parse_origin(v: &LoroValue) -> Option<(f64, f64)> {
    let m = as_map(v)?;
    Some((doc::clamp_pos(m.get("ox").and_then(num)?), doc::clamp_pos(m.get("oy").and_then(num)?)))
}

/// A project or workspace id this client accepts in the document.
fn area_id(id: &str) -> bool {
    keys::valid_region_id(id) && id != keys::HOME
}

fn read_areas(m: &LoroMap) -> BTreeMap<String, Area> {
    let mut out: BTreeMap<String, Area> = BTreeMap::new();
    m.for_each(|key, v| {
        let ValueOrContainer::Value(v) = v else { return };
        let Some((id, field)) = key.split_once('/') else { return };
        if !area_id(id) {
            return;
        }
        let a = out.entry(id.to_string()).or_default();
        let s = || text(&v).map(String::from);
        match field {
            "name" => a.name = s().unwrap_or_default(),
            "color" => a.color = s().filter(|c| doc::valid_color(c)),
            "rect" => {
                a.rect = parse_rect(&v);
                a.origin = parse_origin(&v);
            }
            "project" => a.project = s(),
            "created" => a.created = stamp(&v),
            "by" => a.by = s(),
            "core" => a.core = s(),
            "op" => a.op = s(),
            "deleted" => a.deleted = !v.is_null(),
            f => {
                if let (Some(k), Some(val)) = (f.strip_prefix("meta/"), text(&v)) {
                    a.meta.insert(k.to_string(), val.to_string());
                }
            }
        }
    });
    out
}

/// `None` when unusable: not a map, an `r` that isn't a region id, only
/// one of `x`/`y`, a non-finite number, or an `at` that isn't a stamp.
pub fn parse_place(v: &LoroValue) -> Option<Place> {
    let m = as_map(v)?;
    let r = match m.get("r") {
        None | Some(LoroValue::Null) => None,
        Some(r) => Some(text(r).filter(|r| area_id(r))?.to_string()),
    };
    let coord = |k: &str| match m.get(k) {
        None | Some(LoroValue::Null) => Some(None),
        Some(v) => num(v).map(|n| Some(doc::clamp_pos(n))),
    };
    let pos = match (coord("x")?, coord("y")?) {
        (Some(x), Some(y)) => Some((x, y)),
        (None, None) => None,
        _ => return None,
    };
    let at = match m.get("at") {
        None | Some(LoroValue::Null) => 0,
        Some(a) => stamp(a)?,
    };
    // Not usable as a core id: ignored, not the placement.
    let core = |k: &str| m.get(k).and_then(text).filter(|c| core_id(c)).map(String::from);
    Some(Place { r, pos, at, home: core("h") })
}

/// A core id this client accepts in the document (they are 32 hex digits;
/// anything short and without `/` is kept as it is).
fn core_id(c: &str) -> bool {
    !c.is_empty() && c.len() <= 64 && !c.contains('/')
}

fn read_imported(m: &LoroMap) -> BTreeMap<String, Imported> {
    let mut out = BTreeMap::new();
    m.for_each(|core, v| {
        let ValueOrContainer::Value(v) = v else { return };
        let Some(o) = as_map(&v).filter(|_| core_id(core)) else { return };
        let docs = o.get("docs").and_then(as_map).map(|d| d.iter().filter_map(|(k, v)| Some((k.clone(), stamp(v)?))).collect()).unwrap_or_default();
        let home = o.get("home").and_then(as_map).map(|h| Home {
            color: h.get("color").and_then(text).filter(|c| doc::valid_color(c)).map(String::from),
            meta: h.get("meta").and_then(as_map).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), text(v)?.to_string()))).collect()).unwrap_or_default(),
        });
        let by = o.get("by").and_then(text).filter(|c| core_id(c)).map(String::from);
        let partial = o.get("partial").and_then(boolean).unwrap_or(false);
        out.insert(core.to_string(), Imported { docs, by, partial, home });
    });
    out
}

fn parse_pin(v: &LoroValue) -> Option<ItemPin> {
    let m = as_map(v)?;
    Some(ItemPin { x: doc::clamp_pos(num(m.get("x")?)?), y: doc::clamp_pos(num(m.get("y")?)?), at: stamp(m.get("at")?)? })
}

pub(crate) fn pin_key(node: &str, path: &str) -> String {
    serde_json::to_string(&(node, path)).unwrap_or_default()
}

/// A `pins` key: `[node, path]`.
fn parse_pin_key(key: &str) -> Option<(String, String)> {
    serde_json::from_str(key).ok()
}

/// Parse the whole document. Never fails: what can't be used is skipped.
pub fn read(d: &LoroDoc) -> Model {
    let mut m = Model { projects: read_areas(&d.get_map(PROJECTS)), regions: read_areas(&d.get_map(REGIONS)), imported: read_imported(&d.get_map(IMPORTED)), ..Model::default() };
    d.get_map(PLACE).for_each(|key, v| {
        let p = match v {
            ValueOrContainer::Value(v) => parse_place(&v),
            ValueOrContainer::Container(_) => None,
        };
        m.place.insert(key.to_string(), p);
    });
    d.get_map(LAYOUT).for_each(|key, v| {
        let ValueOrContainer::Value(v) = v else { return };
        let Some((field, node)) = key.split_once('/') else { return };
        let f = m.fields.entry(node.to_string()).or_default();
        let l = &mut f.layout;
        let dim = |lo: u64, hi: u64| match &v {
            LoroValue::I64(i) => u64::try_from(*i).ok().map(|n| n.clamp(lo, hi) as u16),
            _ => None,
        };
        match field {
            "cols" => l.cols = dim(2, 1000),
            "rows" => l.rows = dim(2, 500),
            "min" => l.min = boolean(&v),
            "min_workers" => l.min_workers = boolean(&v),
            "lock_workers" => l.lock_workers = boolean(&v),
            "font" => l.font = num(&v).map(|f| f.clamp(4.0, 72.0)),
            "w" => l.w = num(&v).map(|n| n.clamp(1.0, doc::MAX_SIZE)),
            "h" => l.h = num(&v).map(|n| n.clamp(1.0, doc::MAX_SIZE)),
            "filter" => l.filter = text(&v).map(|s| s.chars().take(doc::MAX_FILTER).collect()),
            "label" => f.label = text(&v).map(|s| s.chars().take(doc::MAX_LABEL).collect()),
            _ => {}
        }
    });
    let mut pins: BTreeMap<String, BTreeMap<String, ItemPin>> = BTreeMap::new();
    d.get_map(PINS).for_each(|key, v| {
        let ValueOrContainer::Value(v) = v else { return };
        let Some((node, path)) = parse_pin_key(key) else { return };
        if let (true, Some(p)) = (doc::valid_item_path(&path), parse_pin(&v)) {
            pins.entry(node).or_default().insert(path, p);
        }
    });
    for (node, p) in pins {
        m.fields.entry(node).or_default().layout.items = p.into_iter().take(doc::MAX_ITEMS).collect();
    }
    m
}

// ----- the canvas -----

fn reach_access(s: &Snapshot, m: &Machine) -> Access {
    match s.cores.reach(m) {
        Reach::Usable => Access::Write,
        Reach::DuplicateCoreId => Access::ReadOnly(Why::DuplicateCoreId),
        Reach::NotAdded => Access::ReadOnly(Why::MachineNotAdded),
        Reach::TooOld => Access::Dimmed(Why::TooOld),
        Reach::Unreachable { silent } => Access::Dimmed(Why::Unreachable { silent }),
    }
}

/// Today's [`Canvas`] from the document (S5: the one every client reads
/// and writes, in its own core's copy).
///
/// - Every live project and workspace, whatever core made it. Each is in
///   every copy and written in this client's own (decision 1: every
///   machine has the same authority over it), so it is keyed as this
///   computer's (`RegionKey.machine` is [`Machine::Local`]) and its access
///   is [`Access::Write`]; the core it was made on is only its `core`.
/// - An Inbox (`home`) for this computer, and for each machine with a node
///   there; its access is its machine's reach (the app dims an unreachable
///   machine's terminals), but a write to it is this copy's like any other.
/// - Drawing order: `home` first, then by creation, then id.
/// - Each node once, where its `place` says; a node placed in a deleted
///   project or workspace is in its Inbox at its spot; one placed in an
///   unknown region is as if it had no entry (unplaced).
/// - Then what [`canvas::build`] adds (unplaced terminals and cards, pinned
///   cards). `s.regions` is not used.
pub fn canvas(m: &Model, s: &Snapshot) -> Canvas {
    let mut views: BTreeMap<RegionKey, RegionView> = BTreeMap::new();
    // Ids to keys; at most `MAX_REGIONS`, the oldest.
    let mut live: Vec<(u64, &String, &Area, bool)> = m
        .projects
        .iter()
        .map(|(id, a)| (id, a, true))
        .chain(m.regions.iter().map(|(id, a)| (id, a, false)))
        .filter(|(_, a, _)| a.live())
        .map(|(id, a, p)| (a.created.unwrap_or(0), id, a, p))
        .collect();
    live.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    live.truncate(doc::MAX_REGIONS);
    let mut key_of: BTreeMap<&str, (RegionKey, Rect)> = BTreeMap::new();
    for (ms, id, a, project) in live {
        let key = RegionKey::new(Machine::Local, id.clone());
        let mut meta = a.meta.clone();
        if project {
            meta.insert(META_KIND.into(), KIND_PROJECT.into());
        } else {
            // A workspace may have another kind; never a project's.
            if meta.get(META_KIND).is_some_and(|k| k == KIND_PROJECT) {
                meta.remove(META_KIND);
            }
            meta.remove(META_PROJECT);
            if let Some(p) = &a.project {
                meta.insert(META_PROJECT.into(), p.clone());
            }
        }
        // Where its nodes are measured from, and the frame it is listed with.
        key_of.insert(id, (key.clone(), a.origin_rect(project)));
        let rect = a.rect.unwrap_or(DEFAULT_RECT);
        views.insert(
            key.clone(),
            RegionView { key, home: false, name: a.name.clone(), color: a.color.clone(), rect, meta, access: Access::Write, ms, created_by: a.by.clone(), nodes: Vec::new() },
        );
    }
    let home = |views: &mut BTreeMap<RegionKey, RegionView>, mach: &Machine| {
        let key = RegionKey::home(mach.clone());
        let h = s.cores.core_of(mach).and_then(|c| m.imported.get(c)).and_then(|i| i.home.clone()).unwrap_or_default();
        views.entry(key.clone()).or_insert_with(|| RegionView {
            key,
            home: true,
            name: String::new(),
            color: h.color,
            rect: Rect::HOME,
            meta: h.meta,
            access: reach_access(s, mach),
            ms: 0,
            created_by: None,
            nodes: Vec::new(),
        });
    };
    home(&mut views, &Machine::Local);
    // The Inbox a node placed there shows in: the core the import found it
    // in, else its own machine's (this computer's for a source's node, an
    // unknown kind, or a node whose core is no machine here).
    let inbox = |n: &NodeRef, h: Option<&str>| -> Machine {
        let own = || n.core().and_then(|c| s.cores.machine_of(c)).unwrap_or(Machine::Local);
        h.and_then(|c| s.cores.machine_of(c)).unwrap_or_else(own)
    };

    let terminals: BTreeMap<&Addr, &TerminalInfo> = s.terminals.iter().map(|t| (&t.addr, *t)).collect();
    let mut placed_nodes: BTreeSet<NodeRef> = BTreeSet::new();
    let mut counts: BTreeMap<RegionKey, usize> = BTreeMap::new();
    // By node, in `NodeRef` order (unknown kinds last), as `canvas::build` draws them.
    let by_node: BTreeMap<NodeRef, (&String, &Place)> = m.place.iter().filter_map(|(k, p)| Some((NodeRef::parse(k), (k, p.as_ref()?)))).collect();
    let none = Fields::default();
    for (r, (key, p)) in by_node {
        let (rkey, rect) = match &p.r {
            Some(id) => match (key_of.get(id.as_str()), m.deleted(id)) {
                (Some(x), _) => x.clone(),
                (None, Some(rect)) => {
                    let mach = inbox(&r, None);
                    home(&mut views, &mach);
                    (RegionKey::home(mach), rect)
                }
                // Unknown (or past `MAX_REGIONS`): as if it had no entry.
                (None, None) => continue,
            },
            None => {
                let mach = inbox(&r, p.home.as_deref());
                home(&mut views, &mach);
                (RegionKey::home(mach), Rect::HOME)
            }
        };
        let n = counts.entry(rkey.clone()).or_default();
        if *n >= doc::MAX_NODES {
            continue;
        }
        *n += 1;
        let f = m.fields.get(key).unwrap_or(&none);
        let node = if r.is_known() {
            let Some(what) = canvas::what_of(s, &terminals, &r) else { continue };
            placed_nodes.insert(r.clone());
            NodeView { r, region: Some(rkey.clone()), pos: p.pos.map(|q| canvas::abs(rect, q)), layout: f.layout.clone(), label: f.label.clone(), placed: p.at, what }
        } else {
            let pos = canvas::abs(rect, p.pos.unwrap_or((0.0, 0.0)));
            NodeView { r, region: Some(rkey.clone()), pos: Some(pos), layout: Layout::default(), label: f.label.clone(), placed: 0, what: NodeWhat::Placeholder(Why::UnknownKind) }
        };
        if let Some(v) = views.get_mut(&rkey) {
            v.nodes.push(node);
        }
    }

    let mut out = Canvas::default();
    canvas::unplaced_and_pinned(s, &placed_nodes, &mut out);
    let mut regions: Vec<RegionView> = views.into_values().collect();
    regions.sort_by(|x, y| (!x.home, x.ms, &x.key).cmp(&(!y.home, y.ms, &y.key)));
    out.regions = regions;
    out
}

// ----- writing -----

fn lib(_: loro::LoroError) -> Error {
    // Only a detached document or a container where a value belongs can
    // make a root map refuse a write; neither happens to a copy loaded for
    // a write. Treated like a document this client can't write.
    Error::Unreadable { doc: DOC.into() }
}

pub(crate) fn set(m: &LoroMap, key: &str, v: impl Into<LoroValue>) -> Result<(), Error> {
    // Loro records nothing when the key already holds this value.
    m.insert(key, v).map_err(lib)
}

/// Remove a key, recording nothing when it is absent (Loro would).
pub(crate) fn del(m: &LoroMap, key: &str) -> Result<(), Error> {
    if m.get(key).is_some() { m.delete(key).map_err(lib) } else { Ok(()) }
}

fn commit<R>(d: &LoroDoc, r: R) -> Result<R, Error> {
    d.commit();
    Ok(r)
}

/// `r` when it is a live project or workspace; else why not.
fn live_region<'a>(m: &'a Model, id: &str) -> Result<(&'a Area, bool), Error> {
    if let Some(a) = m.area(id) {
        return Ok(a);
    }
    let deleted = m.projects.get(id).or_else(|| m.regions.get(id)).is_some_and(|a| a.deleted);
    Err(if deleted { Error::RegionDeleted } else { Error::NotFound { what: format!("region {id}") } })
}

fn name_taken(m: &Model, name: &str, except: &str) -> bool {
    m.projects.iter().chain(&m.regions).any(|(id, a)| a.live() && id != except && a.name == name)
}

fn checked_rect(x: f64, y: f64, w: f64, h: f64) -> Result<Rect, Error> {
    if ![x, y, w, h].iter().all(|v| v.is_finite()) {
        return Err(Error::Invalid("not a finite rect".into()));
    }
    Ok(Rect { x: doc::clamp_pos(x), y: doc::clamp_pos(y), w: w.clamp(1.0, doc::MAX_SIZE), h: h.clamp(1.0, doc::MAX_SIZE) })
}

/// Make a project (`new.meta` has `kind = project`) or a workspace (its
/// project, if any, in `meta.project`: an id or a name) with this id, made
/// on `core` at `ms` by operation `op`. Seen again, an id whose `op` is
/// ours is ours (even if deleted since); one made or deleted by anyone else is [`Created::Taken`].
/// Another live project or workspace with the name: [`Error::NameTaken`].
/// `new.id` and `new.token` are not read: pass the resolved ones.
pub fn create_region(d: &LoroDoc, id: &str, op: &str, new: &NewRegion, core: &str, ms: u64) -> Result<Created, Error> {
    if !area_id(id) {
        return Err(Error::Invalid(format!("not a region id: {id:?}")));
    }
    if new.name.is_empty() {
        return Err(Error::Invalid("a region needs a name".into()));
    }
    if let Some(c) = &new.color
        && !doc::valid_color(c)
    {
        return Err(Error::Invalid(format!("not a #rrggbb color: {c:?}")));
    }
    let m = read(d);
    if let Some(a) = m.projects.get(id).or_else(|| m.regions.get(id)).filter(|a| a.taken()) {
        // Ours even when deleted since: a retry after an unknown outcome
        // must not make a second region (the id and `op` are chosen once).
        let ours = a.op.as_deref() == Some(op);
        return Ok(if ours { Created::Ours } else { Created::Taken });
    }
    if name_taken(&m, &new.name, id) {
        return Err(Error::NameTaken);
    }
    let project = new.meta.get(META_KIND).is_some_and(|k| k == KIND_PROJECT);
    let (x, y, w, h) = new.rect;
    let rect = checked_rect(x, y, w, h)?;
    let map = d.get_map(if project { PROJECTS } else { REGIONS });
    let k = |f: &str| format!("{id}/{f}");
    set(&map, &k("name"), new.name.as_str())?;
    if let Some(c) = &new.color {
        set(&map, &k("color"), c.as_str())?;
    }
    set(&map, &k("rect"), rect_value(rect))?;
    for (mk, mv) in &new.meta {
        match mk.as_str() {
            META_KIND => {}
            META_PROJECT if !project => set(&map, &k("project"), mv.as_str())?,
            _ => set(&map, &k(&format!("meta/{mk}")), mv.as_str())?,
        }
    }
    if let Some(by) = &new.by {
        set(&map, &k("by"), by.as_str())?;
    }
    set(&map, &k("core"), core)?;
    set(&map, &k("op"), op)?;
    set(&map, &k("created"), ms_value(ms))?;
    commit(d, Created::Ours)
}

pub(crate) fn ms_value(ms: u64) -> LoroValue {
    LoroValue::I64(ms.min(doc::MAX_STAMP) as i64)
}

/// A change to a project's or a workspace's own fields, as
/// [`crate::ops::region_set`] makes it today, except: the Inbox (`home`)
/// has no fields here; a project's frame is only listed, never changed
/// (its nodes are placed absolutely); `kind` can't change. A workspace's
/// `meta.project` is its `project`. A new name another live one has:
/// [`Error::NameTaken`]. Each change is one write of one key: a frame
/// change that keeps the members where they are (`Frame`) keeps the
/// origin they are measured from ([`Area::origin`]); a move (`Rect`)
/// moves the origin with the corner.
pub fn update_region(d: &LoroDoc, id: &str, c: &RegionChange) -> Result<(), Error> {
    if id == keys::HOME {
        return Err(Error::Invalid("the Inbox has no name, frame, color or meta".into()));
    }
    let m = read(d);
    let (a, project) = live_region(&m, id)?;
    let map = d.get_map(if project { PROJECTS } else { REGIONS });
    let k = |f: &str| format!("{id}/{f}");
    match c {
        RegionChange::Name(n) if n.is_empty() => return Err(Error::Invalid("a region needs a name".into())),
        RegionChange::Name(n) => {
            if name_taken(&m, n, id) {
                return Err(Error::NameTaken);
            }
            set(&map, &k("name"), n.as_str())?;
        }
        RegionChange::Color(c) if !doc::valid_color(c) => return Err(Error::Invalid(format!("not a #rrggbb color: {c:?}"))),
        RegionChange::Color(c) => set(&map, &k("color"), c.as_str())?,
        RegionChange::Rect { .. } | RegionChange::Frame { .. } if project => {
            return Err(Error::Invalid("a project has no frame to change (its nodes are placed on the canvas itself)".into()));
        }
        RegionChange::Rect { x, y, w, h } => {
            let r = checked_rect(*x, *y, *w, *h)?;
            let (old, o) = (a.rect.unwrap_or(DEFAULT_RECT), a.origin_rect(false));
            let origin = (doc::clamp_pos(o.x + r.x - old.x), doc::clamp_pos(o.y + r.y - old.y));
            set(&map, &k("rect"), rect_with_origin(r, Some(origin)))?;
        }
        RegionChange::Frame { x, y, w, h } => {
            let r = checked_rect(*x, *y, *w, *h)?;
            let o = a.origin_rect(false);
            set(&map, &k("rect"), rect_with_origin(r, Some((o.x, o.y))))?;
        }
        RegionChange::Meta(mk, _) if mk == META_KIND => return Err(Error::Invalid("a region's kind can't change".into())),
        RegionChange::Meta(mk, v) => {
            let key = if mk == META_PROJECT && !project { k("project") } else { k(&format!("meta/{mk}")) };
            match v {
                Some(v) => set(&map, &key, v.as_str())?,
                None => del(&map, &key)?,
            }
        }
    }
    commit(d, ())
}

/// Rewrite one `place` value, keeping the fields `f` doesn't touch (a
/// newer client's included).
pub(crate) fn write_place(place: &LoroMap, node: &str, f: impl FnOnce(&mut BTreeMap<String, LoroValue>)) -> Result<(), Error> {
    let mut v: BTreeMap<String, LoroValue> = get(place, node).as_ref().and_then(as_map).map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    f(&mut v);
    set(place, node, LoroValue::Map(LoroMapValue::from(v.into_iter().collect::<Vec<_>>())))
}

/// Delete a project or a workspace (never `home`): one write, its
/// `deleted`. Each node placed in it then reads as in its Inbox at the same
/// spot on the canvas ([`canvas()`]), so a move into it racing the delete
/// (or replayed after a trim) lands there too, and nothing needs
/// rewriting. A project's workspaces stay and show on the Inbox. Already
/// deleted, or never made: nothing.
pub fn delete_region(d: &LoroDoc, id: &str, ms: u64) -> Result<(), Error> {
    if id == keys::HOME {
        return Err(Error::Invalid("home can't be deleted".into()));
    }
    let m = read(d);
    let Some((_, project)) = m.area(id) else { return Ok(()) };
    let map = d.get_map(if project { PROJECTS } else { REGIONS });
    set(&map, &format!("{id}/deleted"), ms_value(ms.max(1)))?;
    commit(d, ())
}

/// Move a node into a project or workspace (`None`: the Inbox), at an
/// absolute point (`None`: automatic placement inside it), stamped `at`
/// (the caller passes `now.max(shown.placed + 1)`, as today). One write:
/// the node leaves wherever it was. Its `label` is written too, for a kind
/// this client knows. Already there with this spot and a stamp at least
/// `at`: nothing. Into a deleted region: [`Error::RegionDeleted`].
pub fn place(d: &LoroDoc, node: &NodeRef, into: Option<&str>, spot: Option<(f64, f64)>, label: Option<&str>, at: u64) -> Result<(), Error> {
    let m = read(d);
    let rect = match into {
        None => Rect::HOME,
        Some(id) => {
            live_region(&m, id)?;
            m.origin(Some(id)).unwrap_or(Rect::HOME)
        }
    };
    if spot.is_some_and(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return Err(Error::Invalid("not a finite point".into()));
    }
    let pos = spot.map(|(x, y)| (doc::clamp_pos(x - rect.x), doc::clamp_pos(y - rect.y)));
    let key = node.key();
    let at = at.min(doc::MAX_STAMP);
    let cur = m.place.get(&key).cloned().flatten();
    let there = cur.is_some_and(|c| c.r.as_deref() == into && c.pos == pos && c.at >= at);
    if !there {
        write_place(&d.get_map(PLACE), &key, |v| {
            put_spot(v, into, pos);
            v.insert("at".into(), ms_value(at));
        })?;
    }
    write_label(d, node, label)?;
    commit(d, ())
}

fn put_spot(v: &mut BTreeMap<String, LoroValue>, into: Option<&str>, pos: Option<(f64, f64)>) {
    // A move, not the import's: its own machine's Inbox.
    v.remove("h");
    match into {
        Some(r) => v.insert("r".into(), r.into()),
        None => v.remove("r"),
    };
    match pos {
        Some((x, y)) => {
            v.insert("x".into(), x.into());
            v.insert("y".into(), y.into());
        }
        None => {
            v.remove("x");
            v.remove("y");
        }
    }
}

fn write_label(d: &LoroDoc, node: &NodeRef, label: Option<&str>) -> Result<(), Error> {
    match label {
        Some(l) if node.is_known() => {
            let l: String = l.chars().take(doc::MAX_LABEL).collect();
            set(&d.get_map(LAYOUT), &format!("label/{}", node.key()), l)
        }
        _ => Ok(()),
    }
}

/// An automatic placement (`at` 0, no spot) in a project or workspace
/// (`None`: the Inbox), unless the node has any `place` already: a new
/// child goes into its parent's region this way, and any real move beats
/// it. With its `label`.
pub fn place_if_absent(d: &LoroDoc, node: &NodeRef, into: Option<&str>, label: Option<&str>) -> Result<(), Error> {
    let key = node.key();
    let place = d.get_map(PLACE);
    if place.get(&key).is_some() {
        return Ok(());
    }
    if let Some(id) = into {
        live_region(&read(d), id)?;
    }
    write_place(&place, &key, |v| {
        put_spot(v, into, None);
        v.insert("at".into(), LoroValue::I64(0));
    })?;
    write_label(d, node, label)?;
    commit(d, ())
}

/// Write a node's queued layout changes, as `State`'s layout flush does
/// today: `Pos` (absolute) moves its spot inside the region it is in; the
/// other fields are keys of their own; `ItemAt` and `ItemsCleared` apply to
/// its pins in order, pinned at `ms` (read once by the caller, so a retry
/// writes the same), past [`doc::MAX_ITEMS`] the oldest going first but
/// never one pinned here. A node with no usable placement gets an
/// automatic one in the Inbox (with its `label`), as today.
pub fn set_layout(d: &LoroDoc, node: &NodeRef, changes: &[LayoutChange], label: Option<&str>, ms: u64) -> Result<(), Error> {
    let m = read(d);
    let key = node.key();
    let cur = m.place.get(&key).cloned().flatten();
    let origin = cur.as_ref().and_then(|c| m.origin(c.r.as_deref()));
    let place = d.get_map(PLACE);
    let pos = changes.iter().rev().find_map(|c| match c {
        LayoutChange::Pos { x, y } if x.is_finite() && y.is_finite() => Some((*x, *y)),
        _ => None,
    });
    match (origin, cur) {
        (Some(rect), Some(c)) => {
            if let Some((x, y)) = pos {
                let p = (doc::clamp_pos(x - rect.x), doc::clamp_pos(y - rect.y));
                if c.pos != Some(p) {
                    write_place(&place, &key, |v| {
                        v.insert("x".into(), p.0.into());
                        v.insert("y".into(), p.1.into());
                    })?;
                }
            }
        }
        // In a deleted project or workspace: it reads as in the Inbox at its
        // spot ([`delete_region`]), so a new spot is an Inbox one.
        (None, Some(c)) if c.r.as_deref().is_some_and(|r| m.deleted(r).is_some()) => {
            if let Some((x, y)) = pos {
                write_place(&place, &key, |v| put_spot(v, None, Some((doc::clamp_pos(x), doc::clamp_pos(y)))))?;
            }
        }
        // Unplaced, or in a region unknown here: an automatic Inbox entry.
        _ => {
            write_place(&place, &key, |v| {
                put_spot(v, None, pos.map(|(x, y)| (doc::clamp_pos(x), doc::clamp_pos(y))));
                v.insert("at".into(), LoroValue::I64(0));
            })?;
            write_label(d, node, label)?;
        }
    }
    let layout = d.get_map(LAYOUT);
    let mut want: BTreeMap<&str, Option<LoroValue>> = BTreeMap::new();
    for c in changes {
        match c {
            LayoutChange::Pos { .. } | LayoutChange::ItemAt { .. } | LayoutChange::ItemsCleared => {}
            LayoutChange::Size { cols, rows } => {
                want.insert("cols", Some((*cols).clamp(2, 1000).into()));
                want.insert("rows", Some((*rows).clamp(2, 500).into()));
            }
            LayoutChange::Min(b) => {
                want.insert("min", Some((*b).into()));
            }
            LayoutChange::MinWorkers(b) => {
                want.insert("min_workers", Some((*b).into()));
            }
            LayoutChange::LockWorkers(b) => {
                want.insert("lock_workers", Some((*b).into()));
            }
            LayoutChange::Font(f) => {
                want.insert("font", f.filter(|f| f.is_finite()).map(|f| f.clamp(4.0, 72.0).into()));
            }
            LayoutChange::Extent { w, h } => {
                let dim = |v: f64| if v.is_finite() { v.round().clamp(1.0, doc::MAX_SIZE) } else { 1.0 };
                want.insert("w", Some(dim(*w).into()));
                want.insert("h", Some(dim(*h).into()));
            }
            LayoutChange::Filter(f) => {
                let f: Option<String> = f.as_deref().map(str::trim).filter(|f| !f.is_empty()).map(|f| f.chars().take(doc::MAX_FILTER).collect());
                want.insert("filter", f.map(LoroValue::from));
            }
        }
    }
    for (field, v) in want {
        let k = format!("{field}/{key}");
        match v {
            Some(v) => set(&layout, &k, v)?,
            None => del(&layout, &k)?,
        }
    }
    let items: Vec<&LayoutChange> = changes.iter().filter(|c| matches!(c, LayoutChange::ItemAt { .. } | LayoutChange::ItemsCleared)).collect();
    if !items.is_empty() {
        write_pins(d, &key, &items, ms)?;
    }
    commit(d, ())
}

/// A node's pins as stored: path -> (key, value). Keys that don't parse
/// are another node's business (or nobody's) and are left alone.
pub(crate) fn pins_of(pins: &LoroMap, node: &str) -> BTreeMap<String, (String, LoroValue)> {
    let mut out = BTreeMap::new();
    pins.for_each(|key, v| {
        let ValueOrContainer::Value(v) = v else { return };
        if let Some((n, path)) = parse_pin_key(key)
            && n == node
        {
            out.entry(path).or_insert((key.to_string(), v));
        }
    });
    out
}

fn write_pins(d: &LoroDoc, node: &str, edits: &[&LayoutChange], ms: u64) -> Result<(), Error> {
    let pins = d.get_map(PINS);
    let before = pins_of(&pins, node);
    let mut after: BTreeMap<String, LoroValue> = before.iter().map(|(p, (_, v))| (p.clone(), v.clone())).collect();
    let mut mine: BTreeSet<&str> = BTreeSet::new();
    for c in edits {
        match c {
            LayoutChange::ItemsCleared => {
                after.clear();
                mine.clear();
            }
            LayoutChange::ItemAt { path, at: Some((x, y)) } if doc::valid_item_path(path) && x.is_finite() && y.is_finite() => {
                let mut p: BTreeMap<String, LoroValue> = after.get(path).and_then(as_map).map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
                p.insert("x".into(), doc::clamp_pos(*x).into());
                p.insert("y".into(), doc::clamp_pos(*y).into());
                p.insert("at".into(), ms_value(ms));
                after.insert(path.clone(), LoroValue::Map(LoroMapValue::from(p.into_iter().collect::<Vec<_>>())));
                mine.insert(path);
            }
            LayoutChange::ItemAt { path, at: None } if doc::valid_item_path(path) => {
                after.remove(path);
                mine.remove(path.as_str());
            }
            _ => {}
        }
    }
    let over = after.len().saturating_sub(doc::MAX_ITEMS);
    if over > 0 {
        let mut old: Vec<(u64, String)> =
            after.iter().filter(|(k, _)| !mine.contains(k.as_str())).map(|(k, v)| (as_map(v).and_then(|m| m.get("at")).and_then(stamp).unwrap_or(0), k.clone())).collect();
        old.sort();
        for (_, k) in old.into_iter().take(over) {
            after.remove(&k);
        }
    }
    for (path, (k, _)) in &before {
        if !after.contains_key(path) {
            del(&pins, k)?;
        }
    }
    for (path, v) in after {
        let k = before.get(&path).map(|(k, _)| k.clone()).unwrap_or_else(|| pin_key(node, &path));
        set(&pins, &k, v)?;
    }
    Ok(())
}

/// Take a node's placement out (`bgr region` for a member it can't
/// reach): it shows unplaced.
pub fn unplace(d: &LoroDoc, node: &NodeRef) -> Result<(), Error> {
    del(&d.get_map(PLACE), &node.key())?;
    commit(d, ())
}

/// Take a node's placement out when it is shown in `from` (`None`: the
/// Inbox, where a node placed in a deleted region shows): `bgr region
/// remove`. Shown elsewhere: nothing.
pub fn unplace_from(d: &LoroDoc, node: &NodeRef, from: Option<&str>) -> Result<(), Error> {
    let m = read(d);
    let Some(Some(p)) = m.place.get(&node.key()) else { return Ok(()) };
    let shown_in = p.r.as_deref().filter(|r| m.deleted(r).is_none());
    if shown_in == from {
        del(&d.get_map(PLACE), &node.key())?;
    }
    commit(d, ())
}

/// A node proved gone (a terminal `not_found` on a reachable machine):
/// its placement, its layout fields and its pins go. Layout keys this
/// client doesn't know stay.
pub fn forget(d: &LoroDoc, node: &NodeRef) -> Result<(), Error> {
    let key = node.key();
    del(&d.get_map(PLACE), &key)?;
    let layout = d.get_map(LAYOUT);
    for f in LAYOUT_FIELDS {
        del(&layout, &format!("{f}/{key}"))?;
    }
    let pins = d.get_map(PINS);
    for (k, _) in pins_of(&pins, &key).into_values() {
        del(&pins, &k)?;
    }
    commit(d, ())
}

#[cfg(test)]
mod tests;

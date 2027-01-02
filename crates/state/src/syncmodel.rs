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
//!   never share an id.
//! - **A node's placement is one value**, `place[node]`: its region `r`
//!   (absent: the Inbox), its spot `x`, `y` relative to that region's
//!   corner (absent: automatic), and `at`, when the move was made (`0`: an
//!   automatic placement). A move is one write of one key, so a node is
//!   never in two regions.
//! - Each layout field is a key of its own, field first (a node key may
//!   hold `/`). A source widget's pins are keyed by `[node, path]` as JSON.
//! - `imported` and `h` are the import's (S4, `import.rs`): what it
//!   read of each core's old documents (their versions, the core that
//!   imported them, whether any of it couldn't be, and that core's `home`),
//!   and, on a placement it wrote into the Inbox, the core whose `home` held
//!   the node (`h`). A move drops `h`.
//! - Deleting a project or a workspace sets its `deleted`; its keys stay,
//!   so a rename racing the delete doesn't bring it back.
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
//! as `bgr region delete` says. A region made on a core that is no
//! machine here isn't shown (today's canvas can't read it), nor are the
//! nodes placed in it.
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
    /// measured from it; a project's are placed absolutely, and its frame is
    /// only what is listed (as the old documents have it).
    pub rect: Option<Rect>,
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
            Some(id) => self.area(id).map(|(a, project)| if project { Rect::HOME } else { a.rect.unwrap_or(DEFAULT_RECT) }),
        }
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
    LoroValue::Map(LoroMapValue::from(vec![("x".to_string(), r.x.into()), ("y".to_string(), r.y.into()), ("w".to_string(), r.w.into()), ("h".to_string(), r.h.into())]))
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
            "rect" => a.rect = parse_rect(&v),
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

/// The machine a region made on `core` is drawn on, and what this client
/// may do with it. Until the writes move to this document (S5) a region is
/// written where it was made, so its access is its machine's, as today.
/// `None`: its core is no machine here (not added, or its id isn't
/// unique): today's canvas can't read its documents, so it isn't shown.
fn access_of(s: &Snapshot, core: Option<&str>) -> Option<(Machine, Access)> {
    let Some(core) = core else { return Some((Machine::Local, Access::Write)) };
    let m = s.cores.machine_of(core)?;
    let a = reach_access(s, &m);
    Some((m, a))
}

fn reach_access(s: &Snapshot, m: &Machine) -> Access {
    match s.cores.reach(m) {
        Reach::Usable => Access::Write,
        Reach::DuplicateCoreId => Access::ReadOnly(Why::DuplicateCoreId),
        Reach::NotAdded => Access::ReadOnly(Why::MachineNotAdded),
        Reach::TooOld => Access::Dimmed(Why::TooOld),
        Reach::Unreachable { silent } => Access::Dimmed(Why::Unreachable { silent }),
    }
}

/// Today's [`Canvas`] from the document: the live projects and workspaces
/// and an Inbox (`home`) for this computer and for each machine with a node
/// there, in drawing order (`home` first, then by creation); each node
/// once, where its `place` says; then what [`canvas::build`] adds
/// (unplaced terminals and cards, pinned cards). `s.regions` is not used.
pub fn canvas(m: &Model, s: &Snapshot) -> Canvas {
    view(m, s, None)
}

/// [`canvas()`], showing only what came from the cores in `only` when it
/// is `Some` (S4's read switch, `import.rs`: the cores whose old
/// documents this client read, at the versions imported): a region made on
/// core C only if C is in `only` and C's `imported` record names its
/// document, and C's Inbox only if C is in `only`. Without `only`, every
/// region made on a machine here. An Inbox is shown for this computer
/// (unless the import found none in its old documents), for each core whose
/// old documents had one, and for each machine with a node placed there.
pub(crate) fn view(m: &Model, s: &Snapshot, only: Option<&BTreeSet<String>>) -> Canvas {
    let local = s.cores.local.as_str();
    let shown = |core: &str| only.is_none_or(|o| o.contains(core));
    let mut views: BTreeMap<RegionKey, RegionView> = BTreeMap::new();
    // Ids to keys; at most `MAX_REGIONS`, the oldest.
    let mut live: Vec<(u64, &String, &Area, bool)> = m
        .projects
        .iter()
        .map(|(id, a)| (id, a, true))
        .chain(m.regions.iter().map(|(id, a)| (id, a, false)))
        .filter(|(_, a, _)| a.live())
        .filter(|(id, a, _)| {
            let core = a.core.as_deref().unwrap_or(local);
            only.is_none() || (shown(core) && m.imported.get(core).is_some_and(|i| i.docs.contains_key(&keys::region_doc(id))))
        })
        .map(|(id, a, p)| (a.created.unwrap_or(0), id, a, p))
        .collect();
    live.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    live.truncate(doc::MAX_REGIONS);
    let mut key_of: BTreeMap<&str, (RegionKey, Rect)> = BTreeMap::new();
    for (ms, id, a, project) in live {
        let Some((machine, access)) = access_of(s, a.core.as_deref()) else { continue };
        let key = RegionKey::new(machine, id.clone());
        let mut meta = a.meta.clone();
        // `rect` is where its nodes are measured from; `shown` is the frame it
        // is listed with (a project's own, as `region list` prints it today).
        let (rect, shown) = if project {
            meta.insert(META_KIND.into(), KIND_PROJECT.into());
            (Rect::HOME, a.rect.unwrap_or(DEFAULT_RECT))
        } else {
            // A workspace may have another kind; never a project's.
            if meta.get(META_KIND).is_some_and(|k| k == KIND_PROJECT) {
                meta.remove(META_KIND);
            }
            meta.remove(META_PROJECT);
            if let Some(p) = &a.project {
                meta.insert(META_PROJECT.into(), p.clone());
            }
            let r = a.rect.unwrap_or(DEFAULT_RECT);
            (r, r)
        };
        key_of.insert(id, (key.clone(), rect));
        views.insert(
            key.clone(),
            RegionView { key, home: false, name: a.name.clone(), color: a.color.clone(), rect: shown, meta, access, ms, created_by: a.by.clone(), nodes: Vec::new() },
        );
    }
    // Deleted projects and workspaces: their nodes are in the Inbox, at their spot.
    let gone: BTreeMap<&str, Rect> = m
        .projects
        .iter()
        .map(|(id, a)| (id, a, true))
        .chain(m.regions.iter().map(|(id, a)| (id, a, false)))
        .filter(|(_, a, _)| a.deleted && a.created.is_some())
        .map(|(id, a, p)| (id.as_str(), if p { Rect::HOME } else { a.rect.unwrap_or(DEFAULT_RECT) }))
        .collect();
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
    if shown(local) && m.imported.get(local).is_none_or(|i| i.home.is_some()) {
        home(&mut views, &Machine::Local);
    }
    for (core, _) in m.imported.iter().filter(|(c, i)| i.home.is_some() && shown(c)) {
        if let Some(mach) = s.cores.machine_of(core) {
            home(&mut views, &mach);
        }
    }
    // The Inbox a node placed there shows in: the core the import found it
    // in, else its own machine's (this computer's for a source's node, an
    // unknown kind, or a node whose core is no machine here).
    let inbox = |n: &NodeRef, h: Option<&str>| -> Option<Machine> {
        match h {
            Some(c) => s.cores.machine_of(c).filter(|_| shown(c)),
            None => {
                let mach = n.core().and_then(|c| s.cores.machine_of(c)).unwrap_or(Machine::Local);
                s.cores.core_of(&mach).is_some_and(shown).then_some(mach)
            }
        }
    };

    let terminals: BTreeMap<&Addr, &TerminalInfo> = s.terminals.iter().map(|t| (&t.addr, *t)).collect();
    let mut placed_nodes: BTreeSet<NodeRef> = BTreeSet::new();
    let mut counts: BTreeMap<RegionKey, usize> = BTreeMap::new();
    // By node, in `NodeRef` order (unknown kinds last), as `canvas::build` draws them.
    let by_node: BTreeMap<NodeRef, (&String, &Place)> = m.place.iter().filter_map(|(k, p)| Some((NodeRef::parse(k), (k, p.as_ref()?)))).collect();
    let none = Fields::default();
    for (r, (key, p)) in by_node {
        let (rkey, rect) = match &p.r {
            Some(id) => match (key_of.get(id.as_str()), gone.get(id.as_str())) {
                (Some(x), _) => x.clone(),
                (None, Some(rect)) => {
                    let Some(mach) = inbox(&r, None) else { continue };
                    home(&mut views, &mach);
                    (RegionKey::home(mach), *rect)
                }
                // Unknown, or not shown here: as if it had no entry.
                (None, None) => continue,
            },
            None => {
                let Some(mach) = inbox(&r, p.home.as_deref()) else { continue };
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
/// ours is ours; one made or deleted by anyone else is [`Created::Taken`].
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
        let ours = !a.deleted && a.op.as_deref() == Some(op);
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
    if !project {
        set(&map, &k("rect"), rect_value(rect))?;
    }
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
/// has no fields here; a project has no frame (its nodes are placed
/// absolutely); `kind` can't change. A workspace's `meta.project` is its
/// `project`. A new name another live one has: [`Error::NameTaken`].
pub fn update_region(d: &LoroDoc, id: &str, c: &RegionChange) -> Result<(), Error> {
    if id == keys::HOME {
        return Err(Error::Invalid("the Inbox has no name, frame, color or meta".into()));
    }
    let m = read(d);
    let (a, project) = live_region(&m, id)?;
    let map = d.get_map(if project { PROJECTS } else { REGIONS });
    let k = |f: &str| format!("{id}/{f}");
    match c {
        RegionChange::Name(n) => {
            if name_taken(&m, n, id) {
                return Err(Error::NameTaken);
            }
            set(&map, &k("name"), n.as_str())?;
        }
        RegionChange::Color(c) if !doc::valid_color(c) => return Err(Error::Invalid(format!("not a #rrggbb color: {c:?}"))),
        RegionChange::Color(c) => set(&map, &k("color"), c.as_str())?,
        RegionChange::Rect { .. } | RegionChange::Frame { .. } if project => return Err(Error::Invalid("a project has no frame".into())),
        RegionChange::Rect { x, y, w, h } => set(&map, &k("rect"), rect_value(checked_rect(*x, *y, *w, *h)?))?,
        RegionChange::Frame { x, y, w, h } => {
            let r = checked_rect(*x, *y, *w, *h)?;
            let old = a.rect.unwrap_or(DEFAULT_RECT);
            let (dx, dy) = (old.x - r.x, old.y - r.y);
            set(&map, &k("rect"), rect_value(r))?;
            if dx != 0.0 || dy != 0.0 {
                // Members stay where they are on the canvas.
                let place = d.get_map(PLACE);
                for (node, p) in &m.place {
                    let Some(Place { r: Some(r), pos: Some((x, y)), .. }) = p else { continue };
                    if r == id {
                        write_place(&place, node, |v| {
                            v.insert("x".into(), doc::clamp_pos(x + dx).into());
                            v.insert("y".into(), doc::clamp_pos(y + dy).into());
                        })?;
                    }
                }
            }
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

/// Delete a project or a workspace (never `home`): each node placed in it
/// goes to the Inbox at the same spot on the canvas, stamped `ms` (or one
/// past its own stamp), then it is marked deleted. A project's workspaces
/// stay and show on the Inbox. Already deleted, or never made: nothing.
pub fn delete_region(d: &LoroDoc, id: &str, ms: u64) -> Result<(), Error> {
    if id == keys::HOME {
        return Err(Error::Invalid("home can't be deleted".into()));
    }
    let m = read(d);
    let Some((_, project)) = m.area(id) else { return Ok(()) };
    let rect = m.origin(Some(id)).unwrap_or(Rect::HOME);
    let place = d.get_map(PLACE);
    for (node, p) in &m.place {
        let Some(p) = p.as_ref().filter(|p| p.r.as_deref() == Some(id)) else { continue };
        let at = ms.max(p.at.saturating_add(1)).min(doc::MAX_STAMP);
        write_place(&place, node, |v| {
            v.remove("r");
            if let Some(q) = p.pos {
                let (x, y) = canvas::abs(rect, q);
                v.insert("x".into(), x.into());
                v.insert("y".into(), y.into());
            }
            v.insert("at".into(), ms_value(at));
        })?;
    }
    let map = d.get_map(if project { PROJECTS } else { REGIONS });
    set(&map, &format!("{id}/deleted"), ms_value(ms))?;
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
        // Unplaced, or in a region that is gone: an automatic Inbox entry.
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

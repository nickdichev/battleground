//! What the canvas shows, built from the documents read: one entry per
//! node. Pure.

use std::collections::{BTreeMap, BTreeSet};

use battleground_hcclient::{Addr, Machine, TerminalInfo};
use serde_json::Value;

use crate::doc::{self, CardData, Envelope, Kind, Rect, RegionData};
use crate::keys::{CardRef, Cores, NodeRef, Reach, RegionKey};
use crate::rank::{self, Cand};

/// Why something can't be used, or is drawn as a placeholder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    Unreachable {
        silent: bool,
    },
    TooOld,
    MachineNotAdded,
    /// A newer schema: read-only.
    Newer,
    Unreadable,
    UnknownKind,
    /// Its machine's core id isn't unique here.
    DuplicateCoreId,
}

/// What this client may do with a region.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Access {
    Write,
    /// Its machine is unreachable: drawn from the last copy read, edits
    /// refused (a drag out into a near region excepted).
    Dimmed(Why),
    ReadOnly(Why),
}

/// A node's layout fields (`None`: the first-layout defaults).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Layout {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    pub min: Option<bool>,
    pub min_workers: Option<bool>,
    pub lock_workers: Option<bool>,
    /// Text size in points; `None`: the viewer's own.
    pub font: Option<f64>,
    /// A source widget's frame (world units) and filter.
    pub w: Option<f64>,
    pub h: Option<f64>,
    pub filter: Option<String>,
    /// A source widget's pinned items, by item path: offsets from its corner.
    pub items: std::collections::BTreeMap<String, crate::doc::ItemPin>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeWhat {
    Terminal(Addr),
    Card(CardRef),
    /// A source's node (`s/<source>/<path>`): what it shows is the source's
    /// (the app's model of it), not the documents'.
    Source {
        source: String,
        path: String,
    },
    /// Drawn with the entry's `label`; nothing can be attached or sent.
    Placeholder(Why),
}

#[derive(Clone, Debug, PartialEq)]
pub struct NodeView {
    pub r: NodeRef,
    /// The region whose entry shows it; `None` when unplaced.
    pub region: Option<RegionKey>,
    /// Absolute position; `None`: automatic placement (inside the region,
    /// or the unplaced layout).
    pub pos: Option<(f64, f64)>,
    pub layout: Layout,
    /// The entry's `label` (untrusted text).
    pub label: Option<String>,
    /// The winning entry's stamp (`0`: automatic).
    pub placed: u64,
    pub what: NodeWhat,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RegionView {
    pub key: RegionKey,
    pub home: bool,
    /// Untrusted text.
    pub name: String,
    pub color: Option<String>,
    pub rect: Rect,
    pub meta: BTreeMap<String, String>,
    pub access: Access,
    /// From the index, for drawing order.
    pub ms: u64,
    pub created_by: Option<String>,
    pub nodes: Vec<NodeView>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardView {
    pub card: CardRef,
    pub data: CardData,
    /// Pinned to this terminal.
    pub pinned_to: Option<Addr>,
}

/// The whole canvas: regions in drawing order (oldest at the bottom,
/// across all cores), nodes in no region, and cards pinned to terminals.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Canvas {
    pub regions: Vec<RegionView>,
    pub unplaced: Vec<NodeView>,
    pub pinned: Vec<CardView>,
}

/// `meta` key naming what a region is; [`KIND_PROJECT`] makes it a project.
pub const META_KIND: &str = "kind";
/// `meta.kind` of a project: a frameless region that is its canvas's home.
pub const KIND_PROJECT: &str = "project";
/// `meta` key putting a workspace in a project: the project's id (or,
/// failing that, its name, so `bgr region set project=alpha` works).
pub const META_PROJECT: &str = "project";

impl RegionView {
    /// A project: drawn as a canvas of its own, never as a box.
    pub fn is_project(&self) -> bool {
        !self.home && self.meta.get(META_KIND).is_some_and(|k| k == KIND_PROJECT)
    }
}

/// A new project's `meta`.
pub fn project_meta() -> BTreeMap<String, String> {
    BTreeMap::from([(META_KIND.to_string(), KIND_PROJECT.to_string())])
}

impl Canvas {
    /// Where a node is shown.
    pub fn node(&self, r: &NodeRef) -> Option<&NodeView> {
        self.regions.iter().flat_map(|g| &g.nodes).chain(&self.unplaced).find(|n| &n.r == r)
    }

    pub fn region(&self, k: &RegionKey) -> Option<&RegionView> {
        self.regions.iter().find(|g| &g.key == k)
    }

    /// The topmost region (not `home`, not a project) under a point,
    /// whatever project it is in. The app uses [`Canvas::drop_target_in`].
    pub fn drop_target(&self, x: f64, y: f64) -> Option<&RegionKey> {
        self.regions.iter().rev().find(|g| !g.home && !g.is_project() && g.rect.contains(x, y)).map(|g| &g.key)
    }

    /// The projects, in drawing (creation) order.
    pub fn projects(&self) -> impl Iterator<Item = &RegionView> {
        self.regions.iter().filter(|g| g.is_project())
    }

    /// The project a region belongs to: a project itself; a workspace whose
    /// `meta.project` names one (by id, on its own core first, then this
    /// computer's, then anywhere; else by name, the oldest of that name). `None`:
    /// the Inbox (every `home`, and every workspace in no project).
    pub fn project_of(&self, k: &RegionKey) -> Option<RegionKey> {
        let g = self.region(k)?;
        if g.is_project() {
            return Some(g.key.clone());
        }
        if g.home {
            return None;
        }
        let want = g.meta.get(META_PROJECT)?;
        let by_id = |m: Option<&Machine>| self.projects().find(|p| &p.key.id == want && m.is_none_or(|m| &p.key.machine == m));
        if let Some(p) = by_id(Some(&k.machine)).or_else(|| by_id(Some(&Machine::Local))).or_else(|| by_id(None)) {
            return Some(p.key.clone());
        }
        // Names can't be kept unique across copies made apart: of several
        // by that name, the oldest (drawing order), the same on every machine.
        self.projects().find(|p| &p.name == want).map(|p| p.key.clone())
    }

    /// The project a shown node is in (`None`: the Inbox, unplaced included).
    pub fn project_of_node(&self, r: &NodeRef) -> Option<RegionKey> {
        self.project_of(self.node(r)?.region.as_ref()?)
    }

    /// Where a drop at a point lands on one project's canvas (`None`: the
    /// Inbox): its topmost workspace there, else the project itself. On the
    /// Inbox, `None` off every workspace: the node's machine's `home`.
    pub fn drop_target_in(&self, x: f64, y: f64, project: Option<&RegionKey>) -> Option<RegionKey> {
        self.regions
            .iter()
            .rev()
            .find(|g| !g.home && !g.is_project() && g.rect.contains(x, y) && self.project_of(&g.key).as_ref() == project)
            .map(|g| g.key.clone())
            .or_else(|| project.cloned())
    }
}

/// One region document as read.
#[derive(Clone, Debug)]
pub struct RegionSrc {
    pub key: RegionKey,
    pub version: u64,
    pub value: Value,
    /// From the index (`0` for `home` unless listed).
    pub ms: u64,
}

/// Everything the canvas is built from.
#[derive(Clone, Debug, Default)]
pub struct Snapshot<'a> {
    pub cores: Cores,
    pub regions: Vec<&'a RegionSrc>,
    pub terminals: Vec<&'a TerminalInfo>,
    /// Each machine's cards, if read.
    pub cards: BTreeMap<Machine, Vec<CardData>>,
}

pub fn access(cores: &Cores, m: &Machine, v: &Value) -> Access {
    match cores.reach(m) {
        Reach::DuplicateCoreId => return Access::ReadOnly(Why::DuplicateCoreId),
        Reach::NotAdded => return Access::ReadOnly(Why::MachineNotAdded),
        Reach::TooOld => return Access::Dimmed(Why::TooOld),
        Reach::Unreachable { silent } => return Access::Dimmed(Why::Unreachable { silent }),
        Reach::Usable => {}
    }
    match doc::envelope(Kind::Region, v) {
        Envelope::Newer(_) => Access::ReadOnly(Why::Newer),
        Envelope::Unreadable => Access::ReadOnly(Why::Unreadable),
        Envelope::Ok | Envelope::Absent => Access::Write,
    }
}

/// A usable known-kind entry, for ranking.
struct Found {
    region: usize,
    core: String,
    doc: String,
    home: bool,
    entry: doc::Entry,
}

/// Build the canvas.
pub fn build(s: &Snapshot) -> Canvas {
    let local = s.cores.local.clone();
    let mut regions: Vec<(RegionView, Option<RegionData>)> = Vec::new();
    for src in &s.regions {
        // A deleted region isn't drawn; an unreadable one is, empty.
        if src.value.is_null() {
            continue;
        }
        let readable = !matches!(doc::envelope(Kind::Region, &src.value), Envelope::Unreadable) && s.cores.reach(&src.key.machine) != Reach::DuplicateCoreId;
        let data = readable.then(|| RegionData::parse(&src.value));
        let home = src.key.is_home();
        let d = data.clone().unwrap_or_default();
        let view = RegionView {
            key: src.key.clone(),
            home,
            name: if home { String::new() } else { d.name.clone() },
            color: d.color.clone(),
            rect: if home { Rect::HOME } else { d.rect.unwrap_or(Rect { x: 0.0, y: 0.0, w: 1000.0, h: 640.0 }) },
            meta: d.meta.clone(),
            access: access(&s.cores, &src.key.machine, &src.value),
            ms: src.ms,
            created_by: d.created.by.clone(),
            nodes: Vec::new(),
        };
        regions.push((view, data));
    }
    // Drawing order: index `ms`, then (machine, id) so it is stable.
    let mut order: Vec<usize> = (0..regions.len()).collect();
    order.sort_by(|&a, &b| {
        let (x, y) = (&regions[a].0, &regions[b].0);
        (!x.home, x.ms, &x.key).cmp(&(!y.home, y.ms, &y.key))
    });

    // Every usable known-kind entry, by node; unknown kinds as they are.
    let mut by_node: BTreeMap<NodeRef, Vec<Found>> = BTreeMap::new();
    let mut unknown: Vec<(usize, NodeView)> = Vec::new();
    for (i, (view, data)) in regions.iter().enumerate() {
        let Some(data) = data else { continue };
        let Some(core) = s.cores.core_of(&view.key.machine).map(String::from) else { continue };
        for (key, entry) in &data.nodes {
            let r = NodeRef::parse(key);
            match (&r, entry) {
                (NodeRef::Other(_), _) => {
                    let raw = view_raw(&s.regions, &view.key, key);
                    let pos = raw.and_then(|e| Some((e.get("x")?.as_f64()?, e.get("y")?.as_f64()?))).map(|(x, y)| (doc::clamp_pos(x), doc::clamp_pos(y)));
                    let label = raw.and_then(|e| e.get("label")?.as_str()).map(|l| l.chars().take(doc::MAX_LABEL).collect());
                    unknown.push((
                        i,
                        NodeView {
                            r: r.clone(),
                            region: Some(view.key.clone()),
                            pos: abs(view.rect, pos.unwrap_or((0.0, 0.0))).into(),
                            layout: Layout::default(),
                            label,
                            placed: 0,
                            what: NodeWhat::Placeholder(Why::UnknownKind),
                        },
                    ));
                }
                (_, Some(e)) => by_node.entry(r).or_default().push(Found { region: i, core: core.clone(), doc: view.key.doc(), home: view.home, entry: e.clone() }),
                // Unusable known-kind entries are never drawn.
                (_, None) => {}
            }
        }
    }

    let terminals: BTreeMap<&Addr, &TerminalInfo> = s.terminals.iter().map(|t| (&t.addr, *t)).collect();
    let mut placed_nodes: BTreeSet<NodeRef> = BTreeSet::new();
    for (r, found) in &by_node {
        let node_core = r.core().unwrap_or("");
        let cands: Vec<Cand> = found.iter().map(|f| Cand { core: &f.core, doc: &f.doc, home: f.home, placed: f.entry.placed }).collect();
        let Some(w) = rank::winner(&local, node_core, &cands) else { continue };
        let f = &found[w];
        let Some(what) = what_of(s, &terminals, r) else { continue };
        let view = &regions[f.region].0;
        let node = NodeView {
            r: r.clone(),
            region: Some(view.key.clone()),
            pos: f.entry.pos.map(|p| abs(view.rect, p)),
            layout: Layout {
                cols: f.entry.cols,
                rows: f.entry.rows,
                min: f.entry.min,
                min_workers: f.entry.min_workers,
                lock_workers: f.entry.lock_workers,
                font: f.entry.font,
                w: f.entry.w,
                h: f.entry.h,
                filter: f.entry.filter.clone(),
                items: f.entry.items.clone(),
            },
            label: f.entry.label.clone(),
            placed: f.entry.placed,
            what,
        };
        placed_nodes.insert(r.clone());
        regions[f.region].0.nodes.push(node);
    }
    for (i, n) in unknown {
        regions[i].0.nodes.push(n);
    }

    let mut canvas = Canvas::default();
    unplaced_and_pinned(s, &placed_nodes, &mut canvas);
    let mut regions: Vec<Option<RegionView>> = regions.into_iter().map(|(v, _)| Some(v)).collect();
    canvas.regions = order.into_iter().filter_map(|i| regions[i].take()).collect();
    canvas
}

/// Unplaced: Battleground's terminals and free cards not in `placed_nodes`
/// (those drawn in a region). And every card pinned to a terminal.
pub(crate) fn unplaced_and_pinned(s: &Snapshot, placed_nodes: &BTreeSet<NodeRef>, canvas: &mut Canvas) {
    for t in s.terminals.iter().filter(|t| t.labels.get(crate::labels::BG).is_some_and(|v| v == "1")) {
        let Some(r) = s.cores.node_of(&t.addr) else { continue };
        if !placed_nodes.contains(&r) {
            canvas.unplaced.push(NodeView { r, region: None, pos: None, layout: Layout::default(), label: None, placed: 0, what: NodeWhat::Terminal(t.addr.clone()) });
        }
    }
    for (m, cards) in &s.cards {
        let Some(core) = s.cores.core_of(m) else { continue };
        for c in cards {
            let card = CardRef { machine: m.clone(), n: c.n };
            match &c.pin {
                Some(p) => canvas.pinned.push(CardView { card, data: c.clone(), pinned_to: Some(Addr::on(m.clone(), p.t.clone())) }),
                None if c.archived => {}
                None => {
                    let r = NodeRef::card(core, c.n);
                    if !placed_nodes.contains(&r) {
                        canvas.unplaced.push(NodeView { r, region: None, pos: None, layout: Layout::default(), label: None, placed: 0, what: NodeWhat::Card(card) });
                    }
                }
            }
        }
    }
}

pub(crate) fn abs(rect: Rect, (x, y): (f64, f64)) -> (f64, f64) {
    (doc::clamp_pos(rect.x + x), doc::clamp_pos(rect.y + y))
}

fn view_raw<'a>(srcs: &[&'a RegionSrc], key: &RegionKey, node: &str) -> Option<&'a Value> {
    srcs.iter().find(|s| &s.key == key)?.value.get("nodes")?.get(node)
}

/// What a known-kind node is for this viewer; `None`: not drawn (a card
/// that is gone, an archived one).
pub(crate) fn what_of(s: &Snapshot, terminals: &BTreeMap<&Addr, &TerminalInfo>, r: &NodeRef) -> Option<NodeWhat> {
    if let NodeRef::Source { source, path } = r {
        return Some(NodeWhat::Source { source: source.clone(), path: path.clone() });
    }
    let core = r.core()?;
    let Some(m) = s.cores.machine_of(core) else {
        // Its core is no machine here: not added, or not unique.
        let dup = s.cores.machines().any(|m| m.id == core) || core == s.cores.local;
        return Some(NodeWhat::Placeholder(if dup { Why::DuplicateCoreId } else { Why::MachineNotAdded }));
    };
    match r {
        NodeRef::Terminal { id, .. } => {
            let addr = Addr::on(m.clone(), id.clone());
            if terminals.contains_key(&addr) {
                return Some(NodeWhat::Terminal(addr));
            }
            Some(match s.cores.reach(&m) {
                Reach::Usable => NodeWhat::Terminal(addr),
                Reach::Unreachable { silent } => NodeWhat::Placeholder(Why::Unreachable { silent }),
                Reach::TooOld => NodeWhat::Placeholder(Why::TooOld),
                Reach::NotAdded => NodeWhat::Placeholder(Why::MachineNotAdded),
                Reach::DuplicateCoreId => NodeWhat::Placeholder(Why::DuplicateCoreId),
            })
        }
        NodeRef::Card { n, .. } => match s.cards.get(&m) {
            Some(cards) => cards.iter().find(|c| c.n == *n && c.pin.is_none() && !c.archived).map(|_| NodeWhat::Card(CardRef { machine: m.clone(), n: *n })),
            None => Some(match s.cores.reach(&m) {
                Reach::Unreachable { silent } => NodeWhat::Placeholder(Why::Unreachable { silent }),
                _ => NodeWhat::Card(CardRef { machine: m.clone(), n: *n }),
            }),
        },
        NodeRef::Source { .. } | NodeRef::Other(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::test_machine;
    use battleground_hcclient::Link;
    use serde_json::json;

    const L: &str = "11111111111111111111111111111111";
    const B: &str = "22222222222222222222222222222222";

    fn src(m: Machine, id: &str, ms: u64, v: Value) -> RegionSrc {
        RegionSrc { key: RegionKey::new(m, id), version: 1, value: v, ms }
    }

    fn region(name: &str, x: f64, nodes: Value) -> Value {
        json!({"bg": "region", "v": 1, "name": name, "rect": {"x": x, "y": 0, "w": 500, "h": 500}, "nodes": nodes})
    }

    fn term(addr: Addr, bg: bool) -> TerminalInfo {
        let mut labels = BTreeMap::new();
        if bg {
            labels.insert("bg".to_string(), "1".to_string());
        }
        TerminalInfo {
            addr,
            name: None,
            labels,
            argv: vec![],
            cwd: String::new(),
            state: "live".into(),
            cols: 80,
            rows: 24,
            pid: Some(1),
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: None,
            exit_code: None,
            signal: None,
            reason: None,
            keep: false,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: Value::Null,
        }
    }

    #[test]
    fn one_entry_per_node_and_placeholders() {
        let cores = Cores::new(L, [test_machine("box", B)]);
        let lt1 = format!("t/{L}/t1");
        let bt1 = format!("t/{B}/t1");
        let gone_core = format!("t/{}/t4", "9".repeat(32));
        let srcs = [
            src(
                Machine::Local,
                "aaaaaaaa",
                2,
                region(
                    "mine",
                    100.0,
                    json!({lt1.clone(): {"x": 5, "y": 6, "placed": 10, "cols": 90}, bt1.clone(): {"placed": 3}, gone_core.clone(): {"x": 1, "y": 1, "placed": 1, "label": "orch · gone"}}),
                ),
            ),
            src(
                Machine::named("box"),
                "bbbbbbbb",
                1,
                region("boxr", 1000.0, json!({lt1.clone(): {"x": 1, "y": 1, "placed": 99}, bt1.clone(): {"x": 2, "y": 2, "placed": 4}, "unit/1": {"x": 7, "y": 8, "label": "u"}})),
            ),
            src(Machine::Local, "home", 0, json!({"bg": "region", "v": 1, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}, "nodes": {}})),
            src(Machine::Local, "cccccccc", 3, Value::Null),
        ];
        let terms = [term(Addr::local("t1"), true), term(Addr::local("t9"), true), term(Addr::local("t8"), false), term(Addr::on(Machine::named("box"), "t1"), true)];
        let snap = Snapshot { cores, regions: srcs.iter().collect(), terminals: terms.iter().collect(), cards: BTreeMap::new() };
        let c = build(&snap);
        // Home first, then index order; the deleted region isn't drawn.
        assert_eq!(c.regions.iter().map(|r| r.key.id.as_str()).collect::<Vec<_>>(), vec!["home", "bbbbbbbb", "aaaaaaaa"]);
        // Local t1: near (local core) beats box's far entry, whatever the stamp.
        let n = c.node(&NodeRef::parse(&lt1)).unwrap();
        assert_eq!((n.region.as_ref().unwrap().id.as_str(), n.pos, n.layout.cols), ("aaaaaaaa", Some((105.0, 6.0)), Some(90)));
        // box/t1: both near (local and its own core): the higher stamp.
        let n = c.node(&NodeRef::parse(&bt1)).unwrap();
        assert_eq!((n.region.as_ref().unwrap().id.as_str(), n.pos), ("bbbbbbbb", Some((1002.0, 2.0))));
        // A core that is no machine here: a placeholder with its label.
        let n = c.node(&NodeRef::parse(&gone_core)).unwrap();
        assert_eq!((n.what.clone(), n.label.as_deref()), (NodeWhat::Placeholder(Why::MachineNotAdded), Some("orch · gone")));
        // Unknown kind: a placeholder at its x, y.
        let n = c.node(&NodeRef::parse("unit/1")).unwrap();
        assert_eq!((n.what.clone(), n.pos), (NodeWhat::Placeholder(Why::UnknownKind), Some((1007.0, 8.0))));
        // Unplaced: only Battleground's.
        assert_eq!(c.unplaced.iter().map(|n| n.r.key()).collect::<Vec<_>>(), vec![format!("t/{L}/t9")]);
        assert_eq!(c.drop_target(1100.0, 10.0).map(|k| k.id.as_str()), Some("bbbbbbbb"));
        assert_eq!(c.drop_target(-5.0, 10.0), None);
    }

    #[test]
    fn unreachable_too_old_newer_unreadable_duplicate() {
        let mut down = test_machine("box", B);
        down.link = Link::Unreachable { since_ms: None, why: None };
        let cores = Cores::new(L, [down, test_machine("dup", L)]);
        let bt = format!("t/{B}/t1");
        let srcs = [
            src(Machine::named("box"), "bbbbbbbb", 1, region("boxr", 0.0, json!({bt.clone(): {"x": 1, "y": 1, "placed": 4}}))),
            src(Machine::Local, "aaaaaaaa", 2, json!({"bg": "region", "v": 7, "name": "future", "rect": {"x": 0, "y": 0, "w": 5, "h": 5}, "nodes": {}})),
            src(Machine::Local, "dddddddd", 3, json!({"bg": "cards", "v": 1})),
            src(Machine::named("dup"), "eeeeeeee", 4, region("dup", 0.0, json!({format!("t/{L}/t1"): {"x": 1, "y": 1, "placed": 4}}))),
        ];
        let snap = Snapshot { cores, regions: srcs.iter().collect(), terminals: vec![], cards: BTreeMap::new() };
        let c = build(&snap);
        let by = |id: &str| c.regions.iter().find(|r| r.key.id == id).unwrap();
        assert_eq!(by("bbbbbbbb").access, Access::Dimmed(Why::Unreachable { silent: false }));
        assert_eq!(by("bbbbbbbb").nodes[0].what, NodeWhat::Placeholder(Why::Unreachable { silent: false }));
        assert_eq!(by("aaaaaaaa").access, Access::ReadOnly(Why::Newer));
        assert_eq!(by("aaaaaaaa").name, "future");
        assert_eq!(by("dddddddd").access, Access::ReadOnly(Why::Unreadable));
        assert_eq!(by("eeeeeeee").access, Access::ReadOnly(Why::DuplicateCoreId));
        assert!(by("eeeeeeee").nodes.is_empty(), "a duplicate core's entries are never used");
    }

    #[test]
    fn projects_and_their_workspaces() {
        let cores = Cores::new(L, [test_machine("box", B)]);
        let lt1 = format!("t/{L}/t1");
        let lt2 = format!("t/{L}/t2");
        let project =
            |name: &str, nodes: Value| json!({"bg": "region", "v": 1, "name": name, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}, "meta": {"kind": "project"}, "nodes": nodes});
        let ws = |name: &str, x: f64, p: Option<&str>| {
            let mut v = region(name, x, json!({}));
            if let Some(p) = p {
                v["meta"] = json!({"project": p});
            }
            v
        };
        let srcs = [
            src(Machine::Local, "pppppppp", 1, project("alpha", json!({lt1.clone(): {"x": 5, "y": 6, "placed": 10}}))),
            src(Machine::Local, "qqqqqqqq", 2, project("beta", json!({}))),
            src(Machine::Local, "aaaaaaaa", 3, ws("in alpha", 0.0, Some("pppppppp"))),
            src(Machine::Local, "bbbbbbbb", 4, ws("inbox ws", 0.0, None)),
            src(Machine::named("box"), "cccccccc", 5, ws("by name", 0.0, Some("beta"))),
            src(Machine::named("box"), "dddddddd", 6, ws("dangling", 0.0, Some("gone"))),
            src(Machine::Local, "home", 0, json!({"bg": "region", "v": 1, "rect": {"x": 0, "y": 0, "w": 1, "h": 1}, "nodes": {lt2.clone(): {"x": 1, "y": 1, "placed": 3}}})),
        ];
        let snap = Snapshot { cores, regions: srcs.iter().collect(), terminals: vec![], cards: BTreeMap::new() };
        let c = build(&snap);
        assert_eq!(c.projects().map(|p| p.name.as_str()).collect::<Vec<_>>(), vec!["alpha", "beta"]);
        let key = |m: Machine, id: &str| RegionKey::new(m, id);
        let (alpha, beta) = (key(Machine::Local, "pppppppp"), key(Machine::Local, "qqqqqqqq"));
        assert_eq!(c.project_of(&alpha), Some(alpha.clone()));
        assert_eq!(c.project_of(&key(Machine::Local, "aaaaaaaa")), Some(alpha.clone()));
        assert_eq!(c.project_of(&key(Machine::Local, "bbbbbbbb")), None);
        assert_eq!(c.project_of(&key(Machine::named("box"), "cccccccc")), Some(beta.clone()), "by name");
        assert_eq!(c.project_of(&key(Machine::named("box"), "dddddddd")), None, "names no project: the Inbox");
        assert_eq!(c.project_of(&RegionKey::home(Machine::Local)), None);
        // Nodes in a project are absolute (its rect is at the origin).
        assert_eq!(c.node(&NodeRef::parse(&lt1)).unwrap().pos, Some((5.0, 6.0)));
        assert_eq!(c.project_of_node(&NodeRef::parse(&lt1)), Some(alpha.clone()));
        assert_eq!(c.project_of_node(&NodeRef::parse(&lt2)), None);
        // Drops: only the current project's workspaces, else its home.
        assert_eq!(c.drop_target_in(10.0, 10.0, Some(&alpha)), Some(key(Machine::Local, "aaaaaaaa")));
        // On the Inbox, the topmost: the one naming no project that exists.
        assert_eq!(c.drop_target_in(10.0, 10.0, None), Some(key(Machine::named("box"), "dddddddd")));
        assert_eq!(c.drop_target_in(10.0, 10.0, Some(&beta)), Some(key(Machine::named("box"), "cccccccc")));
        assert_eq!(c.drop_target_in(-50.0, 10.0, Some(&beta)), Some(beta.clone()));
        assert_eq!(c.drop_target_in(-50.0, 10.0, None), None);
        // A project is never a drop target itself (its 1×1 rect at the origin).
        assert_eq!(c.drop_target(0.5, 0.5).map(|k| k.id.as_str()), Some("dddddddd"));
    }

    /// A source's node: shown from an entry like any node; near only on
    /// this computer's core (it has no machine), so a host's entry never
    /// outranks a local one, whatever its stamp; a host's alone is shown.
    #[test]
    fn source_nodes_are_entries_near_only_here() {
        let cores = Cores::new(L, [test_machine("box", B)]);
        let agent = "s/portal/agent/o11y-triage";
        let fleet = "s/portal/fleet";
        let other = "s/beads/issue/7";
        let project = json!({"bg": "region", "v": 1, "name": "Dashboard", "rect": {"x": 0, "y": 0, "w": 1, "h": 1}, "meta": {"kind": "project"},
            "nodes": {fleet: {"x": 40, "y": 60, "placed": 5, "label": "fleet · portal"}, agent: {"x": 900, "y": 60, "placed": 3}}});
        let srcs = [
            src(Machine::Local, "pppppppp", 1, project),
            src(Machine::named("box"), "bbbbbbbb", 2, region("boxr", 1000.0, json!({agent: {"x": 1, "y": 1, "placed": 99}, other: {"x": 2, "y": 3, "placed": 4}}))),
        ];
        let snap = Snapshot { cores, regions: srcs.iter().collect(), terminals: vec![], cards: BTreeMap::new() };
        let c = build(&snap);
        let n = c.node(&NodeRef::parse(agent)).unwrap();
        assert_eq!(n.what, NodeWhat::Source { source: "portal".into(), path: "agent/o11y-triage".into() });
        assert_eq!((n.region.as_ref().unwrap().id.as_str(), n.pos), ("pppppppp", Some((900.0, 60.0))), "the local entry wins over a newer far one");
        let f = c.node(&NodeRef::parse(fleet)).unwrap();
        assert_eq!((f.pos, f.label.as_deref()), (Some((40.0, 60.0)), Some("fleet · portal")));
        assert_eq!(c.project_of_node(&NodeRef::parse(fleet)), Some(RegionKey::new(Machine::Local, "pppppppp")));
        // Only on a host: shown there.
        let o = c.node(&NodeRef::parse(other)).unwrap();
        assert_eq!((o.region.as_ref().unwrap().id.as_str(), o.pos), ("bbbbbbbb", Some((1002.0, 3.0))));
        // Each once.
        assert_eq!(c.regions.iter().flat_map(|g| &g.nodes).filter(|n| n.r.key() == agent).count(), 1);
    }

    #[test]
    fn cards_free_and_pinned() {
        let cores = Cores::new(L, []);
        let cards = doc::cards(&json!({"cards": {"1": {"text": "a"}, "2": {"text": "b", "pin": {"t": "t7", "dx": 1, "dy": 1}}, "3": {"text": "c"}, "4": {"archived": true}}}));
        let srcs =
            [src(Machine::Local, "aaaaaaaa", 1, region("r", 0.0, json!({format!("c/{L}/3"): {"x": 1, "y": 1, "placed": 2}, format!("c/{L}/9"): {"x": 1, "y": 1, "placed": 2}})))];
        let snap = Snapshot { cores, regions: srcs.iter().collect(), terminals: vec![], cards: BTreeMap::from([(Machine::Local, cards)]) };
        let c = build(&snap);
        assert_eq!(c.pinned.len(), 1);
        assert_eq!(c.pinned[0].pinned_to, Some(Addr::local("t7")));
        assert_eq!(c.unplaced.iter().map(|n| n.r.key()).collect::<Vec<_>>(), vec![format!("c/{L}/1")]);
        assert_eq!(c.regions[0].nodes.len(), 1, "a card that is gone isn't drawn");
    }
}

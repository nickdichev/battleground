//! The canvas from the state documents, and the user's changes written
//! back. Regions, positions, sizes and flags come from `State::canvas`
//! (one entry per node); a node the user just moved keeps its spot until
//! the documents agree, or the write is refused and it goes back.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use battleground_hcclient::{Addr, Machine};
use battleground_state::{self as st, Canvas, CardChange, LayoutChange, NodeView, NodeWhat, RegionChange, RegionKey, Why};
use gpui::{Context, Hsla, Point, point, rgb, size};

use super::hosts::{self, CARD_SIZE};
use super::{CanvasView, Drag, HEADER_H, Key, Node, NodeKind, Pin, Region, writes};
use crate::remote;

/// How long a change of ours keeps a node where the user put it while
/// the documents catch up.
pub(super) const HOLD: Duration = Duration::from_secs(3);
const PLACEHOLDER_SIZE: (f32, f32) = (280., HEADER_H + 64.);
/// Where nodes in no region start (the old first shell's spot).
const UNPLACED_AT: (f32, f32) = (80., 260.);
/// How wide a row of automatically placed nodes gets before the next row.
const AUTO_ROW_W: f32 = 3200.;

fn unplaced_terminal(r: st::NodeRef, a: Addr) -> NodeView {
    NodeView { r, region: None, pos: None, layout: Default::default(), label: None, placed: 0, what: NodeWhat::Terminal(a) }
}

/// Words for why a region or member can't be used.
pub fn why_words(why: &Why, m: &Machine) -> String {
    let name = match m {
        Machine::Local => "this computer".to_string(),
        Machine::Named(n) => remote::clean(n),
    };
    match why {
        Why::Unreachable { silent: true } => format!("{name} · not answering"),
        Why::Unreachable { silent: false } => format!("{name} · unreachable"),
        Why::TooOld => format!("{name} · herdr-core too old"),
        Why::MachineNotAdded => "machine not added here".into(),
        Why::Newer => "read-only (made by a newer Battleground)".into(),
        Why::Unreadable => "can't be read".into(),
        Why::UnknownKind => "not something this version shows".into(),
        Why::DuplicateCoreId => format!("{name} · same core id as another machine"),
    }
}

/// A terminal closed here (`CanvasView::killed`) is kept off the canvas
/// while the state still lists it or a region still places it. The state
/// drops the record before the close's cleanup removes the region entries,
/// and that write can fail (the region's machine unreachable); until it
/// lands, the entry alone would bring the terminal back as "attaching…".
/// Once neither has it, nothing can show it again, and the set would
/// otherwise grow by one with every terminal closed. The canvas kept for a
/// lost connection (`last_canvas`) is the same `canvas`, so it does not
/// have it either.
fn forget_killed(killed: &mut HashSet<Addr>, known: &HashSet<Addr>, canvas: &Canvas) {
    let placed: HashSet<&Addr> = canvas
        .regions
        .iter()
        .flat_map(|r| &r.nodes)
        .chain(&canvas.unplaced)
        .filter_map(|nv| match &nv.what {
            NodeWhat::Terminal(a) => Some(a),
            _ => None,
        })
        .collect();
    killed.retain(|a| known.contains(a) || placed.contains(a));
}

fn parse_color(c: Option<&str>) -> Option<Hsla> {
    let h = c?.strip_prefix('#')?;
    (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok()).flatten().map(|v| rgb(crate::theme::workspace_color(v)).into())
}

/// A card node from its data: what it shows always; its size, flag and
/// text size unless a change of ours is on its way (`held`).
pub(super) fn card_from_data(n: &mut Node, d: &st::doc::CardData, held: bool) {
    n.title = hosts::card_heading(&d.color, &d.text);
    n.kind = NodeKind::Card { todo: d.color == "blue", body: d.text.clone() };
    n.accent = crate::theme::card_tone(&d.color);
    let sz = size(d.w.unwrap_or(CARD_SIZE.0 as f64) as f32, d.h.unwrap_or(CARD_SIZE.1 as f64) as f32);
    let font = d.font.map(|f| f as f32);
    n.saved.size = Some(sz);
    n.saved.minimized = d.min;
    n.saved.font = font;
    if !held {
        n.size = sz;
        n.minimized = d.min;
        n.font = font;
    }
}

/// What to write for a card: what the user changed. Its size only when the
/// user gave it one (`user_sized`), never the height it grew to fit its
/// text: that would become its minimum, so a card whose text got bigger
/// and then smaller again could never shrink back.
pub(super) fn card_changes(n: &Node) -> Vec<CardChange> {
    let mut ch = Vec::new();
    if n.minimized != n.saved.minimized {
        ch.push(CardChange::Min(n.minimized));
    }
    if n.user_sized && n.saved.size != Some(n.size) {
        ch.push(CardChange::Size { w: n.size.width as f64, h: n.size.height as f64 });
    }
    if n.font != n.saved.font {
        ch.push(CardChange::Font(n.font.map(f64::from)));
    }
    ch
}

/// What `save_layout` writes for a node ([`CanvasView::layout_write`]).
#[derive(Default)]
pub(super) struct LayoutWrite {
    /// Its place changed: written as a move into the region under it.
    pub moved: bool,
    /// A terminal's layout: minimized, its workers minimized or locked,
    /// its text size, its grid.
    pub layout: Vec<LayoutChange>,
    /// A card's changes, with a pinned card's offset from its terminal.
    pub card: Option<(st::CardRef, Vec<CardChange>)>,
    /// A pinned card's place as an offset from its terminal, kept on the
    /// node as the write goes.
    pub pin: Option<Pin>,
}

fn to_point(p: (f64, f64)) -> Point<f32> {
    point(p.0 as f32, p.1 as f32)
}

/// The workspaces on a canvas (`None`: the Inbox), from the documents;
/// projects are canvases, not boxes. One being moved (`moving`) or just
/// changed by us keeps the frame it has in `old`.
fn regions_of(canvas: &Canvas, project: Option<&RegionKey>, old: &[Region], moving: impl Fn(&RegionKey) -> bool, now: Instant) -> Vec<Region> {
    canvas
        .regions
        .iter()
        .filter(|r| !r.home && !r.is_project() && canvas.project_of(&r.key).as_ref() == project)
        .map(|r| {
            let old = old.iter().find(|o| o.key == r.key);
            let held = moving(&r.key) || old.is_some_and(|o| o.hold_until.is_some_and(|t| t > now));
            let (pos, sz) = match old {
                Some(o) if held => (o.pos, o.size),
                _ => (point(r.rect.x as f32, r.rect.y as f32), size(r.rect.w as f32, r.rect.h as f32)),
            };
            let name = remote::clean(&r.name);
            Region {
                key: r.key.clone(),
                label: if name.is_empty() { "(no name)".into() } else { name },
                pos,
                size: sz,
                color: parse_color(r.color.as_deref()).unwrap_or_else(|| crate::theme::c(crate::theme::t().info)),
                access: r.access.clone(),
                hold_until: old.and_then(|o| o.hold_until).filter(|t| *t > now),
            }
        })
        .collect()
}

impl CanvasView {
    /// Rebuild now if the documents changed. Called after every event, so
    /// the canvas (and attaching) doesn't wait for a frame to be drawn.
    pub(super) fn sync_if_dirty(&mut self, cx: &mut Context<Self>) {
        if self.canvas_dirty {
            self.sync_from_state(cx);
        }
    }

    /// Rebuild from the documents read (after a change event). While
    /// they are being read again after the connection failed: the canvas
    /// as last read, every region dimmed.
    pub(super) fn sync_from_state(&mut self, cx: &mut Context<Self>) {
        self.canvas_dirty = false;
        let mut canvas = match self.state.clone() {
            Some(s) => {
                // A record the state no longer has is gone, whether or not
                // a `Removed` was heard (a silent machine's terminal can be
                // dropped later without one).
                let known: HashSet<Addr> = s.terminals().into_iter().map(|t| t.addr).collect();
                self.records.retain(|a, _| known.contains(a));
                let c = s.canvas();
                forget_killed(&mut self.killed, &known, &c);
                self.last_canvas = Some(c.clone());
                c
            }
            #[cfg(test)]
            None if self.fixed_canvas.is_some() => self.fixed_canvas.clone().unwrap_or_default(),
            None => match &self.last_canvas {
                Some(c) => {
                    let mut c = c.clone();
                    for r in &mut c.regions {
                        r.access = st::Access::Dimmed(Why::Unreachable { silent: false });
                    }
                    c
                }
                None => self.early_canvas(),
            },
        };
        self.add_children(&mut canvas);
        self.sync_canvas(&canvas, cx);
    }

    /// Before the state is read: this machine's terminals, unplaced.
    fn early_canvas(&self) -> Canvas {
        let mut canvas = Canvas::default();
        let Some(core) = self.hc.as_ref().and_then(|c| c.core()).map(|c| c.id) else { return canvas };
        let mut ours: Vec<&battleground_hcclient::TerminalInfo> =
            self.records.values().filter(|t| t.addr.machine.is_local() && t.labels.get("bg").is_some_and(|v| v == "1")).collect();
        ours.sort_by_key(|t| t.created_ms);
        for t in ours {
            canvas.unplaced.push(unplaced_terminal(st::NodeRef::terminal(core.clone(), t.addr.id.clone()), t.addr.clone()));
        }
        canvas
    }

    /// Terminals without `bg=1` that a shown terminal started (an
    /// orchestrator's plain `hc run`): shown too, unplaced until moved.
    fn add_children(&self, canvas: &mut Canvas) {
        let mut shown: HashSet<Addr> = HashSet::new();
        for nv in canvas.regions.iter().flat_map(|r| r.nodes.iter()).chain(canvas.unplaced.iter()) {
            if let NodeWhat::Terminal(a) = &nv.what {
                shown.insert(a.clone());
            }
        }
        let before = shown.clone();
        let shown = hosts::shown_terminals(self.records.values(), shown);
        let mut kids: Vec<&battleground_hcclient::TerminalInfo> = self.records.values().filter(|t| shown.contains(&t.addr) && !before.contains(&t.addr)).collect();
        kids.sort_by_key(|t| t.created_ms);
        let local_core = self.hc.as_ref().and_then(|c| c.core()).map(|c| c.id);
        for t in kids {
            let r = match &self.state {
                Some(s) => s.node_of(&t.addr),
                None => local_core.clone().filter(|_| t.addr.machine.is_local()).map(|c| st::NodeRef::terminal(c, t.addr.id.clone())),
            };
            if let Some(r) = r {
                canvas.unplaced.push(unplaced_terminal(r, t.addr.clone()));
            }
        }
    }

    pub(super) fn sync_canvas(&mut self, canvas: &Canvas, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.sync_regions(canvas, now);

        // Which project each region is in (`None`: the Inbox).
        let project_of: HashMap<RegionKey, Option<RegionKey>> = canvas.regions.iter().map(|r| (r.key.clone(), canvas.project_of(&r.key))).collect();
        let mut seen: HashSet<Key> = HashSet::new();
        // New nodes by id (removals below shift indices), with their layout.
        let mut fresh: Vec<(usize, Option<st::Layout>)> = Vec::new();
        for nv in canvas.regions.iter().flat_map(|r| r.nodes.iter()).chain(canvas.unplaced.iter()) {
            if let NodeWhat::Terminal(a) = &nv.what
                && self.killed.contains(a)
            {
                continue;
            }
            // A source that is off: its widgets aren't drawn (fleet.rs).
            if self.fleet_hides(&nv.what) {
                continue;
            }
            let key = Key::Node(nv.r.clone());
            seen.insert(key.clone());
            let project = nv.region.as_ref().and_then(|k| project_of.get(k).cloned().flatten());
            if let Some(ni) = self.sync_node(key, nv, project, now) {
                let terminal = matches!(nv.what, NodeWhat::Terminal(_));
                fresh.push((self.nodes[ni].id, terminal.then(|| nv.layout.clone())));
            }
        }
        for cv in &canvas.pinned {
            let key = Key::Pinned(cv.card.clone());
            seen.insert(key.clone());
            self.sync_pinned(key, cv, now);
        }
        // Source nodes come and go with their source (`sync_fleet`).
        let gone: Vec<usize> = self.nodes.iter().filter(|n| n.key.as_ref().is_some_and(|k| !seen.contains(k) && !super::fleet::is_source_key(k))).map(|n| n.id).collect();
        for id in gone {
            self.remove_node(id);
        }
        self.first_layouts(&fresh);
        let fresh: Vec<usize> = fresh.iter().filter_map(|(id, _)| self.node_index(*id)).collect();
        self.place_auto(&fresh);
        self.link_pins();
        self.inherit_projects();
        self.label_projects(cx);
        self.try_focus_new();
        self.attach_missing(cx);
        self.fleet_placed_from(canvas);
        self.sync_fleet();
        self.start_pending_edit(cx);
        self.fit_regions();
        cx.notify();
    }

    fn sync_regions(&mut self, canvas: &Canvas, now: Instant) {
        // Each split's indices into its `regions` are kept by key across the rebuild.
        let first = self.on_pane(false, |v| v.region_keys());
        let second = self.on_pane(true, |v| v.region_keys());
        self.sync_projects(canvas);
        if let Some(keys) = first {
            self.on_pane(false, |v| v.rebuild_regions(canvas, now, keys));
        }
        if let Some(keys) = second {
            self.on_pane(true, |v| v.rebuild_regions(canvas, now, keys));
        }
    }

    /// The view's own split's selected, dragged and gliding workspaces, by key.
    fn region_keys(&self) -> RegionKeys {
        let key_at = |k: usize| self.regions.get(k).map(|r| r.key.clone());
        // The drag is the split with the keyboard's.
        let dragging = match &self.drag {
            Some(Drag::Region { index, .. } | Drag::RegionResize { index }) if self.has_keyboard() => key_at(*index),
            _ => None,
        };
        RegionKeys {
            selected: self.selected_regions.iter().filter_map(|&k| key_at(k)).collect(),
            dragging,
            gliding: self.glides.iter().enumerate().filter_map(|(g, gl)| gl.region().map(|k| (g, key_at(k)))).collect(),
        }
    }

    /// The view's own split's workspaces from the canvas, its indices re-keyed.
    fn rebuild_regions(&mut self, canvas: &Canvas, now: Instant, keys: RegionKeys) {
        let RegionKeys { selected, dragging, gliding } = keys;
        let moving = |k: &RegionKey| dragging.as_ref() == Some(k) || gliding.iter().any(|(_, g)| g.as_ref() == Some(k));
        self.regions = regions_of(canvas, self.project.as_ref(), &self.regions, moving, now);
        let index_of = |k: &RegionKey| self.regions.iter().position(|r| &r.key == k);
        self.selected_regions = selected.iter().filter_map(index_of).collect();
        if dragging.is_some() {
            match (&mut self.drag, dragging.as_ref().and_then(index_of)) {
                (Some(Drag::Region { index, .. } | Drag::RegionResize { index }), Some(k)) => *index = k,
                (Some(Drag::Region { .. } | Drag::RegionResize { .. }), None) => self.drag = None,
                _ => {}
            }
        }
        for (g, k) in gliding {
            match k.as_ref().and_then(index_of) {
                Some(k) => self.glides[g].set_region(k),
                None => self.glides[g].set_region(usize::MAX),
            }
        }
        self.glides.retain(|g| g.region() != Some(usize::MAX));
    }

    /// Nodes being moved by the user right now.
    fn moving(&self) -> HashSet<usize> {
        let mut out: HashSet<usize> = HashSet::new();
        match &self.drag {
            Some(Drag::Node { index, followers, .. }) => {
                out.extend(self.nodes.get(*index).map(|n| n.id));
                out.extend(followers.iter().map(|f| f.0));
            }
            Some(Drag::Resize { index, .. }) => out.extend(self.nodes.get(*index).map(|n| n.id)),
            Some(Drag::Group { nodes, .. } | Drag::Region { nodes, .. }) => out.extend(nodes.iter().copied()),
            _ => {}
        }
        out.extend(self.glides.iter().flat_map(|g| g.node_ids()));
        // And what glides in the other split.
        out.extend(self.split.iter().flat_map(|s| s.other.glides.iter().flat_map(|g| g.node_ids())));
        out
    }

    /// One node from its entry. Returns its index when it is new.
    fn sync_node(&mut self, key: Key, nv: &NodeView, project: Option<RegionKey>, now: Instant) -> Option<usize> {
        let key_for_lane = key.clone();
        let moving = self.moving();
        let existing = self.node_by_key(&key).and_then(|id| self.node_index(id));
        let is_new = existing.is_none();
        let ni = match existing {
            Some(i) => i,
            None => {
                let id = self.next_id;
                self.next_id += 1;
                let mut n = Node::new(
                    id,
                    String::new(),
                    NodeKind::Placeholder { text: String::new() },
                    point(0., 0.),
                    size(PLACEHOLDER_SIZE.0, PLACEHOLDER_SIZE.1),
                    crate::theme::Tone::TextFaint,
                );
                n.key = Some(key.clone());
                self.nodes.push(n);
                self.node_keys.insert(key, id);
                self.nodes.len() - 1
            }
        };
        // Held while its write is out (the lane may be queued behind a slow machine).
        let writing = matches!(&key_for_lane, Key::Node(r) if self.writes.busy(&writes::node_lane(r)));
        let held = !is_new && (self.nodes[ni].held(now) || moving.contains(&self.nodes[ni].id) || writing);
        let grid = nv.layout.cols.zip(nv.layout.rows);
        match &nv.what {
            NodeWhat::Terminal(a) => {
                let label = self.machine_label(&a.machine);
                let rec = self.records.get(a).cloned();
                let n = &mut self.nodes[ni];
                n.addr = Some(a.clone());
                n.accent = crate::theme::Tone::Ok;
                n.badge = Some(match &rec {
                    Some(t) if !t.is_live() => format!("{label} · {}", st::attention::exit_text(t)),
                    _ => label,
                });
                // Its own text size, before anything is sized from its grid.
                let font = nv.layout.font.map(|f| f as f32);
                n.saved.font = font;
                let font_changed = !is_new && !held && n.font != font;
                if is_new || !held {
                    n.font = font;
                }
                if !matches!(n.kind, NodeKind::Terminal { .. }) {
                    n.title = rec
                        .as_ref()
                        .map(|t| t.argv.first().map(|p| p.rsplit('/').next().unwrap_or(p).to_string()).unwrap_or_default())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "terminal".into());
                    let text = match &rec {
                        Some(t) if !t.is_live() => format!("{} · ⌘W removes it", st::attention::exit_text(t)),
                        _ => match self.down_word(a) {
                            Some(w) => format!("{} · {w}", self.machine_label(&a.machine)),
                            None => "attaching…".into(),
                        },
                    };
                    let g = grid.unwrap_or(hosts::DEFAULT_GRID);
                    let sz = self.grid_node_size(ni, g.0, g.1);
                    let n = &mut self.nodes[ni];
                    n.kind = NodeKind::Placeholder { text };
                    if is_new || !held {
                        n.size = sz;
                    }
                } else if !held
                    && let Some(g) = grid
                    && (self.nodes[ni].saved.grid != Some(g) || font_changed)
                    && self.maximized.as_ref().is_none_or(|m| m.node != self.nodes[ni].id)
                    && let NodeKind::Terminal { session } = self.nodes[ni].kind
                {
                    // Sized elsewhere (another computer): follow, text size too.
                    let (cw, ch) = self.cell_of(ni);
                    self.terminals[session].resize_cells(g.0, g.1, cw, ch);
                    let (c, r) = self.terminals[session].grid_size();
                    self.nodes[ni].size = self.grid_node_size(ni, c, r);
                }
            }
            NodeWhat::Card(c) => {
                let data = self.card_data.get(&c.machine).and_then(|cs| cs.iter().find(|x| x.card == *c)).map(|x| x.data.clone());
                let author = data.as_ref().and_then(|d| d.author.clone()).map(|t| self.addr_name(&Addr::on(c.machine.clone(), t)));
                let n = &mut self.nodes[ni];
                n.card = Some(c.clone());
                n.badge = author;
                if let Some(d) = &data {
                    card_from_data(n, d, held);
                } else if is_new {
                    n.title = "card".into();
                    n.kind = NodeKind::Card { todo: false, body: String::new() };
                    n.size = size(CARD_SIZE.0, CARD_SIZE.1);
                    n.accent = crate::theme::card_tone("yellow");
                }
            }
            NodeWhat::Source { source, path } => self.sync_source_entry(ni, source, path, nv.label.as_deref(), is_new, held),
            NodeWhat::Placeholder(why) => {
                let m = nv.region.as_ref().map(|r| r.machine.clone()).unwrap_or_default();
                let n = &mut self.nodes[ni];
                n.title = nv.label.as_deref().map(remote::clean).filter(|l| !l.is_empty()).unwrap_or_else(|| nv.r.key());
                n.kind = NodeKind::Placeholder { text: format!("Can't be shown here: {}", why_words(why, &m)) };
                n.accent = crate::theme::Tone::TextFaint;
                if is_new {
                    n.size = size(PLACEHOLDER_SIZE.0, PLACEHOLDER_SIZE.1);
                }
            }
        }
        let terminal = matches!(nv.what, NodeWhat::Terminal(_));
        let n = &mut self.nodes[ni];
        n.region = nv.region.clone();
        n.saved.pos = nv.pos.map(to_point);
        if terminal {
            n.saved.grid = grid;
            n.saved.minimized = nv.layout.min.unwrap_or(false);
            n.saved.minimize_workers = nv.layout.min_workers.unwrap_or(false);
            n.saved.lock_workers = nv.layout.lock_workers.unwrap_or(false);
        }
        if is_new || !held {
            n.project = project;
        }
        if held {
            return None;
        }
        n.hold_until = None;
        match nv.pos {
            Some(p) => {
                n.pos = to_point(p);
                n.auto = false;
            }
            None if !n.auto || is_new => n.auto = true,
            None => {}
        }
        if terminal && !is_new {
            // Absent flags keep what the node has (the first-layout defaults).
            n.minimized = nv.layout.min.unwrap_or(n.minimized);
            n.minimize_workers = nv.layout.min_workers.unwrap_or(n.minimize_workers);
            n.lock_workers = nv.layout.lock_workers.unwrap_or(n.lock_workers);
        }
        if let Some(Point { x, y }) = self.addr_of(ni).and_then(|a| self.pending_pos.remove(&a)) {
            let n = &mut self.nodes[ni];
            if n.auto {
                n.pos = point(x, y);
                n.auto = false;
                n.hold_until = Some(now + HOLD);
            }
        }
        is_new.then_some(ni)
    }

    fn addr_of(&self, ni: usize) -> Option<Addr> {
        self.nodes[ni].addr.clone()
    }

    /// New terminals laid out for the first time, parents before their
    /// workers (a worker starts minimized if its parent minimizes its
    /// workers, whichever order the documents list them in).
    fn first_layouts(&mut self, fresh: &[(usize, Option<st::Layout>)]) {
        let mut todo: Vec<(usize, &st::Layout)> = fresh.iter().filter_map(|(id, l)| Some((*id, l.as_ref()?))).collect();
        while !todo.is_empty() {
            let pending: HashSet<usize> = todo.iter().map(|t| t.0).collect();
            let parent_pending =
                |v: &Self, id: usize| v.node_index(id).and_then(|ni| v.parent_of(&v.nodes[ni])).and_then(|p| v.terminal_node(&p)).is_some_and(|p| p != id && pending.contains(&p));
            let ready = todo.iter().position(|t| !parent_pending(self, t.0)).unwrap_or(0);
            let (id, l) = todo.remove(ready);
            if let Some(ni) = self.node_index(id) {
                self.first_layout(ni, l);
            }
        }
    }

    /// A node laid out for the first time: absent flags get the defaults
    /// (start minimized if its parent minimizes its workers; orchestrators
    /// carry their workers).
    fn first_layout(&mut self, ni: usize, l: &st::Layout) {
        let orchestrator = self.role_of(&self.nodes[ni]).as_deref() == Some("orchestrator");
        let parent_min = self.parent_of(&self.nodes[ni]).and_then(|p| self.terminal_node(&p)).and_then(|id| self.node_index(id)).is_some_and(|pi| self.nodes[pi].minimize_workers);
        let n = &mut self.nodes[ni];
        n.minimized = l.min.unwrap_or(parent_min);
        n.minimize_workers = l.min_workers.unwrap_or(false);
        n.lock_workers = l.lock_workers.unwrap_or(orchestrator);
    }

    fn sync_pinned(&mut self, key: Key, cv: &st::CardView, now: Instant) {
        let moving = self.moving();
        let ni = match self.node_by_key(&key).and_then(|id| self.node_index(id)) {
            Some(i) => i,
            None => {
                let id = self.next_id;
                self.next_id += 1;
                let mut n = Node::new(
                    id,
                    String::new(),
                    NodeKind::Card { body: String::new(), todo: false },
                    point(0., 0.),
                    size(CARD_SIZE.0, CARD_SIZE.1),
                    crate::theme::Tone::CardYellow,
                );
                n.key = Some(key.clone());
                self.nodes.push(n);
                self.node_keys.insert(key, id);
                self.nodes.len() - 1
            }
        };
        let d = &cv.data;
        let author = d.author.clone().map(|t| self.addr_name(&Addr::on(cv.card.machine.clone(), t)));
        let anchor = cv.pinned_to.as_ref().and_then(|a| self.terminal_node(a)).unwrap_or(usize::MAX);
        let held = self.nodes[ni].held(now) || moving.contains(&self.nodes[ni].id);
        let n = &mut self.nodes[ni];
        n.card = Some(cv.card.clone());
        n.badge = author;
        card_from_data(n, d, held);
        let offset = d.pin.as_ref().map(|p| point(p.dx as f32, p.dy as f32)).unwrap_or(point(0., 0.));
        n.saved.pin_offset = Some(offset);
        if held {
            if let Some(p) = &mut n.pin {
                p.anchor = anchor;
            }
            return;
        }
        n.hold_until = None;
        n.pin = Some(Pin { anchor, offset });
    }

    /// Pins whose anchor wasn't on the canvas yet.
    fn link_pins(&mut self) {
        let fix: Vec<(usize, usize)> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.pin.is_some_and(|p| p.anchor == usize::MAX || self.node_index(p.anchor).is_none()))
            .filter_map(|(i, n)| {
                let Some(Key::Pinned(c)) = &n.key else { return None };
                let cv = self.card_data.get(&c.machine)?.iter().find(|x| x.card == *c)?;
                let a = Addr::on(c.machine.clone(), cv.data.pin.as_ref()?.t.clone());
                Some((i, self.terminal_node(&a)?))
            })
            .collect();
        for (i, anchor) in fix {
            if let Some(p) = &mut self.nodes[i].pin {
                p.anchor = anchor;
            }
        }
    }

    /// Positions for nodes placed automatically: a child to the right of
    /// its parent, below its siblings; else inside its region; else in a
    /// column outside every region.
    fn place_auto(&mut self, fresh: &[usize]) {
        let todo: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].auto && (fresh.contains(&i) || self.nodes[i].pos == self.nodes[i].auto_at)).collect();
        // Parents first, so children find them placed.
        let mut placed: HashSet<usize> = (0..self.nodes.len()).filter(|i| !todo.contains(i)).collect();
        for _ in 0..todo.len().max(1) {
            let mut progress = false;
            for &i in &todo {
                if placed.contains(&i) {
                    continue;
                }
                let parent = self.parent_of(&self.nodes[i]).and_then(|p| self.terminal_node(&p)).and_then(|id| self.node_index(id));
                if parent.is_some_and(|p| !placed.contains(&p) && todo.contains(&p)) {
                    continue;
                }
                let at = self.auto_pos(i, parent, &placed);
                let n = &mut self.nodes[i];
                n.pos = at;
                n.auto_at = at;
                placed.insert(i);
                progress = true;
            }
            if !progress {
                break;
            }
        }
        for &i in &todo {
            if !placed.contains(&i) {
                let at = self.auto_pos(i, None, &placed);
                self.nodes[i].pos = at;
                self.nodes[i].auto_at = at;
                placed.insert(i);
            }
        }
    }

    fn auto_pos(&self, i: usize, parent: Option<usize>, placed: &HashSet<usize>) -> Point<f32> {
        let me = &self.nodes[i];
        if let Some(pi) = parent {
            let p = &self.nodes[pi];
            let pa = p.addr.clone();
            let y = self
                .nodes
                .iter()
                .enumerate()
                .filter(|(k, n)| *k != i && placed.contains(k) && n.addr.is_some() && pa.is_some() && self.parent_of(n) == pa)
                .map(|(_, n)| n.pos.y + n.shown_size().height + 40.)
                .fold(p.pos.y, f32::max);
            return point(p.pos.x + p.size.width + 80., y);
        }
        let region = me.region.as_ref().filter(|r| !r.is_home()).and_then(|k| self.regions.iter().find(|r| &r.key == k));
        let start = match region {
            Some(r) => point(r.pos.x + 40., r.pos.y + 60.),
            None => point(UNPLACED_AT.0, UNPLACED_AT.1),
        };
        // In rows, to the right of the ones placed automatically already
        // (their workers included); a row starts at a parentless one.
        let peers: Vec<&Node> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(k, n)| *k != i && placed.contains(k) && n.auto && n.region == me.region && n.project == me.project && n.pin.is_none())
            .map(|(_, n)| n)
            .collect();
        let heads = peers.iter().filter(|n| self.parent_of(n).and_then(|p| self.terminal_node(&p)).is_none());
        let Some(row_y) = heads.map(|n| n.pos.y).reduce(f32::max) else { return start };
        let right = peers.iter().filter(|n| n.pos.y >= row_y).map(|n| n.pos.x + n.shown_size().width).fold(start.x, f32::max);
        if right + 40. + me.size.width <= start.x + AUTO_ROW_W {
            point(right + 40., row_y)
        } else {
            let bottom = peers.iter().map(|n| n.pos.y + n.shown_size().height).fold(row_y, f32::max);
            point(start.x, bottom + 40.)
        }
    }

    /// Attach every terminal shown that isn't attached yet.
    fn attach_missing(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let want: Vec<Addr> = self
            .nodes
            .iter()
            .filter_map(|n| n.addr.clone())
            .filter(|a| !self.links.contains_key(a) && !self.attaching.contains(a))
            .filter(|a| self.records.get(a).is_some_and(|t| t.is_live()))
            .filter(|a| self.down_word(a).is_none())
            .filter(|a| self.attach_failed.get(a).is_none_or(|t| now.duration_since(*t) > Duration::from_secs(5)))
            .collect();
        for a in want {
            self.attach(a, cx);
        }
    }

    // ----- writing back -----

    /// Keep nodes where they are for a moment (they moved with a region).
    pub(super) fn hold_nodes(&mut self, ids: &[usize]) {
        let until = Instant::now() + HOLD;
        for &id in ids {
            if let Some(i) = self.node_index(id) {
                self.nodes[i].hold_until = Some(until);
            }
        }
    }

    /// A write was refused: let the documents put everything back.
    pub(super) fn release_holds(&mut self) {
        for n in &mut self.nodes {
            n.hold_until = None;
        }
        for r in &mut self.regions {
            r.hold_until = None;
        }
        self.canvas_dirty = true;
    }

    /// What [`Self::save_layout`] writes for node `ni` (its document key
    /// `key`): each thing where the canvas differs from the documents.
    /// Pure: it reads the view and changes nothing, so the headless tests
    /// ask it too (`Harness::unsaved`).
    pub(super) fn layout_write(&self, ni: usize, key: &Key) -> LayoutWrite {
        let n = &self.nodes[ni];
        let mut w = LayoutWrite::default();
        match key {
            Key::Node(_) => {
                w.moved = if n.auto { n.pos != n.auto_at } else { n.saved.pos != Some(n.pos) };
                match (&n.card, n.addr.is_some()) {
                    (Some(c), _) => {
                        let ch = card_changes(n);
                        if !ch.is_empty() {
                            w.card = Some((c.clone(), ch));
                        }
                    }
                    (None, true) => {
                        if n.minimized != n.saved.minimized {
                            w.layout.push(LayoutChange::Min(n.minimized));
                        }
                        if n.minimize_workers != n.saved.minimize_workers {
                            w.layout.push(LayoutChange::MinWorkers(n.minimize_workers));
                        }
                        if n.lock_workers != n.saved.lock_workers {
                            w.layout.push(LayoutChange::LockWorkers(n.lock_workers));
                        }
                        if n.font != n.saved.font {
                            w.layout.push(LayoutChange::Font(n.font.map(f64::from)));
                        }
                        if let NodeKind::Terminal { session } = n.kind
                            && self.maximized.as_ref().is_none_or(|m| m.node != n.id)
                        {
                            let (cols, rows) = self.terminals[session].grid_size();
                            if n.saved.grid != Some((cols, rows)) {
                                w.layout.push(LayoutChange::Size { cols, rows });
                            }
                        }
                    }
                    _ => {}
                }
            }
            Key::Pinned(c) => {
                let mut ch = Vec::new();
                if let Some(p) = n.pin
                    && let Some(ai) = self.node_index(p.anchor)
                {
                    let a = self.nodes[ai].pos;
                    let offset = point(n.pos.x - a.x, n.pos.y - a.y);
                    if n.saved.pin_offset != Some(offset) {
                        ch.push(CardChange::PinOffset { dx: offset.x as f64, dy: offset.y as f64 });
                    }
                    w.pin = Some(Pin { anchor: p.anchor, offset });
                }
                ch.extend(card_changes(n));
                if !ch.is_empty() {
                    w.card = Some((c.clone(), ch));
                }
            }
        }
        w
    }

    /// Save what the user changed about a node: where it is (a drop into
    /// the region under it, else its machine's `home`), its size, and its
    /// flags. Only what differs from the documents is written, as one
    /// write on the node's lane: a move first, then the layout, so the
    /// layout lands where the node now is.
    pub(super) fn save_layout(&mut self, ni: usize) {
        if self.fleet_save(ni) {
            return;
        }
        let Some(key) = self.nodes[ni].key.clone() else { return };
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if let Some((c, ch)) = self.layout_write(ni, &key).card {
                self.unsent.push(writes::Unsent::Cards(ch.into_iter().map(|x| (c.clone(), Some(x))).collect()));
            }
            self.status = STILL_READING.into();
            return;
        };
        let id = self.nodes[ni].id;
        let tx = self.write_errors.clone();
        let LayoutWrite { moved, layout, card: card_ch, pin } = self.layout_write(ni, &key);
        if let Some(p) = pin {
            self.nodes[ni].pin = Some(p);
        }
        let mut lanes = Vec::new();
        let mut mv: Option<(RegionKey, (f64, f64))> = None;
        if let Key::Node(r) = &key {
            lanes.push(writes::node_lane(r));
            if moved {
                let (target, at, name) = self.drop_target_of(ni, &s.canvas());
                if let Some(name) = name.filter(|_| self.nodes[ni].region.as_ref() != Some(&target)) {
                    self.status = format!("→ {name}");
                }
                lanes.push(writes::region_lane(&target));
                lanes.push(writes::FLUSH_LANE.to_string());
                mv = Some((target, at));
            }
        }
        if let Some((c, _)) = &card_ch {
            lanes.push(writes::card_lane(c));
        }
        // Its size (if the user gave it one) is in this write.
        self.nodes[ni].user_sized = false;
        if mv.is_none() && layout.is_empty() && card_ch.is_none() {
            return;
        }
        self.nodes[ni].hold_until = Some(Instant::now() + HOLD);
        let node = match &key {
            Key::Node(r) => Some(r.clone()),
            Key::Pinned(_) => None,
        };
        let queues = node.as_ref().filter(|_| mv.is_some() || !layout.is_empty()).map(writes::node_lane);
        let (what, flush_what) = match (&self.nodes[ni].addr, &self.nodes[ni].card) {
            (Some(a), _) => (format!("the {} of {a}", if mv.is_some() { "move" } else { "layout" }), format!("the layout of {a}")),
            (None, Some(_)) => ("a card's place".to_string(), "a card's place".to_string()),
            _ => ("a node's place".to_string(), "a node's place".to_string()),
        };
        self.write_thread("bg-layout", what, &lanes, async move {
            if let (Some(r), Some((target, at))) = (&node, mv)
                && let Err(e) = move_to(&s, r, &target, at).await
            {
                let _ = tx.send((Some(id), format!("Not moved: {}", remote::clean(&e.to_string())))).await;
            }
            // After the move (or its refusal): written where the node is shown then.
            if let Some(r) = &node {
                for c in layout {
                    s.set_layout(r, c);
                }
            }
            if let Some((c, ch)) = card_ch {
                for c2 in ch {
                    if let Err(e) = s.update_card(&c, c2).await {
                        let _ = tx.send((Some(id), format!("Card not saved: {}", remote::clean(&e.to_string())))).await;
                        break;
                    }
                }
            }
        });
        if let Some(lane) = queues {
            self.flush_layout_soon(flush_what, vec![lane]);
        }
    }

    /// Where a node dropped where it is now goes: the topmost region under
    /// its center, else its machine's `home`; the point; the region's name.
    pub(super) fn drop_target_of(&self, ni: usize, canvas: &Canvas) -> (RegionKey, (f64, f64), Option<String>) {
        let n = &self.nodes[ni];
        let sz = n.shown_size();
        let center = (n.pos.x as f64 + sz.width as f64 / 2., n.pos.y as f64 + sz.height as f64 / 2.);
        let machine = n
            .addr
            .as_ref()
            .map(|a| a.machine.clone())
            .or_else(|| n.card.as_ref().map(|c| c.machine.clone()))
            .or_else(|| n.region.as_ref().map(|r| r.machine.clone()))
            .unwrap_or_default();
        let target = canvas.drop_target_in(center.0, center.1, self.project.as_ref()).unwrap_or_else(|| RegionKey::home(machine));
        let name = self.regions.iter().find(|g| g.key == target).map(|g| g.label.clone());
        (target, (n.pos.x as f64, n.pos.y as f64), name)
    }

    /// Save a region's rect (moved or resized): its members move with it.
    pub(super) fn save_region(&mut self, k: usize) {
        self.write_region_rect(k, false);
    }

    /// Save a region's rect, its members staying where they are on the
    /// canvas (it grew around them, `fit_region`).
    pub(super) fn save_region_frame(&mut self, k: usize) {
        self.write_region_rect(k, true);
    }

    fn write_region_rect(&mut self, k: usize, keep_members: bool) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if let Some(r) = self.regions.get(k).filter(|r| r.editable()) {
                let rect = (r.pos.x as f64, r.pos.y as f64, r.size.width as f64, r.size.height as f64);
                self.unsent.push(writes::Unsent::Region { key: r.key.clone(), keep_members, rect });
            }
            self.status = STILL_READING.into();
            return;
        };
        let Some(r) = self.regions.get_mut(k) else { return };
        if !r.editable() {
            return;
        }
        r.hold_until = Some(Instant::now() + HOLD);
        let key = r.key.clone();
        let (x, y, w, h) = (r.pos.x as f64, r.pos.y as f64, r.size.width as f64, r.size.height as f64);
        let ch = if keep_members { RegionChange::Frame { x, y, w, h } } else { RegionChange::Rect { x, y, w, h } };
        let tx = self.write_errors.clone();
        self.write_thread("bg-region-write", "a workspace's place".into(), &[writes::region_lane(&key)], async move {
            if let Err(e) = s.update_region(&key, ch).await {
                let _ = tx.send((None, format!("Workspace not saved: {}", remote::clean(&e.to_string())))).await;
            }
        });
    }

    /// A refused write: say so, and put things back as the documents have them.
    pub(super) fn on_write_error(&mut self, node: Option<usize>, line: String) {
        #[cfg(feature = "screenshot")]
        eprintln!("write refused: {line}");
        self.status = line;
        self.stop_quitting();
        match node.and_then(|id| self.node_index(id)) {
            Some(i) => {
                self.nodes[i].hold_until = None;
                // A widget's: what was written to it (its frame, filter,
                // pins) is no longer shown over the documents.
                if let Some(w) = self.widget_of_node(self.nodes[i].id).map(|w| w.addr.clone()) {
                    self.fleet.cfg_pending.remove(&battleground_state::NodeRef::source(w.source.as_str(), w.path.as_str()));
                    for n in self.nodes.iter_mut().filter(|n| n.in_widget.as_ref() == Some(&w)) {
                        n.hold_until = None;
                    }
                }
            }
            None => {
                self.release_holds();
                self.fleet.cfg_pending.clear();
            }
        }
        self.canvas_dirty = true;
    }
}

/// Words for a change made before the documents are read.
pub const STILL_READING: &str = "Still reading the canvas: that change isn't saved";

/// Move a node into `target` at `at`, unless it is shown there already
/// (then only its spot changes). Decided when the write runs, after the
/// writes before it on the node's lane.
pub(super) async fn move_to(s: &st::State, r: &st::NodeRef, target: &RegionKey, at: (f64, f64)) -> Result<(), st::Error> {
    let shown = s.canvas().node(r).map(|v| v.region.clone());
    let same = match &shown {
        Some(Some(g)) => g == target,
        _ => target.is_home(),
    };
    if same {
        s.set_layout(r, LayoutChange::Pos { x: at.0, y: at.1 });
        return Ok(());
    }
    // Queued layout goes into the source first, so the move carries it.
    let _ = s.flush().await;
    s.place(r, target, Some(at)).await
}

/// A split's workspace indices as keys, while its workspaces are rebuilt.
struct RegionKeys {
    selected: Vec<RegionKey>,
    dragging: Option<RegionKey>,
    gliding: Vec<(usize, Option<RegionKey>)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finding 3's note in the 2026-12-31 scan: `killed` only grew. An
    /// entry stays while the state lists the terminal (the close's cleanup
    /// is still arriving) and goes once it does not.
    #[test]
    fn a_closed_terminal_is_forgotten_once_the_state_drops_it() {
        let a = |t: &str| Addr::local(t);
        let mut killed: HashSet<Addr> = HashSet::new();
        for k in 0..100 {
            let t = format!("t{k}");
            killed.insert(a(&t));
            // Still listed right after the close: kept off the canvas.
            forget_killed(&mut killed, &HashSet::from([a(&t), a("other")]), &Canvas::default());
            assert!(killed.contains(&a(&t)));
            // The state drops it: forgotten.
            forget_killed(&mut killed, &HashSet::from([a("other")]), &Canvas::default());
        }
        assert!(killed.is_empty());
    }

    /// #48's review: the state drops a closed terminal's record before the
    /// close's cleanup removes its region entries, and that write can fail.
    /// While a region still places it, it stays in `killed` (else it comes
    /// back as "attaching…"); once the entry goes, it is forgotten.
    #[test]
    fn a_closed_terminal_still_placed_in_a_region_stays_killed() {
        let a = Addr::local("t1");
        let mut killed = HashSet::from([a.clone()]);
        let node = NodeView { region: Some(st::RegionKey::new(Machine::Local, "r1")), ..unplaced_terminal(st::NodeRef::terminal("core", "t1"), a.clone()) };
        let region = st::RegionView {
            key: st::RegionKey::new(Machine::Local, "r1"),
            home: false,
            name: "work".into(),
            color: None,
            rect: st::doc::Rect { x: 0.0, y: 0.0, w: 1000.0, h: 640.0 },
            meta: Default::default(),
            access: st::Access::Dimmed(Why::Unreachable { silent: false }),
            ms: 0,
            created_by: None,
            nodes: vec![node],
        };
        let placed = Canvas { regions: vec![region], ..Default::default() };
        // No record any more, but the region's entry is still there.
        forget_killed(&mut killed, &HashSet::new(), &placed);
        assert!(killed.contains(&a), "kept off the canvas while a region places it");
        // The cleanup landed: forgotten.
        forget_killed(&mut killed, &HashSet::new(), &Canvas::default());
        assert!(killed.is_empty());
    }
}

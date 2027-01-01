//! Source widgets: a source's things drawn in a frame on a canvas
//! (`docs/design/sources.md`, Widgets).
//!
//! - **A widget is an entry** `s/<source>/widget/<id>` in a region document
//!   on this computer's core (the older `s/<source>/fleet` is one too). So a
//!   source can have widgets on any number of canvases, several on one, and
//!   each moves like any node (drag its header, ⋯ → Move to project).
//! - **The entry keeps its frame and filter** (`w`, `h`, `filter`). The
//!   frame's width is the user's (drag the corner); what is inside is laid
//!   out again to fit it, and the height never goes below what that needs.
//! - **The filter** (`wfilter.rs`) picks what the widget shows: agents by
//!   name, host and state; decisions by title, urgency and who filed them;
//!   deploy targets by name, environment, owner, state and observation,
//!   and with `kind:` which deployments show beside them.
//! - **A source with no widget** has one anyway, on the Inbox (not saved
//!   until it is moved, resized or filtered), so turning a source on shows
//!   something.
//! - **The widget's node is its whole frame.** It is grabbed, ⇧-clicked,
//!   lassoed and wanded by its header strip, as a workspace is by its
//!   label; its corner resizes it (`Drag::Resize`); its body is canvas
//!   ([`part_at`]). Arrange, selection bounds and workspace fitting read
//!   the node's size, which is the frame.
//! - Items in a widget are nodes of their own (one per widget they are in),
//!   placed from the widget's corner each frame, so they follow a drag. An
//!   agent dragged out of a fleet widget is placed on its own (its own
//!   entry, as before); other items go back to their slot.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use battleground_hcclient::Machine;
use battleground_source::viz::{AgentViz, Class, FleetViz, Kpis, State};
use battleground_source::{Deployment, Model, NodeAddr, Target};
use battleground_state::{Canvas, LayoutChange, NodeRef, NodeWhat, RegionKey};
use gpui::{AnyElement, Context, Point, Size, div, point, prelude::*, px, rgb, size};

use super::fleet::{CLABEL, CLUSTER_GAP, CPAD, FLEET_PATH, KPI_H, LABEL_H, PAD, UX, UY};
use super::wfilter::Filter;
use super::{CanvasView, Key, Node, NodeKind, deploys, desk, writes};
use crate::camera::CameraFlight;
use crate::theme::Tone;

/// The corner that resizes a widget, in world units.
pub const CORNER: f32 = 30.;
/// A widget is never narrower than this.
pub const MIN_W: f32 = 450.;
/// Nor shorter than its strip and this much of a body (what the corner
/// can ask for; the contents may need more).
pub const MIN_BODY: f32 = 60.;

/// Which part of a widget's frame a point is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The header strip: grab, ⇧-click, lasso and wand it, as a
    /// workspace's label.
    Strip,
    /// The resize corner (bottom right).
    Corner,
    /// Canvas: a click there pans, starts the wand or a lasso, as on empty
    /// canvas; what is in it is hit on its own.
    Body,
    Outside,
}

/// Where `local` (world units from the frame's corner) falls in a frame of
/// `frame`. The strip wins over the corner in a frame too short for both
/// (the corner can't make one that short).
pub fn part_at(local: Point<f32>, frame: Size<f32>) -> Part {
    if local.x < 0. || local.y < 0. || local.x > frame.width || local.y > frame.height {
        Part::Outside
    } else if local.y <= LABEL_H {
        Part::Strip
    } else if local.x >= frame.width - CORNER && local.y >= frame.height - CORNER {
        Part::Corner
    } else {
        Part::Body
    }
}

/// The part of a frame that selects it (lasso, wand): its strip.
pub fn strip(frame: Size<f32>) -> Size<f32> {
    size(frame.width, LABEL_H.min(frame.height))
}

/// What the corner asks for when it is dragged to `corner` (world units
/// from the frame's corner): never narrower than [`MIN_W`], never shorter
/// than the strip and [`MIN_BODY`].
pub fn asked_size(corner: Point<f32>) -> Size<f32> {
    size(corner.x.max(MIN_W), corner.y.max(LABEL_H + MIN_BODY))
}

/// Space between widgets stacked on the Inbox.
const STACK_GAP: f32 = 80.;

/// What a source's widget shows, from the topic it joins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WKind {
    Fleet,
    Desk,
    Deploys,
}

impl WKind {
    pub fn of_topic(topic: &str) -> Option<WKind> {
        match topic {
            "fleet" => Some(WKind::Fleet),
            "queue" => Some(WKind::Desk),
            "deploys" => Some(WKind::Deploys),
            _ => None,
        }
    }

    /// Its name in titles and in `wfilter::keys`.
    pub fn word(self) -> &'static str {
        match self {
            WKind::Fleet => "fleet",
            WKind::Desk => "desk",
            WKind::Deploys => "deploys",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            WKind::Fleet => "fleet",
            WKind::Desk => "decisions",
            WKind::Deploys => "deploys",
        }
    }
}

/// A widget path: `fleet` (the first, older key) or `widget/<id>`.
pub fn is_widget_path(path: &str) -> bool {
    path == FLEET_PATH || path.starts_with("widget/")
}

/// A saved widget's frame and filter, as its entry says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetCfg {
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub filter: String,
}

/// A cluster of agents in a fleet widget: its label, counts and members.
#[derive(Clone, Debug)]
pub struct ClusterSpec {
    pub label: String,
    pub live: usize,
    pub needs: usize,
    pub agents: Vec<NodeAddr>,
}

/// A widget drawn now (recomputed by [`CanvasView::layout_widgets`]).
#[derive(Clone, Debug)]
pub struct Inst {
    pub addr: NodeAddr,
    pub kind: WKind,
    /// Its node, whose size is the whole frame (`widget_rect`).
    pub node: usize,
    pub filter: String,
    /// It has an entry (else: the source's stand-in on the Inbox).
    pub saved: bool,
    /// `portal · fleet`, `portal · pr-review-*` (status lines, ⌘K).
    pub label: String,
    /// `portal · fleet`: what it is, without its filter (drawn beside it as chips).
    pub title: String,
    /// Connected, or why not.
    pub status: String,
    pub down: bool,
    /// What it shows, and how many of those need the user.
    pub count: usize,
    pub needs: usize,
    /// Words beside the label: (text, colour).
    pub summary: Vec<(String, u32)>,
    /// A fleet widget's KPI row (of the agents it shows).
    pub kpis: Option<Kpis>,
    pub clusters: Vec<ClusterSpec>,
    /// Shown when it shows nothing.
    pub empty: Option<String>,
}

/// One thing in a widget: where it sits from the widget's corner (an
/// agent: its centre; others: their corner), and how it looks.
struct ItemSpec {
    addr: NodeAddr,
    off: Point<f32>,
    /// `None`: an agent, sized by zoom (`size_fleet_nodes`).
    size: Option<Size<f32>>,
    title: String,
    tone: Tone,
}

/// What a kind's layout gives back.
struct Laid {
    items: Vec<ItemSpec>,
    content: Size<f32>,
    count: usize,
    needs: usize,
    summary: Vec<(String, u32)>,
    kpis: Option<Kpis>,
    clusters: Vec<ClusterSpec>,
    empty: Option<String>,
}

/// An agent's state as filter words (`state:`).
fn agent_states(s: State) -> Vec<String> {
    let w: &[&str] = match s {
        State::Live | State::Last(Class::Running) => &["live"],
        State::NeedsYou => &["needs", "failed"],
        State::Last(Class::Ok) => &["ok"],
        State::Last(Class::Fail) => &["failed"],
        State::Last(Class::Timeout) => &["timeout", "failed"],
        State::Last(Class::Interrupted) => &["interrupted", "failed"],
        State::Last(Class::Other) => &["other"],
        State::Idle => &["idle"],
    };
    w.iter().map(|s| s.to_string()).collect()
}

fn agent_passes(f: &Filter, a: &AgentViz) -> bool {
    f.matches(
        |k| match k {
            None => Some(vec![a.name.clone()]),
            Some("host") => Some(vec![a.host.clone()]),
            Some("state") => Some(agent_states(a.state)),
            Some("model") => Some(vec![a.model.clone()]),
            Some(_) => None,
        },
        &[],
    )
}

/// The KPI row of some agents (the source's own when nothing is filtered).
fn kpis_of(agents: &[&AgentViz]) -> Kpis {
    let runs24: usize = agents.iter().map(|a| a.runs24).sum();
    let ok24: usize = agents.iter().map(|a| a.ok24).sum();
    Kpis {
        live: agents.iter().filter(|a| a.live.is_some()).count(),
        runs24,
        success24: (runs24 > 0).then(|| ok24 as f32 / runs24 as f32),
        needs: agents.iter().filter(|a| a.needs.is_some()).count(),
        // `+ 0.0`: an empty sum is -0.0, which prints as `$-0.00`.
        spend24: agents.iter().map(|a| a.cost24).sum::<f64>() + 0.0,
    }
}

/// A fleet widget: its agents in clusters (by host, then a shared name
/// prefix). With no width, the clusters sit in one row, one or two columns
/// each (as the first fleet block did); with a width, clusters take as many
/// columns as fit and wrap onto new rows.
fn lay_fleet(name: &str, v: &FleetViz, f: &Filter, placed: &HashSet<NodeRef>, width: Option<f32>) -> Laid {
    let row_top = LABEL_H + KPI_H + 16.;
    let mut items = Vec::new();
    let mut clusters = Vec::new();
    let mut shown: Vec<&AgentViz> = Vec::new();
    let avail = width.map(|w| (w - 2. * PAD).max(UX + 2. * CPAD));
    let (mut x, mut y, mut shelf, mut right) = (PAD, row_top, 0f32, PAD);
    for c in &v.clusters {
        let members: Vec<&AgentViz> = c.agents.iter().map(|&i| &v.agents[i]).filter(|a| !placed.contains(&NodeRef::source(name, a.path.as_str())) && agent_passes(f, a)).collect();
        if members.is_empty() {
            continue;
        }
        let n = members.len();
        let cols = match avail {
            None => {
                if n > 3 {
                    2
                } else {
                    1
                }
            }
            Some(a) => n.min((((a - 2. * CPAD) / UX).floor() as usize).max(1)),
        };
        let rows = n.div_ceil(cols);
        let (cw, ch) = (cols as f32 * UX + 2. * CPAD, CLABEL + rows as f32 * UY + CPAD);
        if let Some(a) = avail
            && x > PAD
            && x + cw > PAD + a
        {
            x = PAD;
            y += shelf + CLUSTER_GAP;
            shelf = 0.;
        }
        let mut agents = Vec::new();
        for (k, a) in members.iter().enumerate() {
            let off = point(x + CPAD + UX * ((k % cols) as f32 + 0.5), y + CLABEL + UY * ((k / cols) as f32 + 0.5));
            let addr = NodeAddr::new(name, a.path.as_str());
            items.push(ItemSpec { addr: addr.clone(), off, size: None, title: a.name.clone(), tone: super::fleetviz::state_tone(a.state) });
            agents.push(addr);
        }
        clusters.push(ClusterSpec {
            label: c.label.clone(),
            live: members.iter().filter(|a| a.live.is_some()).count(),
            needs: members.iter().filter(|a| a.needs.is_some()).count(),
            agents,
        });
        shown.extend(members);
        right = right.max(x + cw);
        x += cw + CLUSTER_GAP;
        shelf = shelf.max(ch);
    }
    let content = size(width.unwrap_or(right + PAD), (y + shelf + PAD).max(LABEL_H + KPI_H + 60.).max(row_top + UY));
    let kpis = if f.is_empty() { v.kpis.clone() } else { kpis_of(&shown) };
    let mut summary = Vec::new();
    if kpis.live > 0 {
        summary.push((format!("{} live", kpis.live), super::fleetviz::pal::run()));
    }
    if kpis.needs > 0 {
        summary.push((format!("{} ✗ need you", kpis.needs), super::fleetviz::pal::fail()));
    }
    let empty = shown.is_empty().then(|| if f.is_empty() { "No agents yet.".to_string() } else { "No agent matches the filter.".to_string() });
    Laid { count: shown.len(), needs: kpis.needs, items, content, summary, kpis: Some(kpis), clusters, empty }
}

/// A desk widget: the open and sent-back decisions it shows, urgent first,
/// in as many columns as fit (three with no width).
fn lay_desk(name: &str, m: &Model, f: &Filter, width: Option<f32>) -> Laid {
    use desk::{GAP, ITEM_H, ITEM_W};
    let items_in: Vec<&battleground_source::Item> = m
        .active_items()
        .into_iter()
        .filter(|it| {
            f.matches(
                |k| match k {
                    None => Some(vec![it.title.clone()]),
                    Some("urgency") => Some(vec![it.urgency.clone()]),
                    Some("from") => Some(vec![it.filer.clone(), it.origin.clone(), it.acting_for.clone()]),
                    Some("state") => Some(vec![it.state.clone()]),
                    Some(_) => None,
                },
                &[],
            )
        })
        .collect();
    let cols = width.map_or(desk::COLS, |w| (((w - 2. * PAD + GAP) / (ITEM_W + GAP)).floor() as usize).max(1));
    let row_top = LABEL_H + 12.;
    let items = items_in
        .iter()
        .enumerate()
        .map(|(k, it)| ItemSpec {
            addr: NodeAddr::new(name, it.id.as_str()),
            off: point(PAD + (k % cols) as f32 * (ITEM_W + GAP), row_top + (k / cols) as f32 * (ITEM_H + GAP)),
            size: Some(size(ITEM_W, ITEM_H)),
            title: crate::remote::clean(&it.title),
            tone: if it.state == "sent_back" { Tone::TextFaint } else { desk::urgency_tone(&it.urgency) },
        })
        .collect();
    let rows = items_in.len().div_ceil(cols).max(1);
    let used = items_in.len().clamp(1, cols);
    let content = size(width.unwrap_or(2. * PAD + used as f32 * ITEM_W + (used - 1) as f32 * GAP).max(560.), row_top + rows as f32 * (ITEM_H + GAP) - GAP + PAD);
    let to_answer = items_in.iter().filter(|i| i.needs_answer()).count();
    let mut summary = vec![(format!("{} open", items_in.len()), super::fleetviz::pal::dim())];
    if to_answer > 0 {
        summary.push((format!("{to_answer} for you"), super::fleetviz::pal::fail()));
    }
    let empty = items_in.is_empty().then(|| if f.is_empty() { "Nothing is waiting on you.".to_string() } else { "No decision matches the filter.".to_string() });
    Laid { count: items_in.len(), needs: to_answer, items, content, summary, kpis: None, clusters: Vec::new(), empty }
}

impl CanvasView {
    /// A deploy target's filter fields.
    fn target_passes(&self, f: &Filter, m: &Model, t: &Target) -> bool {
        f.matches(
            |k| match k {
                None => Some(vec![t.name.clone()]),
                Some("env") => Some(vec![t.environment.clone().unwrap_or_default()]),
                Some("owner") => Some(vec![t.owner.clone()]),
                Some("observed") => Some(vec![t.observed.as_ref().map(|o| o.state.clone()).unwrap_or_else(|| "unknown".into())]),
                Some("state") => {
                    let mut s = Vec::new();
                    if m.deployments_of(&t.name).iter().any(|d| !d.is_final()) {
                        s.push("deploying".to_string());
                    }
                    if self.target_tone(m, t) == Tone::Err {
                        s.push("flagged".to_string());
                    }
                    if s.is_empty() {
                        s.push("idle".to_string());
                    }
                    Some(s)
                }
                Some(_) => None,
            },
            &["kind"],
        )
    }

    /// A deploys widget: a row per target it shows (production first), its
    /// card then its deployments; with a width, the deployments wrap under
    /// one another beside the card.
    fn lay_deploys(&self, name: &str, m: &Model, f: &Filter, width: Option<f32>) -> Laid {
        use deploys::{CARD_H, CARD_W, DEPLOY_H, DEPLOY_W, GAP};
        let mut targets: Vec<&Target> = m.targets.values().filter(|t| self.target_passes(f, m, t)).collect();
        targets.sort_by(|a, b| b.is_production().cmp(&a.is_production()).then_with(|| a.name.cmp(&b.name)));
        let kinds = f.only("kind");
        let per_line = width.map(|w| (((w - 2. * PAD - CARD_W) / (DEPLOY_W + GAP)).floor() as usize).max(1));
        let row_top = LABEL_H + 12.;
        let mut y = row_top;
        let mut items = Vec::new();
        let (mut widest, mut deploying, mut flagged) = (0usize, 0usize, 0usize);
        for t in &targets {
            let tone = self.target_tone(m, t);
            if tone == Tone::Err {
                flagged += 1;
            }
            items.push(ItemSpec { addr: NodeAddr::new(name, t.id.as_str()), off: point(PAD, y), size: Some(size(CARD_W, CARD_H)), title: crate::remote::clean(&t.name), tone });
            let shown: Vec<&Deployment> = m
                .deployments_of(&t.name)
                .into_iter()
                .filter(|d| !d.is_final() || self.deploys.opened.iter().any(|o| o.source == name && o.path == d.id))
                .filter(|d| kinds.is_empty() || kinds.matches(|k| (k == Some("kind")).then(|| vec![d.deployment_kind.clone()]), &[]))
                .collect();
            deploying += shown.iter().filter(|d| !d.is_final()).count();
            let line = per_line.unwrap_or(shown.len().max(1));
            for (j, d) in shown.iter().enumerate() {
                let at = point(PAD + CARD_W + GAP + (j % line) as f32 * (DEPLOY_W + GAP), y + (j / line) as f32 * (DEPLOY_H + GAP));
                let title = crate::remote::clean(&format!("{} {} · {}", d.deployment_kind, t.name, d.commit.as_deref().map(battleground_source::deploys::short).unwrap_or("")));
                items.push(ItemSpec { addr: NodeAddr::new(name, d.id.as_str()), off: at, size: Some(size(DEPLOY_W, DEPLOY_H)), title, tone: deploys::deployment_tone(d) });
            }
            widest = widest.max(shown.len().min(line));
            let lines = shown.len().div_ceil(line).max(1);
            y += (lines as f32 * (DEPLOY_H + GAP) - GAP).max(CARD_H) + GAP;
        }
        let bottom = if targets.is_empty() { row_top + 60. } else { y - GAP };
        let content = size(width.unwrap_or(2. * PAD + CARD_W + widest as f32 * (DEPLOY_W + GAP)).max(560.), bottom + PAD);
        let mut summary = vec![(format!("{deploying} deploying"), super::fleetviz::pal::dim())];
        if flagged > 0 {
            summary.push((format!("{flagged} need you"), super::fleetviz::pal::fail()));
        }
        if m.fenced {
            summary.push(("restore fence holds".into(), super::fleetviz::pal::timeout()));
        }
        let empty = targets.is_empty().then(|| if f.is_empty() { "No targets yet.".to_string() } else { "No target matches the filter.".to_string() });
        Laid { count: targets.len(), needs: flagged, items, content, summary, kpis: None, clusters: Vec::new(), empty }
    }

    /// Which widgets each source has, from the canvas read: its entries
    /// (with their frame and filter), else a stand-in.
    pub(super) fn widget_cfg_from(&mut self, canvas: &Canvas) {
        let now = Instant::now();
        self.fleet.cfg_pending.retain(|_, (_, t)| *t > now);
        let mut cfg = HashMap::new();
        for n in canvas.regions.iter().flat_map(|g| &g.nodes) {
            if let NodeWhat::Source { path, .. } = &n.what
                && is_widget_path(path)
            {
                let l = &n.layout;
                cfg.insert(n.r.clone(), WidgetCfg { w: l.w.map(|v| v as f32), h: l.h.map(|v| v as f32), filter: l.filter.clone().unwrap_or_default() });
            }
        }
        self.fleet.widget_cfg = cfg;
    }

    /// A widget's frame and filter: what we last wrote (until the read
    /// says it), else its entry's.
    fn cfg_of(&self, r: &NodeRef) -> WidgetCfg {
        if let Some((c, _)) = self.fleet.cfg_pending.get(r) {
            return c.clone();
        }
        self.fleet.widget_cfg.get(r).cloned().unwrap_or_default()
    }

    /// Lay out every source's widgets and what is in them, from the models
    /// as of the last update. Returns the addresses of the singleton nodes
    /// to keep (headers); items are kept by node id.
    pub(super) fn layout_widgets(&mut self, origin: Point<f32>, want: &mut HashSet<NodeAddr>, keep: &mut HashSet<usize>) {
        let now = Instant::now();
        let moving = self.fleet_moving();
        let mut y = origin.y;
        let mut insts = Vec::new();
        self.fleet.item_offsets.clear();
        for src in self.fleet.sources.clone() {
            let name = src.name().to_string();
            let Some(kind) = WKind::of_topic(src.topic()) else { continue };
            let Some(m) = self.fleet_model(&name) else { continue };
            let v = self.fleet_viz(&name);
            if kind == WKind::Fleet && v.is_none() {
                continue;
            }
            let mut paths: Vec<String> = self
                .fleet
                .placed
                .iter()
                .filter_map(|r| match r {
                    NodeRef::Source { source, path } if *source == name && is_widget_path(path) => Some(path.clone()),
                    _ => None,
                })
                .collect();
            paths.sort();
            let saved = !paths.is_empty();
            if !saved {
                paths.push(FLEET_PATH.to_string());
            }
            let down = !matches!(src.status(), battleground_source::Status::Connected);
            let status = if down { src.status().describe() } else { src.describe() };
            for path in paths {
                let addr = NodeAddr::new(&name, &path);
                let r = NodeRef::source(&name, &path);
                want.insert(addr.clone());
                let cfg = self.cfg_of(&r);
                let f = Filter::parse(&cfg.filter);
                let label = if cfg.filter.trim().is_empty() { format!("{name} · {}", kind.title()) } else { format!("{name} · {}", crate::remote::clean(cfg.filter.trim())) };
                let hid = self.ensure_source_node(&r, &addr, label.clone(), Tone::Info);
                // Its corner being dragged: the size asked for is the node's
                // (`ask_widget_size`), not the entry's.
                let resizing = self.widget_resizing(hid);
                let width = resizing.map(|s| s.width).or(cfg.w);
                let laid = match kind {
                    WKind::Fleet => lay_fleet(&name, v.as_deref().expect("checked"), &f, &self.fleet.placed, width),
                    WKind::Desk => lay_desk(&name, &m, &f, width),
                    WKind::Deploys => self.lay_deploys(&name, &m, &f, width),
                };
                let min_h = laid.content.height;
                let frame = size(width.unwrap_or(laid.content.width).max(MIN_W), resizing.map(|s| s.height).or(cfg.h).unwrap_or(0.).max(min_h));
                if let Some(i) = self.node_index(hid) {
                    let n = &mut self.nodes[i];
                    n.title = label.clone();
                    // The node is the whole frame.
                    n.size = frame;
                    // The stand-in: on the Inbox, below the ones before it.
                    if !saved && !n.held(now) && !moving.contains(&hid) {
                        n.pos = point(origin.x, y);
                        n.auto_at = n.pos;
                        n.region = None;
                        n.project = None;
                        n.saved.pos = None;
                        y += frame.height + STACK_GAP;
                    }
                }
                for it in &laid.items {
                    let id = self.ensure_item_node(&addr, it);
                    keep.insert(id);
                    self.fleet.item_offsets.insert(id, it.off);
                }
                insts.push(Inst {
                    addr,
                    kind,
                    node: hid,
                    filter: cfg.filter.clone(),
                    saved,
                    title: format!("{name} · {}", kind.title()),
                    label,
                    status: status.clone(),
                    down,
                    count: laid.count,
                    needs: laid.needs,
                    summary: laid.summary,
                    kpis: laid.kpis,
                    clusters: laid.clusters,
                    empty: laid.empty,
                });
            }
        }
        self.fleet.widgets = insts;
    }

    /// The node of an item in a widget, made if it isn't there.
    fn ensure_item_node(&mut self, widget: &NodeAddr, it: &ItemSpec) -> usize {
        let k = (widget.clone(), it.addr.clone());
        if let Some(&id) = self.fleet.items.get(&k)
            && let Some(i) = self.node_index(id)
        {
            let n = &mut self.nodes[i];
            n.title = it.title.clone();
            n.accent = it.tone;
            if let Some(s) = it.size {
                n.size = s;
            }
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut n = Node::new(id, it.title.clone(), NodeKind::Source { node: it.addr.clone() }, point(0., 0.), it.size.unwrap_or(size(0., 0.)), it.tone);
        n.badge = Some(it.addr.source.clone());
        n.in_widget = Some(widget.clone());
        self.nodes.push(n);
        self.fleet.items.insert(k, id);
        id
    }

    /// The widget a header node is.
    pub(super) fn widget_of_node(&self, node_id: usize) -> Option<&Inst> {
        self.fleet.widgets.iter().find(|w| w.node == node_id)
    }

    pub(super) fn widget_by_addr(&self, a: &NodeAddr) -> Option<&Inst> {
        self.fleet.widgets.iter().find(|w| &w.addr == a)
    }

    /// A widget's frame (world units) and the canvas it is on: its node's.
    pub(super) fn widget_rect(&self, w: &Inst) -> Option<(Point<f32>, Size<f32>, Option<RegionKey>)> {
        let n = &self.nodes[self.node_index(w.node)?];
        Some((n.pos, n.size, n.project.clone()))
    }

    /// A widget's own node (its frame), not one of its items.
    pub(super) fn is_widget_node(&self, n: &Node) -> bool {
        n.in_widget.is_none() && self.source_node_of(n).is_some_and(|a| is_widget_path(&a.path))
    }

    /// What selects a node with a lasso or the wand: a widget's strip,
    /// anything else all of it.
    pub(super) fn pick_size(&self, n: &Node) -> Size<f32> {
        if self.is_widget_node(n) { strip(n.size) } else { n.shown_size() }
    }

    /// The size asked for by the corner of widget `node_id`, while it is
    /// being dragged (`Drag::Resize`, `ask_widget_size`).
    fn widget_resizing(&self, node_id: usize) -> Option<Size<f32>> {
        match self.drag {
            Some(super::Drag::Resize { index }) => self.nodes.get(index).filter(|n| n.id == node_id && n.user_sized).map(|n| n.size),
            _ => None,
        }
    }

    /// Widget node `id` came to the front (clicked): its items come with
    /// it, in their order, or they would be drawn under what it now covers.
    pub(super) fn raise_widget_items(&mut self, id: usize) {
        let Some(addr) = self.node_index(id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()) else { return };
        let (items, mut rest): (Vec<Node>, Vec<Node>) = std::mem::take(&mut self.nodes).into_iter().partition(|n| n.in_widget.as_ref() == Some(&addr));
        rest.extend(items);
        self.nodes = rest;
    }

    /// A node in, or the header of, a widget: that widget.
    pub(super) fn widget_for_node(&self, node_id: usize) -> Option<&Inst> {
        let n = &self.nodes[self.node_index(node_id)?];
        match &n.in_widget {
            Some(w) => self.widget_by_addr(w),
            None => self.widget_of_node(node_id),
        }
    }

    /// The fleet widget of a source on this canvas under a point.
    pub(super) fn fleet_widget_at(&self, source: &str, at: Point<f32>) -> Option<&Inst> {
        self.fleet.widgets.iter().find(|w| {
            w.kind == WKind::Fleet
                && w.addr.source == source
                && self.widget_rect(w).is_some_and(|(p, s, project)| project == self.project && at.x >= p.x && at.x <= p.x + s.width && at.y >= p.y && at.y <= p.y + s.height)
        })
    }

    /// The corner of widget node `ni` at `world`: the node takes the size
    /// asked for (the frame is laid out from it, `layout_widgets`), marked
    /// for `save_layout` to write.
    pub(super) fn ask_widget_size(&mut self, ni: usize, world: Point<f32>) {
        let n = &mut self.nodes[ni];
        n.size = asked_size(point(world.x - n.pos.x, world.y - n.pos.y));
        n.user_sized = true;
    }

    /// Dragging a widget's corner (`Drag::Resize`): its new frame, laid out
    /// again now. Returns the node's index afterwards (laying out may
    /// remove nodes before it).
    pub(super) fn resize_widget_to(&mut self, ni: usize, world: Point<f32>) -> Option<usize> {
        let id = self.nodes[ni].id;
        self.ask_widget_size(ni, world);
        self.relayout_widgets();
        let i = self.node_index(id)?;
        if let Some(w) = self.widget_of_node(id) {
            let s = self.nodes[i].size;
            self.status = format!("{} · {:.0} × {:.0}", w.label, s.width, s.height);
        }
        Some(i)
    }

    /// Lay the widgets out again without new data (a resize, a filter).
    pub(super) fn relayout_widgets(&mut self) {
        self.sync_fleet_nodes();
    }

    /// `save_layout` of a widget the user sized (its corner let go): write
    /// the size asked for as `Extent` (placing a stand-in first), then lay
    /// the frame out from it. The height written is the one asked for, so
    /// the frame shrinks again when its contents do.
    pub(super) fn save_widget_size(&mut self, ni: usize) {
        let n = &mut self.nodes[ni];
        n.user_sized = false;
        let (id, want) = (n.id, n.size);
        let Some(w) = self.widget_of_node(id).cloned() else { return };
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        let mut cfg = self.cfg_of(&r);
        cfg.w = Some(want.width);
        cfg.h = Some(want.height);
        self.write_widget(&w, cfg, format!("the size of {}", w.label));
        self.relayout_widgets();
    }

    /// Filter a widget (empty: show everything).
    pub(super) fn set_widget_filter(&mut self, widget: &NodeAddr, text: &str) {
        let Some(w) = self.widget_by_addr(widget).cloned() else {
            self.status = "That widget is gone".into();
            return;
        };
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        let mut cfg = self.cfg_of(&r);
        cfg.filter = text.trim().chars().take(battleground_state::doc::MAX_FILTER).collect();
        let shown = if cfg.filter.is_empty() { "everything".to_string() } else { format!("{:?}", cfg.filter) };
        self.write_widget(&w, cfg, format!("the filter of {}", w.label));
        self.relayout_widgets();
        if let Some(n) = self.widget_by_addr(widget) {
            self.status = format!("{}: {shown} · {} shown", n.label, n.count);
        }
    }

    /// Write a widget's frame and filter; a stand-in is placed where it is
    /// first (on the canvas it is on), which makes it a widget of its own.
    fn write_widget(&mut self, w: &Inst, cfg: WidgetCfg, what: String) {
        let Some(s) = self.state.clone() else {
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        self.fleet.cfg_pending.insert(r.clone(), (cfg.clone(), Instant::now() + super::sync::HOLD * 2));
        let Some(i) = self.node_index(w.node) else { return };
        let n = &self.nodes[i];
        let at = (n.pos.x as f64, n.pos.y as f64);
        let place = (!w.saved).then(|| n.project.clone().unwrap_or_else(|| RegionKey::home(Machine::Local)));
        if let Some(target) = &place {
            self.fleet.placing.insert(r.clone(), Instant::now() + super::sync::HOLD);
            self.fleet.placed.insert(r.clone());
            self.nodes[i].hold_until = Some(Instant::now() + super::sync::HOLD);
            let _ = target;
        }
        let tx = self.write_errors.clone();
        let id = w.node;
        let mut lanes = vec![writes::node_lane(&r)];
        if let Some(t) = &place {
            lanes.push(writes::region_lane(t));
        }
        let changes = [
            cfg.w.map(|ww| LayoutChange::Extent { w: ww as f64, h: cfg.h.unwrap_or(0.).max(1.) as f64 }),
            Some(LayoutChange::Filter(Some(cfg.filter.clone()).filter(|f| !f.is_empty()))),
        ];
        let r2 = r.clone();
        self.write_thread("bg-layout", what.clone(), &lanes, async move {
            if let Some(target) = place
                && let Err(e) = super::sync::move_to(&s, &r2, &target, at).await
            {
                let _ = tx.send((Some(id), format!("Not saved: {}", crate::remote::clean(&e.to_string())))).await;
                return;
            }
            for c in changes.into_iter().flatten() {
                s.set_layout(&r2, c);
            }
        });
        self.flush_layout_soon(what, vec![writes::node_lane(&r)]);
    }

    /// A new widget of a source on the canvas on screen (top left of the
    /// view), with a filter (empty: everything).
    pub(super) fn add_widget(&mut self, source: &str, filter: &str, cx: &mut Context<Self>) {
        let Some(src) = self.fleet_source(source) else {
            self.status = match self.fleet.makers.iter().any(|(n, _)| n == source) {
                true => format!("{}: off or not connected yet (⌘, Settings)", crate::remote::clean(source)),
                false => format!(
                    "No source called {:?} (configured: {})",
                    crate::remote::clean(source),
                    self.fleet.makers.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
                ),
            };
            return;
        };
        let Some(kind) = WKind::of_topic(src.topic()) else {
            self.status = format!("{}: no widget for topic {:?}", crate::remote::clean(source), src.topic());
            return;
        };
        let Some(s) = self.state.clone() else {
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let path = format!("widget/{}", new_id());
        let r = NodeRef::source(source, path.as_str());
        let addr = NodeAddr::new(source, path.as_str());
        let at = self.free_widget_spot(source);
        let target = self.project.clone().unwrap_or_else(|| RegionKey::home(Machine::Local));
        let filter: String = filter.trim().chars().take(battleground_state::doc::MAX_FILTER).collect();
        let until = Instant::now() + super::sync::HOLD;
        self.fleet.cfg_pending.insert(r.clone(), (WidgetCfg { w: None, h: None, filter: filter.clone() }, until + super::sync::HOLD));
        self.fleet.placing.insert(r.clone(), until);
        self.fleet.placed.insert(r.clone());
        let id = self.ensure_source_node(&r, &addr, format!("{source} · {}", kind.title()), Tone::Info);
        if let Some(i) = self.node_index(id) {
            let n = &mut self.nodes[i];
            n.pos = at;
            n.project = self.project.clone();
            n.hold_until = Some(until);
        }
        let tx = self.write_errors.clone();
        let lanes = [writes::node_lane(&r), writes::region_lane(&target), writes::FLUSH_LANE.to_string()];
        let (r2, f2) = (r.clone(), filter.clone());
        let pt = (at.x as f64, at.y as f64);
        self.write_thread("bg-layout", format!("a {source} widget"), &lanes, async move {
            if let Err(e) = s.place(&r2, &target, Some(pt)).await {
                let _ = tx.send((Some(id), format!("Widget not added: {}", crate::remote::clean(&e.to_string())))).await;
                return;
            }
            if !f2.is_empty() {
                s.set_layout(&r2, LayoutChange::Filter(Some(f2)));
            }
        });
        self.flush_layout_soon(format!("a {source} widget"), vec![writes::node_lane(&r)]);
        self.relayout_widgets();
        let here = self.project_name(self.project.as_ref());
        self.status = match filter.is_empty() {
            true => format!("{source} widget added to {here} · ⋯ → Filter… to narrow it ({})", super::wfilter::keys(kind.word())),
            false => format!("{source} widget added to {here}, showing {filter:?}"),
        };
        cx.notify();
    }

    /// Where a new widget goes on this canvas: the top left of the view if
    /// that is free (for a frame the size of the source's widgets), else
    /// right of everything here, level with the top.
    fn free_widget_spot(&self, source: &str) -> Point<f32> {
        let at = self.camera.screen_to_world(point(self.sidebar_width() + 60., 90.));
        let sz = self.fleet.widgets.iter().find(|w| w.addr.source == source).and_then(|w| self.widget_rect(w)).map_or(size(900., 600.), |r| r.1);
        // The widgets here are among the nodes: their whole frames.
        let mut rects: Vec<(f32, f32, f32, f32)> = self
            .nodes
            .iter()
            .filter(|n| self.shown(n) && n.in_widget.is_none() && n.pin.is_none())
            .map(|n| (n.pos.x, n.pos.y, n.pos.x + n.shown_size().width, n.pos.y + n.shown_size().height))
            .collect();
        rects.extend(self.regions.iter().map(|g| (g.pos.x, g.pos.y, g.pos.x + g.size.width, g.pos.y + g.size.height)));
        let hits = |x: f32, y: f32| rects.iter().any(|r| x < r.2 + 40. && r.0 < x + sz.width + 40. && y < r.3 + 40. && r.1 < y + sz.height + 40.);
        if !hits(at.x, at.y) {
            return at;
        }
        let right = rects.iter().map(|r| r.2).fold(f32::MIN, f32::max);
        let top = rects.iter().map(|r| r.1).fold(f32::MAX, f32::min);
        point(right + 80., top)
    }

    /// ⋯ → Remove widget. A source keeps at least one (turn the source off
    /// in Settings to hide it everywhere).
    pub(super) fn remove_widget(&mut self, node_id: usize) {
        let Some(w) = self.widget_of_node(node_id).cloned() else { return };
        let others = self.fleet.widgets.iter().filter(|o| o.addr.source == w.addr.source && o.node != node_id && o.saved).count();
        if !w.saved || others == 0 {
            self.status = format!("{} is {}'s only widget: move it, or turn {} off in Settings (⌘,)", w.label, w.addr.source, w.addr.source);
            return;
        }
        let Some(s) = self.state.clone() else {
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let Some(from) = self.node_index(node_id).and_then(|i| self.nodes[i].region.clone()) else {
            self.status = format!("{}: not saved yet; try again in a moment", w.label);
            return;
        };
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        self.fleet.unplacing.insert(r.clone(), Instant::now() + super::sync::HOLD);
        self.fleet.placing.remove(&r);
        self.fleet.placed.remove(&r);
        let tx = self.write_errors.clone();
        let lanes = [writes::node_lane(&r), writes::region_lane(&from)];
        let label = w.label.clone();
        self.write_thread("bg-layout", format!("removing {label}"), &lanes, async move {
            if let Err(e) = s.remove_entry(&r, &from).await {
                let _ = tx.send((None, format!("Not removed: {}", crate::remote::clean(&e.to_string())))).await;
            }
        });
        self.status = format!("Removed {label}");
        self.sync_fleet_nodes();
    }

    /// Fly to a widget (on its canvas), framing it.
    pub(super) fn go_to_widget_node(&mut self, node_id: usize, cx: &mut Context<Self>) {
        let Some(w) = self.widget_of_node(node_id).cloned() else { return };
        let Some((_, _, project)) = self.widget_rect(&w) else { return };
        self.restore_maximized();
        if project != self.project {
            self.switch_project(project, cx);
        }
        let Some((pos, sz, _)) = self.widget_rect(&w) else { return };
        let target = self.framing(point(pos.x - 40., pos.y - 40.), (sz.width + 80., sz.height + 80.));
        self.flight = Some(CameraFlight::new(self.camera, target));
        self.status = w.label.clone();
    }

    /// A source's widget: the first on this canvas, else its first.
    pub(super) fn go_to_block(&mut self, source: &str, cx: &mut Context<Self>) {
        let pick = {
            let mine = self.fleet.widgets.iter().filter(|w| w.addr.source == source);
            let here = mine.clone().find(|w| self.widget_rect(w).is_some_and(|r| r.2 == self.project));
            here.or_else(|| self.fleet.widgets.iter().find(|w| w.addr.source == source)).map(|w| w.node)
        };
        match pick {
            Some(id) => self.go_to_widget_node(id, cx),
            None => self.status = format!("{}: not connected yet", crate::remote::clean(source)),
        }
    }

    /// The node showing a source's thing: on this canvas if one is, else
    /// any (an index).
    pub(super) fn source_node_index(&self, a: &NodeAddr) -> Option<usize> {
        let mut first = None;
        for (i, n) in self.nodes.iter().enumerate() {
            if self.source_node_of(n) == Some(a) {
                if self.shown(n) {
                    return Some(i);
                }
                first.get_or_insert(i);
            }
        }
        first
    }

    /// The node that stands for each source thing in lists (⌘J): one per
    /// address, on this canvas when it is.
    pub(super) fn source_primaries(&self) -> HashSet<usize> {
        let mut best: HashMap<&NodeAddr, (bool, usize)> = HashMap::new();
        for n in &self.nodes {
            let Some(a) = self.source_node_of(n) else { continue };
            let shown = self.shown(n);
            match best.get(a) {
                Some((s, _)) if *s || !shown => {}
                _ => {
                    best.insert(a, (shown, n.id));
                }
            }
        }
        best.into_values().map(|(_, id)| id).collect()
    }

    /// An agent in a fleet widget became a node of its own (dragged out):
    /// it keeps this node, now keyed by its entry.
    pub(super) fn detach_from_widget(&mut self, ni: usize, r: &NodeRef) {
        let id = self.nodes[ni].id;
        if let Some(w) = self.nodes[ni].in_widget.take() {
            let a = self.source_node_of(&self.nodes[ni]).cloned();
            if let Some(a) = a {
                self.fleet.items.remove(&(w, a.clone()));
                self.fleet.nodes.insert(a, id);
            }
        }
        self.fleet.item_offsets.remove(&id);
        let key = Key::Node(r.clone());
        self.nodes[ni].key = Some(key.clone());
        self.node_keys.insert(key, id);
        self.fleet.placing.insert(r.clone(), Instant::now() + super::sync::HOLD);
        self.fleet.placed.insert(r.clone());
    }
}

/// A widget's filter as chips, `fs` pixels high text: the key faint, the
/// values bright (`state failed or needs`), an excluding term led by a red
/// `not`. Empty for no filter.
pub(super) fn filter_chips(filter: &str, fs: f32) -> Vec<AnyElement> {
    let t = crate::theme::t();
    Filter::parse(filter)
        .chips()
        .into_iter()
        .map(|c| {
            let word = |s: &str, col: u32| div().text_color(rgb(col)).child(crate::remote::clean(s));
            let mut d = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(fs * 0.35))
                .px(px(fs * 0.5))
                .rounded(px(fs * 0.4))
                .border_1()
                .border_color(rgb(t.border))
                .bg(rgb(t.surface_hi))
                .text_size(px(fs))
                .line_height(px(fs * 1.5))
                .whitespace_nowrap();
            if c.not {
                d = d.child(word("not", t.err));
            }
            if let Some(k) = &c.key {
                d = d.child(word(k, t.text_faint));
            }
            for (i, v) in c.values.iter().enumerate() {
                if i > 0 {
                    d = d.child(word("or", t.text_faint));
                }
                d = d.child(word(v, t.text));
            }
            d.into_any_element()
        })
        .collect()
}

/// The same in little room (a sidebar row): the first term as one chip
/// whose text ends in … when it doesn't fit, then `+N` for the rest.
pub(super) fn filter_chips_compact(filter: &str, fs: f32) -> Vec<AnyElement> {
    let t = crate::theme::t();
    let chips = Filter::parse(filter).chips();
    let Some(c) = chips.first() else { return Vec::new() };
    let mut out = vec![
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(fs * 0.35))
            .px(px(fs * 0.5))
            .rounded(px(fs * 0.4))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.surface_hi))
            .text_size(px(fs))
            .line_height(px(fs * 1.5))
            .whitespace_nowrap()
            .overflow_hidden()
            .when(c.not, |d| d.child(div().flex_none().text_color(rgb(t.err)).child("not")))
            .children(c.key.as_ref().map(|k| div().flex_none().text_color(rgb(t.text_faint)).child(crate::remote::clean(k))))
            .child(div().min_w_0().truncate().text_color(rgb(t.text)).child(crate::remote::clean(&c.values.join(" | "))))
            .into_any_element(),
    ];
    if chips.len() > 1 {
        out.push(div().flex_none().text_size(px(fs)).text_color(rgb(t.text_faint)).child(format!("+{}", chips.len() - 1)).into_any_element());
    }
    out
}

/// 8 of `[a-z0-9]`, from the clock and a counter (a widget's id).
fn new_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let mut x = t ^ (N.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ (std::process::id() as u64) << 32;
    let mut s = String::new();
    for _ in 0..8 {
        let d = (x % 36) as u8;
        s.push(if d < 10 { (b'0' + d) as char } else { (b'a' + d - 10) as char });
        x /= 36;
        if x == 0 {
            x = t.rotate_left(17) | 1;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_grabbed_by_its_strip_resized_by_its_corner_and_its_body_is_canvas() {
        let frame = size(600., 400.);
        let at = |x: f32, y: f32| part_at(point(x, y), frame);
        // The strip: the whole width, down to its bottom edge.
        assert_eq!(at(0., 0.), Part::Strip);
        assert_eq!(at(599., LABEL_H), Part::Strip);
        assert_eq!(at(300., 10.), Part::Strip);
        // The corner: the bottom right CORNER × CORNER.
        assert_eq!(at(600., 400.), Part::Corner);
        assert_eq!(at(600. - CORNER, 400. - CORNER), Part::Corner);
        assert_eq!(at(600. - CORNER - 1., 399.), Part::Body);
        assert_eq!(at(599., 400. - CORNER - 1.), Part::Body);
        // Everything else inside is canvas.
        assert_eq!(at(300., 200.), Part::Body);
        assert_eq!(at(1., LABEL_H + 1.), Part::Body);
        assert_eq!(at(1., 399.), Part::Body);
        // Outside.
        assert_eq!(at(-1., 10.), Part::Outside);
        assert_eq!(at(10., -1.), Part::Outside);
        assert_eq!(at(601., 10.), Part::Outside);
        assert_eq!(at(300., 401.), Part::Outside);
    }

    #[test]
    fn in_a_frame_too_short_for_both_the_strip_wins() {
        let frame = size(MIN_W, LABEL_H + 10.);
        assert_eq!(part_at(point(MIN_W - 1., LABEL_H - 1.), frame), Part::Strip);
        assert_eq!(part_at(point(MIN_W - 1., LABEL_H + 5.), frame), Part::Corner);
    }

    #[test]
    fn a_widget_is_selected_by_its_strip_and_measured_by_its_frame() {
        // What a lasso or the wand tests: the strip, as wide as the frame.
        assert_eq!(strip(size(900., 420.)), size(900., LABEL_H));
        // Never taller than the frame.
        assert_eq!(strip(size(900., 20.)), size(900., 20.));
    }

    #[test]
    fn the_corner_asks_for_at_least_the_smallest_frame() {
        assert_eq!(asked_size(point(900., 400.)), size(900., 400.));
        assert_eq!(asked_size(point(10., 10.)), size(MIN_W, LABEL_H + MIN_BODY));
        assert_eq!(asked_size(point(-50., 700.)), size(MIN_W, 700.));
    }

    #[test]
    fn widget_paths() {
        assert!(is_widget_path("fleet"));
        assert!(is_widget_path("widget/ab12cd34"));
        assert!(!is_widget_path("agent/x"));
        assert!(!is_widget_path("widgets"));
    }

    #[test]
    fn ids_are_eight_lowercase_alphanumerics_and_differ() {
        let (a, b) = (new_id(), new_id());
        assert_eq!(a.len(), 8);
        assert!(a.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
        assert_ne!(a, b);
    }

    #[test]
    fn agent_state_words_cover_failures() {
        assert!(agent_states(State::NeedsYou).contains(&"failed".to_string()));
        assert!(agent_states(State::Last(Class::Timeout)).contains(&"failed".to_string()));
        assert_eq!(agent_states(State::Idle), vec!["idle".to_string()]);
    }
}

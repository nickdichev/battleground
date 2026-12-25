//! Source nodes on the canvas (`docs/design/sources.md`,
//! `docs/design/fleet-viz.md`): each configured source's agents in a
//! computed "Fleet" region to the right of everything else, grouped in
//! clusters (by host, then a shared name prefix such as `pr-review-*`).
//! Nothing here is stored: the layout is recomputed from the source's
//! model, and an agent the user moved keeps its place until the app
//! restarts.
//!
//! - **Agents change form with zoom** (`fleetviz.rs`): a dot far out, a
//!   chip with a 24 h sparkline in the middle, the full card (24 h strip,
//!   live footer, 7 × 24 heat grid) close up.
//! - **A run node** opens on demand (an agent's footer, a double-click, the
//!   HUD, a toast, ⌘J, `bgr open`): the run's trace streaming, meters, and
//!   Step in. It stays until closed; an unpinned one is reused by the next
//!   run opened from the same agent.
//! - **The HUD** (⌘⇧F) is a strip docked at the top of the window, and a run
//!   that fails or times out live raises a **toast** for ~9 s.
//! - A failed or interrupted run that is its agent's latest needs the user
//!   (⌘J) until it is seen: its run node focused, or a toast dismissed.
//! - "Step in" sends `step_in`; the reply's spawn spec becomes an ordinary
//!   terminal through the state layer, on its host when hc has that machine.
//!   A spec whose host isn't one (empty, `local`, unknown) is only shown,
//!   with its argv, until the user clicks "Run here" on the run node. Only a
//!   `step_in` reply's spec is opened at all.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_hcclient::{Machine, Spec};
use battleground_source::viz::{self, Class, FleetViz};
use battleground_source::{self as source, Model, NodeAddr, Source, Spawn, Status, Update};
use gpui::{Context, Hsla, Point, Size, point, rgb, size};
use serde_json::json;

use super::{CanvasView, Node, NodeKind};
use crate::camera::{Camera, CameraFlight};

/// Agent slots in world units (centre to centre).
pub const UX: f32 = 200.;
pub const UY: f32 = 160.;
/// Inside a cluster box: padding and the label's height.
const CPAD: f32 = 14.;
const CLABEL: f32 = 26.;
const CLUSTER_GAP: f32 = 40.;
const PAD: f32 = 30.;
/// The region's header: its label row, then the KPI row.
pub const LABEL_H: f32 = 40.;
pub const KPI_H: f32 = 64.;
/// A run node, in world units.
pub const RUN_W: f32 = 960.;
pub const RUN_H: f32 = 470.;
/// Zoom levels: below FAR agents are dots; from NEAR on, cards.
pub const FAR: f32 = 0.7;
pub const NEAR: f32 = 1.45;
/// How long the app waits for an action's reply; a later one is dropped.
const REPLY: Duration = Duration::from_secs(15);
/// How long a failure toast stays.
pub const TOAST: Duration = Duration::from_secs(9);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Far,
    Mid,
    Near,
}

pub fn level(zoom: f32) -> Level {
    if zoom < FAR {
        Level::Far
    } else if zoom < NEAR {
        Level::Mid
    } else {
        Level::Near
    }
}

/// An open run node.
#[derive(Clone, Debug)]
pub struct OpenRun {
    pub addr: NodeAddr,
    pub node: usize,
    pub agent: String,
    pub pinned: bool,
    /// Its timeout (the agent's `timeout_sec`, else deadline − start, else
    /// the agent's usual), worked out on update, not per frame.
    pub timeout: f64,
}

/// A run that failed or timed out live.
#[derive(Clone, Debug)]
pub struct Toast {
    pub run: NodeAddr,
    pub agent: String,
    pub class: Class,
    pub line: String,
    pub at: Instant,
}

/// A cluster box (world units), recomputed each frame from where its
/// agents are.
#[derive(Clone, Debug)]
pub struct ClusterBox {
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub label: String,
    pub live: usize,
    pub needs: usize,
}

/// The region of one source (world units).
#[derive(Clone, Debug)]
pub struct RegionBox {
    pub source: String,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub label: String,
    pub down: bool,
    pub clusters: Vec<ClusterBox>,
}

#[derive(Default)]
pub struct Fleet {
    pub sources: Vec<Arc<dyn Source>>,
    /// Node address → canvas node id.
    pub nodes: HashMap<NodeAddr, usize>,
    /// Runs the user has looked at (in memory: `sources.md`, Open 3).
    pub seen: HashSet<NodeAddr>,
    /// Where the Fleet region starts (fixed at the first sync).
    origin: Option<Point<f32>>,
    /// Per source: its region and cluster boxes, as last drawn.
    pub regions: Vec<RegionBox>,
    /// Per source: the model as of the last update (read by every frame;
    /// cloned from the source once per update, not per frame).
    pub models: HashMap<String, Arc<Model>>,
    /// Per source: what the visuals draw, computed once per change.
    pub viz: HashMap<String, Arc<FleetViz>>,
    /// The models changed or time moved on: compute `viz` before drawing.
    pub viz_dirty: bool,
    pub open_runs: Vec<OpenRun>,
    /// Runs seen running: one of them ending failed raises a toast.
    live: HashSet<NodeAddr>,
    pub toasts: Vec<Toast>,
    /// The HUD is shown (⌘⇧F).
    pub hud: bool,
    /// Where the HUD and the toasts were drawn (screen), for clicks.
    pub hud_rect: Option<(Point<f32>, Size<f32>)>,
    pub toast_rect: Option<(Point<f32>, Size<f32>)>,
    /// Local time's offset from UTC (s), for the heat grid's hours.
    pub tz_offset: i64,
    /// Runs whose backlog (`run:<id>`) was asked for.
    backlog: HashSet<NodeAddr>,
    /// A spawn spec that would run on this computer, waiting for "Run here"
    /// on the node it came from: (canvas node id, node, spec).
    pub pending_spawn: Option<(usize, NodeAddr, Spawn)>,
    /// The newest `bgr open` handled (ms), and when the app started.
    pub open_ms: u64,
    pub started_ms: Option<u64>,
    /// The last spawn spec per run node (shown on it).
    pub last_spawn: HashMap<usize, Spawn>,
    /// The `fleet` scene's in-memory source, to play updates into.
    #[cfg(feature = "screenshot")]
    pub scene: Option<Arc<battleground_source::StaticSource>>,
    /// The `fleetviz` scene's fake console, served in-process.
    #[cfg(feature = "screenshot")]
    pub fake: Option<battleground_source::fake::FakeFleet>,
}

/// A run's colour: its outcome, a timeout amber.
pub fn run_color(r: &source::Run) -> Hsla {
    super::fleetviz::class_color(viz::class(&r.outcome, r.failure_reason.as_deref()))
}

/// Seconds east of UTC on this computer.
fn local_offset() -> i64 {
    // SAFETY: `localtime_r` writes only into `tm`.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        tm.tm_gmtoff
    }
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

impl CanvasView {
    /// Start the configured sources (or the scene's), and follow each.
    pub(super) fn init_fleet(&mut self, cx: &mut Context<Self>) {
        self.fleet.tz_offset = local_offset();
        self.fleet.started_ms = Some((now_secs() * 1000.) as u64);
        self.fleet.hud = true;
        #[cfg(feature = "screenshot")]
        match std::env::var("BG_SHOT_SCENE").as_deref() {
            Ok("fleet") => {
                let src = Arc::new(scene_source());
                self.fleet.scene = Some(src.clone());
                self.fleet.sources.push(src);
            }
            Ok("fleetviz") => {
                // The roster fake, in-process, playing; reached as a real
                // source over a websocket (history request and all).
                use battleground_source::fake::{FakeFleet, FakeState, fleet_model, play_fleet};
                let state = FakeState::new(fleet_model(now_secs() as u64, 20261225));
                if let Ok(f) = FakeFleet::serve("127.0.0.1:0", state.clone()) {
                    play_fleet(state, 7);
                    let url = f.url();
                    self.fleet.fake = Some(f);
                    self.fleet.sources.push(Arc::new(source::Client::start("portal", source::Endpoint::Url { url, token: None })));
                }
            }
            _ => {}
        }
        if self.fleet.sources.is_empty() {
            for e in &crate::settings::get().sources {
                self.fleet.sources.push(Arc::new(source::start(e)));
            }
        }
        for src in self.fleet.sources.clone() {
            let updates = src.subscribe();
            let name = src.name().to_string();
            cx.spawn(async move |this, cx| {
                while let Ok(first) = updates.recv().await {
                    // A burst is one rebuild; each update is still looked at.
                    let mut batch = vec![first];
                    while let Ok(u) = updates.try_recv() {
                        batch.push(u);
                    }
                    if this
                        .update(cx, |v, cx| {
                            v.fleet_updates(&name, &batch, cx);
                            v.sync_fleet();
                            v.refetch_evicted(cx);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        if !self.fleet.sources.is_empty() {
            // Time moves on: elapsed times, strips, toasts going away.
            cx.spawn(async move |this, cx| {
                let mut k: u64 = 0;
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    k += 1;
                    let Ok(()) = this.update(cx, |v, cx| {
                        if v.fleet_tick(k) {
                            cx.notify();
                        }
                    }) else {
                        break;
                    };
                }
            })
            .detach();
        }
        self.sync_fleet();
    }

    /// Look at a burst of updates: live runs that end failed raise toasts;
    /// a rejoin asks again for the backlog of open runs.
    fn fleet_updates(&mut self, src: &str, batch: &[Update], cx: &mut Context<Self>) {
        for u in batch {
            match u {
                Update::Run(r) => {
                    let addr = NodeAddr::new(src, &r.id);
                    if r.is_running() {
                        self.fleet.live.insert(addr);
                    } else if self.fleet.live.remove(&addr) {
                        self.raise_toast(addr, r);
                    }
                }
                Update::RunRemoved(path) => {
                    self.fleet.live.remove(&NodeAddr::new(src, path));
                }
                Update::Snapshot => {
                    // Reconcile what we saw running with the new snapshot: a
                    // run that ended while we were away (failed: a toast), or
                    // that it no longer lists, stops counting as live.
                    if let Some(s) = self.fleet_source(src) {
                        let m = s.model_arc();
                        let was: Vec<NodeAddr> = self.fleet.live.iter().filter(|a| a.source == src).cloned().collect();
                        for a in was {
                            match m.runs.get(&a.path) {
                                Some(r) if r.is_running() => {}
                                Some(r) => {
                                    self.fleet.live.remove(&a);
                                    self.raise_toast(a, r);
                                }
                                None => {
                                    self.fleet.live.remove(&a);
                                }
                            }
                        }
                        for r in m.runs.values().filter(|r| r.is_running()) {
                            self.fleet.live.insert(NodeAddr::new(src, &r.id));
                        }
                    }
                    let open: Vec<NodeAddr> = self.fleet.open_runs.iter().filter(|o| o.addr.source == src).map(|o| o.addr.clone()).collect();
                    for a in open {
                        self.fleet.backlog.remove(&a);
                        self.fetch_backlog(&a, cx);
                    }
                }
                _ => {}
            }
        }
    }

    /// A run that the app saw running ended: a toast when it failed or timed out.
    fn raise_toast(&mut self, addr: NodeAddr, r: &source::Run) {
        let class = viz::class(&r.outcome, r.failure_reason.as_deref());
        if !class.bad() {
            return;
        }
        let dur = match (source::text::num(&r.started_at), source::text::num(&r.ended_at)) {
            (Some(a), Some(b)) => viz::fmt_dur(b - a),
            _ => String::new(),
        };
        let subject = r.subjects.first().map(viz::subject_label).unwrap_or_default();
        let mut parts: Vec<String> = [subject, dur].into_iter().filter(|s| !s.is_empty()).collect();
        if let Some(t) = r.turns {
            parts.push(format!("{t} turn{}", if t == 1 { "" } else { "s" }));
        }
        if let Some(c) = r.cost_usd {
            parts.push(format!("${c:.2}"));
        }
        self.fleet.toasts.retain(|t| t.run != addr);
        self.fleet.toasts.push(Toast { run: addr, agent: r.agent.clone(), class, line: parts.join(" · "), at: Instant::now() });
        // At most three at once: the oldest goes.
        while self.fleet.toasts.len() > 3 {
            self.fleet.toasts.remove(0);
        }
    }

    /// An open run node whose trace the model evicted: ask for it again.
    fn refetch_evicted(&mut self, cx: &mut Context<Self>) {
        let lost: Vec<NodeAddr> = self
            .fleet
            .open_runs
            .iter()
            .map(|o| o.addr.clone())
            .filter(|a| self.fleet.backlog.contains(a) && self.fleet_source(&a.source).is_some_and(|s| s.model_arc().trace_of(&a.path).is_none()))
            .collect();
        for a in lost {
            self.fleet.backlog.remove(&a);
            self.fetch_backlog(&a, cx);
        }
    }

    /// Once a second. Returns whether to redraw: every second while a run
    /// is live or a toast is up (elapsed times are drawn from start times);
    /// what is drawn is computed again only every 30 s (and on updates),
    /// with the local UTC offset read again (summer time).
    fn fleet_tick(&mut self, k: u64) -> bool {
        let before = self.fleet.toasts.len();
        self.fleet.toasts.retain(|t| t.at.elapsed() < TOAST);
        if k.is_multiple_of(30) {
            self.fleet.tz_offset = local_offset();
            self.fleet.viz_dirty = true;
        }
        let live = self.fleet.models.values().any(|m| m.runs.values().any(|r| r.is_running()));
        live || self.fleet.viz_dirty || before != self.fleet.toasts.len() || !self.fleet.toasts.is_empty()
    }

    pub(super) fn fleet_source(&self, name: &str) -> Option<Arc<dyn Source>> {
        self.fleet.sources.iter().find(|s| s.name() == name).cloned()
    }

    /// The model of a source as of its last update.
    pub(super) fn fleet_model(&self, name: &str) -> Option<Arc<Model>> {
        self.fleet.models.get(name).cloned()
    }

    pub(super) fn fleet_viz(&self, name: &str) -> Option<Arc<FleetViz>> {
        self.fleet.viz.get(name).cloned()
    }

    /// Compute what the visuals draw, when something changed.
    pub(super) fn refresh_fleet_viz(&mut self) {
        if !self.fleet.viz_dirty {
            return;
        }
        self.fleet.viz_dirty = false;
        let now = now_secs();
        for (name, m) in &self.fleet.models {
            let seen = &self.fleet.seen;
            let v = viz::compute(m, now, self.fleet.tz_offset, |p| seen.contains(&NodeAddr::new(name.as_str(), p)));
            self.fleet.viz.insert(name.clone(), Arc::new(v));
        }
    }

    /// The source node behind a canvas node.
    pub(super) fn source_node_of<'a>(&self, n: &'a Node) -> Option<&'a NodeAddr> {
        match &n.kind {
            NodeKind::Source { node } => Some(node),
            _ => None,
        }
    }

    /// A node drawn as an agent (dot, chip or card), not a boxed node.
    pub(super) fn is_fleet_agent(&self, n: &Node) -> bool {
        self.source_node_of(n).is_some_and(|a| a.kind() == "agent")
    }

    /// Rebuild the source nodes from the models.
    pub(super) fn sync_fleet(&mut self) {
        if self.fleet.sources.is_empty() {
            return;
        }
        for src in self.fleet.sources.clone() {
            self.fleet.models.insert(src.name().to_string(), src.model_arc());
        }
        self.fleet.viz_dirty = true;
        self.refresh_fleet_viz();
        // To the right of everything else; when that moves, the fleet moves along.
        // Terminals opened from a source node (`bg.source`) sit with the fleet.
        let others = || self.nodes.iter().filter(|n| !matches!(n.kind, NodeKind::Source { .. }) && !self.record_of(n).is_some_and(|t| t.labels.contains_key("bg.source")));
        let right = others().map(|n| n.pos.x + n.shown_size().width).chain(self.regions.iter().map(|r| r.pos.x + r.size.width)).fold(0f32, f32::max);
        let top = others().map(|n| n.pos.y).chain(self.regions.iter().map(|r| r.pos.y)).fold(f32::MAX, f32::min);
        let origin = point(right + 300., if top == f32::MAX { 0. } else { top });
        if let Some(old) = self.fleet.origin
            && old != origin
        {
            let d = point(origin.x - old.x, origin.y - old.y);
            for n in self.nodes.iter_mut().filter(|n| matches!(n.kind, NodeKind::Source { .. })) {
                n.pos = point(n.pos.x + d.x, n.pos.y + d.y);
            }
        }
        self.fleet.origin = Some(origin);
        let mut want: HashSet<NodeAddr> = HashSet::new();
        let mut y = origin.y;
        for src in self.fleet.sources.clone() {
            let name = src.name().to_string();
            let Some(v) = self.fleet_viz(&name) else { continue };
            let top = y;
            let mut x = origin.x + PAD;
            let row_top = top + LABEL_H + KPI_H + 16.;
            let mut bottom = row_top + UY;
            for c in &v.clusters {
                let cols = if c.agents.len() > 3 { 2 } else { 1 };
                let rows = c.agents.len().div_ceil(cols);
                for (k, &ai) in c.agents.iter().enumerate() {
                    let a = &v.agents[ai];
                    let addr = NodeAddr::new(&name, &a.path);
                    want.insert(addr.clone());
                    let center = point(x + CPAD + UX * ((k % cols) as f32 + 0.5), row_top + CLABEL + UY * ((k / cols) as f32 + 0.5));
                    let accent = super::fleetviz::state_color(a.state);
                    self.upsert_source_node(addr, a.name.clone(), accent, center, &name);
                }
                x += cols as f32 * UX + 2. * CPAD + CLUSTER_GAP;
                bottom = bottom.max(row_top + CLABEL + rows as f32 * UY + CPAD);
            }
            y = bottom + 80.;
        }
        self.refresh_run_timeouts();
        // Open run nodes: kept until closed; title and colour follow the run.
        for o in self.fleet.open_runs.clone() {
            want.insert(o.addr.clone());
            let r = self.fleet_model(&o.addr.source).and_then(|m| m.runs.get(&o.addr.path).cloned());
            if let (Some(i), Some(r)) = (self.node_index(o.node), r) {
                self.nodes[i].title = format!("{} · run {}", r.agent, short_run(&r.id));
                self.nodes[i].accent = run_color(&r);
            }
        }
        let gone: Vec<NodeAddr> = self.fleet.nodes.keys().filter(|k| !want.contains(*k)).cloned().collect();
        for k in gone {
            if let Some(id) = self.fleet.nodes.remove(&k) {
                self.fleet.open_runs.retain(|o| o.node != id);
                self.remove_node(id);
            }
        }
        self.size_fleet_nodes();
    }

    fn refresh_run_timeouts(&mut self) {
        for k in 0..self.fleet.open_runs.len() {
            let a = self.fleet.open_runs[k].addr.clone();
            let (Some(m), Some(v)) = (self.fleet.models.get(&a.source), self.fleet.viz.get(&a.source)) else { continue };
            let Some(r) = m.runs.get(&a.path) else { continue };
            let usual = v.agent(&r.agent_path()).map_or(viz::DEFAULT_TIMEOUT, |x| x.timeout);
            self.fleet.open_runs[k].timeout = viz::run_timeout(m.agents.get(&r.agent_path()), r, usual);
        }
    }

    fn fleet_index(&self, a: &NodeAddr) -> Option<usize> {
        self.fleet.nodes.get(a).and_then(|id| self.node_index(*id))
    }

    /// Add or update an agent node, centred on `center` when new.
    fn upsert_source_node(&mut self, addr: NodeAddr, title: String, accent: Hsla, center: Point<f32>, src: &str) {
        if let Some(i) = self.fleet_index(&addr) {
            let n = &mut self.nodes[i];
            n.title = title;
            n.accent = accent;
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut n = Node::new(id, title, NodeKind::Source { node: addr.clone() }, point(center.x - 1., center.y - 1.), size(2., 2.), accent);
        n.badge = Some(src.to_string());
        self.nodes.push(n);
        self.fleet.nodes.insert(addr, id);
    }

    /// Agents are drawn at a fixed size on screen per zoom level (like the
    /// mockups): their world size follows the zoom, around their centre.
    pub(super) fn size_fleet_nodes(&mut self) {
        let z = self.camera.zoom;
        let (w, h) = super::fleetviz::form_px(z);
        let want = size(w / z, h / z);
        for n in self.nodes.iter_mut().filter(|n| matches!(&n.kind, NodeKind::Source { node } if node.kind() == "agent")) {
            if n.size != want {
                let c = point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.);
                n.size = want;
                n.pos = point(c.x - want.width / 2., c.y - want.height / 2.);
            }
        }
    }

    /// The region and cluster boxes, from where the agents are now.
    pub(super) fn layout_fleet_boxes(&mut self) {
        let mut out = Vec::new();
        for src in &self.fleet.sources {
            let name = src.name().to_string();
            let Some(v) = self.fleet.viz.get(&name) else { continue };
            let center_of = |path: &str| {
                let id = self.fleet.nodes.get(&NodeAddr::new(name.as_str(), path))?;
                let n = self.nodes.iter().find(|n| n.id == *id)?;
                Some(point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.))
            };
            let mut clusters = Vec::new();
            for c in &v.clusters {
                let pts: Vec<Point<f32>> = c.agents.iter().filter_map(|&i| center_of(&v.agents[i].path)).collect();
                if pts.is_empty() {
                    continue;
                }
                let (hx, hy) = (UX / 2. - 6., UY / 2. - 6.);
                let x0 = pts.iter().map(|p| p.x).fold(f32::MAX, f32::min) - hx;
                let x1 = pts.iter().map(|p| p.x).fold(f32::MIN, f32::max) + hx;
                let y0 = pts.iter().map(|p| p.y).fold(f32::MAX, f32::min) - hy - CLABEL + 8.;
                let y1 = pts.iter().map(|p| p.y).fold(f32::MIN, f32::max) + hy;
                clusters.push(ClusterBox { pos: point(x0, y0), size: size(x1 - x0, y1 - y0), label: c.label.clone(), live: c.live, needs: c.needs });
            }
            let Some(origin) = self.fleet.origin else { continue };
            let top = out.last().map_or(origin.y, |r: &RegionBox| r.pos.y + r.size.height + 80.);
            let right = clusters.iter().map(|c| c.pos.x + c.size.width).fold(origin.x + 420., f32::max) + PAD;
            let bottom = clusters.iter().map(|c| c.pos.y + c.size.height).fold(top + LABEL_H + KPI_H + 60., f32::max) + PAD;
            let label = format!("{name} · fleet · {}", match src.status() {
                Status::Connected => src.describe(),
                s => s.describe(),
            });
            out.push(RegionBox { source: name.clone(), pos: point(origin.x, top), size: size(right - origin.x, bottom - top), label, down: !matches!(src.status(), Status::Connected), clusters });
        }
        self.fleet.regions = out;
    }

    /// Whether a source node needs the user, and why: a run node whose run
    /// needs them, or an agent whose run does while that run has no node.
    pub(super) fn source_attention(&self, n: &Node) -> Option<(String, u64)> {
        let a = self.source_node_of(n)?;
        let run_path = match a.kind() {
            "run" => a.path.clone(),
            "agent" => {
                let p = self.fleet.viz.get(&a.source)?.agent(&a.path)?.needs.clone()?;
                if self.fleet.nodes.contains_key(&NodeAddr::new(&a.source, &p)) {
                    return None;
                }
                p
            }
            _ => return None,
        };
        if self.fleet.seen.contains(&NodeAddr::new(&a.source, &run_path)) {
            return None;
        }
        let m = self.fleet.models.get(&a.source)?;
        let r = m.needing_attention().into_iter().find(|r| r.id == run_path)?;
        let why = r.attention.as_ref().map(|x| if x.text.is_empty() { x.reason.clone() } else { format!("{}: {}", x.reason, x.text) }).unwrap_or_else(|| r.outcome.clone());
        let since = source::text::num(&r.ended_at).or(source::text::num(&r.started_at)).unwrap_or(0.0);
        Some((crate::remote::clean(&why), (since * 1000.) as u64))
    }

    /// The run an agent node's attention is about.
    pub(super) fn agent_attention_run(&self, n: &Node) -> Option<NodeAddr> {
        let a = self.source_node_of(n).filter(|a| a.kind() == "agent")?;
        self.source_attention(n)?;
        let p = self.fleet.viz.get(&a.source)?.agent(&a.path)?.needs.clone()?;
        Some(NodeAddr::new(&a.source, p))
    }

    /// The user looked at it (focus, ⌘J).
    pub(super) fn source_seen(&mut self, node_id: usize) {
        if let Some(a) = self.node_index(node_id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()).filter(|a| a.kind() == "run") {
            self.fleet.toasts.retain(|t| t.run != a);
            self.fleet.seen.insert(a);
            self.fleet.viz_dirty = true;
        }
    }

    /// A toast's Dismiss: the run is acknowledged, as ⌘J's visit does.
    pub(super) fn dismiss_toast(&mut self, run: &NodeAddr) {
        self.fleet.toasts.retain(|t| &t.run != run);
        self.fleet.seen.insert(run.clone());
        self.fleet.viz_dirty = true;
        self.status = format!("{run}: dismissed");
    }

    /// Open (or show) a run's node beside the fleet. Returns its node id.
    pub(super) fn open_run(&mut self, run: &NodeAddr, cx: &mut Context<Self>) -> Option<usize> {
        if let Some(id) = self.fleet.nodes.get(run).copied().filter(|id| self.node_index(*id).is_some()) {
            return Some(id);
        }
        let m = self.fleet_model(&run.source)?;
        let agent = m.runs.get(&run.path).map(|r| r.agent.clone()).or_else(|| m.history.get(&run.path).map(|h| h.agent.clone()))?;
        let agent_center = self.fleet_index(&NodeAddr::new(&run.source, format!("agent/{agent}"))).map(|i| {
            let n = &self.nodes[i];
            point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.)
        });
        // The agent's unpinned run node is reused.
        let mut at = None;
        if let Some(k) = self.fleet.open_runs.iter().position(|o| o.agent == agent && o.addr.source == run.source && !o.pinned) {
            let o = self.fleet.open_runs.remove(k);
            if let Some(i) = self.node_index(o.node) {
                at = Some(self.nodes[i].pos);
            }
            self.fleet.nodes.remove(&o.addr);
            self.remove_node(o.node);
        }
        let at = at.unwrap_or_else(|| self.free_run_spot(&run.source, agent_center));
        let id = self.next_id;
        self.next_id += 1;
        let title = format!("{agent} · run {}", short_run(&run.path));
        let accent = m.runs.get(&run.path).map(run_color).unwrap_or_else(|| rgb(0x7d8590).into());
        let mut n = Node::new(id, title, NodeKind::Source { node: run.clone() }, at, size(RUN_W, RUN_H), accent);
        n.badge = Some(run.source.clone());
        self.nodes.push(n);
        self.fleet.nodes.insert(run.clone(), id);
        self.fleet.open_runs.push(OpenRun { addr: run.clone(), node: id, agent, pinned: false, timeout: viz::DEFAULT_TIMEOUT });
        self.refresh_run_timeouts();
        self.fetch_backlog(run, cx);
        Some(id)
    }

    /// Open a run's node and fly to it (focusing it marks it seen).
    pub(super) fn open_run_and_fly(&mut self, run: &NodeAddr, cx: &mut Context<Self>) {
        match self.open_run(run, cx) {
            Some(id) => {
                self.fly_to_node(id, cx);
                self.status = format!("{run}");
            }
            None => self.status = format!("{run}: not in the source's model"),
        }
    }

    /// Right of the source's region, level with the agent, below other run nodes there.
    fn free_run_spot(&self, src: &str, agent_center: Option<Point<f32>>) -> Point<f32> {
        let r = self.fleet.regions.iter().find(|r| r.source == src);
        let x = r.map_or(0., |r| r.pos.x + r.size.width + 60.);
        let mut y = agent_center.map_or(r.map_or(0., |r| r.pos.y), |c| c.y - 80.);
        let others: Vec<(f32, f32)> = self.fleet.open_runs.iter().filter_map(|o| self.node_index(o.node)).map(|i| (self.nodes[i].pos.y, self.nodes[i].shown_size().height)).collect();
        while let Some((oy, oh)) = others.iter().find(|(oy, oh)| y < oy + oh + 30. && y + RUN_H + 30. > *oy).copied() {
            y = oy + oh + 40.;
        }
        point(x, y)
    }

    /// Ask the source for a run's record and events (`run:<id>`), once.
    fn fetch_backlog(&mut self, run: &NodeAddr, cx: &mut Context<Self>) {
        if !self.fleet.backlog.insert(run.clone()) {
            return;
        }
        let Some(src) = self.fleet_source(&run.source) else { return };
        let pending = src.run(&run.path);
        let addr = run.clone();
        self.run(cx, async move { pending.within(REPLY).await }, move |v, r, _| match r {
            Ok(_) => v.sync_fleet(),
            Err(e) => {
                v.fleet.backlog.remove(&addr);
                v.status = format!("{addr}: no timeline ({})", crate::remote::clean(&e.to_string()));
            }
        });
    }

    /// The × on a run node.
    pub(super) fn close_run_node(&mut self, node_id: usize) {
        if let Some(k) = self.fleet.open_runs.iter().position(|o| o.node == node_id) {
            let o = self.fleet.open_runs.remove(k);
            self.fleet.nodes.remove(&o.addr);
            self.fleet.backlog.remove(&o.addr);
        }
        self.fleet.last_spawn.remove(&node_id);
        self.remove_node(node_id);
    }

    pub(super) fn toggle_pin_run(&mut self, node_id: usize) {
        if let Some(o) = self.fleet.open_runs.iter_mut().find(|o| o.node == node_id) {
            o.pinned = !o.pinned;
            self.status = if o.pinned { format!("{}: pinned (opening another run of {} makes a new node)", o.addr, o.agent) } else { format!("{}: unpinned", o.addr) };
        }
    }

    /// The run an agent node opens: its live run, else the one that needs
    /// the user, else its latest.
    pub(super) fn agent_run_to_open(&self, n: &Node) -> Option<NodeAddr> {
        let a = self.source_node_of(n).filter(|a| a.kind() == "agent")?;
        let v = self.fleet.viz.get(&a.source)?.agent(&a.path)?.clone();
        let p = v.live.map(|l| l.run).or(v.needs).or(v.last.map(|l| l.run))?;
        Some(NodeAddr::new(&a.source, p))
    }

    /// `bgr open <source node>` wrote `bg-view`'s `open`: show that node
    /// (a run: its node; an agent: its card). Each request once, and none
    /// older than the app.
    pub(super) fn on_view_open(&mut self, view: &serde_json::Value, cx: &mut Context<Self>) {
        let Some(o) = view.get("open") else { return };
        let ms = o.get("ms").and_then(serde_json::Value::as_u64).unwrap_or(0);
        let started = self.fleet.started_ms.get_or_insert_with(|| (now_secs() * 1000.) as u64).to_owned();
        if ms <= self.fleet.open_ms.max(started.saturating_sub(5_000)) {
            return;
        }
        self.fleet.open_ms = ms;
        let Some(node) = o.get("node").and_then(serde_json::Value::as_str) else { return };
        let Some((src, path)) = node.split_once(':') else { return };
        if self.fleet_source(src).is_none() {
            self.status = format!("bgr open: no source {:?} here", crate::remote::clean(src));
            return;
        }
        let addr = NodeAddr::new(src, path);
        match addr.kind() {
            "run" => self.open_run_and_fly(&addr, cx),
            "agent" => self.fly_to_agent(&addr),
            _ => self.status = format!("bgr open: {} isn't a run or an agent", crate::remote::clean(node)),
        }
        cx.notify();
    }

    /// A HUD segment: pan and zoom to the agent (its card).
    pub(super) fn fly_to_agent(&mut self, agent: &NodeAddr) {
        let Some(i) = self.fleet_index(agent) else { return };
        let n = &self.nodes[i];
        let c = point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.);
        let left = self.sidebar_width();
        let (vw, vh) = self.last_viewport;
        let zoom = NEAR + 0.15;
        let to = Camera { pos: point(c.x - (left + (vw - left) / 2.) / zoom, c.y - (vh - super::STATUS_H) / 2. / zoom), zoom };
        self.flight = Some(CameraFlight::new(self.camera, to));
        self.status = format!("{agent}");
    }

    /// Send an action; show the reply; open a `step_in` reply's spawn spec.
    pub(super) fn source_action(&mut self, node_id: usize, action: &'static str, cx: &mut Context<Self>) {
        let Some(addr) = self.node_index(node_id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()) else { return };
        let Some(src) = self.fleet_source(&addr.source) else { return };
        self.status = format!("{action} on {addr}…");
        let pending = src.action(&addr.path, action, json!({}));
        self.run(cx, async move { pending.within(REPLY).await }, move |v, r, cx| match r {
            Ok(reply) if reply.accepted() => {
                v.status = format!("{action} on {addr}: {}", crate::remote::clean(&reply.message));
                match reply.spawn {
                    Some(spawn) if action == "step_in" => {
                        v.fleet.last_spawn.insert(node_id, spawn.clone());
                        v.open_spawn(node_id, &addr, &spawn, false, cx)
                    }
                    Some(_) => v.status.push_str(" (its spawn spec is ignored: only step_in opens one)"),
                    None => {}
                }
            }
            Ok(reply) => v.status = format!("{action} on {addr} {}: {}", reply.status, crate::remote::clean(&reply.message)),
            Err(source::Error::Timeout) => v.status = format!("{action} on {addr}: no reply in {} s; it may have happened", REPLY.as_secs()),
            Err(e) => v.status = format!("{action} on {addr}: {}", crate::remote::clean(&e.to_string())),
        });
    }

    /// A toast's Step in: open the run's node, then step in from it (so a
    /// spec held for "Run here" shows its argv there).
    pub(super) fn step_in_run(&mut self, run: &NodeAddr, cx: &mut Context<Self>) {
        if let Some(id) = self.open_run(run, cx) {
            self.fly_to_node(id, cx);
            self.source_action(id, "step_in", cx);
        }
    }

    /// The hc machine a spawn spec's host names, if it names one.
    fn spawn_machine(&self, s: &Spawn) -> Option<Machine> {
        let named = !s.host.is_empty() && s.host != "local";
        (named && self.hc.is_some() && self.machines.get(&s.host).is_some_and(|r| r.info.is_some())).then(|| Machine::named(s.host.clone()))
    }

    /// "Run here" (`confirm`) or "Dismiss" on the card of a spec held back.
    pub(super) fn answer_pending_spawn(&mut self, confirm: bool, cx: &mut Context<Self>) {
        let Some((node_id, addr, s)) = self.fleet.pending_spawn.take() else { return };
        if confirm {
            self.open_spawn(node_id, &addr, &s, true, cx);
        } else {
            self.status = format!("not started: the spawn spec from {addr}");
        }
    }

    /// A spawn spec as a terminal, below the node it came from: on its host
    /// when that is one of hc's machines; on this computer only when the
    /// user confirmed (`here_ok`), else held on the card with its argv.
    fn open_spawn(&mut self, node_id: usize, addr: &NodeAddr, s: &Spawn, here_ok: bool, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        let pos = point(self.nodes[ni].pos.x, self.nodes[ni].pos.y + self.nodes[ni].size.height + 40.);
        let Some((prog, args)) = s.argv.split_first() else {
            self.status = format!("the spawn spec from {addr} has no argv");
            return;
        };
        let argv = crate::remote::clean(&s.argv.join(" "));
        let resolved = self.spawn_machine(s);
        if resolved.is_none() && !here_ok {
            let why = if s.host.is_empty() || s.host == "local" { "names no host".to_string() } else { format!("names {}, which isn't one of hc's machines", crate::remote::clean(&s.host)) };
            self.status = format!("{addr}: the spawn spec {why}; it would run on this computer: {argv} · \"Run here\" on the card starts it");
            self.fleet.pending_spawn = Some((node_id, addr.clone(), s.clone()));
            return;
        }
        let machine = resolved.unwrap_or(Machine::Local);
        let note = format!(" on {}: {argv}", if machine.is_local() { "this computer".to_string() } else { crate::remote::clean(&s.host) });
        if self.hc.is_none() {
            // BG_NO_DAEMON: a terminal the app runs itself.
            let id = self.next_id;
            self.next_id += 1;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            self.add_terminal(id, crate::remote::clean(&s.title), pos, (100, 28), prog, &args, cx);
            self.status = format!("stepped in to {addr}{note} (no herdr-core: a terminal of the app's own)");
            return;
        }
        let cwd = s.cwd.clone().filter(|d| !machine.is_local() || std::path::Path::new(d).is_dir());
        let mut spec = Spec { machine, argv: s.argv.clone(), cwd, size: Some((100, 28)), ..Spec::default() };
        spec.labels.insert("bg.source".into(), addr.to_string());
        spec.labels.insert("bg.role".into(), "step-in".into());
        if !s.title.is_empty() {
            spec.labels.insert("bg.name".into(), s.title.chars().take(64).collect());
        }
        self.create(Some(pos), spec, cx);
        self.status = format!("stepped in to {addr}{note}");
    }
}

/// The `fleet` scene's source: the demo fleet in memory; `step_in` opens a
/// stand-in for the agent's interactive launcher.
#[cfg(feature = "screenshot")]
pub fn scene_source() -> battleground_source::StaticSource {
    use battleground_source::fake::{Control, act, demo_model};
    battleground_source::StaticSource::new("portal", demo_model()).with_actions(|m, node, action, _| {
        let mut r = act(m, Control::Refuse, node, action).map_err(battleground_source::Error::Reply)?;
        if let Some(s) = r.spawn.as_mut() {
            let real = s.argv.join(" ");
            s.argv = vec!["/bin/sh".into(), "-c".into(), format!("printf '%s\\n' 'stand-in for: {real}' 'same settings, MCP config and system prompt as the headless run'; exec cat")];
        }
        Ok(r)
    })
}

/// The scene's live update: the running run moves on a turn.
#[cfg(feature = "screenshot")]
pub fn scene_tick(src: &dyn Source, k: u64) -> Option<battleground_source::Update> {
    let m = src.model();
    let mut r = m.runs.values().find(|r| r.is_running())?.clone();
    let turn = r.live.as_ref().and_then(|l| l.turn).unwrap_or(0) + k;
    if let Some(l) = r.live.as_mut() {
        l.turn = Some(turn);
        l.tool = Some("Edit".into());
        l.cost_usd = l.cost_usd.map(|c| c + 0.07 * k as f64);
    }
    Some(battleground_source::Update::Run(r))
}

/// The first 8 characters of a run id.
pub fn short_run(path: &str) -> String {
    let id = path.trim_start_matches("run/");
    id[..id.len().min(8)].to_string()
}

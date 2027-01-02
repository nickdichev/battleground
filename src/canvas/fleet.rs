//! Source nodes on the canvas (`docs/design/sources.md`,
//! `docs/design/fleet-viz.md`): each configured source's agents in a
//! "fleet block" (its label, KPI row, and the agents grouped in clusters
//! by host, then a shared name prefix such as `pr-review-*`).
//!
//! - **Widgets** (`widgets.rs`): a source's things in a frame on a canvas,
//!   saved as entries `s/<source>/widget/<id>` (or the older
//!   `s/<source>/fleet`) with a frame and a filter; any number per source,
//!   on any canvas. An agent, a decision or a deploy target can also be
//!   placed on its own (`s/portal/agent/x`, at its centre; a card at its
//!   corner): drag it out of its widget, and drop it on one of its
//!   source's to put it back. Runs are never saved:
//!   they open next to their agent, on its canvas.
//! - Sources can be turned off (`bg-view` `sources_off`): not connected,
//!   no widgets, no HUD; their entries are kept, not drawn.
//!
//! - **Agents change form with zoom** (`fleetviz.rs`): a dot far out, a
//!   chip with a 24 h sparkline in the middle, the full card (24 h strip,
//!   live footer, 7 × 24 heat grid) close up.
//! - **A run node** opens on demand (an agent's footer, a double-click, the
//!   HUD, a toast, ⌘J, `bgr open`): the run's trace streaming, meters, and
//!   Step in. It stays until closed; an unpinned one is reused by the next
//!   run opened from the same agent.
//! - **The HUD** is a strip docked at the top of the window, on the
//!   canvases that hold widgets (or that the user turned it on for, ⌘⇧F),
//!   collapsible to a pill; there a run that fails or times out live
//!   raises a **toast** for ~9 s.
//! - A failed or interrupted run that is its agent's latest needs the user
//!   (⌘J) until it is seen: its run node focused, or a toast dismissed.
//! - "Step in" sends `step_in`; the reply's spawn spec becomes an ordinary
//!   terminal through the state layer, beside the node and focused: on its
//!   host when hc has that machine, else here running `ssh -t <host>` with
//!   the argv (then a login shell there). A spec that names no host (empty,
//!   `local`) or one that isn't a plain host name is only shown, with its
//!   argv, until the user clicks "Run here" on the run node. Only a
//!   `step_in` reply's spec is opened at all.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_hcclient::{Machine, Spec};
use battleground_source::viz::{self, Class, FleetViz};
use battleground_source::{self as source, Model, NodeAddr, Source, Spawn, Update};
use battleground_state::{Canvas, NodeRef, NodeWhat, RegionKey};
use gpui::{Context, Point, Size, point, size};
use serde_json::{Value, json};

use super::widgets::is_widget_path;
use super::{CanvasView, Drag, Key, Node, NodeKind, writes};
use crate::camera::{Camera, CameraFlight};
use crate::theme::Tone;

/// The path of a source's whole fleet as one block (`s/portal/fleet`).
pub const FLEET_PATH: &str = "fleet";
/// How long after the app starts it connects its sources anyway, when
/// `bg-view` (which says which are off) hasn't been read.
const PREFS_WAIT: Duration = Duration::from_secs(3);

/// Starts a source's client (the config's line, or a scene's fake).
pub type Maker = Arc<dyn Fn() -> Arc<dyn Source>>;

/// A key of a source's node (an entry `s/<source>/<path>`).
pub fn is_source_key(k: &Key) -> bool {
    matches!(k, Key::Node(NodeRef::Source { .. }))
}

/// Agent slots in world units (centre to centre).
pub const UX: f32 = 200.;
pub const UY: f32 = 160.;
/// Inside a cluster box: padding and the label's height.
pub const CPAD: f32 = 14.;
pub const CLABEL: f32 = 26.;
pub const CLUSTER_GAP: f32 = 40.;
pub const PAD: f32 = 30.;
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
    /// The header, when the toast is not a run's (a deploy flag).
    pub head: Option<String>,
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

#[derive(Default)]
pub struct Fleet {
    /// The sources connected now (the ones configured and not turned off).
    pub sources: Vec<Arc<dyn Source>>,
    /// Every configured source, in config order, and how to start it.
    pub makers: Vec<(String, Maker)>,
    /// Turned off in Settings (`bg-view` `sources_off`).
    pub disabled: HashSet<String>,
    /// `bg-view` was read (or waited for long enough): sources may start.
    pub prefs_read: bool,
    /// Per source, which start is current (an older one's updates are dropped).
    generation: HashMap<String, u64>,
    tick_started: bool,
    /// Node address → canvas node id.
    pub nodes: HashMap<NodeAddr, usize>,
    /// Runs the user has looked at (in memory: `sources.md`, Open 3).
    pub seen: HashSet<NodeAddr>,
    /// Source nodes with an entry of their own (as of the last canvas).
    pub placed: HashSet<NodeRef>,
    /// Entries being removed (a thing dropped back onto a widget, a widget
    /// removed): not counted as placed until then.
    pub unplacing: HashMap<NodeRef, Instant>,
    /// Entries being written (a widget added, an agent dragged out): counted
    /// as placed until the read says so.
    pub placing: HashMap<NodeRef, Instant>,
    /// Every widget drawn, in source order (`widgets.rs`).
    pub widgets: Vec<super::widgets::Inst>,
    /// Saved widgets' frames and filters, from the canvas read.
    pub widget_cfg: HashMap<NodeRef, super::widgets::WidgetCfg>,
    /// A frame or filter written, until the read says it.
    pub cfg_pending: HashMap<NodeRef, (super::widgets::WidgetCfg, Instant)>,
    /// Item nodes in widgets: (widget, item) → node id.
    pub items: HashMap<(NodeAddr, NodeAddr), usize>,
    /// An item node's place from its widget's corner (an agent: its centre).
    pub item_offsets: HashMap<usize, Point<f32>>,
    /// Pins dropped while several nodes are saved together
    /// (`save_layouts`): written at the end, one write per widget.
    pub pin_batch: Option<Vec<super::widgets::PinWrite>>,
    /// An agent was placed on its own or put back in its widgets during
    /// `save_layouts`: the source nodes are rebuilt once at its end, not
    /// at once, which would put the items not saved yet back in their
    /// slots (and read them as clicks).
    pub sync_after_batch: bool,
    /// Per fleet widget: its cluster boxes, as last drawn.
    pub cluster_boxes: HashMap<NodeAddr, Vec<ClusterBox>>,
    /// The widget the palette's filter line is for.
    pub asking_widget: Option<NodeAddr>,
    /// The HUD is collapsed to a pill (`bg-view` `fleet_hud.collapsed`).
    pub hud_collapsed: bool,
    /// The HUD turned on or off per canvas (`bg-view` `fleet_hud.on`, keyed
    /// as `cameras` is); absent: on where widgets are.
    pub hud_on: HashMap<String, bool>,
    /// The Settings overlay is open (⌘,), and where it was drawn.
    pub settings_open: bool,
    pub settings_rect: Option<(Point<f32>, Size<f32>)>,
    /// Per source: the model as of the last update (read by every frame;
    /// cloned from the source once per update, not per frame).
    pub models: HashMap<String, Arc<Model>>,
    /// Per source: what the visuals draw, computed once per change.
    pub viz: HashMap<String, Arc<FleetViz>>,
    /// The models changed or time moved on: compute `viz` before drawing.
    pub viz_dirty: bool,
    pub open_runs: Vec<OpenRun>,
    /// Asks sent that wait for their run (`ask.rs`); the view's, not a pane's.
    pub asks: super::ask::Asks,
    /// A question that was not sent, for ⌘K → Ask agent… to fill in again.
    pub ask_draft: super::ask::Draft,
    /// The wrapped rows of each open run's answer, and how far each is scrolled.
    pub answers: super::ask::AnswerCache,
    pub answer_top: HashMap<NodeAddr, f32>,
    /// Runs seen running: one of them ending failed raises a toast.
    live: HashSet<NodeAddr>,
    pub toasts: Vec<Toast>,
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

/// The configured sources that are turned on, in order.
pub fn enabled<'a>(names: impl Iterator<Item = &'a str>, disabled: &HashSet<String>) -> Vec<String> {
    names.filter(|n| !disabled.contains(*n)).map(String::from).collect()
}

/// A run's colour: its outcome, a timeout amber.
pub fn run_tone(r: &source::Run) -> Tone {
    super::fleetviz::class_tone(viz::class(&r.outcome, r.failure_reason.as_deref()))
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
    /// Learn the configured sources (or the scene's). They start once
    /// `bg-view` says which are turned off ([`Self::apply_fleet_view`]), or
    /// after [`PREFS_WAIT`] without it.
    pub(super) fn init_fleet(&mut self, cx: &mut Context<Self>) {
        self.fleet.tz_offset = local_offset();
        self.fleet.started_ms = Some((now_secs() * 1000.) as u64);
        #[cfg(feature = "screenshot")]
        match std::env::var("BG_SHOT_SCENE").as_deref() {
            Ok("fleet") => {
                let src = Arc::new(scene_source());
                self.fleet.scene = Some(src.clone());
                self.fleet.makers.push(("portal".into(), Arc::new(move || src.clone() as Arc<dyn Source>)));
            }
            Ok("deploys") => {
                // A fake deploy-control in-process, playing (the staging
                // deployment a step every 4 s), reached over a websocket.
                use battleground_source::fake::{FakeFleet, FakeState};
                use battleground_source::fakedeploys::{deploys_model, play_deploys};
                let state = FakeState::deploys(deploys_model(now_secs()));
                if let Ok(f) = FakeFleet::serve("127.0.0.1:0", state.clone()) {
                    play_deploys(state, Duration::from_secs(4));
                    let url = f.url();
                    self.fleet.fake = Some(f);
                    // As a configured source: subscribed, so pushes raise toasts.
                    let make = move || {
                        Arc::new(source::Client::start_on("deploy", source::Endpoint::Url { url: url.clone(), token: None, bearer: false }, "deploys", None)) as Arc<dyn Source>
                    };
                    self.fleet.makers.push(("deploy".into(), Arc::new(make)));
                }
            }
            Ok("signoz") => {
                // A fake bg-signoz in-process, reached over a websocket; the
                // scene pushes its changes (`scenes/sources.rs`).
                use battleground_source::fake::{FakeFleet, FakeState};
                use battleground_source::fakesignoz::signoz_alerts;
                let state = FakeState::signoz(signoz_alerts(now_secs() as u64));
                if let Ok(f) = FakeFleet::serve("127.0.0.1:0", state.clone()) {
                    let url = f.url();
                    self.fleet.fake = Some(f);
                    let make = move || {
                        Arc::new(source::Client::start_on("signoz", source::Endpoint::Url { url: url.clone(), token: None, bearer: false }, "signoz", None)) as Arc<dyn Source>
                    };
                    self.fleet.makers.push(("signoz".into(), Arc::new(make)));
                }
            }
            Ok("fleetviz" | "widgets") => {
                // The roster fake, in-process, playing; reached as a real
                // source over a websocket (history request and all).
                use battleground_source::fake::{FakeFleet, FakeState, fleet_model, play_fleet};
                let state = FakeState::new(fleet_model(now_secs() as u64, 20261225));
                if let Ok(f) = FakeFleet::serve("127.0.0.1:0", state.clone()) {
                    play_fleet(state, 7);
                    let url = f.url();
                    self.fleet.fake = Some(f);
                    let make = move || Arc::new(source::Client::start("portal", source::Endpoint::Url { url: url.clone(), token: None, bearer: false })) as Arc<dyn Source>;
                    self.fleet.makers.push(("portal".into(), Arc::new(make)));
                }
            }
            _ => {}
        }
        if self.fleet.makers.is_empty() {
            for e in &crate::settings::get().sources {
                let e = e.clone();
                self.fleet.makers.push((e.name.clone(), Arc::new(move || Arc::new(source::start(&e)) as Arc<dyn Source>)));
            }
        }
        if self.fleet.makers.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREFS_WAIT).await;
            let _ = this.update(cx, |v, cx| {
                if !v.fleet.prefs_read {
                    v.fleet.prefs_read = true;
                    v.start_enabled_sources(cx);
                }
            });
        })
        .detach();
    }

    /// `sources_off` and `fleet_hud` from `bg-view`; on the first read, the
    /// sources not turned off start.
    pub(super) fn apply_fleet_view(&mut self, view: &Value, cx: &mut Context<Self>) {
        if let Some(off) = view.get("sources_off").and_then(Value::as_array) {
            self.fleet.disabled = off.iter().filter_map(Value::as_str).map(String::from).collect();
        }
        if let Some(h) = view.get("fleet_hud") {
            if let Some(b) = h.get("collapsed").and_then(Value::as_bool) {
                self.fleet.hud_collapsed = b;
            }
            if let Some(m) = h.get("on").and_then(Value::as_object) {
                self.fleet.hud_on = m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect();
            }
        }
        if !self.fleet.prefs_read {
            self.fleet.prefs_read = true;
            self.start_enabled_sources(cx);
        }
    }

    /// Save the sources turned off and the HUD's state in `bg-view`.
    pub(super) fn save_fleet_prefs(&mut self, cx: &mut Context<Self>) {
        let mut off: Vec<&String> = self.fleet.disabled.iter().collect();
        off.sort();
        let off = Value::from(off.into_iter().map(|s| Value::from(s.as_str())).collect::<Vec<_>>());
        let on: serde_json::Map<String, Value> = self.fleet.hud_on.iter().map(|(k, v)| (k.clone(), Value::from(*v))).collect();
        let hud = json!({"collapsed": self.fleet.hud_collapsed, "on": on});
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            {
                self.unsent.push(writes::Unsent::View { key: "sources_off", value: off });
                self.unsent.push(writes::Unsent::View { key: "fleet_hud", value: hud });
            }
            self.status = super::sync::STILL_READING.into();
            return;
        };
        self.run_write(
            cx,
            "the view",
            &[writes::VIEW_LANE.to_string()],
            async move {
                s.set_view("sources_off", off).await?;
                s.set_view("fleet_hud", hud).await
            },
            |v, r, _| {
                if let Err(e) = r {
                    v.status = format!("Settings not saved: {}", crate::remote::clean(&e.to_string()));
                    v.stop_quitting();
                }
            },
        );
    }

    pub(super) fn start_enabled_sources(&mut self, cx: &mut Context<Self>) {
        let names = enabled(self.fleet.makers.iter().map(|(n, _)| n.as_str()), &self.fleet.disabled);
        for n in names {
            self.start_source(&n, cx);
        }
    }

    /// Connect a configured source and follow it.
    fn start_source(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.fleet_source(name).is_some() {
            return;
        }
        let Some(make) = self.fleet.makers.iter().find(|(n, _)| n == name).map(|(_, m)| m.clone()) else { return };
        let src = make();
        self.fleet.sources.push(src.clone());
        let order: Vec<String> = self.fleet.makers.iter().map(|(n, _)| n.clone()).collect();
        self.fleet.sources.sort_by_key(|s| order.iter().position(|n| n == s.name()));
        let generation = {
            let g = self.fleet.generation.entry(name.to_string()).or_default();
            *g += 1;
            *g
        };
        let updates = src.subscribe();
        let name = name.to_string();
        cx.spawn(async move |this, cx| {
            while let Ok(first) = updates.recv().await {
                // A burst is one rebuild; each update is still looked at.
                let mut batch = vec![first];
                while let Ok(u) = updates.try_recv() {
                    batch.push(u);
                }
                let current = this.update(cx, |v, cx| {
                    // Turned off (or started again) since: not this one's.
                    if v.fleet.generation.get(&name) != Some(&generation) || v.fleet_source(&name).is_none() {
                        return false;
                    }
                    v.fleet_updates(&name, &batch, cx);
                    v.sync_fleet();
                    v.follow_asks(&name, cx);
                    v.refetch_evicted(cx);
                    cx.notify();
                    true
                });
                if !current.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
        if !self.fleet.tick_started {
            self.fleet.tick_started = true;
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
        // Its saved widgets are read with the canvas.
        self.canvas_dirty = true;
        self.sync_fleet();
        self.sync_if_dirty(cx);
    }

    /// Disconnect a source: its widgets, runs, toasts and HUD go (its saved
    /// places stay in the documents).
    fn stop_source(&mut self, name: &str) {
        self.fleet.sources.retain(|s| s.name() != name);
        *self.fleet.generation.entry(name.to_string()).or_default() += 1;
        self.fleet.models.remove(name);
        self.fleet.viz.remove(name);
        self.fleet.toasts.retain(|t| t.run.source != name);
        self.fleet.live.retain(|a| a.source != name);
        self.fleet.backlog.retain(|a| a.source != name);
        self.fleet.open_runs.retain(|o| o.addr.source != name);
        self.fleet.asks.drop_source(name);
        self.fleet.ask_draft.drop_source(name);
        self.fleet.answers.forget_source(name);
        if self.fleet.pending_spawn.as_ref().is_some_and(|(_, a, _)| a.source == name) {
            self.fleet.pending_spawn = None;
        }
        self.sync_fleet();
    }

    /// Settings: turn a source on or off (saved in `bg-view`).
    pub(super) fn set_source_enabled(&mut self, name: &str, on: bool, cx: &mut Context<Self>) {
        if on {
            self.fleet.disabled.remove(name);
            self.start_source(name, cx);
            self.status = format!("{}: on", crate::remote::clean(name));
        } else {
            self.fleet.disabled.insert(name.to_string());
            self.stop_source(name);
            self.status = format!("{}: off (not connected; its widgets are kept for when it is on)", crate::remote::clean(name));
        }
        self.save_fleet_prefs(cx);
    }

    /// The HUD on the canvas on screen: as set there, else where widgets are.
    pub(super) fn hud_here(&self) -> bool {
        let key = super::projects::camera_key(self.project.as_ref());
        self.fleet.hud_on.get(&key).copied().unwrap_or_else(|| self.canvas_has_widgets(self.project.as_ref()))
    }

    /// A canvas holds a fleet widget or an agent of a source that is on.
    pub(super) fn canvas_has_widgets(&self, p: Option<&RegionKey>) -> bool {
        self.nodes.iter().any(|n| {
            n.project.as_ref() == p
                && self.source_node_of(n).is_some_and(|a| a.kind() == "agent" || (is_widget_path(&a.path) && self.fleet_source(&a.source).is_some_and(|s| s.topic() == "fleet")))
        })
    }

    /// ⌘⇧F, and Settings: the HUD on or off on this canvas.
    pub(super) fn set_hud_here(&mut self, on: bool, cx: &mut Context<Self>) {
        let key = super::projects::camera_key(self.project.as_ref());
        self.fleet.hud_on.insert(key, on);
        self.status = format!("Fleet HUD {} on {}", if on { "shown" } else { "hidden" }, self.project_name(self.project.as_ref()));
        self.save_fleet_prefs(cx);
    }

    pub(super) fn set_hud_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.fleet.hud_collapsed = collapsed;
        self.save_fleet_prefs(cx);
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
                Update::Item(it) => {
                    // The model as of the last sync: what it was before.
                    let before = self.fleet.models.get(src).and_then(|m| m.items.get(&it.id)).map(|p| p.state.clone());
                    if before.as_deref() != Some("open") {
                        self.desk_update(src, it, before.is_some());
                    }
                }
                Update::Deploy(r) => {
                    // The record's flag as of the last sync: what it was before.
                    let before = self.fleet.models.get(src).and_then(|m| match &**r {
                        battleground_source::DeployRecord::Deployment(d) => m.deployments.get(&d.id).and_then(|x| x.attention.clone()),
                        battleground_source::DeployRecord::Promotion(p) => m.promotions.get(&p.id).and_then(|x| x.attention.clone()),
                        battleground_source::DeployRecord::Request(q) => m.requests.get(&q.id).and_then(|x| x.attention.clone()),
                        battleground_source::DeployRecord::Target(_) => None,
                    });
                    self.deploys_update(src, r, before.map(|a| a.reason));
                }
                Update::Fence(_) => {}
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
        self.fleet.toasts.push(Toast { run: addr, agent: r.agent.clone(), class, line: parts.join(" · "), at: Instant::now(), head: None });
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
        self.fleet.asks.expire(Instant::now());
        if k.is_multiple_of(30) {
            self.fleet.tz_offset = local_offset();
            self.fleet.viz_dirty = true;
            // A recovered alert leaves its widget after a while, with no
            // update to say so: lay the widgets out again until it has.
            let now = now_secs();
            let fading = self.fleet.models.values().any(|m| m.alerts.values().any(|a| !a.is_active() && a.ended().is_some_and(|e| now - e < super::alerts::RECOVERED_SHOWN + 60.)));
            if fading {
                self.sync_fleet_nodes();
            }
        }
        let live = self.fleet.models.values().any(|m| m.runs.values().any(|r| r.is_running()));
        // Deadlines count down on the decision cards.
        let due = self.fleet.models.values().any(|m| m.items.values().any(|i| i.is_active() && i.deadline.is_some()));
        live || due || self.fleet.viz_dirty || before != self.fleet.toasts.len() || !self.fleet.toasts.is_empty()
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
        let desks: HashSet<String> = self.fleet.sources.iter().filter(|s| s.topic() != "fleet").map(|s| s.name().to_string()).collect();
        for (name, m) in &self.fleet.models {
            // A queue or deploys has no agents: nothing for the fleet visuals.
            if desks.contains(name) {
                continue;
            }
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

    /// A node fleetviz draws itself: an agent (dot, chip or card), or a
    /// widget's header (its node: drag it to move the widget).
    pub(super) fn is_fleet_agent(&self, n: &Node) -> bool {
        self.source_node_of(n).is_some_and(|a| a.kind() == "agent" || is_widget_path(&a.path))
    }

    /// A source's entry is drawn only while that source is on.
    pub(super) fn fleet_hides(&self, what: &NodeWhat) -> bool {
        matches!(what, NodeWhat::Source { source, .. } if self.fleet_source(source).is_none())
    }

    /// Which source nodes have an entry of their own (widgets, things
    /// placed on their own), and the widgets' frames and filters, from the
    /// canvas read.
    pub(super) fn fleet_placed_from(&mut self, canvas: &Canvas) {
        let now = Instant::now();
        self.fleet.unplacing.retain(|_, t| *t > now);
        self.fleet.placing.retain(|_, t| *t > now);
        let unplacing = &self.fleet.unplacing;
        let mut placed: HashSet<NodeRef> =
            canvas.regions.iter().flat_map(|g| &g.nodes).filter(|n| matches!(n.what, NodeWhat::Source { .. }) && !unplacing.contains_key(&n.r)).map(|n| n.r.clone()).collect();
        placed.extend(self.fleet.placing.keys().cloned());
        self.fleet.placed = placed;
        self.widget_cfg_from(canvas);
    }

    /// A source entry read from the documents (`sync_node`): the node
    /// becomes the source's. An agent's entry is its centre, so it is
    /// sized from nothing around that point ([`Self::size_fleet_nodes`]); a
    /// decision's or deploy target's is its corner, and it has the size it
    /// has in a widget (its title and colour: [`Self::sync_fleet_nodes`]).
    pub(super) fn sync_source_entry(&mut self, ni: usize, source: &str, path: &str, label: Option<&str>, is_new: bool, held: bool) {
        let addr = NodeAddr::new(source, path);
        let n = &mut self.nodes[ni];
        if !matches!(n.kind, NodeKind::Source { .. }) {
            n.kind = NodeKind::Source { node: addr.clone() };
            n.title = label.map(crate::remote::clean).filter(|l| !l.is_empty()).unwrap_or_else(|| crate::remote::clean(path));
            n.badge = Some(crate::remote::clean(source));
            n.accent = Tone::TextDim;
        }
        n.in_widget = None;
        if addr.kind() == "agent" {
            if is_new || !held {
                n.size = size(0., 0.);
            }
        } else if let Some(s) = super::widgets::loose_size(&addr) {
            n.size = s;
        } else if is_new {
            n.size = size(450., LABEL_H);
        }
        let id = n.id;
        self.fleet.nodes.insert(addr, id);
    }

    /// Where the Inbox's stand-in widgets start: right of everything else
    /// there (terminals opened from a source node sit with the widgets, so
    /// they don't count).
    fn fleet_default_origin(&self) -> Point<f32> {
        let others = || {
            self.nodes.iter().filter(|n| {
                n.project.is_none() && n.pin.is_none() && !matches!(n.kind, NodeKind::Source { .. }) && !self.record_of(n).is_some_and(|t| t.labels.contains_key("bg.source"))
            })
        };
        let boxes: Vec<(f32, f32, f32)> = match &self.last_canvas {
            Some(c) => c
                .regions
                .iter()
                .filter(|g| !g.home && !g.is_project() && c.project_of(&g.key).is_none())
                .map(|g| (g.rect.x as f32 + g.rect.w as f32, g.rect.y as f32, 0.))
                .collect(),
            None => self.regions.iter().filter(|_| self.project.is_none()).map(|g| (g.pos.x + g.size.width, g.pos.y, 0.)).collect(),
        };
        let right = others().map(|n| n.pos.x + n.shown_size().width).chain(boxes.iter().map(|b| b.0)).fold(0f32, f32::max);
        let top = others().map(|n| n.pos.y).chain(boxes.iter().map(|b| b.1)).fold(f32::MAX, f32::min);
        point(right + 300., if top == f32::MAX { 0. } else { top })
    }

    /// A source node by its entry's key, made if it isn't on the canvas.
    pub(super) fn ensure_source_node(&mut self, r: &NodeRef, addr: &NodeAddr, title: String, accent: Tone) -> usize {
        let key = Key::Node(r.clone());
        if let Some(id) = self.node_by_key(&key)
            && let Some(i) = self.node_index(id)
        {
            let n = &mut self.nodes[i];
            n.title = title;
            n.accent = accent;
            n.badge = Some(addr.source.clone());
            if !matches!(n.kind, NodeKind::Source { .. }) {
                n.kind = NodeKind::Source { node: addr.clone() };
            }
            self.fleet.nodes.insert(addr.clone(), id);
            return id;
        }
        let id = self.next_id;
        self.next_id += 1;
        let sz = if is_widget_path(&addr.path) { size(450., LABEL_H) } else { size(0., 0.) };
        let mut n = Node::new(id, title, NodeKind::Source { node: addr.clone() }, point(0., 0.), sz, accent);
        n.badge = Some(addr.source.clone());
        n.key = Some(key.clone());
        self.nodes.push(n);
        self.node_keys.insert(key, id);
        self.fleet.nodes.insert(addr.clone(), id);
        id
    }

    /// Take the sources' models as of now, then rebuild the source nodes.
    pub(super) fn sync_fleet(&mut self) {
        for src in self.fleet.sources.clone() {
            self.fleet.models.insert(src.name().to_string(), src.model_arc());
        }
        let on: HashSet<String> = self.fleet.sources.iter().map(|s| s.name().to_string()).collect();
        self.fleet.models.retain(|k, _| on.contains(k));
        self.fleet.viz.retain(|k, _| on.contains(k));
        self.fleet.viz_dirty = true;
        self.refresh_fleet_viz();
        self.sync_fleet_nodes();
    }

    /// Rebuild the source nodes from the models as last taken: each
    /// source's widgets (headers and what is in them), agents placed on
    /// their own, open runs.
    pub(super) fn sync_fleet_nodes(&mut self) {
        let on: HashSet<String> = self.fleet.sources.iter().map(|s| s.name().to_string()).collect();
        let origin = self.fleet_default_origin();
        let mut want: HashSet<NodeAddr> = HashSet::new();
        let mut keep: HashSet<usize> = HashSet::new();
        self.layout_widgets(origin, &mut want, &mut keep);
        // Agents, decisions and deploy targets placed on their own (kept
        // even when their source no longer lists them: drawn as gone).
        for r in &self.fleet.placed {
            if let NodeRef::Source { source, path } = r
                && on.contains(source)
                && !is_widget_path(path)
            {
                want.insert(NodeAddr::new(source.as_str(), path.as_str()));
            }
        }
        self.look_of_loose_cards();
        // A held answer whose item went (answered elsewhere, withdrawn): dropped.
        if let Some(h) = &self.desk.held
            && !self.fleet_model(&h.item.source).is_some_and(|m| m.items.get(&h.item.path).is_some_and(|i| i.is_active()))
        {
            self.status = format!("{}: no longer open; the held answer was not sent", h.item);
            self.desk.held = None;
        }
        // A finished deployment `bgr open` asked for, that the model no longer has.
        let models = self.fleet.models.clone();
        self.deploys.opened.retain(|a| models.get(&a.source).is_some_and(|m| m.deployments.contains_key(&a.path)));
        self.refresh_run_timeouts();
        // Open run nodes: kept until closed; title and colour follow the run.
        for o in self.fleet.open_runs.clone() {
            want.insert(o.addr.clone());
            let r = self.fleet_model(&o.addr.source).and_then(|m| m.runs.get(&o.addr.path).cloned());
            if let (Some(i), Some(r)) = (self.node_index(o.node), r) {
                self.nodes[i].title = format!("{} · run {}", r.agent, short_run(&r.id));
                self.nodes[i].accent = run_tone(&r);
            }
        }
        let gone: Vec<usize> = self
            .nodes
            .iter()
            .filter(|n| match (self.source_node_of(n), &n.in_widget) {
                (None, _) => false,
                (Some(_), Some(_)) => !keep.contains(&n.id),
                (Some(a), None) => !want.contains(a),
            })
            .map(|n| n.id)
            .collect();
        for id in gone {
            self.fleet.open_runs.retain(|o| o.node != id);
            self.remove_node(id);
        }
        let ids: HashSet<usize> = self.nodes.iter().map(|n| n.id).collect();
        self.fleet.nodes.retain(|a, id| want.contains(a) && ids.contains(id));
        self.fleet.items.retain(|_, id| keep.contains(id) && ids.contains(id));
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

    /// Nodes the user is moving right now (they don't follow their widget).
    pub(super) fn fleet_moving(&self) -> HashSet<usize> {
        let mut out: HashSet<usize> = HashSet::new();
        match &self.drag {
            Some(Drag::Node { index, followers, .. }) => {
                out.extend(self.nodes.get(*index).map(|n| n.id));
                out.extend(followers.iter().map(|f| f.0));
            }
            Some(Drag::Group { nodes, .. } | Drag::Region { nodes, .. }) => out.extend(nodes.iter().copied()),
            _ => {}
        }
        out.extend(self.glides.iter().flat_map(|g| g.node_ids()));
        out
    }

    /// An agent's centre.
    pub(super) fn center(n: &Node) -> Point<f32> {
        point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.)
    }

    /// Where a node's entry puts it: an agent's centre, else its corner.
    pub(super) fn entry_at(&self, ni: usize) -> (f64, f64) {
        let n = &self.nodes[ni];
        let p = if self.source_node_of(n).is_some_and(|a| a.kind() == "agent") { Self::center(n) } else { n.pos };
        (p.x as f64, p.y as f64)
    }

    /// Agents are drawn at a fixed size on screen per zoom level (like the
    /// mockups): their world size follows the zoom, around their centre.
    /// What is in a widget sits in its slot from the widget's corner, on
    /// the widget's canvas.
    pub(super) fn size_fleet_nodes(&mut self) {
        let z = self.camera.zoom;
        let (w, h) = super::fleetviz::form_px(z);
        let want = size(w / z, h / z);
        let moving = self.fleet_moving();
        let headers: HashMap<NodeAddr, (Point<f32>, Option<RegionKey>)> =
            self.fleet.widgets.iter().filter_map(|w| self.node_index(w.node).map(|i| (w.addr.clone(), (self.nodes[i].pos, self.nodes[i].project.clone())))).collect();
        let offsets = &self.fleet.item_offsets;
        for n in self.nodes.iter_mut() {
            let NodeKind::Source { node } = &n.kind else { continue };
            let agent = node.kind() == "agent";
            if agent && n.size != want {
                let c = Self::center(n);
                n.size = want;
                n.pos = point(c.x - want.width / 2., c.y - want.height / 2.);
            }
            let Some(widget) = &n.in_widget else { continue };
            let (Some(off), Some((at, project))) = (offsets.get(&n.id), headers.get(widget)) else { continue };
            n.project = project.clone();
            // A held item (its pin on its way) still follows its widget:
            // its offset is kept (`layout_widgets`), not its place.
            if moving.contains(&n.id) {
                continue;
            }
            n.pos = if agent { point(at.x + off.x - want.width / 2., at.y + off.y - want.height / 2.) } else { point(at.x + off.x, at.y + off.y) };
            n.auto_at = n.pos;
        }
    }

    /// Fleet widgets' cluster boxes, from where their agents are now.
    pub(super) fn layout_fleet_boxes(&mut self) {
        let mut out = HashMap::new();
        for w in self.fleet.widgets.iter().filter(|w| w.kind == super::widgets::WKind::Fleet) {
            let mut boxes = Vec::new();
            for c in &w.clusters {
                let pts: Vec<Point<f32>> = c
                    .agents
                    .iter()
                    .filter_map(|a| self.fleet.items.get(&(w.addr.clone(), a.clone())))
                    .filter_map(|id| self.node_index(*id))
                    .map(|i| Self::center(&self.nodes[i]))
                    .collect();
                if pts.is_empty() {
                    continue;
                }
                let (hx, hy) = (UX / 2. - 6., UY / 2. - 6.);
                let x0 = pts.iter().map(|p| p.x).fold(f32::MAX, f32::min) - hx;
                let x1 = pts.iter().map(|p| p.x).fold(f32::MIN, f32::max) + hx;
                let y0 = pts.iter().map(|p| p.y).fold(f32::MAX, f32::min) - hy - CLABEL + 8.;
                let y1 = pts.iter().map(|p| p.y).fold(f32::MIN, f32::max) + hy;
                boxes.push(ClusterBox { pos: point(x0, y0), size: size(x1 - x0, y1 - y0), label: c.label.clone(), live: c.live, needs: c.needs });
            }
            out.insert(w.addr.clone(), boxes);
        }
        self.fleet.cluster_boxes = out;
    }

    /// A thing placed on its own (an agent, a decision, a deploy target)
    /// back in its source's widgets: its entry removed, so they show it
    /// again. A drop on one of them (`Drop::Unplace`), or ⋯ → Back in its
    /// widgets and its ⌘K entry ([`Self::back_in_widgets`]). The caller has
    /// checked that the documents are read.
    fn unplace(&mut self, ni: usize, addr: &NodeAddr) {
        let r = NodeRef::source(addr.source.as_str(), addr.path.as_str());
        self.nodes[ni].hold_until = None;
        let Some(from) = self.nodes[ni].region.clone() else { return };
        let id = self.nodes[ni].id;
        let name = crate::remote::clean(&self.nodes[ni].title);
        self.fleet.unplacing.insert(r.clone(), Instant::now() + super::sync::HOLD);
        self.fleet.placing.remove(&r);
        self.fleet.placed.remove(&r);
        self.status = format!("{name}: back in the {} widgets", crate::remote::clean(&addr.source));
        let lanes = [writes::node_lane(&r), writes::region_lane(&from)];
        let tx = self.write_errors.clone();
        match self.state.clone() {
            Some(s) => self.write_thread("bg-layout", format!("{name} back in its widgets"), &lanes, async move {
                if let Err(e) = s.remove_entry(&r, &from).await {
                    let _ = tx.send((Some(id), format!("Not moved: {}", crate::remote::clean(&e.to_string())))).await;
                }
            }),
            #[cfg(test)]
            None => self.unsent.push(writes::Unsent::Unplace { node: r, from }),
            #[cfg(not(test))]
            None => {}
        }
        self.sync_fleet_nodes_after_save();
    }

    /// The source node `node_id` is placed on its own: not in a widget,
    /// with an entry of its own.
    pub(super) fn is_loose(&self, node_id: usize) -> bool {
        let Some(ni) = self.node_index(node_id) else { return false };
        let n = &self.nodes[ni];
        n.in_widget.is_none()
            && self
                .source_node_of(n)
                .is_some_and(|a| super::widgets::What::of(a).can_be_loose() && self.fleet.placed.contains(&NodeRef::source(a.source.as_str(), a.path.as_str())))
    }

    /// ⋯ → Back in its widgets (and ⌘K) on a thing placed on its own: its
    /// entry removed, as a drop on one of its source's widgets does. The
    /// way to clear a decision decided while on its own when no widget of
    /// its source is at hand.
    pub(super) fn back_in_widgets(&mut self, node_id: usize) {
        if !self.is_loose(node_id) {
            self.status = "Not placed on its own: it is in its widgets already".into();
            return;
        }
        let Some(ni) = self.node_index(node_id) else { return };
        let Some(addr) = self.source_node_of(&self.nodes[ni]).cloned() else { return };
        #[cfg(test)]
        let fixed = self.fixed_canvas.is_some();
        #[cfg(not(test))]
        let fixed = false;
        if self.state.is_none() && !fixed {
            self.status = super::sync::STILL_READING.into();
            return;
        }
        self.unplace(ni, &addr);
    }

    /// A drop (or arrange) of a source node, instead of `save_layout`'s.
    /// [`super::widgets::drop_rule`] decides; this makes the one write it
    /// names: a widget's place (its corner writes its size instead:
    /// `save_widget_size`), an item's pin in its widget, an agent, a
    /// decision or a deploy target placed on its own or back in its
    /// widgets, or nothing (a run; an item its widget carries; a deployment
    /// dragged out, or an item dropped on another widget, which goes back
    /// to its slot and says so). True when it was a source node.
    pub(super) fn fleet_save(&mut self, ni: usize) -> bool {
        use super::widgets::{Drop, What, Why, drop_rule};
        let Some(addr) = self.source_node_of(&self.nodes[ni]).cloned() else { return false };
        let r = NodeRef::source(addr.source.as_str(), addr.path.as_str());
        let n = &self.nodes[ni];
        let id = n.id;
        let home = n.in_widget.clone();
        let loose = home.is_none() && self.fleet.placed.contains(&r);
        let widget = is_widget_path(&addr.path);
        let landed = self.landed(&addr.source, home.as_ref(), Self::center(n));
        let widget_moving = home.as_ref().and_then(|h| self.widget_by_addr(h)).is_some_and(|w| self.fleet_moving().contains(&w.node));
        // An item not moved from its slot (or pin): a click, not a drop.
        let still = home.is_some() && (n.pos.x - n.auto_at.x).abs() <= 0.5 && (n.pos.y - n.auto_at.y).abs() <= 0.5;
        let name = crate::remote::clean(&n.title);
        let drop = drop_rule(What::of(&addr), home.is_some(), landed, loose, widget_moving);
        match drop {
            Drop::Nothing => return true,
            _ if still => return true,
            Drop::Back(why) => {
                self.nodes[ni].hold_until = None;
                self.status = match why {
                    Why::Deployment => format!("{name} went back to its place: a deployment stays beside its target in the widget"),
                    Why::OtherWidget => format!("{name} went back to its place: it can be pinned only in its own widget"),
                };
                return true;
            }
            _ => {}
        }
        let state = self.state.clone();
        // Where it lands is read from the state's documents (the headless
        // tests': theirs, and the writes are kept in `unsent`).
        #[cfg(test)]
        let fixed = self.fixed_canvas.clone();
        #[cfg(not(test))]
        let fixed: Option<Canvas> = None;
        if state.is_none() && fixed.is_none() {
            self.status = super::sync::STILL_READING.into();
            return true;
        }
        let tx = self.write_errors.clone();
        match drop {
            Drop::Pin => {
                self.pin_item(ni);
                return true;
            }
            Drop::Unplace => {
                self.unplace(ni, &addr);
                return true;
            }
            _ => {}
        }
        // `Place` (a widget; a thing placed on its own) or `Loosen` (an
        // agent, a decision or a deploy target dragged out of its widget).
        // The entry holds an agent's middle, anything else's corner; the
        // workspace it joins is the one its middle is in (a widget: its
        // corner, as before).
        let n = &self.nodes[ni];
        let agent = addr.kind() == "agent";
        let at = if agent { Self::center(n) } else { n.pos };
        let probe = if widget { n.pos } else { Self::center(n) };
        let moved = match (drop, widget) {
            (Drop::Loosen, _) => true,
            (_, true) if loose => n.saved.pos != Some(n.pos),
            (_, false) if loose => n.saved.pos.is_none_or(|p| (p.x - at.x).abs() > 0.5 || (p.y - at.y).abs() > 0.5),
            _ => n.pos != n.auto_at,
        };
        if !moved {
            return true;
        }
        let canvas = state.as_ref().map(|s| s.canvas()).or(fixed).unwrap_or_default();
        let target = match canvas.drop_target_in(probe.x as f64, probe.y as f64, self.project.as_ref()) {
            Some(k) if k.machine.is_local() => k,
            _ => self.project.clone().unwrap_or_else(|| RegionKey::home(Machine::Local)),
        };
        let mut unpin = None;
        if drop == Drop::Loosen {
            // Its pin in the widget it leaves goes with it.
            unpin = self.item_pin(id).map(|(w, path)| super::widgets::PinWrite { widget: w.addr, path, at: None });
            self.detach_from_widget(ni, &r);
            self.status = format!("{name} placed on its own (drop it on a {} widget to put it back)", crate::remote::clean(&addr.source));
        }
        self.nodes[ni].hold_until = Some(Instant::now() + super::sync::HOLD);
        let lanes = vec![writes::node_lane(&r), writes::region_lane(&target), writes::FLUSH_LANE.to_string()];
        let pt = (at.x as f64, at.y as f64);
        let r2 = r.clone();
        match state {
            Some(s) => self.write_thread("bg-layout", format!("the place of {name}"), &lanes, async move {
                if let Err(e) = super::sync::move_to(&s, &r2, &target, pt).await {
                    let _ = tx.send((Some(id), format!("Not moved: {}", crate::remote::clean(&e.to_string())))).await;
                }
            }),
            #[cfg(test)]
            None => self.unsent.push(writes::Unsent::Place { node: r2, target, at: pt }),
            #[cfg(not(test))]
            None => {}
        }
        self.flush_layout_soon(format!("the place of {name}"), vec![writes::node_lane(&r)]);
        if drop == Drop::Loosen {
            if let Some(p) = unpin {
                self.queue_pin(p);
            }
            self.sync_fleet_nodes_after_save();
        }
        true
    }

    /// Rebuild the source nodes after an agent left or rejoined its
    /// widgets: now, or at the end of the `save_layouts` under way, so the
    /// nodes after it in the batch are still where they were dropped.
    fn sync_fleet_nodes_after_save(&mut self) {
        if self.fleet.pin_batch.is_some() {
            self.fleet.sync_after_batch = true;
        } else {
            self.sync_fleet_nodes();
        }
    }

    /// Save several nodes dropped or arranged together (`save_layout` for
    /// each): pins among them are written at the end, one write per
    /// widget, and the source nodes rebuilt once after the last.
    pub(super) fn save_layouts(&mut self, ids: &[usize]) {
        let outer = self.fleet.pin_batch.is_none();
        if outer {
            self.fleet.pin_batch = Some(Vec::new());
        }
        for &id in ids {
            if let Some(i) = self.node_index(id) {
                self.save_layout(i);
            }
        }
        if outer && let Some(pins) = self.fleet.pin_batch.take() {
            self.write_pins(pins);
            if std::mem::take(&mut self.fleet.sync_after_batch) {
                self.sync_fleet_nodes();
            }
        }
    }

    /// Whether a source node needs the user, and why: a run node whose run
    /// needs them, or an agent whose run does while that run has no node.
    pub(super) fn source_attention(&self, n: &Node) -> Option<(String, u64)> {
        let a = self.source_node_of(n)?;
        let run_path = match a.kind() {
            "item" => return self.item_attention(n),
            "target" | "deployment" => return self.deploy_attention(n),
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
        let agent_node = self.source_node_index(&NodeAddr::new(&run.source, format!("agent/{agent}")));
        let project = agent_node.map(|i| self.nodes[i].project.clone()).unwrap_or_else(|| self.project.clone());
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
        let at = at.unwrap_or_else(|| self.free_run_spot(agent_node));
        let id = self.next_id;
        self.next_id += 1;
        let title = format!("{agent} · run {}", short_run(&run.path));
        let accent = m.runs.get(&run.path).map(run_tone).unwrap_or(Tone::TextDim);
        let mut n = Node::new(id, title, NodeKind::Source { node: run.clone() }, at, size(RUN_W, RUN_H), accent);
        n.badge = Some(run.source.clone());
        // On its agent's canvas.
        n.project = project;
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

    /// Right of the agent's widget (an agent placed on its own: right of
    /// it), level with the agent, below other run nodes on that canvas.
    fn free_run_spot(&self, agent: Option<usize>) -> Point<f32> {
        let a = agent.map(|i| &self.nodes[i]);
        let project = a.map_or(self.project.clone(), |n| n.project.clone());
        let r = a.and_then(|n| n.in_widget.as_ref()).and_then(|w| self.widget_by_addr(w)).and_then(|w| self.widget_rect(w));
        let x = match (&r, a) {
            (Some((p, s, _)), _) => p.x + s.width + 60.,
            (None, Some(n)) => n.pos.x + n.size.width + 60.,
            (None, None) => self.camera.screen_to_world(point(self.sidebar_width() + 60., 90.)).x,
        };
        let mut y = a.map_or_else(|| self.camera.screen_to_world(point(0., 90.)).y, |n| Self::center(n).y - 80.);
        let others: Vec<(f32, f32)> = self
            .fleet
            .open_runs
            .iter()
            .filter_map(|o| self.node_index(o.node))
            .filter(|&i| self.nodes[i].project == project)
            .map(|i| (self.nodes[i].pos.y, self.nodes[i].shown_size().height))
            .collect();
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
            "agent" => self.fly_to_agent(&addr, cx),
            "item" => self.fly_to_item(&addr, cx),
            "target" | "deployment" | "promotion" | "request" => self.open_deploy(&addr, cx),
            "alert" => self.fly_to_alert(&addr, cx),
            _ => self.status = format!("bgr open: {} isn't a run, an agent, an item, a deploy node or an alert", crate::remote::clean(node)),
        }
        cx.notify();
    }

    /// A HUD segment, the sidebar, ⌘K: pan and zoom to the agent (its
    /// card), on its canvas.
    pub(super) fn fly_to_agent(&mut self, agent: &NodeAddr, cx: &mut Context<Self>) {
        let Some(i) = self.source_node_index(agent) else {
            self.status = format!("{agent}: in no widget (its widgets' filters leave it out)");
            return;
        };
        let project = self.nodes[i].project.clone();
        if project != self.project {
            self.switch_project(project, cx);
            self.size_fleet_nodes();
        }
        let Some(i) = self.source_node_index(agent) else { return };
        let id = self.nodes[i].id;
        self.set_focused_node(Some(id));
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

    /// A spawn spec as a terminal, below the node it came from, focused
    /// once placed: on its host when that is one of hc's machines; else,
    /// when it names a host, here running `ssh -t` to it ([`ssh_argv`]);
    /// on this computer only when the user confirmed (`here_ok`), else held
    /// on the card with its argv.
    fn open_spawn(&mut self, node_id: usize, addr: &NodeAddr, s: &Spawn, here_ok: bool, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        let pos = point(self.nodes[ni].pos.x, self.nodes[ni].pos.y + self.nodes[ni].size.height + 40.);
        if s.argv.is_empty() {
            self.status = format!("the spawn spec from {addr} has no argv");
            return;
        }
        let argv = crate::remote::clean(&battleground_source::text::command(&s.argv));
        let resolved = self.spawn_machine(s);
        // A host hc doesn't have: reach it over ssh from a terminal here.
        let ssh = if resolved.is_none() { ssh_argv(s) } else { None };
        if resolved.is_none() && ssh.is_none() && !here_ok {
            let why = if s.host.is_empty() || s.host == "local" {
                "names no host".to_string()
            } else {
                format!("names {}, which isn't one of hc's machines", crate::remote::clean(&s.host))
            };
            self.status = format!("{addr}: the spawn spec {why}; it would run on this computer: {argv} · \"Run here\" on the card starts it");
            self.fleet.pending_spawn = Some((node_id, addr.clone(), s.clone()));
            return;
        }
        let machine = resolved.unwrap_or(Machine::Local);
        let place = match (&ssh, machine.is_local()) {
            (Some(_), _) => format!("{} over ssh", crate::remote::clean(&s.host)),
            (None, true) => "this computer".to_string(),
            (None, false) => crate::remote::clean(&s.host),
        };
        let note = format!(" on {place}: {argv}");
        if self.hc.is_none() {
            self.status = format!("not started: no herdr-core (not connected yet){note}");
            return;
        }
        // Over ssh the directory is on the far side (in the command).
        let cwd = s.cwd.clone().filter(|d| ssh.is_none() && (!machine.is_local() || std::path::Path::new(d).is_dir()));
        let mut spec = Spec { machine, argv: ssh.unwrap_or_else(|| s.argv.clone()), cwd, size: Some((100, 28)), ..Spec::default() };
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
            // No host: not ssh to a made-up one; held for "Run here".
            s.host.clear();
            let real = s.argv.join(" ");
            s.argv =
                vec!["/bin/sh".into(), "-c".into(), format!("printf '%s\\n' 'stand-in for: {real}' 'same settings, MCP config and system prompt as the headless run'; exec cat")];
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

/// A spawn spec whose host isn't one of hc's machines, as the argv of a
/// terminal here that runs it there over ssh:
/// `ssh -t -- <host> 'cd <cwd> && <argv>; exec "${SHELL:-/bin/sh}" -l'`.
/// The agent's command runs on its host, as "Step in" promises, and when it
/// ends a login shell there keeps the terminal open. `None` when the host
/// is empty, `local`, or not a plain host name (so it can never be read as
/// an ssh option), or a word holds a control character (the far shell is
/// unknown, so it can't be quoted safely).
pub fn ssh_argv(s: &Spawn) -> Option<Vec<String>> {
    let h = s.host.as_str();
    let plain = h != "local" && (1..=253).contains(&h.len()) && !h.starts_with(['-', '.']) && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
    if !plain || s.argv.is_empty() {
        return None;
    }
    let q = |w: &str| battleground_state::resume::quote(w, false);
    let cmd = s.argv.iter().map(|w| q(w)).collect::<Option<Vec<_>>>()?.join(" ");
    let cd = match &s.cwd {
        Some(d) => format!("cd {} && ", q(d)?),
        None => String::new(),
    };
    Some(vec!["ssh".into(), "-t".into(), "--".into(), h.into(), format!("{cd}{cmd}; exec \"${{SHELL:-/bin/sh}}\" -l")])
}

/// The first 8 characters of a run id.
pub fn short_run(path: &str) -> String {
    battleground_source::text::short_id(path, 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(host: &str, argv: &[&str], cwd: Option<&str>) -> Spawn {
        Spawn { host: host.into(), argv: argv.iter().map(|a| a.to_string()).collect(), cwd: cwd.map(Into::into), ..Spawn::default() }
    }

    #[test]
    fn a_source_switched_off_is_not_started_and_offers_no_ask_rows() {
        use battleground_source::{Agent, Model};
        let names = ["portal".to_string(), "staging".to_string()];
        let off: HashSet<String> = ["staging".to_string()].into();
        let on = enabled(names.iter().map(String::as_str), &off);
        assert_eq!(on, ["portal"]);
        // Only the sources that are on have models, so only their agents can be asked.
        let mut m = Model::default();
        m.upsert_agent(Agent { id: "agent/x".into(), name: "x".into(), actions: vec![super::super::ask::ACTION.into()], ..Agent::default() });
        let models: Vec<(&str, &Model)> = on.iter().map(|n| (n.as_str(), &m)).collect();
        let rows = super::super::ask::rows(&models);
        assert!(rows.iter().all(|r| r.source == "portal") && rows.len() == 1);
        assert!(enabled(names.iter().map(String::as_str), &names.iter().cloned().collect()).is_empty());
    }

    #[test]
    fn ssh_runs_the_command_on_the_host_then_a_login_shell() {
        let s = spec("netc-man-staging-private-app-1", &["/nix/store/x-agent/bin/agent-interactive", "--resume", "a62a"], Some("/var/lib/agent o11y"));
        assert_eq!(
            ssh_argv(&s).unwrap(),
            [
                "ssh",
                "-t",
                "--",
                "netc-man-staging-private-app-1",
                r#"cd '/var/lib/agent o11y' && /nix/store/x-agent/bin/agent-interactive --resume a62a; exec "${SHELL:-/bin/sh}" -l"#
            ]
        );
        let s = spec("box.tail.ts.net", &["it's"], None);
        assert_eq!(ssh_argv(&s).unwrap()[4], r#"'it'\''s'; exec "${SHELL:-/bin/sh}" -l"#);
    }

    #[test]
    fn ssh_only_for_a_plain_host_name() {
        for host in ["", "local", "-oProxyCommand=touch /tmp/x", ".box", "user@box", "box;rm", "box name", "box\n"] {
            assert_eq!(ssh_argv(&spec(host, &["a"], None)), None, "{host:?}");
        }
        assert_eq!(ssh_argv(&spec(&"a".repeat(254), &["a"], None)), None);
        assert_eq!(ssh_argv(&spec("box", &[], None)), None);
        assert_eq!(ssh_argv(&spec("box", &["a\u{1b}[2J"], None)), None);
        assert_eq!(ssh_argv(&spec("box", &["a"], Some("/x\ny"))), None);
    }
}

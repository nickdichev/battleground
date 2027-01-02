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
//!   and with `kind:` which deployments show beside them; alerts by name,
//!   state, severity and label.
//! - **A source with no widget** has one anyway, on the Inbox (not saved
//!   until it is moved, resized or filtered), so turning a source on shows
//!   something.
//! - **The widget's node is its whole frame.** It is grabbed, ⇧-clicked,
//!   lassoed and wanded by its header strip, as a workspace is by its
//!   label; its corner resizes it (`Drag::Resize`); its body is canvas
//!   ([`part_at`]). Arrange, selection bounds and workspace fitting read
//!   the node's size, which is the frame.
//! - Items in a widget are nodes of their own (one per widget they are in),
//!   placed from the widget's corner each frame, so they follow a drag.
//!   Each sits in the slot the flow gives it until it is dropped somewhere
//!   else inside the frame: then it is **pinned** there (`items` on the
//!   widget's entry, an offset from its corner) and leaves the flow. What a
//!   drop does is one pure function, [`drop_rule`]: an agent, a decision,
//!   a deploy target or an alert dragged out of its widget is placed on its own (an
//!   entry of its own, which the widgets of its source then leave out); a
//!   deployment dragged out goes back to its slot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use battleground_hcclient::Machine;
use battleground_source::viz::{AgentViz, Class, FleetViz, Kpis, State};
use battleground_source::{Deployment, Model, NodeAddr, Target};
use battleground_state::{Canvas, LayoutChange, NodeRef, NodeWhat, RegionKey};
use gpui::{AnyElement, Context, Point, Size, div, point, prelude::*, px, rgb, size};

use super::fleet::{CLABEL, CLUSTER_GAP, CPAD, FLEET_PATH, KPI_H, LABEL_H, PAD, UX, UY};
use super::wfilter::Filter;
use super::{CanvasView, Key, Node, NodeKind, alerts, deploys, desk, writes};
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

/// What was dropped, for [`drop_rule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// A widget (its frame).
    Widget,
    Agent,
    /// A decision card (`item/…`).
    Decision,
    /// A deploy target's card (`target/…`).
    Target,
    /// A deployment's card (`deployment/…`): shown beside its target while
    /// it runs, so never placed on its own.
    Deployment,
    /// A SigNoz alert's card (`alert/…`).
    Alert,
    Run,
    /// Anything else a source sent.
    Other,
}

impl What {
    /// What may be placed on its own, outside every widget of its source.
    pub fn can_be_loose(self) -> bool {
        matches!(self, What::Agent | What::Decision | What::Target | What::Alert)
    }

    pub fn of(a: &NodeAddr) -> What {
        if is_widget_path(&a.path) {
            return What::Widget;
        }
        match a.kind() {
            "agent" => What::Agent,
            "item" => What::Decision,
            "target" => What::Target,
            "deployment" => What::Deployment,
            "alert" => What::Alert,
            "run" => What::Run,
            _ => What::Other,
        }
    }
}

/// Where a dragged source node was let go (its middle), for [`drop_rule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landed {
    /// Inside the frame of the widget it is in. For a thing placed on its
    /// own (no widget): on a widget of its source.
    InItsFrame,
    /// On another widget of its source, not its own.
    OnAnother,
    Elsewhere,
}

/// Why an item went back to its slot (said on the status line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A deployment stays beside its target in its widget (it goes when it
    /// finishes, as a run does).
    Deployment,
    /// Dropped on another widget of its source: an item is pinned only in
    /// its own.
    OtherWidget,
}

/// The one write a drop makes (`fleet_save` makes it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    /// Nothing: a run, or an item its widget carries.
    Nothing,
    /// Its entry's place: a widget, or a thing placed on its own.
    Place,
    /// Pinned where it is: `ItemAt` on its widget's entry.
    Pin,
    /// Placed on its own (an agent, a decision, a deploy target): its own
    /// entry, and its pin (if any) taken out of its widget's entry.
    Loosen,
    /// A thing placed on its own, dropped on a widget of its source: its
    /// entry removed, so the widgets show it again.
    Unplace,
    /// Back to its slot (or its pin); nothing is written.
    Back(Why),
}

/// What a drop of a source node does (`docs/design/sources.md`, "What
/// `fleet_save` does"): `what` it is, whether it is an item `in_widget`,
/// where it `landed`, whether it is `loose` (placed on its own: an entry
/// of its own), and whether its widget moves with it (`widget_moving`).
pub fn drop_rule(what: What, in_widget: bool, landed: Landed, loose: bool, widget_moving: bool) -> Drop {
    match what {
        What::Run => Drop::Nothing,
        What::Widget => Drop::Place,
        _ if in_widget && widget_moving => Drop::Nothing,
        _ if in_widget => match landed {
            Landed::InItsFrame => Drop::Pin,
            Landed::OnAnother => Drop::Back(Why::OtherWidget),
            Landed::Elsewhere if what.can_be_loose() => Drop::Loosen,
            Landed::Elsewhere => Drop::Back(Why::Deployment),
        },
        _ if loose => match landed {
            Landed::InItsFrame | Landed::OnAnother => Drop::Unplace,
            Landed::Elsewhere => Drop::Place,
        },
        // A thing whose entry is on its way out (not yet read): placed.
        _ if what.can_be_loose() => Drop::Place,
        _ => Drop::Nothing,
    }
}

/// Half an agent's slot: how far a pinned agent's middle stays from the
/// frame's sides, and how much below it the frame's height covers.
const AGENT_HALF: (f32, f32) = (UX / 2. - 6., UY / 2. - 6.);

/// Where a pin is drawn in a frame `width` wide: inside it and below its
/// strip (the saved offset is kept). `size`: `None` for an agent, whose
/// offset is its middle.
pub fn pin_drawn(off: Point<f32>, size: Option<Size<f32>>, width: f32) -> Point<f32> {
    match size {
        None => point(off.x.min(width - AGENT_HALF.0).max(AGENT_HALF.0), off.y.max(LABEL_H + AGENT_HALF.1)),
        Some(s) => point(off.x.min(width - s.width).max(0.), off.y.max(LABEL_H)),
    }
}

/// How far down its frame a pin drawn at `off` reaches.
pub fn pin_bottom(off: Point<f32>, size: Option<Size<f32>>) -> f32 {
    match size {
        None => off.y + AGENT_HALF.1,
        Some(s) => off.y + s.height,
    }
}

/// A pin to write: on `widget`'s entry, for the item at `path`, at an
/// offset from the widget's corner (`None`: taken out).
#[derive(Clone, Debug)]
pub struct PinWrite {
    pub widget: NodeAddr,
    pub path: String,
    pub at: Option<Point<f32>>,
}

/// Space between widgets stacked on the Inbox.
const STACK_GAP: f32 = 80.;

/// What a source's widget shows, from the topic it joins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WKind {
    Fleet,
    Desk,
    Deploys,
    Alerts,
}

impl WKind {
    pub fn of_topic(topic: &str) -> Option<WKind> {
        match topic {
            "fleet" => Some(WKind::Fleet),
            "queue" => Some(WKind::Desk),
            "deploys" => Some(WKind::Deploys),
            "signoz" => Some(WKind::Alerts),
            _ => None,
        }
    }

    /// Its name in titles and in `wfilter::keys`.
    pub fn word(self) -> &'static str {
        match self {
            WKind::Fleet => "fleet",
            WKind::Desk => "desk",
            WKind::Deploys => "deploys",
            WKind::Alerts => "alerts",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            WKind::Fleet => "fleet",
            WKind::Desk => "decisions",
            WKind::Deploys => "deploys",
            WKind::Alerts => "alerts",
        }
    }
}

/// A widget path: `fleet` (the first, older key) or `widget/<id>`.
pub fn is_widget_path(path: &str) -> bool {
    path == FLEET_PATH || path.starts_with("widget/")
}

/// A saved widget's frame, filter and pins, as its entry says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetCfg {
    pub w: Option<f32>,
    pub h: Option<f32>,
    pub filter: String,
    /// Pinned items, by path: offsets from the frame's corner (an agent:
    /// its middle). Kept whether or not the thing is listed.
    pub items: BTreeMap<String, Point<f32>>,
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
    /// At its pin, not in the flow.
    pinned: bool,
}

/// The pins a widget's layout is given: offsets by item path.
type Pins = BTreeMap<String, Point<f32>>;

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
/// columns as fit and wrap onto new rows. A pinned agent sits at its pin,
/// out of the flow and out of its cluster's box.
fn lay_fleet(name: &str, v: &FleetViz, f: &Filter, placed: &HashSet<NodeRef>, pins: &Pins, width: Option<f32>) -> Laid {
    let row_top = LABEL_H + KPI_H + 16.;
    let mut items = Vec::new();
    let mut clusters = Vec::new();
    let mut shown: Vec<&AgentViz> = Vec::new();
    let avail = width.map(|w| (w - 2. * PAD).max(UX + 2. * CPAD));
    let (mut x, mut y, mut shelf, mut right) = (PAD, row_top, 0f32, PAD);
    for c in &v.clusters {
        let listed = c.agents.iter().filter_map(|&i| v.agents.get(i)).filter(|a| !placed.contains(&NodeRef::source(name, a.path.as_str())) && agent_passes(f, a));
        let (pinned, members): (Vec<&AgentViz>, Vec<&AgentViz>) = listed.partition(|a| pins.contains_key(a.path.as_str()));
        for a in &pinned {
            let off = pins.get(a.path.as_str()).copied().unwrap_or_default();
            items.push(ItemSpec { addr: NodeAddr::new(name, a.path.as_str()), off, size: None, title: a.name.clone(), tone: super::fleetviz::state_tone(a.state), pinned: true });
        }
        shown.extend(pinned);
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
            items.push(ItemSpec { addr: addr.clone(), off, size: None, title: a.name.clone(), tone: super::fleetviz::state_tone(a.state), pinned: false });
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

/// A decision card's colour: faint when sent back or decided (answered,
/// withdrawn: only one placed on its own is drawn then), else its
/// urgency's.
fn decision_tone(it: &battleground_source::Item) -> Tone {
    if it.state == "sent_back" || !it.is_active() { Tone::TextFaint } else { desk::urgency_tone(&it.urgency) }
}

/// The size of a card that can be placed on its own (a decision, a deploy
/// target, an alert): the size it has in its widget. `None` for anything else.
pub fn loose_size(a: &NodeAddr) -> Option<Size<f32>> {
    match a.kind() {
        "item" => Some(size(desk::ITEM_W, desk::ITEM_H)),
        "target" => Some(size(deploys::CARD_W, deploys::CARD_H)),
        "alert" => Some(size(alerts::CARD_W, alerts::CARD_H)),
        _ => None,
    }
}

/// An alerts widget (`alerts.rs`): the alerts it shows, firing first, in
/// as many columns as fit (two with no width); a recovered one stays,
/// faint, for ten minutes. A pinned one sits at its pin, one placed on its
/// own (in `placed`) is left out, and the rest close the gap. `connected`:
/// whether "nothing firing" can be said.
#[allow(clippy::too_many_arguments, reason = "the layouts share one shape; `now` and `connected` are what alerts add")]
fn lay_alerts(name: &str, m: &Model, f: &Filter, placed: &HashSet<NodeRef>, pins: &Pins, width: Option<f32>, now: f64, connected: bool) -> Laid {
    use alerts::{CARD_H, CARD_W, COLS, GAP};
    let mut shown: Vec<&battleground_source::Alert> = m
        .alerts
        .values()
        .filter(|a| alerts::shown_at(a, now))
        .filter(|a| !placed.contains(&NodeRef::source(name, a.id.as_str())))
        .filter(|a| {
            f.matches(
                |k| match k {
                    None => Some(vec![a.name.clone()]),
                    Some("state") => Some(vec![a.state.clone()]),
                    Some("severity") => Some(vec![a.severity.clone()]),
                    Some("label") => Some(alerts::label_words(a)),
                    Some(_) => None,
                },
                &[],
            )
        })
        .collect();
    shown.sort_by(|a, b| alerts::order(a, b));
    let cols = width.map_or(COLS, |w| (((w - 2. * PAD + GAP) / (CARD_W + GAP)).floor() as usize).max(1));
    let row_top = LABEL_H + 12.;
    let spec = |a: &battleground_source::Alert, off: Point<f32>, pinned: bool| ItemSpec {
        addr: NodeAddr::new(name, a.id.as_str()),
        off,
        size: Some(size(CARD_W, CARD_H)),
        title: crate::remote::clean(if a.name.is_empty() { a.rule_id.as_str() } else { a.name.as_str() }),
        tone: alerts::alert_tone(a),
        pinned,
    };
    let (pinned, flow): (Vec<&battleground_source::Alert>, Vec<&battleground_source::Alert>) = shown.iter().copied().partition(|a| pins.contains_key(a.id.as_str()));
    let mut items: Vec<ItemSpec> = pinned.iter().map(|a| spec(a, pins.get(a.id.as_str()).copied().unwrap_or_default(), true)).collect();
    items.extend(flow.iter().enumerate().map(|(k, a)| spec(a, point(PAD + (k % cols) as f32 * (CARD_W + GAP), row_top + (k / cols) as f32 * (CARD_H + GAP)), false)));
    let rows = flow.len().div_ceil(cols).max(1);
    let used = flow.len().clamp(1, cols);
    let content = size(width.unwrap_or(2. * PAD + used as f32 * CARD_W + (used - 1) as f32 * GAP).max(560.), row_top + rows as f32 * (CARD_H + GAP) - GAP + PAD);
    let firing = shown.iter().filter(|a| a.state == "firing").count();
    let pending = shown.iter().filter(|a| a.state == "pending").count();
    let mut summary = vec![(format!("{firing} firing"), if firing > 0 { super::fleetviz::pal::fail() } else { super::fleetviz::pal::dim() })];
    if pending > 0 {
        summary.push((format!("{pending} pending"), super::fleetviz::pal::run()));
    }
    let empty = shown.is_empty().then(|| {
        if !connected {
            "Not connected: SigNoz's alerts are unknown.".to_string()
        } else if !f.is_empty() {
            "No alert matches the filter.".to_string()
        } else if m.alerts.values().any(|a| a.is_active()) {
            "Every alert is placed on its own.".to_string()
        } else {
            "Nothing firing.".to_string()
        }
    });
    Laid { count: shown.len(), needs: 0, items, content, summary, kpis: None, clusters: Vec::new(), empty }
}

/// A desk widget: the open and sent-back decisions it shows, urgent first,
/// in as many columns as fit (three with no width). A pinned one sits at
/// its pin, and the rest close the gap. One placed on its own (in
/// `placed`) is left out, as a fleet widget leaves out such an agent.
fn lay_desk(name: &str, m: &Model, f: &Filter, placed: &HashSet<NodeRef>, pins: &Pins, width: Option<f32>) -> Laid {
    use desk::{GAP, ITEM_H, ITEM_W};
    let items_in: Vec<&battleground_source::Item> = m
        .active_items()
        .into_iter()
        .filter(|it| !placed.contains(&NodeRef::source(name, it.id.as_str())))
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
    let spec = |it: &battleground_source::Item, off: Point<f32>, pinned: bool| ItemSpec {
        addr: NodeAddr::new(name, it.id.as_str()),
        off,
        size: Some(size(ITEM_W, ITEM_H)),
        title: crate::remote::clean(&it.title),
        tone: decision_tone(it),
        pinned,
    };
    let (pinned, flow): (Vec<&battleground_source::Item>, Vec<&battleground_source::Item>) = items_in.iter().copied().partition(|it| pins.contains_key(it.id.as_str()));
    let mut items: Vec<ItemSpec> = pinned.iter().map(|it| spec(it, pins.get(it.id.as_str()).copied().unwrap_or_default(), true)).collect();
    items.extend(flow.iter().enumerate().map(|(k, it)| spec(it, point(PAD + (k % cols) as f32 * (ITEM_W + GAP), row_top + (k / cols) as f32 * (ITEM_H + GAP)), false)));
    let rows = flow.len().div_ceil(cols).max(1);
    let used = flow.len().clamp(1, cols);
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
    /// one another beside the card. A pinned card (a target's or a
    /// deployment's) sits at its pin; a row keeps its place for what is
    /// left in it, and goes when nothing is. A target placed on its own (in
    /// `placed`) is left out (not drawn, not counted), as a pinned card is
    /// left out of its row: its deployments stay in the widget.
    fn lay_deploys(&self, name: &str, m: &Model, f: &Filter, placed: &HashSet<NodeRef>, pins: &Pins, width: Option<f32>) -> Laid {
        use deploys::{CARD_H, CARD_W, DEPLOY_H, DEPLOY_W, GAP};
        let mut targets: Vec<&Target> = m.targets.values().filter(|t| self.target_passes(f, m, t)).collect();
        targets.sort_by(|a, b| b.is_production().cmp(&a.is_production()).then_with(|| a.name.cmp(&b.name)));
        let kinds = f.only("kind");
        let per_line = width.map(|w| (((w - 2. * PAD - CARD_W) / (DEPLOY_W + GAP)).floor() as usize).max(1));
        let row_top = LABEL_H + 12.;
        let mut y = row_top;
        let mut items = Vec::new();
        let (mut widest, mut deploying, mut flagged, mut count) = (0usize, 0usize, 0usize, 0usize);
        for t in &targets {
            let tone = self.target_tone(m, t);
            let loose = placed.contains(&NodeRef::source(name, t.id.as_str()));
            if !loose {
                count += 1;
                if tone == Tone::Err {
                    flagged += 1;
                }
            }
            let card = |off: Point<f32>, pinned: bool| ItemSpec {
                addr: NodeAddr::new(name, t.id.as_str()),
                off,
                size: Some(size(CARD_W, CARD_H)),
                title: crate::remote::clean(&t.name),
                tone,
                pinned,
            };
            let target_pin = pins.get(t.id.as_str()).copied();
            let shown: Vec<&Deployment> = m
                .deployments_of(&t.name)
                .into_iter()
                .filter(|d| !d.is_final() || self.deploys.opened.iter().any(|o| o.source == name && o.path == d.id))
                .filter(|d| kinds.is_empty() || kinds.matches(|k| (k == Some("kind")).then(|| vec![d.deployment_kind.clone()]), &[]))
                .collect();
            deploying += shown.iter().filter(|d| !d.is_final()).count();
            let deployment = |d: &Deployment, off: Point<f32>, pinned: bool| {
                let title = crate::remote::clean(&format!("{} {} · {}", d.deployment_kind, t.name, d.commit.as_deref().map(battleground_source::deploys::short).unwrap_or("")));
                ItemSpec { addr: NodeAddr::new(name, d.id.as_str()), off, size: Some(size(DEPLOY_W, DEPLOY_H)), title, tone: deploys::deployment_tone(d), pinned }
            };
            let (pinned, shown): (Vec<&Deployment>, Vec<&Deployment>) = shown.into_iter().partition(|d| pins.contains_key(d.id.as_str()));
            for d in &pinned {
                items.push(deployment(d, pins.get(d.id.as_str()).copied().unwrap_or_default(), true));
            }
            match target_pin {
                _ if loose => {}
                Some(p) => items.push(card(p, true)),
                None => items.push(card(point(PAD, y), false)),
            }
            // A row whose card is pinned or placed on its own goes when
            // nothing is left in it.
            if (loose || target_pin.is_some()) && shown.is_empty() {
                continue;
            }
            let line = per_line.unwrap_or(shown.len().max(1));
            for (j, d) in shown.iter().enumerate() {
                let at = point(PAD + CARD_W + GAP + (j % line) as f32 * (DEPLOY_W + GAP), y + (j / line) as f32 * (DEPLOY_H + GAP));
                items.push(deployment(d, at, false));
            }
            widest = widest.max(shown.len().min(line));
            let lines = shown.len().div_ceil(line).max(1);
            y += (lines as f32 * (DEPLOY_H + GAP) - GAP).max(CARD_H) + GAP;
        }
        // No row (no targets, or every one pinned): room for the empty line.
        let bottom = if y <= row_top { row_top + 60. } else { y - GAP };
        let content = size(width.unwrap_or(2. * PAD + CARD_W + widest as f32 * (DEPLOY_W + GAP)).max(560.), bottom + PAD);
        let mut summary = vec![(format!("{deploying} deploying"), super::fleetviz::pal::dim())];
        if flagged > 0 {
            summary.push((format!("{flagged} need you"), super::fleetviz::pal::fail()));
        }
        if m.fenced {
            summary.push(("restore fence holds".into(), super::fleetviz::pal::timeout()));
        }
        // Said only over an empty body (a loose target's deployments may be there).
        let empty = (count == 0 && items.is_empty()).then(|| {
            if !targets.is_empty() {
                "Every target is placed on its own.".to_string()
            } else if f.is_empty() {
                "No targets yet.".to_string()
            } else {
                "No target matches the filter.".to_string()
            }
        });
        Laid { count, needs: flagged, items, content, summary, kpis: None, clusters: Vec::new(), empty }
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
                let items = l.items.iter().map(|(p, at)| (p.clone(), point(at.x as f32, at.y as f32))).collect();
                cfg.insert(n.r.clone(), WidgetCfg { w: l.w.map(|v| v as f32), h: l.h.map(|v| v as f32), filter: l.filter.clone().unwrap_or_default(), items });
            }
        }
        self.fleet.widget_cfg = cfg;
    }

    /// A widget's frame and filter: what we last wrote (until the read
    /// says it, or it expires), else its entry's.
    fn cfg_of(&self, r: &NodeRef) -> WidgetCfg {
        if let Some((c, until)) = self.fleet.cfg_pending.get(r)
            && *until > Instant::now()
        {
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
        // A held item (its pin on its way) keeps the offset it was given.
        let before = std::mem::take(&mut self.fleet.item_offsets);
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
                    WKind::Fleet => lay_fleet(&name, v.as_deref().expect("checked"), &f, &self.fleet.placed, &cfg.items, width),
                    WKind::Desk => lay_desk(&name, &m, &f, &self.fleet.placed, &cfg.items, width),
                    WKind::Deploys => self.lay_deploys(&name, &m, &f, &self.fleet.placed, &cfg.items, width),
                    WKind::Alerts => lay_alerts(&name, &m, &f, &self.fleet.placed, &cfg.items, width, super::fleet::now_secs(), !down),
                };
                let frame_w = width.unwrap_or(laid.content.width).max(MIN_W);
                // Pins are drawn inside the frame (their saved offsets are
                // kept), and the frame is never shorter than the flow and
                // every pin drawn.
                let offs: Vec<Point<f32>> = laid.items.iter().map(|it| if it.pinned { pin_drawn(it.off, it.size, frame_w) } else { it.off }).collect();
                let pins_h = laid.items.iter().zip(&offs).filter(|(it, _)| it.pinned).map(|(it, off)| pin_bottom(*off, it.size) + PAD).fold(0f32, f32::max);
                let min_h = laid.content.height.max(pins_h);
                let frame = size(frame_w, resizing.map(|s| s.height).or(cfg.h).unwrap_or(0.).max(min_h));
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
                for (it, off) in laid.items.iter().zip(offs) {
                    let id = self.ensure_item_node(&addr, it);
                    keep.insert(id);
                    let held = self.node_index(id).is_some_and(|i| self.nodes[i].held(now));
                    let off = before.get(&id).copied().filter(|_| held).unwrap_or(off);
                    self.fleet.item_offsets.insert(id, off);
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
    /// being dragged and has moved (`Drag::Resize`'s `asked`). Only the drag
    /// holds it: a drag dropped midway leaves the widget as saved.
    fn widget_resizing(&self, node_id: usize) -> Option<Size<f32>> {
        match self.drag {
            Some(super::Drag::Resize { index, asked }) => asked.filter(|_| self.nodes.get(index).is_some_and(|n| n.id == node_id)),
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

    /// Dragging a widget's corner (`Drag::Resize`, whose `asked` is already
    /// set): its new frame, laid out again now. Returns the node's index
    /// afterwards (laying out may remove nodes before it).
    pub(super) fn resize_widget_to(&mut self, ni: usize) -> Option<usize> {
        let id = self.nodes[ni].id;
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

    /// A widget's corner let go after it moved: write `want`, the size it
    /// asked for, as `Extent` (placing a stand-in first), then lay the
    /// frame out from it. The height written is the one asked for, so the
    /// frame shrinks again when its contents do.
    pub(super) fn save_widget_size(&mut self, ni: usize, want: Size<f32>) {
        let id = self.nodes[ni].id;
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
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        let changes: Vec<LayoutChange> = [
            cfg.w.map(|ww| LayoutChange::Extent { w: ww as f64, h: cfg.h.unwrap_or(0.).max(1.) as f64 }),
            Some(LayoutChange::Filter(Some(cfg.filter.clone()).filter(|f| !f.is_empty()))),
        ]
        .into_iter()
        .flatten()
        .collect();
        if self.state.is_none() {
            self.write_entry(w, changes, what);
            self.status = super::sync::STILL_READING.into();
            return;
        }
        self.fleet.cfg_pending.insert(r, (cfg, Instant::now() + super::sync::HOLD * 2));
        self.write_entry(w, changes, what);
    }

    /// Whether a widget's entry can be written now: the documents are read
    /// (the headless tests: theirs, and the writes are kept in `unsent`).
    /// Else says so.
    fn can_write_widgets(&mut self) -> bool {
        #[cfg(test)]
        let fixed = self.fixed_canvas.is_some();
        #[cfg(not(test))]
        let fixed = false;
        if self.state.is_none() && !fixed {
            self.status = super::sync::STILL_READING.into();
            return false;
        }
        true
    }

    /// Write `changes` to a widget's entry, on its lane; a stand-in is
    /// placed first (where it is, on the canvas it is on), which makes it
    /// a widget of its own. With no `State` (the headless tests) the write
    /// is kept in `unsent`.
    fn write_entry(&mut self, w: &Inst, changes: Vec<LayoutChange>, what: String) {
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::Layout { node: r, saved: w.saved, changes });
            return;
        };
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
        let r2 = r.clone();
        self.write_thread("bg-layout", what.clone(), &lanes, async move {
            if let Some(target) = place
                && let Err(e) = super::sync::move_to(&s, &r2, &target, at).await
            {
                let _ = tx.send((Some(id), format!("Not saved: {}", crate::remote::clean(&e.to_string())))).await;
                return;
            }
            for c in changes {
                s.set_layout(&r2, c);
            }
        });
        self.flush_layout_soon(what, vec![writes::node_lane(&r)]);
    }

    /// How many pins a widget keeps (drawn or not).
    pub(super) fn widget_pins(&self, w: &Inst) -> usize {
        self.cfg_of(&NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str())).items.len()
    }

    /// The item node `node_id` and the path it is pinned by in its widget,
    /// if it is pinned there.
    pub(super) fn item_pin(&self, node_id: usize) -> Option<(Inst, String)> {
        let n = &self.nodes[self.node_index(node_id)?];
        let w = self.widget_by_addr(n.in_widget.as_ref()?)?;
        let path = self.source_node_of(n)?.path.clone();
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        self.cfg_of(&r).items.contains_key(&path).then(|| (w.clone(), path))
    }

    /// Where a source node dropped with its middle at `at` landed: inside
    /// its own widget's frame (`home`), on another widget of its source
    /// (for a thing with no widget: on any of them), or elsewhere.
    pub(super) fn landed(&self, source: &str, home: Option<&NodeAddr>, at: Point<f32>) -> Landed {
        let inside =
            |w: &Inst| self.widget_rect(w).is_some_and(|(p, s, project)| project == self.project && at.x >= p.x && at.x <= p.x + s.width && at.y >= p.y && at.y <= p.y + s.height);
        match home {
            Some(h) if self.widget_by_addr(h).is_some_and(inside) => Landed::InItsFrame,
            Some(h) if self.fleet.widgets.iter().any(|w| w.addr.source == source && &w.addr != h && inside(w)) => Landed::OnAnother,
            None if self.fleet.widgets.iter().any(|w| w.addr.source == source && inside(w)) => Landed::InItsFrame,
            _ => Landed::Elsewhere,
        }
    }

    /// Item `ni` dropped inside its widget's frame: pinned where it is (as
    /// it is drawn there), held until its write lands.
    pub(super) fn pin_item(&mut self, ni: usize) {
        let n = &self.nodes[ni];
        let (Some(home), Some(addr)) = (n.in_widget.clone(), self.source_node_of(n).cloned()) else { return };
        let Some((wp, ws, _)) = self.widget_by_addr(&home).and_then(|w| self.widget_rect(w)) else { return };
        let agent = addr.kind() == "agent";
        let p = if agent { Self::center(n) } else { n.pos };
        let off = pin_drawn(point(p.x - wp.x, p.y - wp.y), (!agent).then_some(n.size), ws.width);
        let (id, name) = (n.id, crate::remote::clean(&n.title));
        self.fleet.item_offsets.insert(id, off);
        self.nodes[ni].hold_until = Some(Instant::now() + super::sync::HOLD);
        self.queue_pin(PinWrite { widget: home, path: addr.path.clone(), at: Some(off) });
        self.status = format!("{name} pinned here (⋯ → Back to its slot)");
    }

    /// A pin to write now, or with the others of the drop or arrangement
    /// being saved (`save_layouts`): one write per widget.
    pub(super) fn queue_pin(&mut self, p: PinWrite) {
        match &mut self.fleet.pin_batch {
            Some(b) => b.push(p),
            None => self.write_pins(vec![p]),
        }
    }

    /// Write pins, one write of `ItemAt`s per widget (placing a stand-in
    /// first), shown at once (`cfg_pending`), then lay the widgets out.
    pub(super) fn write_pins(&mut self, pins: Vec<PinWrite>) {
        if pins.is_empty() || !self.can_write_widgets() {
            return;
        }
        let mut by: Vec<(NodeAddr, Vec<PinWrite>)> = Vec::new();
        for p in pins {
            match by.iter_mut().find(|(w, _)| *w == p.widget) {
                Some((_, g)) => g.push(p),
                None => by.push((p.widget.clone(), vec![p])),
            }
        }
        for (widget, group) in by {
            let Some(w) = self.widget_by_addr(&widget).cloned() else { continue };
            let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
            let mut cfg = self.cfg_of(&r);
            let mut changes = Vec::new();
            for p in &group {
                match p.at {
                    Some(a) => cfg.items.insert(p.path.clone(), a),
                    None => cfg.items.remove(&p.path),
                };
                changes.push(LayoutChange::ItemAt { path: p.path.clone(), at: p.at.map(|a| (a.x as f64, a.y as f64)) });
            }
            self.fleet.cfg_pending.insert(r, (cfg, Instant::now() + super::sync::HOLD * 2));
            let what = match group.len() {
                1 => format!("a pin in {}", w.label),
                k => format!("{k} pins in {}", w.label),
            };
            self.write_entry(&w, changes, what);
        }
        self.relayout_widgets();
    }

    /// ⋯ → Back to its slot on a pinned item: its pin taken out.
    pub(super) fn unpin_item(&mut self, node_id: usize) {
        let Some((w, path)) = self.item_pin(node_id) else {
            self.status = "Not pinned: it is in its slot already".into();
            return;
        };
        let Some(i) = self.node_index(node_id) else { return };
        if !self.can_write_widgets() {
            return;
        }
        self.nodes[i].hold_until = None;
        let name = crate::remote::clean(&self.nodes[i].title);
        self.write_pins(vec![PinWrite { widget: w.addr.clone(), path, at: None }]);
        self.status = format!("{name}: back in its slot in {}", w.label);
    }

    /// ⋯ → Reset layout on a widget (or on something in it): every pin
    /// taken out, its items back in their slots.
    pub(super) fn reset_widget_layout(&mut self, node_id: usize) {
        let Some(w) = self.widget_for_node(node_id).cloned() else {
            self.status = "Focus a widget (its header) or something in one first".into();
            return;
        };
        if !self.can_write_widgets() {
            return;
        }
        let r = NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str());
        let mut cfg = self.cfg_of(&r);
        let k = std::mem::take(&mut cfg.items).len();
        self.fleet.cfg_pending.insert(r, (cfg, Instant::now() + super::sync::HOLD * 2));
        for n in self.nodes.iter_mut().filter(|n| n.in_widget.as_ref() == Some(&w.addr)) {
            n.hold_until = None;
        }
        self.write_entry(&w, vec![LayoutChange::ItemsCleared], format!("the layout of {}", w.label));
        self.relayout_widgets();
        self.status = match k {
            0 => format!("{}: nothing was pinned", w.label),
            1 => format!("{}: layout reset, 1 item back in its slot", w.label),
            k => format!("{}: layout reset, {k} items back in their slots", w.label),
        };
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
        let filter: String = filter.trim().chars().take(battleground_state::doc::MAX_FILTER).collect();
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::AddWidget { source: source.into(), project: self.project.clone(), at: self.free_widget_spot(source), filter });
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let path = format!("widget/{}", new_id());
        let r = NodeRef::source(source, path.as_str());
        let addr = NodeAddr::new(source, path.as_str());
        let at = self.free_widget_spot(source);
        let target = self.project.clone().unwrap_or_else(|| RegionKey::home(Machine::Local));
        let until = Instant::now() + super::sync::HOLD;
        self.fleet.cfg_pending.insert(r.clone(), (WidgetCfg { filter: filter.clone(), ..WidgetCfg::default() }, until + super::sync::HOLD));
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

    /// Decisions and deploy targets placed on their own take their title
    /// and colour from the model, as they do in a widget. One the model no
    /// longer lists keeps the last it had (its body says it is gone).
    pub(super) fn look_of_loose_cards(&mut self) {
        let mut looks = Vec::new();
        for (i, n) in self.nodes.iter().enumerate() {
            if n.in_widget.is_some() {
                continue;
            }
            let Some(a) = self.source_node_of(n) else { continue };
            let Some(m) = self.fleet.models.get(&a.source) else { continue };
            let look = match a.kind() {
                // A decided one says so in its header: "<title> · answered".
                "item" => m.items.get(&a.path).map(|it| {
                    let title = crate::remote::clean(&it.title);
                    let title = match desk::decided_word(it) {
                        Some(w) => format!("{title} · {w}"),
                        None => title,
                    };
                    (title, decision_tone(it))
                }),
                "target" => m.targets.get(&a.path).map(|t| (crate::remote::clean(&t.name), self.target_tone(m, t))),
                "alert" => m.alerts.get(&a.path).map(|al| (crate::remote::clean(if al.name.is_empty() { al.rule_id.as_str() } else { al.name.as_str() }), alerts::alert_tone(al))),
                _ => None,
            };
            if let Some(l) = look {
                looks.push((i, l));
            }
        }
        for (i, (title, tone)) in looks {
            self.nodes[i].title = title;
            self.nodes[i].accent = tone;
        }
    }

    /// An item in a widget (an agent, a decision, a deploy target) became a
    /// node of its own (dragged out): it keeps this node, now keyed by its
    /// entry.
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

    /// The design note's table ("What `fleet_save` does"), row by row,
    /// with every kind where the row is about any item.
    #[test]
    fn the_drop_table() {
        use Landed::*;
        let items = [What::Agent, What::Decision, What::Target, What::Alert, What::Deployment];
        let loosable = [What::Agent, What::Decision, What::Target, What::Alert];
        // A widget, anywhere: its entry's place.
        for l in [InItsFrame, OnAnother, Elsewhere] {
            assert_eq!(drop_rule(What::Widget, false, l, false, false), Drop::Place);
            assert_eq!(drop_rule(What::Widget, false, l, true, false), Drop::Place);
        }
        // An item in a widget, inside its frame: pinned, every kind.
        for w in items {
            assert_eq!(drop_rule(w, true, InItsFrame, false, false), Drop::Pin, "{w:?}");
        }
        // An item in a widget, outside it: an agent, a decision, a deploy target
        // or an alert is placed on its own; a deployment goes back to its slot.
        for w in loosable {
            assert_eq!(drop_rule(w, true, Elsewhere, false, false), Drop::Loosen, "{w:?}");
        }
        assert_eq!(drop_rule(What::Deployment, true, Elsewhere, false, false), Drop::Back(Why::Deployment));
        // On another widget of its source: back to its slot, every kind.
        for w in items {
            assert_eq!(drop_rule(w, true, OnAnother, false, false), Drop::Back(Why::OtherWidget), "{w:?}");
        }
        // A loose item on a widget of its source (its own kind's or
        // another): its entry removed.
        for w in loosable {
            for l in [InItsFrame, OnAnother] {
                assert_eq!(drop_rule(w, false, l, true, false), Drop::Unplace, "{w:?} {l:?}");
            }
        }
        // A loose item elsewhere: its entry's place.
        for w in loosable {
            assert_eq!(drop_rule(w, false, Elsewhere, true, false), Drop::Place, "{w:?}");
        }
        // An item whose widget moved with it: nothing, wherever it is.
        for w in items {
            for l in [InItsFrame, OnAnother, Elsewhere] {
                assert_eq!(drop_rule(w, true, l, false, true), Drop::Nothing, "{w:?} {l:?}");
            }
        }
        // A run: nothing, ever.
        for (inw, loose, moving) in [(false, false, false), (true, false, false), (false, true, false), (true, false, true)] {
            for l in [InItsFrame, OnAnother, Elsewhere] {
                assert_eq!(drop_rule(What::Run, inw, l, loose, moving), Drop::Nothing);
            }
        }
        // Not in a widget and not placed on its own (an opened deployment,
        // something unknown): nothing. What can be placed on its own is
        // placed (its entry on its way out, not yet read).
        assert_eq!(drop_rule(What::Deployment, false, Elsewhere, false, false), Drop::Nothing);
        assert_eq!(drop_rule(What::Other, false, InItsFrame, false, false), Drop::Nothing);
        for w in loosable {
            assert_eq!(drop_rule(w, false, Elsewhere, false, false), Drop::Place, "{w:?}");
        }
    }

    #[test]
    fn what_a_path_is() {
        let of = |p: &str| What::of(&NodeAddr::new("s", p));
        assert_eq!(of("fleet"), What::Widget);
        assert_eq!(of("widget/ab12cd34"), What::Widget);
        assert_eq!(of("agent/x"), What::Agent);
        assert_eq!(of("item/01J"), What::Decision);
        assert_eq!(of("target/prod"), What::Target);
        assert_eq!(of("deployment/d1"), What::Deployment);
        assert_eq!(of("alert/0199a1f2"), What::Alert);
        assert_eq!(of("run/r1"), What::Run);
        assert_eq!(of("thing/1"), What::Other);
    }

    #[test]
    fn a_pin_is_drawn_inside_its_frame_and_the_frame_covers_it() {
        let card = Some(size(100., 50.));
        // Inside already: where it was pinned.
        assert_eq!(pin_drawn(point(200., 120.), card, 600.), point(200., 120.));
        // A narrower frame: pushed in from the right; never over the strip.
        assert_eq!(pin_drawn(point(580., 10.), card, 600.), point(500., LABEL_H));
        assert_eq!(pin_drawn(point(-30., 90.), card, 600.), point(0., 90.));
        // An agent by its middle.
        assert_eq!(pin_drawn(point(0., 0.), None, 600.), point(AGENT_HALF.0, LABEL_H + AGENT_HALF.1));
        assert_eq!(pin_drawn(point(900., 300.), None, 600.), point(600. - AGENT_HALF.0, 300.));
        assert_eq!(pin_bottom(point(0., 300.), card), 350.);
        assert_eq!(pin_bottom(point(0., 300.), None), 300. + AGENT_HALF.1);
    }

    fn pins(paths: &[(&str, f32, f32)]) -> Pins {
        paths.iter().map(|(p, x, y)| (p.to_string(), point(*x, *y))).collect()
    }

    fn at_of<'a>(laid: &'a Laid, path: &str) -> Option<&'a ItemSpec> {
        laid.items.iter().find(|it| it.addr.path == path)
    }

    #[test]
    fn a_pinned_decision_leaves_the_desk_flow_and_the_rest_close_the_gap() {
        use battleground_source::fakedesk::{DeskActor, desk_items, desk_model};
        let m = desk_model(desk_items(), DeskActor::Person);
        let f = Filter::parse("");
        let flow = lay_desk("desk", &m, &f, &HashSet::new(), &Pins::new(), Some(900.));
        assert!(flow.items.len() >= 3 && flow.items.iter().all(|it| !it.pinned), "{} items", flow.items.len());
        let (first, second) = (&flow.items[0], &flow.items[1]);
        let pinned = lay_desk("desk", &m, &f, &HashSet::new(), &pins(&[(first.addr.path.as_str(), 400., 700.)]), Some(900.));
        // Still shown and counted, at its pin.
        assert_eq!(pinned.count, flow.count);
        let p = at_of(&pinned, &first.addr.path).expect("the pinned one is still shown");
        assert!(p.pinned && p.off == point(400., 700.));
        // Left out of the flow: the next one takes its slot.
        assert_eq!(at_of(&pinned, &second.addr.path).map(|it| (it.off, it.pinned)), Some((first.off, false)));
        // A pin whose thing isn't listed is kept, not drawn.
        let gone = lay_desk("desk", &m, &f, &HashSet::new(), &pins(&[("item/not-there", 10., 10.)]), Some(900.));
        assert_eq!(gone.items.len(), flow.items.len());
        assert!(gone.items.iter().all(|it| !it.pinned));
    }

    #[test]
    fn a_decision_placed_on_its_own_leaves_the_desk_flow_and_its_count() {
        use battleground_source::fakedesk::{DeskActor, desk_items, desk_model};
        let m = desk_model(desk_items(), DeskActor::Person);
        let f = Filter::parse("");
        let flow = lay_desk("desk", &m, &f, &HashSet::new(), &Pins::new(), Some(900.));
        let (first, second) = (&flow.items[0], &flow.items[1]);
        let placed: HashSet<NodeRef> = [NodeRef::source("desk", first.addr.path.as_str())].into_iter().collect();
        // Its pin, if it kept one, is kept and not drawn.
        let laid = lay_desk("desk", &m, &f, &placed, &pins(&[(first.addr.path.as_str(), 400., 700.)]), Some(900.));
        assert!(at_of(&laid, &first.addr.path).is_none(), "not in the widget");
        assert_eq!(laid.count, flow.count - 1, "not counted");
        assert_eq!(at_of(&laid, &second.addr.path).map(|it| it.off), Some(first.off), "the next takes its slot");
        // Another source's entry of the same path changes nothing.
        let other: HashSet<NodeRef> = [NodeRef::source("other", first.addr.path.as_str())].into_iter().collect();
        assert_eq!(lay_desk("desk", &m, &f, &other, &Pins::new(), Some(900.)).count, flow.count);
    }

    #[test]
    fn an_alerts_widget_firing_first_filtered_and_the_recovered_fade() {
        use battleground_source::fakesignoz::{alert, signoz_alerts, signoz_model};
        let now = 1_800_000_000u64;
        let mut all = signoz_alerts(now);
        let mut old = alert("r-old", "disk full", "inactive", "critical", now - 5000, &[]);
        old.ended_at = Some((now - 700).into());
        let mut new = alert("r-new", "queue lag", "inactive", "warning", now - 5000, &[]);
        new.ended_at = Some((now - 60).into());
        all.extend([old, new]);
        let m = signoz_model(all);
        let none = HashSet::new();
        let lay = |f: &str, placed: &HashSet<NodeRef>, connected: bool| lay_alerts("signoz", &m, &Filter::parse(f), placed, &Pins::new(), Some(900.), now as f64, connected);
        let flow = lay("", &none, true);
        let paths: Vec<&str> = flow.items.iter().map(|it| it.addr.path.as_str()).collect();
        // Firing (critical, then warning), pending, then the one recovered a minute ago; not the one 11 minutes ago.
        assert_eq!(paths, ["alert/0199a1f2-checkout-p99", "alert/0199a1f3-email-ingest", "alert/0199a1f4-auth-errors", "alert/r-new"]);
        assert_eq!(flow.count, 4);
        assert_eq!(flow.summary.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), ["2 firing", "1 pending"]);
        assert_eq!(flow.items[0].tone, Tone::Err);
        assert_eq!(flow.items[3].tone, Tone::TextFaint);
        // Two columns in 900: the third starts the second row.
        assert_eq!(flow.items[2].off.x, flow.items[0].off.x);
        assert!(flow.items[2].off.y > flow.items[0].off.y);
        // The filter keys.
        let only = |f: &str| lay(f, &none, true).items.iter().map(|it| it.addr.path.clone()).collect::<Vec<_>>();
        assert_eq!(only("severity:critical state:firing"), ["alert/0199a1f2-checkout-p99"]);
        assert_eq!(only("label:env=staging"), ["alert/0199a1f4-auth-errors"]);
        assert_eq!(only("label:service.name=email*"), ["alert/0199a1f3-email-ingest"]);
        assert_eq!(only("-state:inactive checkout|auth").len(), 2);
        assert!(only("nosuchkey:x").is_empty(), "an unknown key matches nothing");
        // One placed on its own leaves the flow and the count.
        let placed: HashSet<NodeRef> = [NodeRef::source("signoz", "alert/0199a1f2-checkout-p99")].into_iter().collect();
        let laid = lay("", &placed, true);
        assert_eq!(laid.count, 3);
        assert_eq!(laid.items[0].off, flow.items[0].off, "the next takes its slot");
        // The empty line: "nothing firing" only while connected.
        let quiet = signoz_model(Vec::new());
        let empty = |connected: bool, f: &str| lay_alerts("signoz", &quiet, &Filter::parse(f), &none, &Pins::new(), None, now as f64, connected).empty;
        assert_eq!(empty(true, "").as_deref(), Some("Nothing firing."));
        assert_eq!(empty(false, "").as_deref(), Some("Not connected: SigNoz's alerts are unknown."));
        assert_eq!(empty(true, "severity:critical").as_deref(), Some("No alert matches the filter."));
    }

    #[test]
    fn a_pinned_agent_leaves_the_flow_and_its_cluster() {
        let m = battleground_source::fake::demo_model();
        let v = battleground_source::viz::compute(&m, 1_800_000_000., 0, |_| false);
        let f = Filter::parse("");
        let none = HashSet::new();
        let flow = lay_fleet("portal", &v, &f, &none, &Pins::new(), Some(1200.));
        let first = flow.clusters.iter().find(|c| c.agents.len() >= 2).expect("a cluster of two or more");
        let (a, b) = (first.agents[0].path.clone(), first.agents[1].path.clone());
        let slot_a = at_of(&flow, &a).expect("a").off;
        let pinned = lay_fleet("portal", &v, &f, &none, &pins(&[(a.as_str(), 50., 900.)]), Some(1200.));
        let p = at_of(&pinned, &a).expect("the pinned agent is still shown");
        assert!(p.pinned && p.off == point(50., 900.));
        assert_eq!(pinned.count, flow.count, "still counted");
        // Out of its cluster's box, and the next one takes its slot.
        assert!(pinned.clusters.iter().all(|c| !c.agents.iter().any(|x| x.path == a)), "left out of its cluster");
        assert_eq!(at_of(&pinned, &b).map(|it| it.off), Some(slot_a));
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

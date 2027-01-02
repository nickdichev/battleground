//! The infinite canvas: camera, nodes, dragging, camera hotkeys, and routing
//! mouse/keyboard/IME input into terminal nodes.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Entity, FocusHandle, Focusable, Hsla, InputHandler, KeyDownEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, Size, UTF16Selection, Window, canvas, div, fill, point, prelude::*, px, rgb,
    size,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use battleground_hcclient::{Addr, Client, TerminalInfo};
use battleground_state::{Access, Attention, CardRef, CardView, NodeRef, RegionKey, State};

use crate::camera::{Camera, CameraFlight};
use crate::terminal::{self, TerminalSession};
use crate::theme;
use crate::ui::chip::{Chip, Look};
use crate::ui::icon_button::IconButton;
use crate::ui::text::{TextSize, TextStyle as _};

mod appearance;
mod arrange;
mod ask;
mod attention;
mod cardedit;
mod cards;
mod choose;
mod deploys;
mod deploys_act;
mod desk;
mod fleet;
mod fleetviz;
#[cfg(test)]
mod harness;
mod hosts;
mod links;
mod machines;
mod nav;
mod nodemenu;
mod palette;
mod panels;
mod panics;
mod prefs;
mod projects;
#[cfg(feature = "screenshot")]
mod scenes;
mod sessions;
mod settings;
mod sidefold;
mod sidemenu;
mod sideorder;
mod sizes;
mod splits;
mod sync;
#[cfg(test)]
mod tests;
mod transfer;
mod wfilter;
mod widgets;
mod windows;
mod workspaces;
mod writes;

const HEADER_H: f32 = 28.0;
/// The hover group of a node's header: its buttons stay dim until it's hovered.
const NODE_HEADER: &str = "node-header";
/// Height of the status bar along the bottom of the window, in pixels.
const STATUS_H: f32 = 24.0;
/// Size of the resize grip in a terminal's bottom-right corner, in world units.
const GRIP: f32 = 16.0;
const SLOT_COUNT: usize = 4;

pub enum NodeKind {
    /// `todo`: the body is checkable items (blue cards).
    Card { body: String, todo: bool },
    /// Its key in `CanvasView::terminals`: always the node's own id
    /// (`sessions.rs`).
    Terminal { session: usize },
    /// Nothing to show here, only why: a member this computer can't reach,
    /// a kind it doesn't know, or a terminal not attached (yet).
    Placeholder { text: String },
    /// A source's node (`portal:agent/x`, `portal:run/<id>`): data drawn
    /// from the source's model (`fleet.rs`).
    Source { node: battleground_source::NodeAddr },
}

/// Where a node lives in the state documents.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// An entry in a region document: a terminal, a free card, a kind this
    /// app doesn't know.
    Node(NodeRef),
    /// A card pinned to a terminal (it follows the terminal; no entry).
    Pinned(CardRef),
}

/// What the documents say about a node, to tell what the user changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Saved {
    /// Absolute position; `None`: automatic.
    pub pos: Option<Point<f32>>,
    pub minimized: bool,
    pub minimize_workers: bool,
    pub lock_workers: bool,
    /// A terminal's grid.
    pub grid: Option<(u16, u16)>,
    /// A card's size.
    pub size: Option<Size<f32>>,
    /// A pinned card's offset from its terminal.
    pub pin_offset: Option<Point<f32>>,
    /// A terminal's or card's text size in points (`None`: the configured size).
    pub font: Option<f32>,
}

pub struct Node {
    pub id: usize,
    pub title: String,
    pub kind: NodeKind,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub accent: crate::theme::Tone,
    /// Small label on the right of the header (which machine).
    pub badge: Option<String>,
    /// Its place in the state documents; `None` for the app's own offline
    /// terminals (the stress test).
    pub key: Option<Key>,
    /// The terminal behind this node.
    pub addr: Option<Addr>,
    /// The card behind this node.
    pub card: Option<CardRef>,
    /// The region whose entry shows it (`None`: unplaced).
    pub region: Option<RegionKey>,
    /// The project whose canvas shows it (`None`: the Inbox).
    pub project: Option<RegionKey>,
    /// Placed automatically (nothing saved yet), at `auto_at`.
    pub auto: bool,
    pub auto_at: Point<f32>,
    /// A change of ours is on its way: the documents don't move it until then.
    pub hold_until: Option<Instant>,
    pub saved: Saved,
    /// Follows another node around (cards pinned to a terminal).
    pub pin: Option<Pin>,
    /// Collapsed to its header bar.
    pub minimized: bool,
    /// Sessions this one spawns start minimized (and toggling it applies to
    /// its current workers).
    pub minimize_workers: bool,
    /// Its workers move with it when it is dragged.
    pub lock_workers: bool,
    /// A terminal's or card's own text size in points (`None`: the
    /// configured size).
    pub font: Option<f32>,
    /// A card the user gave a size (its grip, the selection's sizes) since
    /// its layout was last saved. Only then is its size saved: never the
    /// height it grew to fit its text (`fit_cards`), which would become its
    /// minimum, so it could never shrink back.
    pub user_sized: bool,
    /// The source widget it is drawn in (its header's address): an agent,
    /// a decision or a deploy card laid out by that widget (`widgets.rs`).
    pub in_widget: Option<battleground_source::NodeAddr>,
}

impl Node {
    fn new(id: usize, title: String, kind: NodeKind, pos: Point<f32>, size: Size<f32>, accent: crate::theme::Tone) -> Self {
        Self {
            id,
            title,
            kind,
            pos,
            size,
            accent,
            badge: None,
            key: None,
            addr: None,
            card: None,
            region: None,
            project: None,
            auto: false,
            auto_at: pos,
            hold_until: None,
            saved: Saved::default(),
            pin: None,
            minimized: false,
            minimize_workers: false,
            lock_workers: false,
            font: None,
            user_sized: false,
            in_widget: None,
        }
    }

    /// Size on the canvas: just the header when minimized.
    pub fn shown_size(&self) -> Size<f32> {
        if self.minimized { size(self.size.width, HEADER_H) } else { self.size }
    }

    fn held(&self, now: Instant) -> bool {
        self.hold_until.is_some_and(|t| t > now)
    }
}

#[derive(Clone, Copy)]
pub struct Pin {
    /// Node id this one follows.
    pub anchor: usize,
    /// Offset from the anchor's origin, in world units.
    pub offset: Point<f32>,
}

/// A message on its way between two nodes (animation only).
pub struct Envelope {
    /// Sender node id; None = from the user (flies in from below).
    pub from: Option<usize>,
    pub to: usize,
    pub start: std::time::Instant,
}

const ENVELOPE_FLIGHT: std::time::Duration = std::time::Duration::from_millis(900);

/// A region: a colored background area that groups nodes (Kinopio-style
/// box), one document on the core it was made on.
#[derive(Clone)]
pub struct Region {
    pub key: RegionKey,
    /// Untrusted text (another machine may have written it), drawn as text.
    pub label: String,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub color: Hsla,
    pub access: Access,
    /// A change of ours is on its way.
    pub hold_until: Option<Instant>,
}

impl Region {
    /// The user can move, resize or delete it.
    pub fn editable(&self) -> bool {
        self.access == Access::Write
    }
}

enum Drag {
    /// Moving a node; `grab` is the cursor's offset from the node origin, in world units.
    Node { index: usize, grab: Point<f32>, followers: Vec<(usize, Point<f32>)> },
    /// Panning by dragging empty canvas.
    Pan { last: Point<f32> },
    /// A button held inside a terminal's grid (selection, or mouse events for the app).
    Terminal { index: usize, button: MouseButton },
    /// Resizing a terminal, a card or a source widget by its corner grip.
    /// `asked` is the size a widget's corner asks for (`asked_size`), set
    /// only once the corner has moved: a click on it asks for nothing, and
    /// a drag dropped midway (`self.drag = None`) leaves nothing behind.
    Resize { index: usize, asked: Option<Size<f32>> },
    /// Moving the selected nodes together; `last` is the previous cursor point, in world units.
    Group { last: Point<f32>, nodes: Vec<usize> },
    /// ⌥-dragging a freehand lasso (world units).
    Lasso { points: Vec<Point<f32>> },
    /// Dragging the magic wand over empty canvas: what it touches is
    /// selected. Its trail, in world units.
    Wand { trail: Vec<Point<f32>> },
    /// Moving a workspace and the nodes in it.
    Region { index: usize, last: Point<f32>, nodes: Vec<usize> },
    /// Resizing a workspace by its corner.
    RegionResize { index: usize },
    /// Moving the camera by dragging on the minimap.
    Minimap,
    /// Moving the line between the splits.
    Divider,
}

pub struct CanvasView {
    camera: Camera,
    flight: Option<CameraFlight>,
    slots: [Option<Camera>; SLOT_COUNT],
    nodes: Vec<Node>,
    regions: Vec<Region>,
    drag: Option<Drag>,
    focus: FocusHandle,
    status: String,
    terminals: sessions::Sessions,
    /// Terminal cell size in world units.
    cell: (f32, f32),
    /// Node id that receives keyboard input (if it's a terminal).
    focused_node: Option<usize>,
    /// The user chose the focused node (click, ⌘J), as opposed to it being focused on launch.
    user_focused: bool,
    /// Recomputed each frame: nodes with a red card on them.
    parked: Vec<usize>,
    envelopes: Vec<Envelope>,
    /// Fractional scroll lines not yet applied to a terminal.
    scroll_accum: f32,
    /// A printable keystroke we declined in key_down; the text input handler
    /// usually delivers its text right after.
    pending_keystroke: Option<Keystroke>,
    /// Uncommitted IME composition text.
    marked_text: Option<String>,
    /// The terminal link ⌘ is held over (underlined; ⌘-click opens it).
    link_hover: Option<links::LinkHover>,
    /// The pointer's last window position, for a modifier change without a move.
    pointer: Point<Pixels>,
    next_id: usize,
    /// The one connection, to this machine's herdr-core.
    hc: Option<Arc<Client>>,
    /// The state documents, once read (`State::watch` can take a while
    /// when a machine is slow; local terminals work meanwhile).
    state: Option<State>,
    /// The terminals read, by address.
    records: HashMap<Addr, TerminalInfo>,
    /// The latest attention per terminal (from `Change::Attention`).
    attn: HashMap<Addr, Attention>,
    unread: HashMap<Addr, u32>,
    /// Terminals offered a resume (a button each).
    offered: BTreeSet<Addr>,
    /// Attached terminals.
    links: HashMap<Addr, hosts::TermLink>,
    link_gen: u64,
    attaching: HashSet<Addr>,
    /// When an attach last failed, so it isn't retried in a loop.
    attach_failed: HashMap<Addr, Instant>,
    /// Terminals whose line is down right now (their stream said so).
    down_terms: HashSet<Addr>,
    /// Typed bytes that may not have arrived (`LinkLost { maybe_lost }`).
    /// Typed bytes that may not have arrived, and when the line came back.
    lost_keys: HashMap<Addr, (usize, Option<Instant>)>,
    /// Terminals whose offered files are being fetched now.
    fetching: HashSet<Addr>,
    /// Where fetched files are saved: `~/Downloads`.
    downloads: std::path::PathBuf,
    /// The status bar says keys were refused.
    refused_shown: bool,
    /// Terminals closed here: not shown again while cleanup runs.
    killed: HashSet<Addr>,
    /// Where new terminals made here go, until the documents say.
    pending_pos: HashMap<Addr, Point<f32>>,
    /// The terminal made here last, and the focused node when it was asked
    /// for: it takes the focus once attached and placed, unless the focus
    /// moved or a click came first (`try_focus_new`).
    focus_new: Option<(Addr, Option<usize>)>,
    /// State key → node id.
    node_keys: HashMap<Key, usize>,
    /// Every machine hc has added, plus configured hosts it couldn't add.
    machines: BTreeMap<String, hosts::MachineRow>,
    /// Each machine's cards (archived ones too), as last read.
    card_data: HashMap<battleground_hcclient::Machine, Vec<CardView>>,
    /// The documents changed: rebuild the canvas from them before drawing.
    canvas_dirty: bool,
    /// A shell was started on the first run.
    created_default: bool,
    /// The camera as last written to `bg-view`, and when.
    view_saved: (Camera, Instant),
    /// A camera write is scheduled.
    camera_pending: bool,
    /// Writes made off the main thread report refusals here.
    write_errors: async_channel::Sender<(Option<usize>, String)>,
    /// Writes in order per lane, and how many are in flight.
    writes: writes::Writes,
    /// ⌘Q was pressed: quit once the writes are done.
    quitting: Option<Instant>,
    /// When the writes were first seen done while quitting.
    quit_settle: Option<Instant>,
    /// The first problem with the config file, kept on screen.
    config_note: Option<String>,
    /// The machine picked in the sidebar: ⌘T and new agents go there
    /// (until a node is clicked).
    target_machine: Option<battleground_hcclient::Machine>,
    /// New terminals always go here (the ⌘T pill on a MACHINES row; `bg-view`
    /// `new_terminals`), over the focused node's machine.
    locked_machine: Option<battleground_hcclient::Machine>,
    /// The machine canvas on screen, and every machine's resource use (`machines.rs`).
    board: machines::Board,
    /// The canvas as last read, drawn dimmed while the connection is back
    /// being made.
    last_canvas: Option<battleground_state::Canvas>,
    /// A note to the user (the view's unsaved-at-quit line, a panic), until dismissed.
    note: Option<String>,
    /// Panics already told in the note (`panics.rs`).
    panics_told: u64,
    /// Terminals made before the documents were read, to place once they are.
    place_later: HashMap<Addr, Point<f32>>,
    /// Configured hosts being added (one attempt or retry at a time each).
    adding: HashSet<String>,
    /// Window size at the last render, in pixels.
    last_viewport: (f32, f32),
    /// The node filling the window, and what to restore.
    maximized: Option<windows::Maximized>,
    /// The keybinding overlay is open.
    show_help: bool,
    /// Node ids picked with ⇧-click or ⇧-drag, for moving and arranging together.
    selected: Vec<usize>,
    /// Selected workspaces (indices into `regions`).
    selected_regions: Vec<usize>,
    /// Nodes on their way to a new spot after an arrangement.
    glides: Vec<arrange::Glide>,
    /// ⌘L was pressed: the next key picks a layout.
    layout_keys: bool,
    /// The ⌘K command palette, when open.
    palette: Option<palette::Palette>,
    /// A node's ⋯ menu, when open.
    node_menu: Option<nodemenu::NodeMenu>,
    /// A card being typed into.
    card_edit: Option<cardedit::CardEdit>,
    /// A project's or workspace's sidebar menu, when open.
    side_menu: Option<sidemenu::SideMenu>,
    /// A list to choose from (Add widget…, Start agent…), when open.
    chooser: Option<choose::Chooser>,
    /// An archived card's ×, armed: a second click deletes it for good.
    archived_confirm: crate::ui::confirm::Confirm<battleground_state::CardRef>,
    /// A project or workspace being renamed in its sidebar row.
    side_rename: Option<sidemenu::SideRename>,
    /// A card made to be typed into, until it is on the canvas.
    card_edit_pending: Option<(battleground_state::CardRef, cardedit::Editing)>,
    show_sidebar: bool,
    /// The sidebar rows' order, as dragged (`bg-view` `sidebar_order`).
    side_order: sideorder::SideOrder,
    /// What is folded in the sidebar (`bg-view` `sidebar_fold`).
    side_fold: sidefold::SideFold,
    /// Screenshot scenes: a drag (from, to, in window pixels) for the
    /// runner to make with mouse events.
    #[cfg(feature = "screenshot")]
    pub scene_drag: Option<(Point<f32>, Point<f32>)>,
    /// Screenshot scenes: files for the runner to drop at a window point,
    /// with the events a drag from Finder makes.
    #[cfg(feature = "screenshot")]
    pub scene_drop: Option<(Point<f32>, Vec<std::path::PathBuf>)>,
    /// The `clipboard` scene: the clipboard as it was (put back at the
    /// end), and what went wrong.
    #[cfg(feature = "screenshot")]
    scene_clip: (Option<ClipboardItem>, Vec<String>),
    show_minimap: bool,
    /// Where the minimap was drawn last frame (for clicks on it).
    minimap_xf: Option<panels::MinimapXf>,
    pub frame_stats: FrameStats,
    /// Sources and their nodes.
    fleet: fleet::Fleet,
    /// The project on screen (`None`: the Inbox), and when it was picked.
    project: Option<RegionKey>,
    project_set_at: Instant,
    /// Every project, in sidebar order: (key, name).
    projects: Vec<(RegionKey, String)>,
    /// Each canvas's last camera, by `projects::camera_key`.
    cameras: HashMap<String, Camera>,
    /// The node last focused on each canvas (by `camera_key`), for ⌘1–⌘9.
    canvas_focus: HashMap<String, usize>,
    /// "+ New project" was clicked: the name being typed.
    naming_project: Option<String>,
    /// Terminals made here for a project, until their entry says where they are.
    pending_project: HashMap<Addr, Option<RegionKey>>,
    /// `bg.project` labels written and not heard back yet (or failed), by
    /// terminal: not written again until the wanted label changes.
    project_labels: HashMap<Addr, String>,
    /// Desk sources' decision cards (`desk.rs`).
    desk: desk::Desk,
    /// Deploys sources' target cards and deployment nodes (`deploys.rs`).
    deploys: deploys::Deploys,
    /// Their action buttons' state: armed, busy, the last replies (`deploys_act.rs`).
    deploy_acts: deploys_act::DeployActs,
    /// The window split in two (`splits.rs`): the other split's fields.
    split: Option<splits::Split>,
    /// Where the view's own split starts in the window, in pixels.
    pane_origin: Point<f32>,
    /// The other split is being drawn: no keyboard focus, no overlays.
    pane_inactive: bool,
    /// The whole window's size at the last render, in pixels.
    window_px: (f32, f32),
    /// The headless tests' documents (`harness.rs`), read in place of a
    /// `State`'s (which needs a core).
    #[cfg(test)]
    fixed_canvas: Option<battleground_state::Canvas>,
    /// The headless tests' writes not sent (no `State`), for them to
    /// assert on.
    #[cfg(test)]
    unsent: Vec<writes::Unsent>,
    /// The headless tests' terminals attached offline (`attach_offline`):
    /// nothing in `links` stands behind them, so what asks whether a
    /// terminal is attached also looks here (`is_attached`).
    #[cfg(test)]
    offline: HashSet<Addr>,
    /// Where a scripted scene is.
    #[cfg(feature = "screenshot")]
    fix_step: usize,
    #[cfg(feature = "screenshot")]
    nudged: Option<f32>,
}

/// Rough frame timing: intervals between renders, and time spent building the element tree.
#[derive(Default)]
pub struct FrameStats {
    last: Option<std::time::Instant>,
    pub intervals_ms: Vec<f32>,
    pub render_ms: Vec<f32>,
    /// Terminal paint time (shaping + quads) of the previous frame, summed across terminals.
    pub paint_ms: Vec<f32>,
    paint_acc: std::rc::Rc<std::cell::Cell<f32>>,
}

#[cfg_attr(not(feature = "screenshot"), allow(dead_code, reason = "only the screenshot scenes read the frame stats"))]
impl FrameStats {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// `secs` is the measured wall time; `active` is whether the window had focus.
    pub fn summary(&self, secs: f32, active: bool) -> String {
        fn pct(v: &[f32], p: f32) -> f32 {
            if v.is_empty() {
                return 0.;
            }
            let mut s = v.to_vec();
            s.sort_by(|a, b| a.total_cmp(b));
            s[((s.len() - 1) as f32 * p) as usize]
        }
        // Main-thread busy time per second: frames/s x (render + paint), i.e. the sums over the run.
        let busy = (self.render_ms.iter().sum::<f32>() + self.paint_ms.iter().sum::<f32>()) / secs;
        format!(
            "active={active} fps={:.1} busy={busy:.0}ms/s | frames={} interval p50={:.1}ms p95={:.1}ms | render() p50={:.2}ms p95={:.2}ms | terminal paint p50={:.2}ms p95={:.2}ms",
            self.intervals_ms.len() as f32 / secs,
            self.intervals_ms.len(),
            pct(&self.intervals_ms, 0.5),
            pct(&self.intervals_ms, 0.95),
            pct(&self.render_ms, 0.5),
            pct(&self.render_ms, 0.95),
            pct(&self.paint_ms, 0.5),
            pct(&self.paint_ms, 0.95)
        )
    }
}

/// The three-dot resize grip in a bottom-right corner.
pub(super) fn grip(z: f32) -> gpui::Div {
    div().absolute().right_0().bottom_0().size(px(GRIP * z)).cursor(CursorStyle::ResizeUpLeftDownRight).child(
        canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let c = theme::c(theme::t().text_faint);
                let s = px((2. * z).max(1.));
                for k in 1..=3 {
                    let d = px(4. * k as f32 * z);
                    window.paint_quad(fill(Bounds::new(point(b.right() - d, b.bottom() - s * 2.), size(s, s)), c));
                    window.paint_quad(fill(Bounds::new(point(b.right() - s * 2., b.bottom() - d), size(s, s)), c));
                }
            },
        )
        .size_full(),
    )
}

/// Where in a node a world point falls.
#[derive(PartialEq)]
enum Zone {
    Header,
    Grip,
    Body,
}

impl CanvasView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut view = Self::bare(cx);
        view.start(cx);
        view
    }

    /// The view with nothing started: no core, no sources, no watchers.
    /// [`Self::new`] starts them ([`Self::start`]); the headless
    /// tests (`harness.rs`) build on this instead.
    fn bare(cx: &mut Context<Self>) -> Self {
        let (write_errors, refused) = async_channel::unbounded::<(Option<usize>, String)>();
        cx.spawn(async move |this, cx| {
            while let Ok((node, line)) = refused.recv().await {
                if this
                    .update(cx, |v, cx| {
                        v.on_write_error(node, line);
                        v.sync_if_dirty(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            camera: Camera::default(),
            flight: None,
            slots: [None; SLOT_COUNT],
            nodes: Vec::new(),
            regions: Vec::new(),
            drag: None,
            focus: cx.focus_handle(),
            status: "Click a terminal to type · scroll or drag to pan · pinch to zoom · ⌘/ for all keys".into(),
            terminals: sessions::Sessions::default(),
            cell: terminal_cell_size(cx),
            focused_node: None,
            user_focused: false,
            parked: Vec::new(),
            envelopes: Vec::new(),
            scroll_accum: 0.,
            pending_keystroke: None,
            marked_text: None,
            link_hover: None,
            pointer: point(px(0.), px(0.)),
            next_id: 3,
            hc: None,
            state: None,
            records: HashMap::new(),
            attn: HashMap::new(),
            unread: HashMap::new(),
            offered: BTreeSet::new(),
            links: HashMap::new(),
            link_gen: 0,
            attaching: HashSet::new(),
            attach_failed: HashMap::new(),
            down_terms: HashSet::new(),
            lost_keys: HashMap::new(),
            fetching: HashSet::new(),
            downloads: std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default().join("Downloads"),
            refused_shown: false,
            killed: HashSet::new(),
            pending_pos: HashMap::new(),
            focus_new: None,
            node_keys: HashMap::new(),
            machines: BTreeMap::new(),
            card_data: HashMap::new(),
            canvas_dirty: false,
            created_default: false,
            view_saved: (Camera::default(), Instant::now()),
            camera_pending: false,
            write_errors,
            writes: writes::Writes::default(),
            quitting: None,
            quit_settle: None,
            config_note: None,
            target_machine: None,
            locked_machine: None,
            board: machines::Board::default(),
            last_canvas: None,
            note: None,
            panics_told: 0,
            place_later: HashMap::new(),
            adding: HashSet::new(),
            last_viewport: (1200., 800.),
            maximized: None,
            show_help: false,
            selected: Vec::new(),
            selected_regions: Vec::new(),
            glides: Vec::new(),
            layout_keys: false,
            palette: None,
            node_menu: None,
            card_edit: None,
            side_menu: None,
            chooser: None,
            archived_confirm: Default::default(),
            side_rename: None,
            card_edit_pending: None,
            show_sidebar: true,
            side_order: Default::default(),
            side_fold: Default::default(),
            #[cfg(feature = "screenshot")]
            scene_drag: None,
            #[cfg(feature = "screenshot")]
            scene_drop: None,
            #[cfg(feature = "screenshot")]
            scene_clip: (None, Vec::new()),
            show_minimap: true,
            minimap_xf: None,
            frame_stats: FrameStats::default(),
            fleet: fleet::Fleet::default(),
            project: None,
            project_set_at: Instant::now(),
            projects: Vec::new(),
            cameras: HashMap::new(),
            canvas_focus: HashMap::new(),
            naming_project: None,
            pending_project: HashMap::new(),
            project_labels: HashMap::new(),
            desk: desk::Desk::default(),
            deploys: deploys::Deploys::default(),
            deploy_acts: deploys_act::DeployActs::default(),
            split: None,
            pane_origin: point(0., 0.),
            pane_inactive: false,
            window_px: (0., 0.),
            #[cfg(test)]
            fixed_canvas: None,
            #[cfg(test)]
            unsent: Vec::new(),
            #[cfg(test)]
            offline: HashSet::new(),
            #[cfg(feature = "screenshot")]
            fix_step: 0,
            #[cfg(feature = "screenshot")]
            nudged: None,
        }
    }

    /// What [`Self::new`] starts on a bare view: the config's first problem
    /// shown, the core, the sources, the watchers, `BG_STRESS`.
    fn start(&mut self, cx: &mut Context<Self>) {
        let config = crate::settings::loaded();
        if let Some(first) = config.problems.first() {
            let more = config.problems.len() - 1;
            let more = if more > 0 { format!(" (+{more} more, see `bgr config check`)") } else { String::new() };
            let line = format!("{}: {}{more}", config.path.display(), crate::remote::clean(first));
            self.status = line.clone();
            self.config_note = Some(line);
            eprintln!("config {}:\n  {}", config.path.display(), config.problems.join("\n  "));
        }
        // Terminals live in herdr-core, here and on the machines it reaches.
        self.init_hosts(cx);
        // Sources: nodes that are data (docs/design/sources.md).
        self.init_fleet(cx);
        // config.kdl is read again when it changes (a Nix switch).
        self.watch_config(cx);
        // A panic on a background thread: a note asks for a restart.
        self.watch_panics(cx);

        // Stress test: BG_STRESS=N adds N terminals with constant colored output.
        let stress: usize = std::env::var("BG_STRESS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        self.start_stress(stress, cx);
    }

    /// `BG_STRESS`: `n` offline terminals (no program, no core) on the right
    /// of the canvas, each fed colored lines every 16 ms on the main thread.
    fn start_stress(&mut self, n: usize, cx: &mut Context<Self>) {
        let mut sessions = Vec::new();
        for k in 0..n {
            let id = self.next_id;
            self.next_id += 1;
            let pos = point(1200. + (k % 6) as f32 * 780., (k / 6) as f32 * 520.);
            if let Some(index) = self.add_offline_terminal(id, format!("stress {k}"), pos, (90, 26)) {
                sessions.push(index);
            }
        }
        if sessions.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let mut i: u64 = 0;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let clock = format!("{:02}:{:02}:{:02}", now / 3600 % 24, now / 60 % 60, now % 60);
                let ok = this.update(cx, |view, cx| {
                    let mut drawn = false;
                    for &s in &sessions {
                        let mut chunk = String::new();
                        for _ in 0..40 {
                            i = i.wrapping_add(1);
                            let c = i % 7 + 1;
                            chunk.push_str(&format!("\x1b[3{c}m{i:06} \x1b[1mbusy agent output\x1b[0m \x1b[4{c}m  \x1b[0m {clock}\r\n"));
                        }
                        if let Some(t) = view.terminals.get_mut(s) {
                            t.feed(chunk.as_bytes());
                        }
                        drawn |= view.node_index(s).is_some_and(|ni| view.body_seen_anywhere(ni));
                    }
                    // As real output does: no frame for terminals nobody sees.
                    if drawn {
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Node size that exactly fits a terminal grid.
    fn terminal_node_size(&self, cols: u16, rows: u16) -> Size<f32> {
        size(cols as f32 * self.cell.0 + 2. * terminal::padding(), rows as f32 * self.cell.1 + 2. * terminal::padding() + HEADER_H)
    }

    /// A terminal's text scale: its own size over the configured one.
    pub(super) fn text_scale(&self, ni: usize) -> f32 {
        self.nodes.get(ni).and_then(|n| n.font).map(|f| f / terminal::base_font_size()).unwrap_or(1.)
    }

    /// Its cell size in world units, at its own text size.
    pub(super) fn cell_of(&self, ni: usize) -> (f32, f32) {
        let s = self.text_scale(ni);
        (self.cell.0 * s, self.cell.1 * s)
    }

    /// Node size that exactly fits node `ni`'s grid at its own text size.
    pub(super) fn grid_node_size(&self, ni: usize, cols: u16, rows: u16) -> Size<f32> {
        let (s, (cw, ch)) = (self.text_scale(ni), self.cell_of(ni));
        size(cols as f32 * cw + 2. * terminal::padding() * s, rows as f32 * ch + 2. * terminal::padding() * s + HEADER_H)
    }

    /// The grid that fits in `w` × `h` world units (below the header) at node `ni`'s text size.
    pub(super) fn grid_fitting(&self, ni: usize, w: f32, h: f32) -> (u16, u16) {
        let (s, (cw, ch)) = (self.text_scale(ni), self.cell_of(ni));
        let pad = 2. * terminal::padding() * s;
        (((w - pad) / cw).floor().max(10.) as u16, ((h - pad) / ch).floor().max(3.) as u16)
    }

    /// Measure the cell again (the font, its size or line height may have
    /// changed) and give every terminal's box its grid at the new size.
    /// Painting always uses the settings in use now, so a box sized from an
    /// old cell would cut off its last rows or leave a gap below them.
    pub(super) fn remeasure_cells(&mut self, cx: &App) {
        let cell = terminal_cell_size(cx);
        if cell == self.cell {
            return;
        }
        self.cell = cell;
        for ni in 0..self.nodes.len() {
            let Some(s) = self.session_of(ni) else { continue };
            let (cols, rows) = self.terminals[s].grid_size();
            let (cw, ch) = self.cell_of(ni);
            self.terminals[s].resize_cells(cols, rows, cw, ch);
            if self.maximized.as_ref().is_none_or(|m| m.node != self.nodes[ni].id) {
                self.nodes[ni].size = self.grid_node_size(ni, cols, rows);
            }
        }
        self.fit_maximized();
        self.canvas_dirty = true;
    }

    /// Repair a terminal whose picture went wrong (its prompt cut off, its
    /// program drawing for another size): the cell measured again, its box
    /// fitted to its grid, the program told its size again so it redraws
    /// everything, and the view back at the bottom.
    pub(super) fn refit_terminal(&mut self, id: usize, cx: &App) {
        self.remeasure_cells(cx);
        let Some(ni) = self.node_index(id) else { return };
        let Some(s) = self.session_of(ni) else {
            self.status = "Only a terminal can be refitted".into();
            return;
        };
        if self.maximized.as_ref().is_some_and(|m| m.node == id) {
            self.fit_maximized();
        } else {
            let (cols, rows) = self.terminals[s].grid_size();
            self.nodes[ni].size = self.grid_node_size(ni, cols, rows);
        }
        self.terminals[s].refit();
        let (cols, rows) = self.terminals[s].grid_size();
        self.status = format!("Refitted at {cols}×{rows}: its program redraws");
        self.canvas_dirty = true;
    }

    /// Add an offline terminal (`TerminalSession::offline`) to the canvas as
    /// a terminal node. Returns its session key (`id`).
    fn add_offline_terminal(&mut self, id: usize, title: String, pos: Point<f32>, (cols, rows): (u16, u16)) -> Option<usize> {
        let (cell_w, cell_h) = self.cell;
        let session = match TerminalSession::offline(cols, rows, cell_w, cell_h) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("failed to make a terminal: {e:#}");
                return None;
            }
        };
        self.terminals.insert(id, session);
        let index = id;
        let node_size = self.terminal_node_size(cols, rows);
        self.nodes.push(Node::new(id, title, NodeKind::Terminal { session: index }, pos, node_size, crate::theme::Tone::Ok));
        Some(index)
    }

    fn session_of(&self, node_index: usize) -> Option<usize> {
        match self.nodes[node_index].kind {
            NodeKind::Terminal { session } => Some(session),
            _ => None,
        }
    }

    fn node_index(&self, id: usize) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    fn focused_terminal(&self) -> Option<usize> {
        self.node_index(self.focused_node?).and_then(|i| self.session_of(i))
    }

    /// The terminal keys and text go to: the focused one, only while it can
    /// be seen in the split with the keyboard (`hosts::takes_keys`).
    fn typing_terminal(&self) -> Option<usize> {
        let i = self.node_index(self.focused_node?)?;
        self.can_take_keys(i).then(|| self.session_of(i)).flatten()
    }

    /// Node `i` is on screen where the keys are typed: the split with the
    /// keyboard shows its canvas, it isn't minimized or behind a maximized
    /// node, and no machine canvas covers it.
    pub(super) fn can_take_keys(&self, i: usize) -> bool {
        let n = &self.nodes[i];
        hosts::takes_keys(&hosts::KeysSeen {
            keyboard: self.has_keyboard(),
            shown: self.shown(n),
            minimized: n.minimized,
            behind_maximized: self.maximized.as_ref().is_some_and(|m| m.node != n.id),
            board: self.board.open.is_some(),
        })
    }

    /// Change keyboard focus, telling terminals that care (focus reporting, mode 1004).
    fn set_focused_node(&mut self, id: Option<usize>) {
        if self.focused_node == id {
            return;
        }
        if let Some(s) = self.focused_terminal() {
            self.terminals[s].set_focus(false);
        }
        self.focused_node = id;
        self.marked_text = None;
        if let Some(s) = self.focused_terminal() {
            self.terminals[s].set_focus(true);
        }
    }

    fn node_at(&self, world: Point<f32>) -> Option<usize> {
        // Topmost first.
        if let Some(m) = &self.maximized {
            // Only the maximized node is on screen.
            let i = self.node_index(m.node)?;
            let (n, s) = (&self.nodes[i], self.nodes[i].size);
            let inside = world.x >= n.pos.x && world.x <= n.pos.x + s.width && world.y >= n.pos.y && world.y <= n.pos.y + s.height;
            return inside.then_some(i);
        }
        // A widget's body is canvas: only its strip and corner are it. Its
        // corner grip is drawn under every node, so any other node there
        // (a terminal, a card, an item) wins over it, whatever the order.
        let mut corner = None;
        for (i, n) in self.nodes.iter().enumerate().rev() {
            let s = n.shown_size();
            let inside = self.shown(n) && world.x >= n.pos.x && world.x <= n.pos.x + s.width && world.y >= n.pos.y && world.y <= n.pos.y + s.height;
            if !inside {
                continue;
            }
            if !self.is_widget_node(n) {
                return Some(i);
            }
            match widgets::part_at(point(world.x - n.pos.x, world.y - n.pos.y), s) {
                widgets::Part::Body | widgets::Part::Outside => {}
                widgets::Part::Corner => {
                    corner.get_or_insert(i);
                }
                widgets::Part::Strip => return Some(corner.unwrap_or(i)),
            }
        }
        corner
    }

    fn zone(&self, index: usize, world: Point<f32>) -> Zone {
        let n = &self.nodes[index];
        let (lx, ly) = (world.x - n.pos.x, world.y - n.pos.y);
        if self.is_widget_node(n) {
            return match widgets::part_at(point(lx, ly), n.size) {
                widgets::Part::Strip => Zone::Header,
                widgets::Part::Corner => Zone::Grip,
                widgets::Part::Body | widgets::Part::Outside => Zone::Body,
            };
        }
        if ly <= HEADER_H || self.is_fleet_agent(n) {
            Zone::Header
        } else if (self.session_of(index).is_some() || matches!(n.kind, NodeKind::Card { .. })) && !n.minimized && lx >= n.size.width - GRIP && ly >= n.size.height - GRIP {
            Zone::Grip
        } else {
            Zone::Body
        }
    }

    /// World point → terminal-grid-local coordinates (world units, origin at cell 0,0).
    fn grid_local(&self, index: usize, world: Point<f32>) -> (f32, f32) {
        let n = &self.nodes[index];
        let pad = terminal::padding() * self.text_scale(index);
        (world.x - n.pos.x - pad, world.y - n.pos.y - HEADER_H - pad)
    }

    /// Before anything under the pointer handles a click: a click in the
    /// other split gives it the keyboard, so the click (and the rows,
    /// buttons and nodes it lands on) act on that split. With an overlay
    /// open the click only closes it.
    fn on_mouse_down_capture(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.over_other_split(ev.position) {
            return;
        }
        if self.overlay_open() {
            self.on_mouse_down(ev, window, cx);
            cx.stop_propagation();
            return;
        }
        self.commit_card_edit(cx);
        self.commit_side_rename(cx);
        self.activate_other_split(cx);
        cx.notify();
    }

    /// An overlay is open (keys and clicks go to it; a click outside
    /// closes it). A new overlay goes here and in the closing list in
    /// `on_mouse_down`.
    fn overlay_open(&self) -> bool {
        self.show_help || self.palette.is_some() || self.node_menu.is_some() || self.side_menu.is_some() || self.chooser.is_some() || self.fleet.settings_open
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // A click before a new terminal is attached: it no longer takes the focus.
        self.focus_new = None;
        // A click anywhere but an archived card's armed × cancels it.
        self.archived_confirm.clear();
        // A click away from a card being typed into saves it.
        self.commit_card_edit(cx);
        // And a row being renamed.
        self.commit_side_rename(cx);
        if self.overlay_open() {
            // A click outside an overlay closes it.
            self.show_help = false;
            self.palette = None;
            self.node_menu = None;
            self.side_menu = None;
            self.chooser = None;
            self.fleet.settings_open = false;
            cx.notify();
            return;
        }
        self.flight = None;
        let screen = self.local(ev.position);
        if panels::is_over(self, screen) {
            return;
        }
        let world = self.camera.screen_to_world(screen);
        let Some(i) = self.node_at(world) else {
            let handle = if self.maximized.is_none() && ev.button == MouseButton::Left { self.region_handle_at(world) } else { None };
            if let Some((index, zone)) = handle {
                let selected = self.selected_regions.contains(&index);
                self.drag = match zone {
                    // ⇧-click a label: add the workspace to (or drop it from) the selection.
                    workspaces::RegionZone::Label if ev.modifiers.shift => {
                        self.toggle_selected_region(index);
                        None
                    }
                    workspaces::RegionZone::Label if selected && self.selection_count() > 1 => Some(Drag::Group { last: world, nodes: self.selection_movers() }),
                    workspaces::RegionZone::Label => {
                        if !selected {
                            self.clear_selection();
                        }
                        Some(Drag::Region { index, last: world, nodes: self.nodes_in_region(index) })
                    }
                    workspaces::RegionZone::Corner => Some(Drag::RegionResize { index }),
                };
            } else if ev.button == MouseButton::Left && ev.modifiers.alt && self.maximized.is_none() {
                self.drag = Some(Drag::Lasso { points: vec![world] });
            } else if ev.button == wand_button(crate::settings::get().drag) && self.maximized.is_none() {
                // The magic wand: select what it is dragged over (⇧: add to the selection).
                // Left-drag, or right-drag with `canvas drag="pan"`.
                self.set_focused_node(None);
                if !ev.modifiers.shift {
                    self.clear_selection();
                }
                self.wand_touch(world, world);
                self.drag = Some(Drag::Wand { trail: vec![world] });
            } else if self.maximized.is_none() {
                // The other buttons pan (as do two fingers on a trackpad).
                self.drag = Some(Drag::Pan { last: screen });
            }
            cx.notify();
            return;
        };
        let in_header = self.zone(i, world) == Zone::Header;
        // ⌥-drag a lasso from a header or a card too (big panes leave little
        // empty canvas); inside a terminal's text ⌥-click is the terminal's.
        if ev.button == MouseButton::Left && ev.modifiers.alt && self.maximized.is_none() && (in_header || self.nodes[i].card.is_some()) {
            self.commit_card_edit(cx);
            self.drag = Some(Drag::Lasso { points: vec![world] });
            cx.notify();
            return;
        }
        // ⇧-click a header: add it to (or drop it from) the selection.
        if ev.button == MouseButton::Left && ev.modifiers.shift && in_header && self.maximized.is_none() {
            let id = self.nodes[i].id;
            self.toggle_selected(id);
            cx.notify();
            return;
        }
        if !self.is_selected(self.nodes[i].id) {
            self.clear_selection();
        }

        // Bring to front (a widget with its items, above it).
        let node = self.nodes.remove(i);
        let id = node.id;
        let widget = self.is_widget_node(&node);
        self.nodes.push(node);
        if widget {
            self.raise_widget_items(id);
        }
        let Some(i) = self.node_index(id) else { return };
        let n = &self.nodes[i];
        let grab = point(world.x - n.pos.x, world.y - n.pos.y);
        // A terminal you are not in is a handle: a drag anywhere on it moves
        // it and a click only focuses it. Inside the focused one, a drag
        // selects text (or goes to its program).
        let handle = self.focused_node != Some(id) && self.session_of(i).is_some();
        self.set_focused_node(Some(id));
        self.user_focused = true;
        self.target_machine = None;
        self.mark_seen(id, cx);

        let maximized = self.maximized.is_some();
        match (self.zone(i, world), ev.button) {
            (Zone::Header, MouseButton::Left) if ev.click_count == 2 && self.is_fleet_agent(&self.nodes[i]) => {
                // An agent: open its live run (else the one that needs you, else its latest).
                if let Some(run) = self.agent_run_to_open(&self.nodes[i]) {
                    self.open_run_and_fly(&run, cx);
                }
            }
            (Zone::Header, MouseButton::Left) if ev.click_count == 2 => {
                self.toggle_maximize(id);
            }
            (Zone::Header, MouseButton::Left) if !maximized => self.start_move(i, world, grab),
            (Zone::Grip, MouseButton::Left) if !maximized => self.drag = Some(Drag::Resize { index: i, asked: None }),
            (Zone::Header, MouseButton::Right) => self.toggle_node_menu(id),
            (Zone::Body, MouseButton::Left) if handle => {
                // ⌘-click still opens a link: ⌘ says which you meant.
                let local = self.grid_local(i, world);
                if self.click_link(i, local, &ev.modifiers, cx) {
                    cx.notify();
                    return;
                }
                if !maximized {
                    self.start_move(i, world, grab);
                }
            }
            // The click that focuses a terminal never reaches its program.
            (Zone::Body, _) if handle => {}
            (Zone::Body, button) => {
                if let Some(s) = self.session_of(i) {
                    let local = self.grid_local(i, world);
                    if button == MouseButton::Left && self.click_link(i, local, &ev.modifiers, cx) {
                        cx.notify();
                        return;
                    }
                    self.terminals[s].mouse_down(local, button, &ev.modifiers);
                    self.drag = Some(Drag::Terminal { index: i, button });
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Start moving node `i`, grabbed at `grab` (world units from its
    /// corner): with the rest of the selection, or with its followers.
    fn start_move(&mut self, i: usize, world: Point<f32>, grab: Point<f32>) {
        if self.selection_count() > 1 {
            self.drag = Some(Drag::Group { last: world, nodes: self.selection_movers() });
            return;
        }
        // A locked orchestrator carries its workers: remember where they sit relative to it.
        let origin = self.nodes[i].pos;
        let followers = self
            .followers(i)
            .into_iter()
            .filter_map(|fid| self.node_index(fid).map(|k| (fid, self.nodes[k].pos)))
            .map(|(fid, p)| (fid, point(p.x - origin.x, p.y - origin.y)))
            .collect();
        self.drag = Some(Drag::Node { index: i, grab, followers });
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.drag, Some(Drag::Divider)) {
            self.drag_divider(ev.position);
            cx.notify();
            return;
        }
        self.hover_link(ev.position, &ev.modifiers, cx);
        let screen = self.local(ev.position);
        let world = self.camera.screen_to_world(screen);
        match self.drag {
            Some(Drag::Node { index, grab, ref followers }) => {
                let p = point(world.x - grab.x, world.y - grab.y);
                self.nodes[index].pos = p;
                for &(fid, off) in followers {
                    if let Some(n) = self.nodes.iter_mut().find(|n| n.id == fid) {
                        n.pos = point(p.x + off.x, p.y + off.y);
                    }
                }
                cx.notify();
            }
            Some(Drag::Lasso { ref mut points }) => {
                points.push(world);
                let points = points.clone();
                self.select_in_lasso(&points);
                cx.notify();
            }
            Some(Drag::Wand { ref mut trail }) => {
                let from = trail.last().copied().unwrap_or(world);
                trail.push(world);
                self.wand_touch(from, world);
                cx.notify();
            }
            Some(Drag::Region { index, ref mut last, ref nodes }) => {
                let (dx, dy) = (world.x - last.x, world.y - last.y);
                *last = world;
                let r = &mut self.regions[index];
                r.pos = point(r.pos.x + dx, r.pos.y + dy);
                for n in self.nodes.iter_mut().filter(|n| nodes.contains(&n.id)) {
                    n.pos = point(n.pos.x + dx, n.pos.y + dy);
                }
                cx.notify();
            }
            Some(Drag::RegionResize { index }) => {
                let r = &mut self.regions[index];
                r.size = size((world.x - r.pos.x).max(240.), (world.y - r.pos.y).max(160.));
                // Never smaller than what is in it.
                self.fit_region(index, &[], false);
                cx.notify();
            }
            Some(Drag::Minimap) => {
                self.minimap_drag(screen);
                cx.notify();
            }
            Some(Drag::Divider) => {}
            Some(Drag::Pan { ref mut last }) => {
                let (dx, dy) = (screen.x - last.x, screen.y - last.y);
                *last = screen;
                self.camera.pan_screen(dx, dy);
                cx.notify();
            }
            Some(Drag::Terminal { index, .. }) => {
                if let Some(s) = self.session_of(index) {
                    let local = self.grid_local(index, world);
                    self.terminals[s].mouse_move(local, &ev.modifiers);
                    cx.notify();
                }
            }
            Some(Drag::Group { ref mut last, ref nodes }) => {
                let (dx, dy) = (world.x - last.x, world.y - last.y);
                *last = world;
                for n in self.nodes.iter_mut().filter(|n| nodes.contains(&n.id)) {
                    n.pos = point(n.pos.x + dx, n.pos.y + dy);
                }
                for &k in &self.selected_regions {
                    if let Some(r) = self.regions.get_mut(k) {
                        r.pos = point(r.pos.x + dx, r.pos.y + dy);
                    }
                }
                cx.notify();
            }
            Some(Drag::Resize { index, .. }) => {
                if self.is_widget_node(&self.nodes[index]) {
                    // A source widget: its contents reflow to the new frame now.
                    let n = &self.nodes[index];
                    let asked = Some(widgets::asked_size(point(world.x - n.pos.x, world.y - n.pos.y)));
                    self.drag = Some(Drag::Resize { index, asked });
                    if let Some(i) = self.resize_widget_to(index) {
                        self.drag = Some(Drag::Resize { index: i, asked });
                        self.fit_while_resizing(i);
                    }
                    cx.notify();
                    return;
                }
                let Some(s) = self.session_of(index) else {
                    // A card: any size, down to something still readable.
                    let n = &mut self.nodes[index];
                    n.size = size((world.x - n.pos.x).max(140.), (world.y - n.pos.y).max(HEADER_H + 50.));
                    n.user_sized = true;
                    self.fit_while_resizing(index);
                    cx.notify();
                    return;
                };
                let n = &self.nodes[index];
                let (w, h) = (world.x - n.pos.x, world.y - n.pos.y - HEADER_H);
                let (cols, rows) = self.grid_fitting(index, w, h);
                self.terminals[s].resize(cols, rows);
                let (cols, rows) = self.terminals[s].grid_size();
                self.nodes[index].size = self.grid_node_size(index, cols, rows);
                self.fit_while_resizing(index);
                self.status = format!("{cols}×{rows}");
                cx.notify();
            }
            None => {
                // Hover motion for apps that track all mouse movement.
                if let Some(id) = self.focused_node
                    && let Some(i) = self.node_index(id)
                    && self.node_at(world) == Some(i)
                    && self.zone(i, world) == Zone::Body
                    && let Some(s) = self.session_of(i)
                {
                    let local = self.grid_local(i, world);
                    self.terminals[s].mouse_move(local, &ev.modifiers);
                }
            }
        }
    }

    fn on_mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let world = self.camera.screen_to_world(self.local(ev.position));
        match self.drag {
            Some(Drag::Terminal { index, button }) if button == ev.button => {
                if let Some(s) = self.session_of(index) {
                    let local = self.grid_local(index, world);
                    self.terminals[s].mouse_up(local, button, &ev.modifiers);
                }
                self.drag = None;
            }
            Some(Drag::Terminal { .. }) => return,
            Some(Drag::Node { index, ref followers, .. }) => {
                let mut dropped: Vec<usize> = followers.iter().map(|f| f.0).collect();
                dropped.push(self.nodes[index].id);
                let moved: Vec<usize> = followers.iter().filter_map(|&(id, _)| self.node_index(id)).collect();
                self.drag = None;
                self.save_layout(index);
                for k in moved {
                    self.save_layout(k);
                }
                // The workspace it lands in grows to hold it.
                self.fit_after_drop(&dropped);
            }
            Some(Drag::Resize { index, asked }) => {
                self.drag = None;
                let id = self.nodes[index].id;
                // A widget writes the size its corner asked for, and only if
                // the corner moved: a click on it writes nothing. Its frame
                // never drops below what its contents need.
                let changed = match (self.is_widget_node(&self.nodes[index]), asked) {
                    (false, _) => {
                        self.save_layout(index);
                        true
                    }
                    (true, Some(want)) => {
                        self.save_widget_size(index, want);
                        true
                    }
                    (true, None) => false,
                };
                if changed {
                    // Saving a widget lays it out again, which may remove nodes.
                    if let Some(i) = self.node_index(id) {
                        self.save_grown(i);
                    }
                    self.fit_after_drop(&[id]);
                }
            }
            Some(Drag::Region { index, ref nodes, .. }) => {
                // Its members' positions are relative to it: one write moves them all.
                let riders = nodes.clone();
                self.drag = None;
                self.save_region(index);
                self.hold_nodes(&riders);
            }
            Some(Drag::RegionResize { index }) => {
                self.drag = None;
                self.save_region_frame(index);
            }
            Some(Drag::Divider) => {
                self.drag = None;
                self.save_split(cx);
            }
            Some(Drag::Group { ref nodes, .. }) => {
                let nodes = nodes.clone();
                self.drag = None;
                let regions = self.selected_regions.clone();
                let carried: Vec<usize> = regions.iter().flat_map(|&k| self.nodes_in_region(k)).collect();
                for k in regions {
                    self.save_region(k);
                }
                self.hold_nodes(&carried);
                let loose: Vec<usize> = nodes.into_iter().filter(|id| !carried.contains(id)).collect();
                self.save_layouts(&loose);
                self.fit_after_drop(&loose);
            }
            Some(_) => self.drag = None,
            None => return,
        }
        cx.notify();
    }

    /// Scroll over the focused terminal goes to the terminal (scrollback, or the app).
    fn scroll_terminal(&mut self, ev: &ScrollEvent) -> bool {
        if ev.modifiers.platform || ev.modifiers.control {
            return false;
        }
        let world = self.camera.screen_to_world(self.local(ev.position));
        let Some(id) = self.focused_node else { return false };
        let Some(i) = self.node_index(id) else { return false };
        let Some(s) = self.session_of(i) else { return false };
        // Zoomed out to its preview there is no scrollback to read: pan.
        if self.node_at(world) != Some(i) || terminal::is_preview(self.camera.zoom * self.text_scale(i)) {
            return false;
        }
        let line_h = self.cell_of(i).1 * self.camera.zoom;
        let lines = match ev.delta {
            ScrollDelta::Pixels(d) => f32::from(d.y) / line_h,
            ScrollDelta::Lines(d) => d.y * 3.,
        };
        self.scroll_accum += lines;
        let whole = self.scroll_accum.trunc();
        self.scroll_accum -= whole;
        let local = self.grid_local(i, world);
        self.terminals[s].wheel(whole as isize, local, &ev.modifiers);
        true
    }

    /// Scrolling over the other split moves its camera (it doesn't take
    /// the keyboard).
    fn on_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.over_other_split(ev.position) {
            let other = !self.second_active();
            self.on_pane(other, |v| v.scroll_canvas(ev, cx));
            return;
        }
        if self.over_board(self.local(ev.position).x) {
            return;
        }
        if self.scroll_terminal(ev) || self.scroll_answer(ev) {
            cx.notify();
            return;
        }
        self.scroll_canvas(ev, cx);
    }

    fn scroll_canvas(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if self.maximized.is_some() || self.over_board(self.local(ev.position).x) {
            return;
        }
        self.flight = None;
        let anchor = self.local(ev.position);
        match ev.delta {
            ScrollDelta::Pixels(d) => {
                let (dx, dy): (f32, f32) = (d.x.into(), d.y.into());
                if ev.modifiers.platform || ev.modifiers.control {
                    self.camera.zoom_at(anchor, (dy * 0.01).exp());
                } else {
                    self.camera.pan_screen(dx, dy);
                }
            }
            // Mouse wheel: zoom.
            ScrollDelta::Lines(d) => self.camera.zoom_at(anchor, (d.y * 0.1).exp()),
        }
        cx.notify();
    }

    fn on_pinch(&mut self, ev: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.over_other_split(ev.position) {
            let other = !self.second_active();
            self.on_pane(other, |v| v.pinch_canvas(ev, cx));
            return;
        }
        self.pinch_canvas(ev, cx);
    }

    fn pinch_canvas(&mut self, ev: &PinchEvent, cx: &mut Context<Self>) {
        if self.maximized.is_some() || self.over_board(self.local(ev.position).x) {
            return;
        }
        self.flight = None;
        self.camera.zoom_at(self.local(ev.position), 1.0 + ev.delta);
        cx.notify();
    }

    /// Camera hotkeys. Returns true if the key was handled.
    fn handle_camera_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        let slot = match ks.key.as_str() {
            "f1" => 0,
            "f2" => 1,
            "f3" => 2,
            "f4" => 3,
            _ => return false,
        };
        // Camera spots are on the canvas: leave the full-window view first.
        self.restore_maximized();
        if ks.modifiers.control {
            self.slots[slot] = Some(self.camera);
            self.status = format!("Saved camera F{} at ({:.0}, {:.0}) zoom {:.2}", slot + 1, self.camera.pos.x, self.camera.pos.y, self.camera.zoom);
        } else if let Some(target) = self.slots[slot] {
            self.flight = Some(CameraFlight::new(self.camera, target));
            self.status = format!("Jumped to camera F{}", slot + 1);
        } else {
            self.status = format!("Camera F{} is empty (Ctrl+F{} to save)", slot + 1, slot + 1);
        }
        cx.notify();
        true
    }

    /// ⌘C / ⌘V / ⌘A on the focused terminal.
    fn handle_clipboard_key(&mut self, ks: &Keystroke, s: usize, cx: &mut Context<Self>) -> bool {
        let m = &ks.modifiers;
        if !m.platform || m.control || m.alt {
            return false;
        }
        match ks.key.as_str() {
            "c" => {
                if let Some(text) = self.terminals[s].selection_text() {
                    self.status = format!("Copied {} chars", text.chars().count());
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "v" => self.paste_clipboard(s, cx),
            "a" => self.terminals[s].select_all(),
            _ => return false,
        }
        true
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.pending_keystroke = None;
        let ks = &ev.keystroke;
        let plain = !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt;
        if self.chooser.is_some() {
            self.handle_chooser_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.palette.is_some() {
            self.handle_palette_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.naming_project.is_some() {
            self.handle_naming_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.side_rename.is_some() {
            self.handle_side_rename_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.side_menu.is_some() {
            self.handle_side_menu_key(ks, ev.is_held, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.card_edit.is_some() && self.handle_card_edit_key(ks, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.node_menu.is_some() {
            self.handle_menu_key(ks, ev.is_held, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // An archived card's armed ×: Esc cancels it.
        if plain && ks.key == "escape" && self.archived_confirm.is_armed() {
            self.archived_confirm.clear();
            self.status.clear();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // The machine canvas hides the focused node and the selection, so only
        // keys that go somewhere else get through: ⌘T (a terminal on this
        // machine, shown at once), ⌘K, ⌘J, ⌘1–⌘9, ⌘\, ⌘/, ⌘, and ⌘Q. ⌘W, ⌘V,
        // ⌘M, ⌘↩, ⌘=, ⌘L and typing would act on what can't be seen. Esc goes back.
        let closes_overlay = plain && ks.key == "escape" && (self.fleet.settings_open || self.show_help);
        if self.board.open.is_some() && !closes_overlay {
            if !machines::passes_board(ks) {
                if plain && ks.key == "escape" {
                    self.close_machine();
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ks.key == "t" {
                self.close_machine();
            }
        }
        if self.layout_keys {
            self.handle_layout_key(ks.key.as_str());
            self.layout_keys = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.fleet.settings_open && plain && ks.key == "escape" {
            self.fleet.settings_open = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.show_help && plain && (ks.key == "escape" || ks.key_char.as_deref() == Some("?")) {
            self.show_help = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.handle_camera_key(ev, cx) || self.handle_node_key(ks, ev.is_held, cx) || self.handle_nav_key(ks, cx) {
            cx.stop_propagation();
            return;
        }
        // Only a terminal that can be seen here takes typing (not minimized,
        // not on the other split's canvas, not behind a maximized node).
        let typing_target = self.typing_terminal();
        if typing_target.is_none() && ks.key == "escape" && self.selection_count() > 0 {
            self.clear_selection();
            cx.notify();
            return;
        }
        if typing_target.is_none() && plain && (ks.key_char.as_deref() == Some("?") || ks.key == "?") {
            self.show_help = !self.show_help;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // A focused decision card takes its keys (a, 1–9, w, r, s, d, u).
        if typing_target.is_none() && plain && self.handle_desk_key(ks.key.as_str(), cx) {
            cx.stop_propagation();
            return;
        }
        // Typing into a node means you've seen it.
        if let Some(id) = self.focused_node {
            self.mark_seen(id, cx);
        }
        let Some(s) = typing_target else { return };
        if self.handle_clipboard_key(&ev.keystroke, s, cx) {
            self.after_input();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.terminals[s].key_down(&ev.keystroke) {
            self.terminals[s].clear_selection();
            self.after_input();
            cx.stop_propagation();
            cx.notify();
        } else {
            // Plain text: the platform's text input will deliver it to `commit_text`.
            self.pending_keystroke = Some(ev.keystroke.clone());
        }
    }

    // ----- IME / text input -----

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked_text = None;
        let ks = self.pending_keystroke.take();
        // Not into a terminal that can't be seen here (`typing_terminal`).
        if let Some(s) = self.typing_terminal() {
            self.terminals[s].clear_selection();
            self.terminals[s].commit_text(text, ks.as_ref());
            self.after_input();
        }
        cx.notify();
    }

    fn set_marked_text(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.marked_text = text.filter(|t| !t.is_empty());
        cx.notify();
    }

    // ----- rendering -----

    fn render_region(&self, k: usize, r: &Region) -> impl IntoElement {
        let selected = self.selected_regions.contains(&k);
        let z = self.camera.zoom;
        let p = self.camera.world_to_screen(r.pos);
        let editable = r.editable();
        // Another machine may have named it: drawn as text, nothing more.
        let label = match &r.access {
            Access::Write => r.label.clone(),
            Access::Dimmed(why) | Access::ReadOnly(why) => format!("{} · {}", r.label, sync::why_words(why, &r.key.machine)),
        };
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(r.size.width * z))
            .h(px(r.size.height * z))
            .rounded(px(10. * z))
            .bg(r.color.opacity(if editable { 0.035 } else { 0.02 }))
            .border_1()
            .border_color(if selected { theme::c(theme::t().accent) } else { r.color.opacity(if editable { 0.22 } else { 0.1 }) })
            .text_scaled(TextSize::Head, z)
            .text_color(r.color.opacity(if editable { 0.75 } else { 0.45 }))
            .child(
                // The label strip: drag it to move a workspace and what's in it.
                div()
                    .h(px(workspaces::LABEL_H * z))
                    .px(px(12. * z))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .when(editable, |d| d.cursor(CursorStyle::OpenHand))
                    .child(label),
            )
            .when(editable, |d| {
                d.child(
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .size(px(workspaces::CORNER * z))
                        .rounded_br(px(10. * z))
                        .bg(workspaces::corner_color(r))
                        .cursor(CursorStyle::ResizeUpLeftDownRight)
                        .child(grip(z)),
                )
            })
    }

    fn render_node(&mut self, i: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let z = self.camera.zoom;
        // The keyboard is in the split with the keyboard, even when both show this node.
        let focused = !self.pane_inactive && self.focused_node == Some(self.nodes[i].id);
        let mut title = self.nodes[i].title.clone();
        let body = match self.nodes[i].kind {
            NodeKind::Card { ref body, todo } => {
                let lines = if todo { self.todo_rows(self.nodes[i].id, body, cx) } else { self.card_text(self.nodes[i].id, body, self.nodes[i].title == "Blocked", cx) };
                // Its own text size: the body scales, the header stays.
                let s = self.card_scale(self.nodes[i].id);
                div()
                    .flex_1()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(div().p(px(10. * z * s)).flex().flex_col().gap(px(4. * z * s)).text_size(px(cardedit::CARD_TEXT * z * s)).children(lines))
                    .child(grip(z))
                    .into_any_element()
            }
            NodeKind::Source { .. } => self.source_body(i, cx),
            NodeKind::Placeholder { ref text } => div().flex_1().w_full().p(px(10. * z)).text_color(rgb(theme::t().text_faint)).child(text.clone()).into_any_element(),
            NodeKind::Terminal { session } => {
                // Its own text size: drawn at camera zoom × its scale.
                let z = z * self.text_scale(i);
                let link = self.link_hover.as_ref().filter(|h| h.node == self.nodes[i].id).map(|h| h.link.clone());
                // Not the focused one: a drag on it moves it (`on_mouse_down`).
                let handle = self.focused_node != Some(self.nodes[i].id);
                let t = &mut self.terminals[session];
                if let Some(t) = t.title() {
                    title = t;
                }
                let frame = t.frame();
                let paint_acc = self.frame_stats.paint_acc.clone();
                let preedit = if focused { self.marked_text.clone() } else { None };
                // Text goes to the palette, not the terminal, while an overlay is open.
                let input = (focused
                    && self.palette.is_none()
                    && self.chooser.is_none()
                    && self.node_menu.is_none()
                    && self.card_edit.is_none()
                    && self.side_rename.is_none()
                    && !self.show_help)
                    .then(|| (cx.entity(), self.focus.clone()));
                let app_mouse = t.wants_mouse(&Modifiers::default());
                div()
                    .debug_selector(|| "terminal-body".into())
                    .flex_1()
                    .w_full()
                    .relative()
                    .cursor(if link.is_some() {
                        CursorStyle::PointingHand
                    } else if handle {
                        CursorStyle::OpenHand
                    } else if app_mouse {
                        CursorStyle::Arrow
                    } else {
                        CursorStyle::IBeam
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let t0 = std::time::Instant::now();
                                terminal::paint_frame(&frame, bounds, z, focused, preedit.as_deref(), window, cx);
                                if let Some(l) = &link {
                                    terminal::paint_link_underline(&frame, l, bounds, z, window);
                                }
                                if let Some((view, focus)) = input {
                                    // Register for text input (typing, IME, dead keys) while focused.
                                    let m = terminal::cell_metrics(z, window);
                                    let cursor_bounds = frame.cursor.map(|(cx_, cy)| {
                                        let o = bounds.origin + point(px(terminal::padding() * z) + m.cell_w * cx_ as f32, px(terminal::padding() * z) + m.line_h * cy as f32);
                                        Bounds::new(o, size(m.cell_w, m.line_h))
                                    });
                                    window.handle_input(&focus, TerminalInput { view, cursor_bounds, cell_w: m.cell_w }, cx);
                                }
                                paint_acc.set(paint_acc.get() + t0.elapsed().as_secs_f32() * 1000.);
                            },
                        )
                        .size_full(),
                    )
                    .child(grip(z))
                    .into_any_element()
            }
        };
        let controls = self.header_controls(i, cx);
        let n = &self.nodes[i];
        let name = self.term_name(n);
        if let Some(name) = &name {
            title = format!("{name} · {title}");
        }
        title = crate::remote::clean(&title);
        let role = self.role_of(n);
        let tags = self.tags_of(n);
        let unread = n.addr.as_ref().and_then(|a| self.unread.get(a)).copied().unwrap_or(0);
        // Flat chips (`ui::chip`): a state chip is its color's text on a faint
        // wash of it; the rest are plain text.
        let minimized = n.minimized;
        let p = self.camera.world_to_screen(n.pos);
        let attn = self.attention_of(n).filter(|_| !self.parked.contains(&n.id)).cloned();
        // A source's failed run: needs the user until looked at.
        let src_attn = self.source_attention(n);
        let attn_color = attn.as_ref().and_then(attention::state_color).or(src_attn.as_ref().map(|_| theme::c(theme::t().err)));
        let needs_user = attn.as_ref().is_some_and(|a| a.needs_user) || src_attn.is_some();
        let selected = self.selected.contains(&n.id);
        // Its machine is down or not answering: dimmed, and it takes no input.
        let down = n.addr.as_ref().and_then(|a| self.down_word(a));
        // Flat: a hairline edge, a step brighter when focused; needs-you
        // tints it (no glow); the status dot in the header carries the rest.
        let border = match attn_color {
            _ if selected => theme::c(theme::t().accent),
            Some(c) if needs_user => c.opacity(0.7),
            _ if focused => theme::c(theme::t().border_hi),
            _ => theme::c(theme::t().border),
        };
        // The header's status dot: the attention state's color; a card's or
        // a source node's own color; else faint.
        let dot = match attn_color {
            _ if down.is_some() => theme::c(theme::t().err),
            Some(c) => c,
            None if n.card.is_some() || matches!(n.kind, NodeKind::Source { .. }) => n.accent.hsla(),
            None => theme::c(theme::t().text_faint).opacity(0.6),
        };
        let attn_chip = attn
            .as_ref()
            .and_then(|a| Some((attention::state_label(a, |t| self.addr_name(t))?, attention::state_color(a)?, a.needs_user)))
            .or(src_attn.as_ref().map(|_| ("needs you".to_string(), theme::c(theme::t().err), true)));
        // An agent's `bgr need-user`: the user can dismiss it.
        let dismiss = attn.as_ref().is_some_and(|a| a.needs_user && a.kind.as_deref() == Some("user")).then(|| n.addr.clone()).flatten();
        let resume = n.addr.clone().filter(|a| self.offered.contains(a));
        let file_offer = n.addr.as_ref().and_then(|a| Some((a.clone(), self.file_offer(a)?, self.fetching.contains(a))));
        let lost = n.addr.as_ref().and_then(|a| self.lost_keys.get(a)).map(|l| l.0).filter(|&b| b > 0);
        let bg: Hsla = if n.card.is_some() {
            // Cards read as sticky notes: tinted by their color.
            theme::c(theme::t().surface).blend(n.accent.hsla().opacity(0.08))
        } else {
            theme::c(theme::t().surface)
        };
        let badge = match (&n.badge, down) {
            (Some(b), Some(w)) => Some(format!("{b} · {w}")),
            (b, _) => b.clone(),
        };
        let node_addr = n.addr.clone();
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(n.shown_size().width * z))
            .h(px(n.shown_size().height * z))
            .rounded(px(6. * z))
            .bg(bg)
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .text_scaled(TextSize::Title, z)
            .text_color(rgb(theme::t().text))
            .flex()
            .flex_col()
            .child(
                div()
                    .group(NODE_HEADER)
                    .h(px(HEADER_H * z))
                    .flex_none()
                    .px(px(10. * z))
                    .flex()
                    .items_center()
                    .when(!minimized, |d| d.border_b_1().border_color(rgb(theme::t().border)))
                    .cursor(CursorStyle::OpenHand)
                    .overflow_hidden()
                    .gap(px(8. * z))
                    .child(div().flex_none().size(px((6. * z).max(3.))).rounded_full().bg(dot))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(if focused || needs_user { theme::c(theme::t().text) } else { theme::c(theme::t().text_dim) })
                            .child(title),
                    )
                    .when(unread > 0, |d| d.child(Chip::new(format!("✉ {unread}"), theme::c(theme::t().warn), Look::Wash).zoom(z).build()))
                    .children(attn_chip.map(|(t, c, solid)| Chip::new(t, c, if solid { Look::Wash } else { Look::Plain }).zoom(z).build()))
                    .children(dismiss.map(|a| {
                        Chip::new("dismiss", theme::c(theme::t().text_dim), Look::Plain)
                            .zoom(z)
                            .build()
                            .cursor_pointer()
                            .hover(|d| d.text_color(rgb(theme::t().text)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.dismiss_need_user(&a, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                    }))
                    .children(resume.map(|a| {
                        let b = a.clone();
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4. * z))
                            .child(Chip::new("⟲ resume", theme::c(theme::t().ok), Look::Wash).zoom(z).build().cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.resume(&a, true, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                            .child(IconButton::new("×").scale(z).build().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.resume(&b, false, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                    }))
                    .children(file_offer.map(|(a, offer, fetching)| {
                        // Files its program offers (`bgr offer`): a click saves them to Downloads.
                        let b = a.clone();
                        let words = if fetching { "fetching…".to_string() } else { transfer::offer_words(&offer) };
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4. * z))
                            .child(Chip::new(format!("↓ {words}"), theme::c(theme::t().ok), Look::Wash).zoom(z).build().cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.fetch_offer(&a, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                            .child(IconButton::new("×").scale(z).build().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.clear_offer(&b, cx);
                                    v.status = "Offer dismissed".into();
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                    }))
                    .children(role.map(|r| Chip::new(r.clone(), hosts::role_color(&r), Look::Plain).zoom(z).build()))
                    .children(tags.into_iter().map(|t| Chip::new(format!("#{t}"), theme::c(theme::t().text_faint), Look::Plain).zoom(z).build()))
                    .children(badge.map(|b| Chip::new(b, if down.is_some() { theme::c(theme::t().err) } else { theme::c(theme::t().text_faint) }, Look::Plain).zoom(z).build()))
                    .children(controls),
            )
            // The warning strips lie over the top of the body, not above it:
            // taking height from a terminal's box would push its last rows (an
            // agent's prompt) out of sight, since its grid doesn't shrink.
            .when(!minimized, |d| {
                let lost = lost.map(|bytes| {
                    div()
                        .px(px(10. * z))
                        .py(px(2. * z))
                        .bg(theme::c(theme::t().surface).blend(theme::c(theme::t().warn).opacity(0.14)))
                        .text_color(rgb(theme::t().warn))
                        .text_scaled(TextSize::Small, z)
                        .cursor_pointer()
                        .child(format!("⚠ the last {bytes} typed bytes may not have arrived · check before going on · click to dismiss"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                if let Some(a) = &node_addr {
                                    v.lost_keys.remove(a);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                });
                let down_strip = down.map(|w| {
                    div()
                        .px(px(10. * z))
                        .py(px(2. * z))
                        .bg(theme::c(theme::t().surface).blend(theme::c(theme::t().err).opacity(0.1)))
                        .text_color(rgb(theme::t().err))
                        .text_scaled(TextSize::Small, z)
                        .child(match w {
                            "not answering" => "Not answering: typing is off until it answers again".to_string(),
                            w => format!("{}: typing is off", capitalized(w)),
                        })
                });
                let strips = (lost.is_some() || down_strip.is_some()).then(|| div().absolute().top_0().left_0().right_0().flex().flex_col().children(lost).children(down_strip));
                d.child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .flex_col()
                        .relative()
                        .child(if down.is_some() { div().flex_1().w_full().flex().flex_col().opacity(0.4).child(body).into_any_element() } else { body })
                        .children(strips),
                )
            })
            .into_any_element()
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// gpui text input handler for the focused terminal: receives typed text,
/// IME composition, and dead-key results from the platform.
struct TerminalInput {
    view: Entity<CanvasView>,
    cursor_bounds: Option<Bounds<Pixels>>,
    cell_w: Pixels,
}

impl InputHandler for TerminalInput {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let len = self.view.read(cx).marked_text.as_ref()?.encode_utf16().count();
        Some(0..len)
    }

    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App) -> Option<String> {
        None
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut App) {
        self.view.update(cx, |v, cx| v.commit_text(text, cx));
        window.invalidate_character_coordinates();
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, new_text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |v, cx| v.set_marked_text(Some(new_text.to_string()), cx));
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |v, cx| v.set_marked_text(None, cx));
    }

    fn bounds_for_range(&mut self, range: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        let mut b = self.cursor_bounds?;
        b.origin.x += self.cell_w * range.start as f32;
        Some(b)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }

    /// Holding a key repeats it (terminal behavior) instead of opening the accent picker.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }

    /// With a CJK input source active, printable keys go to the IME first.
    fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
        true
    }
}

impl Focusable for CanvasView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The button that drags the magic wand over the empty canvas; the others pan.
fn wand_button(drag: battleground_config::PointerDrag) -> MouseButton {
    match drag {
        battleground_config::PointerDrag::Select => MouseButton::Left,
        battleground_config::PointerDrag::Pan => MouseButton::Right,
    }
}

/// Terminal cell size in world units (at zoom 1.0).
fn terminal_cell_size(cx: &App) -> (f32, f32) {
    let ts = cx.text_system();
    let font_size = px(terminal::base_font_size());
    let id = ts.resolve_font(&terminal::term_font());
    let w = ts.advance(id, font_size, 'M').map(|s| f32::from(s.width)).unwrap_or(8.0);
    (w, terminal::base_font_size() * terminal::line_height_factor())
}

impl CanvasView {
    /// Move pinned nodes (cards) to follow their anchor. The one being dragged stays put.
    fn follow_pins(&mut self) {
        let dragged = match self.drag {
            Some(Drag::Node { index, .. }) => Some(index),
            _ => None,
        };
        for i in 0..self.nodes.len() {
            let Some(pin) = self.nodes[i].pin else { continue };
            if Some(i) == dragged {
                continue;
            }
            if let Some(a) = self.node_index(pin.anchor) {
                let p = self.nodes[a].pos;
                self.nodes[i].pos = point(p.x + pin.offset.x, p.y + pin.offset.y);
            }
        }
    }

    /// World-space lines from each spawning terminal to the terminals it spawned.
    fn parent_links(&self) -> Vec<(Point<f32>, Point<f32>, Hsla)> {
        let mut out = Vec::new();
        for n in &self.nodes {
            let Some(parent) = self.parent_of(n) else { continue };
            let Some(pi) = self.terminal_node(&parent).and_then(|nid| self.node_index(nid)) else { continue };
            let p = &self.nodes[pi];
            if !self.shown(n) || !self.shown(p) {
                continue;
            }
            let color = self.role_of(n).as_deref().map(hosts::role_color).unwrap_or(n.accent.hsla());
            out.push((point(p.pos.x + p.size.width, p.pos.y + HEADER_H / 2.), point(n.pos.x, n.pos.y + HEADER_H / 2.), color));
        }
        out
    }
}

fn paint_links(links: &[(Point<f32>, Point<f32>, Hsla)], cam: Camera, origin: Point<f32>, window: &mut Window) {
    let at = |p: Point<f32>| {
        let s = cam.world_to_screen(p);
        point(s.x + origin.x, s.y + origin.y)
    };
    for &(a, b, color) in links {
        let (sa, sb) = (at(a), at(b));
        let dx = ((sb.x - sa.x).abs() / 2.).max(40. * cam.zoom);
        let mut path = gpui::PathBuilder::stroke(px((2. * cam.zoom).max(1.)));
        path.move_to(point(px(sa.x), px(sa.y)));
        path.cubic_bezier_to(point(px(sb.x), px(sb.y)), point(px(sa.x + dx), px(sa.y)), point(px(sb.x - dx), px(sb.y)));
        if let Ok(path) = path.build() {
            window.paint_path(path, color.opacity(0.3));
        }
    }
}

/// Paint a dot grid that thins out as you zoom out.
fn paint_grid(bounds: Bounds<Pixels>, cam: Camera, window: &mut Window) {
    let mut step = 40.0;
    while step * cam.zoom < 18.0 {
        step *= 2.0;
    }
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    let tl = cam.screen_to_world(point(0., 0.));
    let start_x = (tl.x / step).floor() * step;
    let start_y = (tl.y / step).floor() * step;
    let dot = (1.5 * cam.zoom.sqrt()).max(1.0);
    let color = theme::c(theme::t().grid);
    let o = bounds.origin;
    let mut y = start_y;
    while (y - cam.pos.y) * cam.zoom < h {
        let mut x = start_x;
        while (x - cam.pos.x) * cam.zoom < w {
            let s = cam.world_to_screen(point(x, y));
            window.paint_quad(fill(Bounds::new(point(o.x + px(s.x), o.y + px(s.y)), size(px(dot), px(dot))), color));
            x += step;
        }
        y += step;
    }
}

impl Render for CanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_start = std::time::Instant::now();
        if let Some(last) = self.frame_stats.last {
            self.frame_stats.intervals_ms.push(last.elapsed().as_secs_f32() * 1000.);
            let painted = self.frame_stats.paint_acc.replace(0.);
            self.frame_stats.paint_ms.push(painted);
        }
        self.frame_stats.last = Some(render_start);
        if self.canvas_dirty {
            self.sync_from_state(cx);
        }
        self.fit_cards();
        self.follow_pins();
        self.refresh_fleet_viz();
        self.parked = self.parked_nodes();
        let vp = window.viewport_size();
        let (vw, vh): (f32, f32) = (vp.width.into(), vp.height.into());
        self.window_px = (vw, vh);
        let (mine, other) = self.split_rects((vw, vh));
        // The other split first, so what drawing leaves behind (agents'
        // sizes at its zoom, the HUD's place) is this one's, for the
        // events that follow.
        let other = other.map(|r| {
            self.swap_pane();
            self.pane_inactive = true;
            let e = self.render_pane(r, window, cx);
            self.pane_inactive = false;
            self.swap_pane();
            e
        });
        let mine = self.render_pane(mine, window, cx);
        self.frame_stats.render_ms.push(render_start.elapsed().as_secs_f32() * 1000.);
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(theme::t().bg))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .capture_any_mouse_down(cx.listener(Self::on_mouse_down_capture))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| this.hover_link(this.pointer, &ev.modifiers, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_drop(cx.listener(Self::on_file_drop))
            .on_pinch(cx.listener(Self::on_pinch))
            .children(other)
            .child(mine)
            .children(self.render_divider(cx))
    }
}

impl CanvasView {
    /// One split's canvas and panels, in its rectangle of the window (the
    /// whole window when it isn't split). Overlays (menus, the palette,
    /// settings, toasts) go in the split with the keyboard.
    fn render_pane(&mut self, rect: splits::Rect, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let active = !self.pane_inactive;
        self.pane_origin = rect.origin;
        let (vw, vh) = rect.size;
        self.last_viewport = (vw, vh);
        if let Some(flight) = &self.flight {
            let (cam, done) = flight.sample();
            self.camera = cam;
            if done {
                self.flight = None;
            } else {
                window.request_animation_frame();
            }
        }
        if self.step_glides() {
            window.request_animation_frame();
        }
        self.save_camera_soon(cx);
        self.size_fleet_nodes();
        if self.maximized_viewport_changed() {
            self.fit_maximized();
        }
        let maximized = self.maximized.as_ref().map(|m| m.node);
        let cam = self.camera;
        let origin = self.pane_origin;
        let mut node_elements = Vec::with_capacity(self.nodes.len());
        let links = if maximized.is_some() { Vec::new() } else { self.parent_links() };
        let waiting = self.attention_queue().len();
        let minimap = self.render_minimap(cx);
        // Pinned cards draw above everything, so they stay visible on their node.
        let order: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].pin.is_none()).chain((0..self.nodes.len()).filter(|&i| self.nodes[i].pin.is_some())).collect();
        for i in order {
            // Cull nodes that are entirely off screen.
            let n = &self.nodes[i];
            if maximized.is_some_and(|m| m != n.id) || !self.shown(n) {
                continue;
            }
            if !hosts::on_screen(&cam, n.pos, n.shown_size(), (vw, vh)) {
                continue;
            }
            if self.is_fleet_agent(n) {
                node_elements.push(self.render_agent_node(i, cx));
                continue;
            }
            node_elements.push(self.render_node(i, cx));
        }
        // Every source widget on this canvas: its frame, header and grip.
        let mut fleet_regions = if maximized.is_some() { Vec::new() } else { self.render_fleet_regions() };
        if maximized.is_none() {
            fleet_regions.extend(self.render_release_links());
        }
        let hud = self.render_hud(cx);
        let toasts = if active { self.render_toasts(cx) } else { None };
        let status = if active {
            format!(
                "{}    [cam ({:.0}, {:.0}) zoom {:.2}]{}",
                self.status,
                cam.pos.x,
                cam.pos.y,
                cam.zoom,
                match (&self.target_machine, &self.locked_machine) {
                    (Some(m), _) => format!(" · new terminals → {}", self.machine_label(m)),
                    (None, Some(m)) => format!(" · new terminals → {} (locked)", self.machine_label(m)),
                    (None, None) => String::new(),
                }
            )
        } else {
            self.inactive_status()
        };
        // Its own id, so the two splits' rows and scroll areas keep their
        // state apart.
        div()
            .id(if self.second_active() { "split-2" } else { "split-1" })
            .absolute()
            .left(px(rect.origin.x))
            .top(px(rect.origin.y))
            .w(px(vw))
            .h(px(vh))
            .overflow_hidden()
            .bg(rgb(theme::t().bg))
            .child(canvas(|_, _, _| {}, move |bounds, _, window, _| paint_grid(bounds, cam, window)).absolute().size_full())
            .children(self.regions.iter().enumerate().filter(|_| maximized.is_none()).map(|(k, r)| self.render_region(k, r)))
            .children(fleet_regions)
            .child(canvas(|_, _, _| {}, move |_, _, window, _| paint_links(&links, cam, origin, window)).absolute().size_full())
            .children(node_elements)
            .children(if maximized.is_some() { Vec::new() } else { self.render_envelopes(window) })
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(STATUS_H))
                    .flex()
                    .items_center()
                    .px_3()
                    .bg(rgb(theme::t().panel))
                    .border_t_1()
                    .border_color(rgb(theme::t().border))
                    .text_xs()
                    .text_color(rgb(theme::t().text_faint))
                    .when(!active, |d| d.opacity(0.7))
                    .when(waiting > 0, |d| {
                        d.child(div().flex_none().mr(px(24.)).text_color(rgb(theme::t().err)).child(format!("● {waiting} need{} you (⌘J)", if waiting == 1 { "s" } else { "" })))
                    })
                    .child(div().overflow_hidden().whitespace_nowrap().child(status)),
            )
            .children(match &self.drag {
                Some(Drag::Lasso { points }) if active => Some(self.render_lasso(points)),
                Some(Drag::Wand { trail }) if active => Some(self.render_wand(trail)),
                _ => None,
            })
            .children(if active && self.drag.is_none() && maximized.is_none() { self.render_selection_bar(cx) } else { None })
            .children(hud)
            .children(self.render_board(cx))
            .children(self.render_sidebar(cx))
            .children(minimap)
            .children(toasts)
            .children(if active { self.render_note(cx) } else { None })
            .when(active && self.show_help, |d| d.child(self.render_help()))
            .children(if active { self.render_node_menu(cx) } else { None })
            .children(if active { self.render_side_menu(cx) } else { None })
            .children(if active { self.render_palette(cx) } else { None })
            .children(if active { self.render_chooser(cx) } else { None })
            .children(if active { self.render_settings(cx) } else { None })
            .into_any_element()
    }
}

impl CanvasView {
    /// Envelopes flying from sender to recipient along a gentle arc.
    fn render_envelopes(&mut self, window: &mut Window) -> Vec<gpui::AnyElement> {
        self.envelopes.retain(|e| e.start.elapsed() < ENVELOPE_FLIGHT);
        if self.envelopes.is_empty() {
            return Vec::new();
        }
        window.request_animation_frame();
        let z = self.camera.zoom;
        let out_port = |n: &Node| point(n.pos.x + n.size.width, n.pos.y + HEADER_H / 2.);
        let in_port = |n: &Node| point(n.pos.x, n.pos.y + HEADER_H / 2.);
        let mut out = Vec::new();
        for e in &self.envelopes {
            let Some(to) = self.node_index(e.to).filter(|&i| self.shown(&self.nodes[i])).map(|i| in_port(&self.nodes[i])) else { continue };
            let from = e.from.and_then(|f| self.node_index(f)).map(|i| out_port(&self.nodes[i])).unwrap_or(point(to.x - 400., to.y + 300.));
            let t = (e.start.elapsed().as_secs_f32() / ENVELOPE_FLIGHT.as_secs_f32()).min(1.);
            let t = t * t * (3. - 2. * t);
            // Same curve as the parent → child links, so mail rides along them.
            let dx = ((to.x - from.x).abs() / 2.).max(40.);
            let (c1, c2) = (point(from.x + dx, from.y), point(to.x - dx, to.y));
            let u = 1. - t;
            let bez = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d;
            let w = point(bez(from.x, c1.x, c2.x, to.x), bez(from.y, c1.y, c2.y, to.y));
            let s = self.camera.world_to_screen(w);
            let size = (22. * z).max(12.);
            out.push(
                div()
                    .absolute()
                    .left(px(s.x - size / 2.))
                    .top(px(s.y - size / 2.))
                    .size(px(size))
                    .rounded(px(size / 4.))
                    .bg(rgb(theme::t().warn))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(size * 0.7))
                    .text_color(rgb(theme::t().on_color))
                    .child("✉")
                    .into_any_element(),
            );
        }
        out
    }
}

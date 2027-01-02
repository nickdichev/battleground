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
    Resize { index: usize },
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
        self.nodes.iter().rposition(|n| {
            let s = n.shown_size();
            let inside = self.shown(n) && world.x >= n.pos.x && world.x <= n.pos.x + s.width && world.y >= n.pos.y && world.y <= n.pos.y + s.height;
            // A widget's body is canvas: only its strip and corner are it.
            inside && (!self.is_widget_node(n) || widgets::part_at(point(world.x - n.pos.x, world.y - n.pos.y), s) != widgets::Part::Body)
        })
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
            (Zone::Grip, MouseButton::Left) if !maximized => self.drag = Some(Drag::Resize { index: i }),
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
            Some(Drag::Resize { index }) => {
                if self.is_widget_node(&self.nodes[index]) {
                    // A source widget: its contents reflow to the new frame now.
                    if let Some(i) = self.resize_widget_to(index, world) {
                        self.drag = Some(Drag::Resize { index: i });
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
            Some(Drag::Resize { index }) => {
                self.drag = None;
                let id = self.nodes[index].id;
                if self.is_widget_node(&self.nodes[index]) {
                    // A widget saves the size asked for (`save_widget_size`);
                    // its frame never drops below what its contents need.
                    self.ask_widget_size(index, world);
                }
                self.save_layout(index);
                // Saving a widget lays it out again, which may remove nodes.
                if let Some(i) = self.node_index(id) {
                    self.save_grown(i);
                }
                self.fit_after_drop(&[id]);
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
                for &id in &loose {
                    if let Some(i) = self.node_index(id) {
                        self.save_layout(i);
                    }
                }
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
            .children(lost.filter(|_| !minimized).map(|bytes| {
                div()
                    .flex_none()
                    .px(px(10. * z))
                    .py(px(2. * z))
                    .bg(theme::c(theme::t().warn).opacity(0.14))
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
            }))
            .children(down.filter(|_| !minimized).map(|w| {
                div().flex_none().px(px(10. * z)).py(px(2. * z)).bg(theme::c(theme::t().err).opacity(0.1)).text_color(rgb(theme::t().err)).text_scaled(TextSize::Small, z).child(
                    match w {
                        "not answering" => "Not answering: typing is off until it answers again".to_string(),
                        w => format!("{}: typing is off", capitalized(w)),
                    },
                )
            }))
            .when(!minimized, |d| d.child(if down.is_some() { div().flex_1().w_full().flex().flex_col().opacity(0.4).child(body).into_any_element() } else { body }))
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

/// Synthetic keys for the `screenshot` feature's scenes.
#[cfg(feature = "screenshot")]
impl CanvasView {
    fn synth_key(key: &str, ch: Option<&str>, control: bool) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke { key: key.into(), key_char: ch.map(Into::into), modifiers: gpui::Modifiers { control, ..Default::default() } },
            is_held: false,
            prefer_character_input: false,
        }
    }
}

#[cfg(feature = "screenshot")]
impl CanvasView {
    /// Point the camera so every node fits in the viewport.
    pub fn demo_fit_all(&mut self, viewport: Size<f32>) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for n in self.nodes.iter().filter(|n| self.shown(n)) {
            x0 = x0.min(n.pos.x);
            y0 = y0.min(n.pos.y);
            x1 = x1.max(n.pos.x + n.shown_size().width);
            y1 = y1.max(n.pos.y + n.shown_size().height);
        }
        let zoom = (viewport.width / (x1 - x0)).min(viewport.height / (y1 - y0)) * 0.95;
        self.camera = Camera { pos: point(x0 - 20., y0 - 20.), zoom };
    }

    pub fn demo_set_camera(&mut self, pos: Point<f32>, zoom: f32) {
        self.camera = Camera { pos, zoom };
    }

    /// A world point as a window point, for `scene_drag`.
    fn scene_window_point(&self, world: Point<f32>) -> Point<f32> {
        let s = self.camera.world_to_screen(world);
        point(s.x + self.pane_origin.x, s.y + self.pane_origin.y)
    }

    /// The widgets on the canvas on screen (their node ids), left to right.
    fn scene_widgets_here(&self) -> Vec<usize> {
        let mut out: Vec<(f32, usize)> = self.fleet.widgets.iter().filter_map(|w| self.widget_rect(w).filter(|r| r.2 == self.project).map(|r| (r.0.x, w.node))).collect();
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.into_iter().map(|w| w.1).collect()
    }

    /// The widget narrowed and filtered to `state:…` (steps 16, 17).
    fn scene_state_widget(&self) -> Option<usize> {
        self.fleet.widgets.iter().find(|w| w.filter.starts_with("state:")).map(|w| w.node)
    }

    /// The camera on where the widgets here land when arranged in a row
    /// (else a column), while they are still gliding there.
    fn scene_frame_arranged(&mut self, row: bool) {
        let sizes: Vec<(Point<f32>, gpui::Size<f32>)> =
            self.scene_widgets_here().iter().filter_map(|&id| self.node_index(id)).map(|i| (self.nodes[i].pos, self.nodes[i].size)).collect();
        let Some(x) = sizes.iter().map(|s| s.0.x).min_by(f32::total_cmp) else { return };
        let Some(y) = sizes.iter().map(|s| s.0.y).min_by(f32::total_cmp) else { return };
        let gaps = 32. * sizes.len().saturating_sub(1) as f32;
        let (w, h) = if row {
            (sizes.iter().map(|s| s.1.width).sum::<f32>() + gaps, sizes.iter().map(|s| s.1.height).fold(0., f32::max))
        } else {
            (sizes.iter().map(|s| s.1.width).fold(0., f32::max), sizes.iter().map(|s| s.1.height).sum::<f32>() + gaps)
        };
        self.flight = None;
        self.camera = self.framing(point(x - 60., y - 60.), (w + 120., h + 120.));
    }

    /// The widgets here: each frame, and whether any two overlap. A
    /// fleet widget grows with its live runs, so frames can change after
    /// they were arranged: the report before arranging says what arrange saw.
    fn scene_widget_report(&self) -> String {
        let rects: Vec<(Point<f32>, gpui::Size<f32>)> =
            self.scene_widgets_here().iter().filter_map(|&id| self.node_index(id)).map(|i| (self.nodes[i].pos, self.nodes[i].size)).collect();
        let overlap = |a: &(Point<f32>, gpui::Size<f32>), b: &(Point<f32>, gpui::Size<f32>)| {
            a.0.x < b.0.x + b.1.width && b.0.x < a.0.x + a.1.width && a.0.y < b.0.y + b.1.height && b.0.y < a.0.y + a.1.height
        };
        let any = rects.iter().enumerate().any(|(k, a)| rects.iter().skip(k + 1).any(|b| overlap(a, b)));
        let list: Vec<String> = rects.iter().map(|(p, s)| format!("{:.0},{:.0} {:.0}×{:.0}", p.x, p.y, s.width, s.height)).collect();
        format!("{} · overlap: {any}", list.join("; "))
    }

    /// The first widget of a kind: its frame (world units).
    fn first_widget_rect(&self, kind: widgets::WKind) -> Option<(Point<f32>, gpui::Size<f32>)> {
        let w = self.fleet.widgets.iter().find(|w| w.kind == kind)?;
        self.widget_rect(w).map(|(p, s, _)| (p, s))
    }

    /// Point the camera at the first fleet widget (or its cluster `k`) at `zoom`, below the HUD.
    fn fleet_shot_camera(&mut self, zoom: f32, cluster: Option<usize>) {
        self.flight = None;
        self.size_fleet_nodes();
        self.layout_fleet_boxes();
        let Some(w) = self.fleet.widgets.iter().find(|w| w.kind == widgets::WKind::Fleet && self.widget_rect(w).is_some_and(|r| r.2 == self.project)) else { return };
        let Some((pos, _, _)) = self.widget_rect(w) else { return };
        let boxes = self.fleet.cluster_boxes.get(&w.addr);
        let at = match cluster.and_then(|k| boxes.and_then(|b| b.get(k))) {
            Some(c) => point(c.pos.x - 20. / zoom, c.pos.y - 80. / zoom),
            None => point(pos.x - 30. / zoom, pos.y - 70. / zoom),
        };
        let at = point(at.x - self.sidebar_width() / zoom, at.y);
        self.camera = Camera { pos: at, zoom };
        self.size_fleet_nodes();
    }

    /// Point the camera at the first Deploys widget at `zoom`.
    fn deploys_shot_camera(&mut self, zoom: f32) {
        self.flight = None;
        let Some((pos, _)) = self.first_widget_rect(widgets::WKind::Deploys) else { return };
        self.camera = Camera { pos: point(pos.x - 30. / zoom - self.sidebar_width() / zoom, pos.y - 70. / zoom), zoom };
    }

    /// Point the camera at the first Desk widget at `zoom`.
    fn desk_shot_camera(&mut self, zoom: f32) {
        self.flight = None;
        let Some((pos, _)) = self.first_widget_rect(widgets::WKind::Desk) else { return };
        self.camera = Camera { pos: point(pos.x - 30. / zoom - self.sidebar_width() / zoom, pos.y - 70. / zoom), zoom };
    }

    /// A source's first widget, moved to the canvas on screen (top left of
    /// the view), as dragging it there or ⋯ → Move to project does.
    fn place_first_widget_here(&mut self, source: &str, cx: &mut Context<Self>) -> Option<()> {
        let id = self.fleet.widgets.iter().find(|w| w.addr.source == source)?.node;
        let i = self.node_index(id)?;
        self.nodes[i].pos = self.camera.screen_to_world(point(self.sidebar_width() + 60., 90.));
        self.move_node_to_project(id, self.project.clone(), cx);
        self.size_fleet_nodes();
        Some(())
    }

    pub fn status_line(&self) -> String {
        self.status.clone()
    }

    /// The node (index) of the terminal named `name`.
    fn node_named(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| self.term_name(n).as_deref() == Some(name))
    }

    /// The `clipboard` scene's shell: its node and session.
    fn scene_shell(&self) -> Option<(usize, usize)> {
        let i = self.nodes.iter().rposition(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
        Some((i, self.session_of(i)?))
    }

    /// Type into the `clipboard` scene's shell, focused or not.
    fn scene_type(&mut self, text: &str) {
        use crate::pty::PtyBackend as _;
        let pty = self.scene_shell().and_then(|(i, _)| self.nodes[i].addr.clone()).and_then(|a| self.links.get(&a).map(|l| l.pty.clone()));
        match pty {
            Some(pty) => pty.write(text.as_bytes()),
            None => self.scene_clip.1.push(format!("the shell isn't attached: {text:?} not typed")),
        }
    }

    fn scene_check(&mut self, ok: bool, what: String) {
        eprintln!("scene check: {} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.scene_clip.1.push(what);
        }
    }

    /// Steps for `BG_SHOT_SCENE`. Returns (shot name, ms to wait before the shot).
    pub fn scene_step(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        cx.notify();
        match (scene, step) {
            ("fleet", 0) => {
                // The fleet from the scene's source; a failed run glows (⌘J).
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("overview", 600))
            }
            ("fleet", 1) => {
                // A live update: the running run moves on.
                let src = self.fleet.scene.clone()?;
                if let Some(u) = fleet::scene_tick(&*src, 2) {
                    src.apply(u);
                }
                let run = battleground_source::Source::model(&*src).runs.values().find(|r| r.is_running())?.id.clone();
                src.apply(battleground_source::Update::Event {
                    run: run.clone(),
                    event: battleground_source::Event {
                        seq: Some(99),
                        at: None,
                        kind: "tool".into(),
                        turn: Some(5),
                        tool: Some("Edit".into()),
                        summary: "Edit".into(),
                        ..Default::default()
                    },
                });
                self.sync_fleet();
                let n = &self.nodes[self.nodes.iter().position(|n| matches!(&n.kind, NodeKind::Source { node } if node.path == "agent/o11y-triage"))?];
                self.camera = Camera { pos: point(n.pos.x - 300., n.pos.y - 60.), zoom: 1.0 };
                Some(("live", 500))
            }
            ("fleet", 2) => {
                // ⌘J: the failed run's node opens and the camera goes there
                // (focus marks it seen, so the shot is taken before that matters).
                self.jump_to_next_attention_now(cx);
                Some(("attention", 900))
            }
            ("fleet", 3) => {
                // Step in: the spec's host isn't one of hc's machines here, so
                // the run node shows its argv and waits for "Run here".
                let id = self.focused_node.filter(|id| self.node_index(*id).is_some_and(|i| self.source_node_of(&self.nodes[i]).is_some_and(|a| a.kind() == "run")))?;
                self.source_action(id, "step_in", cx);
                Some(("step-in", 1500))
            }
            ("fleet", 4) => {
                // "Run here": the spawn spec becomes a terminal below the run.
                self.answer_pending_spawn(true, cx);
                Some(("run-here", 3000))
            }
            ("fleet", 5) => {
                self.demo_fit_all(viewport);
                Some(("after", 800))
            }
            // BG_SHOT_SCENE=fleetviz: the roster fake (in-process, playing),
            // reached over a websocket: the zoom levels, the HUD and a toast,
            // run nodes.
            // BG_SHOT_SCENE=ask: ⌘K → Ask agent…: the list, the ask line, the
            // run streaming (opened by the job id in the reply), the answer.
            ("ask", 0) => {
                self.show_sidebar = false;
                self.sync_fleet();
                self.fleet_shot_camera(1.0, None);
                self.palette = None;
                self.open_ask_picker();
                Some(("list", 1500))
            }
            ("ask", 1) => {
                let row = self.ask_rows().into_iter().find(|r| r.agent == "o11y-triage")?;
                self.palette = Some(palette::Palette::asking_agent(row, None).with_text("why did checkout p99 jump at 14:10?"));
                Some(("ask-line", 600))
            }
            ("ask", 2) => {
                // Enter: the fake accepts with a job id; its run plays with
                // that id, 0.7 s a step, and ends with an answer.
                let row = self.ask_rows().into_iter().find(|r| r.agent == "o11y-triage")?;
                let st = self.fleet.fake.as_ref()?.state.clone();
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        if let Some(job) = st.jobs().last().and_then(|j| j["job_id"].as_str().map(String::from)) {
                            let answer = ask_scene_answer();
                            battleground_source::fake::play_ask_run(&st, "o11y-triage", &job, "succeeded", Some(&answer), std::time::Duration::from_millis(700));
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                });
                let sent = self.send_ask(&row, "why did checkout p99 jump at 14:10?", cx);
                self.palette = None;
                eprintln!("ask sent: {sent}");
                Some(("sent", 2500))
            }
            ("ask", 3) => Some(("streaming", 2500)),
            ("ask", 4) => Some(("answer", 3500)),
            ("fleetviz", 0) => {
                // The agents panel off: the fleet gets the window.
                self.show_sidebar = false;
                self.sync_fleet();
                self.fleet_shot_camera(fleet::FAR - 0.2, None);
                Some(("far", 1500))
            }
            ("fleetviz", 1) => {
                self.fleet_shot_camera(0.9, None);
                Some(("mid", 1200))
            }
            ("fleetviz", 2) => {
                self.fleet_shot_camera(1.6, Some(0));
                Some(("near", 1200))
            }
            ("fleetviz", 3) => {
                self.fleet_shot_camera(1.6, Some(1));
                Some(("near-o11y", 1000))
            }
            ("fleetviz", 4) => {
                // A run that fails live: a toast, and the HUD counts it.
                let st = self.fleet.fake.as_ref()?.state.clone();
                std::thread::spawn(move || {
                    battleground_source::fake::play_live_run(
                        &st,
                        "pr-review-risk",
                        battleground_source::fake::Play {
                            outcome: "failed",
                            reason: Some("error_max_turns"),
                            secs: 2.5,
                            deadline: 60.0,
                            subject: serde_json::json!({"kind": "pr", "number": 812}),
                        },
                        99,
                    )
                });
                self.fleet_shot_camera(1.0, None);
                Some(("hud-toast", 5000))
            }
            ("fleetviz", 5) => {
                // A live run's node, streaming (start one that runs long enough).
                let st = self.fleet.fake.as_ref()?.state.clone();
                std::thread::spawn(move || {
                    battleground_source::fake::play_live_run(
                        &st,
                        "o11y-triage",
                        battleground_source::fake::Play {
                            outcome: "succeeded",
                            reason: None,
                            secs: 40.0,
                            deadline: 60.0,
                            subject: serde_json::json!({"kind": "alert", "name": "HighErrorRate cms-web"}),
                        },
                        5,
                    )
                });
                Some(("starting", 6000))
            }
            ("fleetviz", 6) => {
                let m = self.fleet_model("portal")?;
                let r = m.runs.values().filter(|r| r.is_running() && r.agent == "o11y-triage").max_by(|a, b| a.started().total_cmp(&b.started()))?.id.clone();
                self.open_run_and_fly(&battleground_source::NodeAddr::new("portal", r), cx);
                Some(("run-live", 2500))
            }
            ("fleetviz", 7) => {
                // The toast's failed run: Open run (the finished trace, needs-you).
                let run = self
                    .fleet_model("portal")?
                    .runs
                    .values()
                    .filter(|r| r.agent == "pr-review-risk" && !r.is_running())
                    .max_by(|a, b| a.started().total_cmp(&b.started()))?
                    .id
                    .clone();
                self.open_run_and_fly(&battleground_source::NodeAddr::new("portal", run), cx);
                Some(("run-failed", 1500))
            }
            ("fleetviz", 8) => {
                // `bgr open` as the app sees it: bg-view's `open` written on
                // the core (here by the app itself), for an old run known only
                // from the history (opened through a run:<id> join).
                let m = self.fleet_model("portal")?;
                let old = m.history_of("o11y-observer").into_iter().find(|h| !m.runs.contains_key(&h.path()))?.path();
                let s = self.state.clone()?;
                let ms = (fleet::now_secs() * 1000.) as u64;
                self.run(cx, async move { s.set_view("open", serde_json::json!({"node": format!("portal:{old}"), "ms": ms})).await }, |_, _, _| {});
                Some(("bgr-open", 2500))
            }
            ("fleetviz", 9) => {
                self.fleet_shot_camera(fleet::FAR - 0.25, None);
                Some(("far-after", 800))
            }
            // BG_SHOT_SCENE=desk: a fake agent-desk (in-process, the owner):
            // the cards, an answer held with Undo, sent, ⌘J, the ask line.
            // Renaming and deleting a workspace and a project from the sidebar.
            ("sidemenu", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                Some(("start", 2500))
            }
            ("sidemenu", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                self.create_workspace("api".into(), cx);
                Some(("made", 3000))
            }
            ("sidemenu", 2) => {
                let key = self.regions.first()?.key.clone();
                self.toggle_side_menu(sidemenu::SideItem::Workspace(key), point(panels::SIDEBAR_W + 4., 300.), None);
                Some(("ws-menu", 400))
            }
            ("sidemenu", 3) => {
                let key = self.regions.first()?.key.clone();
                self.start_side_rename(sidemenu::SideItem::Workspace(key));
                for _ in 0..3 {
                    self.handle_side_rename_key(&Self::synth_key("backspace", None, false).keystroke, cx);
                }
                for ch in "billing".chars() {
                    let c = ch.to_string();
                    self.handle_side_rename_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                }
                Some(("ws-renaming", 400))
            }
            ("sidemenu", 4) => {
                self.handle_side_rename_key(&Self::synth_key("enter", None, false).keystroke, cx);
                Some(("ws-renamed", 2000))
            }
            ("sidemenu", 5) => {
                eprintln!("sidemenu after ws rename: {}", self.scene_report());
                let key = self.regions.first()?.key.clone();
                let at = point(panels::SIDEBAR_W + 4., 300.);
                self.side_delete_click(sidemenu::SideItem::Workspace(key), at, None, cx);
                Some(("ws-delete-armed", 400))
            }
            ("sidemenu", 6) => {
                let key = self.regions.first()?.key.clone();
                self.side_delete_click(sidemenu::SideItem::Workspace(key), point(panels::SIDEBAR_W + 4., 300.), None, cx);
                Some(("ws-deleted", 2500))
            }
            ("sidemenu", 7) => {
                eprintln!("sidemenu after ws delete: {}", self.scene_report());
                let p = self.project.clone()?;
                self.start_side_rename(sidemenu::SideItem::Project(p));
                for ch in " 2".chars() {
                    let c = ch.to_string();
                    self.handle_side_rename_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                }
                Some(("project-renaming", 400))
            }
            ("sidemenu", 8) => {
                self.handle_side_rename_key(&Self::synth_key("enter", None, false).keystroke, cx);
                Some(("project-renamed", 2000))
            }
            ("sidemenu", 9) => {
                eprintln!("sidemenu projects: {:?}", self.projects.iter().map(|p| p.1.clone()).collect::<Vec<_>>());
                let p = self.project.clone()?;
                let at = point(panels::SIDEBAR_W + 4., 140.);
                self.side_delete_click(sidemenu::SideItem::Project(p.clone()), at, None, cx);
                self.side_delete_click(sidemenu::SideItem::Project(p), at, None, cx);
                Some(("project-deleted", 3000))
            }
            ("sidemenu", 10) => {
                eprintln!(
                    "sidemenu after project delete: on {:?} · projects {:?} · {}",
                    self.project_name(self.project.as_ref()),
                    self.projects.iter().map(|p| p.1.clone()).collect::<Vec<_>>(),
                    self.scene_report()
                );
                Some(("inbox", 500))
            }
            ("sidemenu", 11) => None,
            // Sizing a selection: same size, larger, smaller, fit to view, reflow.
            ("sizes", 0) => {
                self.show_minimap = false;
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                for (dx, dy) in [(-300., -500.), (900., 200.)] {
                    self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + dx, c.y + dy)), cx);
                }
                Some(("start", 3000))
            }
            ("sizes", 1) => {
                // Different sizes, scattered and overlapping.
                let terms: Vec<usize> = self.nodes.iter().enumerate().filter(|(_, n)| matches!(n.kind, NodeKind::Terminal { .. })).map(|(i, _)| i).collect();
                for (k, &i) in terms.iter().enumerate() {
                    let (cols, rows) = [(60, 18), (130, 40), (90, 26)][k % 3];
                    let s = self.session_of(i)?;
                    self.terminals[s].resize(cols, rows);
                    self.nodes[i].size = self.grid_node_size(i, cols, rows);
                }
                self.selected = self.nodes.iter().filter(|n| matches!(n.kind, NodeKind::Terminal { .. })).map(|n| n.id).collect();
                self.set_focused_node(None);
                self.demo_fit_all(viewport);
                eprintln!("sizes start: {}", self.sizes_report());
                Some(("selected", 600))
            }
            ("sizes", 2) => {
                self.size_selection(sizes::Sizing::Same);
                Some(("same", 900))
            }
            ("sizes", 3) => {
                eprintln!("sizes same: {}", self.sizes_report());
                self.size_selection(sizes::Sizing::Smaller);
                Some(("smaller", 900))
            }
            ("sizes", 4) => {
                eprintln!("sizes smaller: {}", self.sizes_report());
                self.size_selection(sizes::Sizing::Larger);
                self.size_selection(sizes::Sizing::Larger);
                self.demo_fit_all(viewport);
                Some(("larger", 900))
            }
            ("sizes", 5) => {
                eprintln!("sizes larger x2: {}", self.sizes_report());
                self.camera = Camera { pos: self.camera.pos, zoom: 0.5 };
                self.size_selection(sizes::Sizing::Fit);
                Some(("fit", 1200))
            }
            ("sizes", 6) => {
                eprintln!("sizes fit: {}", self.sizes_report());
                // Grow one, then reflow: the row opens up for it.
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let s = self.session_of(i)?;
                self.terminals[s].resize(150, 30);
                self.nodes[i].size = self.grid_node_size(i, 150, 30);
                Some(("one-grown", 400))
            }
            ("sizes", 7) => {
                self.size_selection(sizes::Sizing::Reflow);
                Some(("reflowed", 1200))
            }
            ("sizes", 8) => {
                eprintln!("sizes reflowed: {}", self.sizes_report());
                None
            }
            // BG_SHOT_SCENE=machine: terminals on two canvases, then this
            // machine's canvas with what runs there and its resource use.
            // The clipboard and files, for real: a program's copy (OSC 52),
            // the focus rule, ⌘V of an image, and files dropped on a
            // terminal. It uses this Mac's clipboard and puts it back.
            // Prints `clipboard scene: PASS` or what failed.
            ("clipboard", 0) => {
                self.show_minimap = false;
                self.scene_clip = (cx.read_from_clipboard(), Vec::new());
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create(Some(point(c.x - 300., c.y - 200.)), battleground_hcclient::Spec { argv: vec!["sh".into()], ..Default::default() }, cx);
                Some(("start", 5000))
            }
            ("clipboard", 1) => {
                // The focused terminal's program copies.
                let (i, _) = self.scene_shell()?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.demo_fit_all(viewport);
                self.scene_type("printf '\\033]52;c;YmctY29weS1vaw==\\a'\r");
                Some(("copied", 1500))
            }
            ("clipboard", 2) => {
                let got = cx.read_from_clipboard().and_then(|c| c.text());
                self.scene_check(got.as_deref() == Some("bg-copy-ok"), format!("focused copy: clipboard is {got:?}, status {:?}", self.status));
                // Without the keyboard, its copy is refused.
                self.set_focused_node(None);
                self.scene_type("printf '\\033]52;c;aGlqYWNr\\a'\r");
                Some(("refused", 1500))
            }
            ("clipboard", 3) => {
                let got = cx.read_from_clipboard().and_then(|c| c.text());
                self.scene_check(
                    got.as_deref() == Some("bg-copy-ok") && self.status.contains("tried to copy"),
                    format!("unfocused copy: clipboard is {got:?}, status {:?}", self.status),
                );
                // ⌘V of an image: it lands beside the terminal and its path is pasted.
                let (i, s) = self.scene_shell()?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.scene_type("clear\r");
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, SCENE_PNG.to_vec())));
                self.paste_clipboard(s, cx);
                Some(("image-pasted", 2500))
            }
            ("clipboard", 4) => {
                let (i, s) = self.scene_shell()?;
                let screen: String = self.terminals[s].frame().lines.iter().map(|l| l.text()).collect();
                let path = screen.split_whitespace().find(|w| w.ends_with("pasted.png")).map(String::from);
                let landed = path.as_ref().and_then(|p| std::fs::read(p).ok());
                self.scene_check(landed.as_deref() == Some(SCENE_PNG), format!("image paste: path {path:?}, status {:?}", self.status));
                eprintln!("clipboard scene: image at {path:?}");
                // Two files dropped on the terminal, one with a space in its name.
                self.scene_type("\x15clear\r");
                let dir = std::env::temp_dir().join(format!("bg-scene-drop-{}", std::process::id()));
                let files = vec![dir.join("a.txt"), dir.join("two words.txt")];
                let _ = std::fs::create_dir_all(&dir);
                for f in &files {
                    let _ = std::fs::write(f, b"dropped");
                }
                self.set_focused_node(None);
                let n = &self.nodes[i];
                let at = self.camera.world_to_screen(point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.));
                self.scene_drop = Some((point(at.x + self.pane_origin.x, at.y + self.pane_origin.y), files));
                Some(("dropped", 2000))
            }
            ("clipboard", 5) => {
                let (i, s) = self.scene_shell()?;
                let screen: String = self.terminals[s].frame().lines.iter().map(|l| l.text()).collect();
                let focused = self.focused_node == Some(self.nodes[i].id);
                self.scene_check(
                    focused && screen.contains("/a.txt") && screen.contains("/two words.txt'"),
                    format!("drop: focused {focused}, status {:?}, screen {:?}", self.status, screen.trim()),
                );
                if let Some(was) = self.scene_clip.0.take() {
                    cx.write_to_clipboard(was);
                }
                let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("bg-scene-drop-{}", std::process::id())));
                match self.scene_clip.1.as_slice() {
                    [] => eprintln!("clipboard scene: PASS"),
                    failed => eprintln!("clipboard scene: FAIL\n  {}", failed.join("\n  ")),
                }
                Some(("done", 300))
            }
            ("clipboard", 6) => None,
            // A file offered with `bgr offer` and fetched, for real: the
            // chip, the click's fetch into a folder of the scene's own (not
            // your Downloads), the checksum, and the offer going away.
            // Needs `bgr` built beside the app. Prints `offer scene: PASS`
            // or what failed.
            ("offer", 0) => {
                self.show_minimap = false;
                self.scene_clip = (None, Vec::new());
                self.downloads = std::env::temp_dir().join(format!("bg-scene-offer-{}", std::process::id())).join("Downloads");
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create(Some(point(c.x - 300., c.y - 200.)), battleground_hcclient::Spec { argv: vec!["sh".into()], ..Default::default() }, cx);
                Some(("start", 5000))
            }
            ("offer", 1) => {
                let (i, _) = self.scene_shell()?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.demo_fit_all(viewport);
                // Over one piece, so the fetch joins two; a name with a space in it.
                let from = self.downloads.parent()?.join("the build.bin");
                let _ = std::fs::create_dir_all(self.downloads.parent()?);
                let _ = std::fs::write(&from, scene_offer_bytes());
                let bgr = std::env::current_exe().ok()?.with_file_name("bgr");
                self.scene_check(bgr.is_file(), format!("bgr is built at {}", bgr.display()));
                self.scene_type(&format!("'{}' offer '{}'\r", bgr.display(), from.display()));
                Some(("offered", 3000))
            }
            ("offer", 2) => {
                let (i, _) = self.scene_shell()?;
                let addr = self.nodes[i].addr.clone()?;
                let offer = self.file_offer(&addr);
                let want = scene_offer_bytes().len() as u64;
                self.scene_check(
                    offer.as_ref().is_some_and(|o| o.files.len() == 1 && o.total_bytes() == want),
                    format!("the offer shows: {:?}", offer.as_ref().map(transfer::offer_words)),
                );
                // The chip's click.
                self.fetch_offer(&addr, cx);
                Some(("fetching", 5000))
            }
            ("offer", 3) => {
                let (i, _) = self.scene_shell()?;
                let addr = self.nodes[i].addr.clone()?;
                let saved = std::fs::read(self.downloads.join("the_build.bin")).ok();
                self.scene_check(
                    saved.as_deref() == Some(scene_offer_bytes().as_slice()),
                    format!("fetched whole: {:?} bytes, status {:?}", saved.as_ref().map(Vec::len), self.status),
                );
                let left: Vec<String> = std::fs::read_dir(&self.downloads).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                self.scene_check(left == ["the_build.bin"], format!("nothing else is left in the folder: {left:?}"));
                self.scene_check(self.file_offer(&addr).is_none() && !self.fetching.contains(&addr), "the offer is gone once fetched".into());
                if let Some(dir) = self.downloads.parent() {
                    let _ = std::fs::remove_dir_all(dir);
                }
                match self.scene_clip.1.as_slice() {
                    [] => eprintln!("offer scene: PASS"),
                    failed => eprintln!("offer scene: FAIL\n  {}", failed.join("\n  ")),
                }
                Some(("fetched", 300))
            }
            ("offer", 4) => None,
            ("links", 0) => {
                self.show_minimap = false;
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 300., c.y - 200.)), cx);
                Some(("start", 6000))
            }
            ("links", 1) => {
                // A line with a link on it, and ⌘ held over the link.
                let i = self.nodes.iter().rposition(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let s = self.session_of(i)?;
                self.terminals[s].feed(b"\x1b[H\x1b[2J\x1b[2;1Hsee \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ for more\r\n");
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.demo_fit_all(viewport);
                self.link_hover = Some(links::LinkHover { node: id, link: terminal::Link { row: 1, start: 4, end: 12, uri: "https://example.com/docs".into() } });
                self.status = "https://example.com/docs  ·  ⌘-click: your browser, ⌘⇧-click: a browser node".into();
                Some(("hover", 800))
            }
            ("links", 2) => None,
            ("machine", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                Some(("start", 2500))
            }
            ("machine", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                Some(("alpha-term", 2500))
            }
            ("machine", 2) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.switch_project(None, cx);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + 100., c.y)), cx);
                Some(("inbox-term", 2500))
            }
            ("machine", 3) => {
                self.open_machine(battleground_hcclient::Machine::Local);
                Some(("board", 7500))
            }
            ("machine", 4) => {
                let st = self.board.stats.get(&battleground_hcclient::Machine::Local);
                eprintln!(
                    "machine board: open {:?} · cpu samples {} · mem {:?} · procs {} · error {:?}",
                    self.board.open,
                    st.map_or(0, |s| s.cpu.len()),
                    st.and_then(|s| s.mem),
                    st.map_or(0, |s| s.procs.len()),
                    st.and_then(|s| s.error.clone())
                );
                self.close_machine();
                Some(("closed", 600))
            }
            ("machine", 5) => {
                // A configured machine hc can't reach: its board says why, not "sampling…".
                self.machines.insert("gone".into(), hosts::MachineRow { configured: true, ..Default::default() });
                self.open_machine(battleground_hcclient::Machine::named("gone"));
                Some(("unreachable", 3500))
            }
            ("machine", 6) => {
                let gone = battleground_hcclient::Machine::named("gone");
                eprintln!("machine unreachable: sampled {} · reason {:?}", self.board.stats.contains_key(&gone), self.unsampled_reason(&gone));
                None
            }
            // The sidebar's machine rings, lined up whatever the names: faked
            // machines and samples (calm, busy, full, no disk), and the Inbox
            // row's count in the projects' column.
            ("rings", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                self.create_session(battleground_hcclient::Machine::Local, None, cx);
                Some(("start", 2500))
            }
            ("rings", 1) => {
                use battleground_hcclient::{Compat, Link, Machine, MachineInfo};
                let fake = [("local", 0.12, 0.45, Some(0.3)), ("devbox", 0.55, 0.78, Some(0.62)), ("a-much-longer-name", 0.97, 0.93, Some(0.95)), ("nas", 0.02, 0.2, None)];
                for (name, cpu, mem, disk) in fake {
                    let m = if name == "local" {
                        Machine::Local
                    } else {
                        let info = MachineInfo {
                            name: name.into(),
                            host: name.into(),
                            id: String::new(),
                            version: String::new(),
                            compat: Compat::Ok,
                            link: Link::Connected,
                            target: name.into(),
                            via: false,
                            session: None,
                            temporary: false,
                        };
                        self.machines.insert(name.into(), hosts::MachineRow { info: Some(info), ..Default::default() });
                        Machine::named(name)
                    };
                    let gb = 1u64 << 30;
                    let frac = |f: f64| ((f * 100.) as u64 * gb / 100, gb);
                    let st = self.board.stats.entry(m).or_default();
                    st.cpu = [cpu * 0.6, cpu].into_iter().collect();
                    st.mem = Some(frac(mem));
                    st.disk = disk.map(frac);
                    st.ncpu = 8;
                    st.os = "Linux".into();
                }
                Some(("rings", 400))
            }
            ("rings", 2) => None,
            // Folding and moving the sidebar's levels: a workspace opened to
            // what is in it, sections and an agent group folded, a section
            // moved, a section's menu, a terminal dropped on the Inbox and a
            // workspace on another project. sidefold2, the next start
            // against the same core, shows what was kept.
            ("sidefold", 0) => {
                self.show_minimap = false;
                self.create_project("beta".into(), cx);
                Some(("beta", 1500))
            }
            ("sidefold", 1) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha", 1500))
            }
            ("sidefold", 2) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + 500., c.y - 100.)), cx);
                Some(("terminals", 3000))
            }
            ("sidefold", 3) => {
                self.create_workspace("api".into(), cx);
                Some(("start", 3000))
            }
            ("sidefold", 4) => {
                let key = self.regions.first()?.key.clone();
                self.toggle_fold(&sidefold::workspace_fold(&key), cx);
                // A terminal into it, to go along when it moves.
                let last = self.nodes.iter().rev().find(|n| n.addr.is_some() && n.project == self.project)?.id;
                self.move_node_to_region(last, key, cx);
                Some(("ws-open", 3000))
            }
            ("sidefold", 5) => {
                let folds = [(sidefold::section_fold("machines").0, true), (sidefold::section_fold("projects").0, true)];
                self.set_folds(&folds, cx);
                let shown: sideorder::Shown = std::rc::Rc::new(sidefold::SECTIONS.iter().map(|s| s.0.to_string()).collect());
                let mut place = sideorder::SideDrag::new("sections", "sections", "agents".into(), "AGENTS");
                place.shown = shown;
                self.side_nudge(&place, isize::MIN, cx);
                Some(("folded", 800))
            }
            ("sidefold", 6) => {
                let shown: sideorder::Shown = std::rc::Rc::new(vec!["agents".into(), "projects".into(), "machines".into(), "workspaces".into()]);
                let mut place = sideorder::SideDrag::new("sections", "sections", "agents".into(), "AGENTS");
                place.shown = shown;
                self.toggle_side_menu(sidemenu::SideItem::Section("agents"), point(panels::SIDEBAR_W + 4., 20.), Some(place));
                Some(("section-menu", 500))
            }
            ("sidefold", 7) => {
                self.side_menu = None;
                // Unfold projects to see the drops land.
                self.set_folds(&[(sidefold::section_fold("projects").0, false)], cx);
                let term = self.nodes.iter().find(|n| n.addr.is_some() && n.project == self.project)?.id;
                self.side_carry(sideorder::Carry::Node(term), sideorder::Carry::Project(None), cx);
                let ws = self.regions.first()?.key.clone();
                // A member focused, selected and maximized: none of it stays here.
                let members: Vec<usize> = self.nodes_in_region(0).into_iter().filter(|&m| m != term).collect();
                eprintln!("sidefold: api holds {} · focus on one", members.len());
                if let Some(&m) = members.first() {
                    self.set_focused_node(Some(m));
                    self.selected = members.clone();
                    self.toggle_maximize(m);
                }
                let beta = self.projects.iter().find(|p| p.1 == "beta")?.0.clone();
                self.side_carry(sideorder::Carry::Workspace(ws), sideorder::Carry::Project(Some(beta)), cx);
                Some(("dropped", 3000))
            }
            ("sidefold", 8) => {
                eprintln!(
                    "sidefold: on {:?} · {} · regions here {} · fold {} · order {}",
                    self.project_name(self.project.as_ref()),
                    self.projects_report(),
                    self.regions.len(),
                    self.side_fold.to_json(),
                    self.side_order.to_json()
                );
                eprintln!("sidefold: after the move · focus {:?} · selected {} · maximized {}", self.focused_node, self.selected.len(), self.maximized.is_some());
                None
            }
            ("sidefold2", 0) => Some(("restored", 3000)),
            ("sidefold2", 1) => {
                eprintln!("sidefold2: {} · fold {} · order {}", self.projects_report(), self.side_fold.to_json(), self.side_order.to_json());
                None
            }
            // Splits: alpha (a terminal, a workspace) beside the Inbox; a
            // real click moves the keyboard; the divider dragged; stacked;
            // one split's sidebar hidden; closed and made again. splits2,
            // the next start against the same core, shows it kept.
            ("splits", 0) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha", 2000))
            }
            ("splits", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                self.create_workspace("api".into(), cx);
                Some(("alpha-made", 3000))
            }
            ("splits", 2) => {
                self.open_split(splits::Dir::Row, cx);
                self.switch_project(None, cx);
                eprintln!("splits: {}", self.splits_report());
                Some(("side-by-side", 1500))
            }
            ("splits", 3) => {
                // A click on the first split's empty canvas (right of its sidebar, above its minimap).
                let at = point(viewport.width * 0.25 + 40., 300.);
                self.scene_drag = Some((at, at));
                Some(("clicked-first", 800))
            }
            ("splits", 4) => {
                eprintln!("splits after click: {}", self.splits_report());
                let x = viewport.width / 2.;
                self.scene_drag = Some((point(x, 400.), point(viewport.width * 0.62, 400.)));
                Some(("divider-dragged", 1500))
            }
            ("splits", 5) => {
                eprintln!("splits after divider: {}", self.splits_report());
                self.open_split(splits::Dir::Column, cx);
                Some(("stacked", 1200))
            }
            ("splits", 6) => {
                self.show_sidebar = false;
                self.save_prefs(cx);
                Some(("sidebar-hidden", 1200))
            }
            ("splits", 7) => {
                eprintln!("splits stacked: {}", self.splits_report());
                self.close_split(cx);
                Some(("closed", 1200))
            }
            ("splits", 8) => {
                eprintln!("splits closed: {}", self.splits_report());
                self.open_split(splits::Dir::Row, cx);
                self.switch_project(None, cx);
                Some(("again", 2500))
            }
            ("splits", 9) => {
                eprintln!("splits again: {}", self.splits_report());
                // The machine canvas in the split with the keyboard only.
                self.open_machine(battleground_hcclient::Machine::Local);
                Some(("machine-in-split", 2500))
            }
            ("splits", 10) => {
                eprintln!("splits machine: {}", self.splits_report());
                self.close_machine();
                // An empty project in the second split (it has the keyboard).
                self.create_project("empty".into(), cx);
                Some(("empty-project", 2000))
            }
            ("splits", 11) => {
                // ⌘T in the first split, then ⌘] to the empty one before the
                // terminal is attached: it must not take the keys typed there.
                self.focus_split(false, cx);
                let mut ks = Self::synth_key("t", Some("t"), false).keystroke;
                ks.modifiers.platform = true;
                self.handle_node_key(&ks, false, cx);
                self.focus_split(true, cx);
                Some(("cmd-t-then-other", 3000))
            }
            ("splits", 12) => {
                let typing = self.typing_terminal().is_some();
                let first_terms = self.on_pane(false, |v| v.nodes.iter().filter(|n| v.shown(n) && n.addr.is_some()).count()).unwrap_or_default();
                eprintln!("splits race: {} · focus {:?} · keys reach a terminal {typing} · terminals in the first split {first_terms}", self.splits_report(), self.focused_node);
                None
            }
            ("splits2", 0) => Some(("restored", 3000)),
            ("splits2", 1) => {
                eprintln!("splits2: {}", self.splits_report());
                None
            }
            ("desk", 0) => {
                self.show_sidebar = false;
                Some(("connect", 1500))
            }
            ("desk", 1) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("overview", 600))
            }
            ("desk", 2) => {
                // The sidebar's desk row, from far away: the camera flies there.
                self.camera = Camera { pos: point(-9000., -9000.), zoom: 1.0 };
                if let Some(src) = self.fleet.widgets.iter().find(|w| w.kind == widgets::WKind::Desk).map(|w| w.addr.source.clone()) {
                    self.go_to_block(&src, cx);
                }
                Some(("flight", 1000))
            }
            ("desk", 3) => Some(("cards", 600)),
            ("desk", 4) => {
                // ⌘J: the urgent item first; `a` holds its recommendation.
                self.jump_to_next_attention_now(cx);
                self.flight = None;
                self.desk_shot_camera(1.0);
                self.handle_desk_key("a", cx);
                Some(("held", 700))
            }
            ("desk", 5) => Some(("answered", (desk::HOLD.as_millis() as u64) + 1500)),
            ("desk", 6) => {
                self.sync_fleet();
                self.desk_shot_camera(1.0);
                self.jump_to_next_attention_now(cx);
                self.flight = None;
                self.desk_shot_camera(1.0);
                self.handle_desk_key("w", cx);
                Some(("own-words", 600))
            }
            // BG_SHOT_SCENE=deploys: a fake deploy-control (in-process): the
            // target cards and deployment nodes, ⌘J, a push that raises a toast.
            ("deploys", 0) => {
                self.show_sidebar = false;
                Some(("connect", 1500))
            }
            ("deploys", 1) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("overview", 600))
            }
            ("deploys", 2) => {
                self.deploys_shot_camera(0.8);
                Some(("cards", 600))
            }
            ("deploys", 3) => {
                // ⌘J: the held deployment or the promotion awaiting a passkey.
                self.jump_to_next_attention_now(cx);
                Some(("attention", 1800))
            }
            ("deploys", 4) => {
                // A staging request refused live: a toast.
                use battleground_source::{DeployRecord, Request};
                if let Some(f) = &self.fleet.fake {
                    let now = fleet::now_secs() as u64;
                    f.state.push_deploy(DeployRecord::Request(Request {
                        id: "request/staging/0193f0b9-0000-7000-8000-000000000001".into(),
                        record_id: "0193f0b9-0000-7000-8000-000000000001".into(),
                        request_kind: "staging".into(),
                        target: "brand-builder-staging".into(),
                        state: "refused".into(),
                        refusal: Some("would_move_backward".into()),
                        commit_sha: Some("1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b".into()),
                        requested_by_id: Some("nick@example.com".into()),
                        inserted_at: Some(now.into()),
                        attention: Some(battleground_source::model::AttentionInfo { reason: "refused".into(), text: "refused: would_move_backward".into(), ..Default::default() }),
                        ..Request::default()
                    }));
                }
                self.deploys_shot_camera(0.8);
                Some(("toast", 1500))
            }
            ("deploys", 5) => {
                // A first press arms Start release (it is never pressed twice
                // here: that would run the real deployctl).
                self.sync_fleet();
                self.deploys_shot_camera(0.8);
                let prod = battleground_source::NodeAddr::new("deploy", "target/cms-production");
                self.press_deploy(prod, "release_start", serde_json::json!({}), "start a release of cms-production".into(), cx);
                Some(("armed", 600))
            }
            ("deploys", 6) => {
                // Cancel on the staging deployment, pressed twice: the fake
                // answers and pushes it cancelling.
                self.deploy_acts.armed = None;
                let dep = battleground_source::NodeAddr::new("deploy", battleground_source::fakedeploys::STAGING_DEPLOYMENT);
                let label = "cancel this staging deployment".to_string();
                self.press_deploy(dep.clone(), "cancel", serde_json::json!({}), label.clone(), cx);
                self.press_deploy(dep, "cancel", serde_json::json!({}), label, cx);
                Some(("cancelled", 1500))
            }
            ("deploys", 7) => {
                self.sync_fleet();
                self.deploys_shot_camera(0.8);
                Some(("later", 3000))
            }
            // BG_SHOT_SCENE=fleetvizlive: the fleet visuals of the configured
            // sources (the real console's demo).
            ("fleetvizlive", 0) => {
                self.show_sidebar = false;
                Some(("connect", 4000))
            }
            ("fleetvizlive", 1) => {
                self.sync_fleet();
                self.fleet_shot_camera(fleet::FAR - 0.2, None);
                Some(("far", 800))
            }
            ("fleetvizlive", 2) => {
                self.fleet_shot_camera(0.9, None);
                Some(("mid", 800))
            }
            ("fleetvizlive", 3) => {
                self.fleet_shot_camera(1.6, Some(0));
                Some(("near", 800))
            }
            ("fleetvizlive", 4) => {
                let src = self.fleet.sources.first()?.name().to_string();
                let m = self.fleet_model(&src)?;
                let r = m
                    .runs
                    .values()
                    .filter(|r| r.is_running())
                    .max_by(|a, b| a.started().total_cmp(&b.started()))
                    .or_else(|| m.runs.values().max_by(|a, b| a.started().total_cmp(&b.started())))?
                    .id
                    .clone();
                self.open_run_and_fly(&battleground_source::NodeAddr::new(src, r), cx);
                Some(("run", 5000))
            }
            ("fleetvizlive", 5) => {
                self.fleet_shot_camera(1.0, None);
                Some(("later", 6000))
            }
            // BG_SHOT_SCENE=fleetlive: the configured sources (a real console),
            // not the scene's fake one. Wait for the snapshot, then two shots.
            ("fleetlive", 0) => Some(("connect", 3000)),
            ("fleetlive", 1) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("real", 800))
            }
            ("fleetlive", 2) => {
                self.sync_fleet();
                self.demo_fit_all(viewport);
                Some(("real-later", 6000))
            }
            // BG_SHOT_SCENE=widgets: the fleet's block saved per canvas.
            // On the Inbox first; a "Dashboard" project gets it; the Inbox
            // then has neither block nor HUD; an agent placed on its own;
            // the HUD collapsed; Settings, the source off and on again. Then
            // (16, 23 to 27) the frame as the node: a corner resize by real
            // mouse events keeps the selection, two widgets arranged in a row
            // and a column do not overlap, and a workspace a widget is dragged
            // into by its strip grows to the whole frame (each printed).
            // BG_SHOT_SCENE=widgets2 against the same core: all of it back.
            ("widgets", 0) => {
                self.size_fleet_nodes();
                self.fleet_shot_camera(0.55, None);
                Some(("inbox", 1200))
            }
            ("widgets", 1) => {
                self.create_project("Dashboard".into(), cx);
                Some(("dashboard-empty", 1500))
            }
            ("widgets", 2) => {
                self.place_first_widget_here("portal", cx)?;
                Some(("dashboard-placing", 1500))
            }
            ("widgets", 3) => {
                self.go_to_block("portal", cx);
                Some(("dashboard-fleet", 1500))
            }
            ("widgets", 4) => {
                self.switch_project(None, cx);
                Some(("inbox-after", 1000))
            }
            ("widgets", 5) => {
                let p = self.projects.iter().find(|(_, n)| n == "Dashboard")?.0.clone();
                self.switch_project(Some(p), cx);
                // An agent dragged out of the block: placed on its own.
                let (bpos, bsize) = self.first_widget_rect(widgets::WKind::Fleet)?;
                let i = self.nodes.iter().position(|n| n.in_widget.is_some() && matches!(&n.kind, NodeKind::Source { node } if node.path == "agent/o11y-triage"))?;
                let n = &mut self.nodes[i];
                n.pos = point(bpos.x + bsize.width + 160., bpos.y + 120.);
                self.save_layout(i);
                Some(("agent-out", 1500))
            }
            ("widgets", 6) => {
                self.go_to_block("portal", cx);
                self.camera.zoom *= 0.8;
                self.flight = None;
                Some(("agent-placed", 1500))
            }
            ("widgets", 7) => {
                self.set_hud_collapsed(true, cx);
                Some(("hud-collapsed", 800))
            }
            ("widgets", 8) => {
                self.toggle_settings();
                Some(("settings", 800))
            }
            // BG_SHOT_SCENE=prefs (its own config.kdl, with managed-by): the
            // config's rows in Settings, two changed here, then the file
            // rewritten as a Nix switch would: the one it now says is dropped.
            ("prefs", 0) => {
                self.toggle_settings();
                Some(("settings", 1500))
            }
            ("prefs", 1) => {
                self.set_setting("terminal.on-exit", Some(battleground_config::Value::Text("keep".into())), cx);
                self.set_setting("shell.cwd", Some(battleground_config::Value::Text("focused".into())), cx);
                eprintln!("prefs: changed here {:?}\n{}", crate::settings::changes(), self.status);
                Some(("changed", 800))
            }
            ("prefs", 2) => {
                let path = crate::settings::file().path.clone();
                let mut text = std::fs::read_to_string(&path).unwrap_or_default();
                text.push_str("terminal on-exit=\"keep\"\n");
                std::fs::write(&path, text).ok();
                // The watch looks every 2 s.
                Some(("file-caught-up", 3500))
            }
            ("prefs", 3) => {
                eprintln!("prefs: after the file changed: {:?} · status {:?} · on-exit {:?}", crate::settings::changes(), self.status, crate::settings::get().on_exit);
                None
            }
            ("widgets", 9) => {
                self.set_source_enabled("portal", false, cx);
                Some(("source-off", 1500))
            }
            ("widgets", 10) => {
                self.set_source_enabled("portal", true, cx);
                Some(("source-on", 3500))
            }
            ("widgets", 11) => {
                self.fleet.settings_open = false;
                self.toggle_palette();
                for k in ["g", "o", "t", "o", "w", "i", "d", "g", "e", "t"] {
                    let ks = gpui::Keystroke { key: k.into(), key_char: Some(k.into()), modifiers: Default::default() };
                    self.handle_palette_key(&ks, cx);
                }
                Some(("palette", 500))
            }
            ("widgets", 12) => {
                let enter = gpui::Keystroke { key: "enter".into(), key_char: None, modifiers: Default::default() };
                self.handle_palette_key(&enter, cx);
                for c in "triage".chars() {
                    let s = c.to_string();
                    let ks = gpui::Keystroke { key: s.clone(), key_char: Some(s), modifiers: Default::default() };
                    self.handle_palette_key(&ks, cx);
                }
                self.handle_palette_key(&enter, cx);
                Some(("go-to-widget", 1500))
            }
            ("widgets", 13) => {
                // From the Inbox, the sidebar's row of the block flies there.
                self.switch_project(None, cx);
                self.go_to_block("portal", cx);
                Some(("sidebar-jump", 1500))
            }
            ("widgets", 14) => {
                // A second portal widget on the Dashboard, filtered to a host.
                let host = self.fleet.viz.get("portal")?.agents.first()?.host.clone();
                self.add_widget("portal", &format!("host:{host}"), cx);
                Some(("second-widget", 1500))
            }
            ("widgets", 15) => {
                let id = self.fleet.widgets.iter().find(|w| !w.filter.is_empty())?.node;
                self.go_to_widget_node(id, cx);
                Some(("second-widget-filtered", 1500))
            }
            ("widgets", 16) => {
                // The first widget made narrow by its corner, with both
                // widgets selected, by real mouse events: its clusters wrap,
                // and the selection stays (`Drag::Resize`).
                let w = self.fleet.widgets.iter().find(|w| w.kind == widgets::WKind::Fleet && w.filter.is_empty())?.clone();
                let other = self.fleet.widgets.iter().find(|o| !o.filter.is_empty())?.node;
                let (pos, sz, _) = self.widget_rect(&w)?;
                self.flight = None;
                // Room right of and below it, so the corner is clear of the minimap.
                self.camera = self.framing(point(pos.x - 40., pos.y - 40.), (sz.width + 700., sz.height + 500.));
                self.clear_selection();
                self.selected = vec![w.node, other];
                let corner = point(pos.x + sz.width - widgets::CORNER / 2., pos.y + sz.height - widgets::CORNER / 2.);
                self.scene_drag = Some((self.scene_window_point(corner), self.scene_window_point(point(pos.x + 900., pos.y + 400.))));
                eprintln!("widgets: resize from {:.0}×{:.0}, selected {:?}", sz.width, sz.height, self.selected);
                Some(("resized-narrow", 1500))
            }
            ("widgets", 17) => {
                let w = self.fleet.widgets.iter().find(|w| w.kind == widgets::WKind::Fleet && w.filter.is_empty())?.clone();
                let other = self.fleet.widgets.iter().find(|o| !o.filter.is_empty())?.node;
                let (_, sz, _) = self.widget_rect(&w)?;
                let cfg = self.fleet.cfg_pending.get(&NodeRef::source(w.addr.source.as_str(), w.addr.path.as_str())).map(|c| (c.0.w, c.0.h));
                let kept = self.selected.contains(&w.node) && self.selected.contains(&other);
                eprintln!("widgets: after the corner drag: frame {:.0}×{:.0}, written (w, h) {cfg:?}, selected {:?}, selection kept: {kept}", sz.width, sz.height, self.selected);
                // ⋯ → Filter… on the narrow one: only failures.
                let w = w.addr;
                self.set_widget_filter(&w, "state:failed|needs|live");
                Some(("filtered-state", 1500))
            }
            ("widgets", 18) => {
                // Its ⋯ menu: what it shows, the filter as chips.
                let id = self.fleet.widgets.iter().find(|w| w.filter.starts_with("state:"))?.node;
                self.toggle_node_menu(id);
                Some(("widget-menu", 800))
            }
            ("widgets", 19) => {
                // New terminals locked to this computer: the ⌘T pill, filled.
                self.node_menu = None;
                self.lock_machine(Some(battleground_hcclient::Machine::Local), cx);
                Some(("machine-locked", 800))
            }
            ("widgets", 20) => {
                // ⌘K → Add widget…: one source, so its filters straight away
                // (everything, the ones in use, or one typed).
                self.open_add_widget(None);
                Some(("add-widget-filters", 800))
            }
            ("widgets", 21) => {
                // The WIDGETS section's menu: Add widget ▸ first.
                self.chooser = None;
                self.toggle_side_menu(sidemenu::SideItem::Section("widgets"), point(panels::SIDEBAR_W + 4., 200.), None);
                Some(("widgets-section-menu", 800))
            }
            ("widgets", 22) => {
                // A machine's menu: New terminal here, Start agent here….
                self.side_menu = None;
                self.toggle_side_menu(sidemenu::SideItem::Machine(battleground_hcclient::Machine::Local), point(panels::SIDEBAR_W + 4., 120.), None);
                Some(("machine-menu", 800))
            }
            ("widgets", 23) => {
                // The two widgets here arranged in a row: side by side, by
                // their frames.
                self.side_menu = None;
                let ids = self.scene_widgets_here();
                self.clear_selection();
                self.selected = ids;
                eprintln!("widgets: arranging in a row, frames as they are now: {}", self.scene_widget_report());
                self.apply_arrangement(arrange::Arrangement::Row);
                self.scene_frame_arranged(true);
                Some(("arranged-row", 1500))
            }
            ("widgets", 24) => {
                eprintln!("widgets: arranged in a row: {}", self.scene_widget_report());
                // A column: one under the other, by their frames' heights.
                eprintln!("widgets: arranging in a column, frames as they are now: {}", self.scene_widget_report());
                self.apply_arrangement(arrange::Arrangement::Column);
                self.scene_frame_arranged(false);
                Some(("arranged-column", 1500))
            }
            ("widgets", 25) => {
                eprintln!("widgets: arranged in a column: {}", self.scene_widget_report());
                self.clear_selection();
                // A workspace right of them, in empty canvas.
                let right = self.scene_widgets_here().iter().filter_map(|&id| self.node_index(id)).map(|i| self.nodes[i].pos.x + self.nodes[i].size.width).fold(0f32, f32::max);
                let top = self.scene_widgets_here().iter().filter_map(|&id| self.node_index(id)).map(|i| self.nodes[i].pos.y).fold(f32::MAX, f32::min);
                let (vw, vh) = self.last_viewport;
                self.flight = None;
                self.camera = self.framing(point(right + 300., top), (1400., 1000.));
                let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
                eprintln!("widgets: a workspace at about ({:.0}, {:.0})", c.x - 500., c.y - 320.);
                self.create_workspace("tray".into(), cx);
                Some(("workspace", 1500))
            }
            ("widgets", 26) => {
                // The narrow widget dragged into it by its strip (real mouse
                // events), its corner well inside, its frame not.
                let k = self.regions.iter().position(|r| r.label == "tray")?;
                let (rpos, rsz) = (self.regions[k].pos, self.regions[k].size);
                let id = self.scene_state_widget()?;
                let i = self.node_index(id)?;
                let (pos, sz) = (self.nodes[i].pos, self.nodes[i].size);
                let (a, b) =
                    (point(pos.x.min(rpos.x), pos.y.min(rpos.y)), point((pos.x + sz.width).max(rpos.x + rsz.width + 900.), (pos.y + sz.height).max(rpos.y + rsz.height + 600.)));
                self.flight = None;
                self.camera = self.framing(point(a.x - 40., a.y - 40.), (b.x - a.x + 80., b.y - a.y + 80.));
                let grab = point(pos.x + 60., pos.y + widgets::strip(sz).height / 2.);
                let to = point(rpos.x + 300. + 60., rpos.y + 200. + widgets::strip(sz).height / 2.);
                eprintln!(
                    "widgets: workspace tray {:.0},{:.0} {:.0}×{:.0}; dropping a {:.0}×{:.0} widget at {:.0},{:.0}",
                    rpos.x,
                    rpos.y,
                    rsz.width,
                    rsz.height,
                    sz.width,
                    sz.height,
                    rpos.x + 300.,
                    rpos.y + 200.
                );
                self.scene_drag = Some((self.scene_window_point(grab), self.scene_window_point(to)));
                Some(("widget-dropped-in", 2000))
            }
            ("widgets", 27) => {
                let r = self.regions.iter().find(|r| r.label == "tray")?;
                let id = self.scene_state_widget()?;
                let n = &self.nodes[self.node_index(id)?];
                let holds = n.pos.x >= r.pos.x && n.pos.y >= r.pos.y && n.pos.x + n.size.width <= r.pos.x + r.size.width && n.pos.y + n.size.height <= r.pos.y + r.size.height;
                eprintln!(
                    "widgets: workspace tray now {:.0},{:.0} {:.0}×{:.0}; widget {:.0},{:.0} {:.0}×{:.0} in {:?}; the workspace holds the whole frame: {holds}",
                    r.pos.x,
                    r.pos.y,
                    r.size.width,
                    r.size.height,
                    n.pos.x,
                    n.pos.y,
                    n.size.width,
                    n.size.height,
                    n.region.as_ref().map(|k| k.id.clone())
                );
                let (pos, sz) = (r.pos, r.size);
                self.camera = self.framing(point(pos.x - 40., pos.y - 40.), (sz.width + 80., sz.height + 80.));
                Some(("workspace-grew", 1000))
            }
            ("widgets2", 0) => {
                self.size_fleet_nodes();
                eprintln!(
                    "widgets2: {}",
                    self.fleet
                        .widgets
                        .iter()
                        .filter_map(|w| self.widget_rect(w).map(|r| (w, r)))
                        .map(|(w, (_, sz, project))| format!("{} [{}] {:.0}×{:.0} on {}", w.addr, w.filter, sz.width, sz.height, self.project_name(project.as_ref())))
                        .collect::<Vec<_>>()
                        .join("; ")
                );
                Some(("restarted", 1500))
            }
            ("widgets2", 1) => {
                self.go_to_block("portal", cx);
                Some(("restarted-fleet", 1500))
            }
            ("widgets2", 2) => {
                self.switch_project(None, cx);
                Some(("restarted-inbox", 1000))
            }
            ("agents", 0) => {
                self.demo_fit_all(viewport);
                Some(("fit", 300))
            }
            ("agents", 1) => {
                // Close-up on the orchestrator and its first worker.
                let n = &self.nodes[self.node_named("orch")?];
                self.camera = Camera { pos: point(n.pos.x - 40., n.pos.y - 120.), zoom: 0.9 };
                Some(("closeup", 300))
            }
            ("mail", 0) => {
                self.demo_fit_all(viewport);
                Some(("fit", 200))
            }
            ("mail", 1) => {
                // The orchestrator mails all workers, through the app's own connection.
                let orch = self.nodes[self.node_named("orch")?].addr.clone()?;
                self.send_mail(orch, battleground_state::Address::Role("worker".into()), "stop pulling new cards".into(), cx);
                Some(("flight", 60))
            }
            ("mail", 2..=8) => Some(("flight", 60)),
            // BG_SHOT_SCENE=keys: the keys overlay, then the palette.
            ("keys", 0) => {
                self.demo_fit_all(viewport);
                self.show_help = true;
                Some(("help", 400))
            }
            ("keys", 1) => {
                self.show_help = false;
                self.toggle_palette();
                Some(("palette", 300))
            }
            ("keys", 2) => {
                let ks = gpui::Keystroke { key: "c".into(), key_char: Some("c".into()), modifiers: Default::default() };
                self.handle_palette_key(&ks, cx);
                Some(("palette-filtered", 300))
            }
            // BG_SHOT_SCENE=glyphs: a terminal printing Nerd Font icons,
            // powerline separators, emoji and CJK over a column ruler.
            ("glyphs", 0) => {
                let text = concat!(
                    "0123456789012345678901234567890123456789\n",
                    "\u{f115}\u{e0b0}\u{e0b2}\u{e725}\u{e7a8}\u{f179}\u{f00c}\u{f07b}\u{f1d3}\u{e5ff}|<- 10 icons\n",
                    "\u{f115} src   \u{e7a8} main.rs   \u{f07b} docs   \u{e60b} package.json\n",
                    "\x1b[30;44m \u{f115} ~/battleground \x1b[34;42m\u{e0b0}\x1b[30m \u{e725} main \x1b[0;32m\u{e0b0}\x1b[0m $\n",
                    "emoji \u{1f980}\u{1f980}| CJK \u{6f22}\u{5b57}| box \u{2500}\u{2502}\u{256d}\u{256e}| end\n",
                );
                let argv = vec!["/bin/sh".into(), "-c".into(), format!("printf '%s' '{text}'; exec cat")];
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                let spec = battleground_hcclient::Spec { machine: battleground_hcclient::Machine::Local, argv, ..Default::default() };
                self.create(Some(point(c.x - 300., c.y - 200.)), spec, cx);
                Some(("created", 2500))
            }
            ("glyphs", 1) => {
                self.show_sidebar = false;
                let n = self.nodes.iter().rev().find(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                self.camera = Camera { pos: point(n.pos.x - 20., n.pos.y - 20.), zoom: 1.6 };
                Some(("closeup", 600))
            }
            ("windows", 0) => {
                self.demo_fit_all(viewport);
                self.show_help = true;
                Some(("help", 300))
            }
            ("windows", 1) => {
                // The orchestrator minimizes its workers.
                self.show_help = false;
                let orch = self.nodes[self.node_named("orch")?].id;
                self.toggle_minimize_workers(orch);
                self.demo_fit_all(viewport);
                Some(("workers-minimized", 300))
            }
            ("windows", 2) => {
                // Close-up of the collapsed workers.
                let n = &self.nodes[self.node_named("orch")?];
                self.camera = Camera { pos: point(n.pos.x + n.size.width - 200., n.pos.y - 60.), zoom: 1.0 };
                Some(("workers-closeup", 300))
            }
            ("windows", 3) => {
                let orch = self.nodes[self.node_named("orch")?].id;
                self.toggle_maximize(orch);
                Some(("maximized", 400))
            }
            ("windows", 4) => {
                let orch = self.nodes[self.node_named("orch")?].id;
                self.toggle_maximize(orch);
                self.toggle_minimize(orch);
                Some(("restored-orch-minimized", 400))
            }
            ("tools", 0) => {
                self.fly_to_fit_all();
                Some(("panels", 700))
            }
            ("tools", 1) => {
                self.toggle_palette();
                Some(("palette", 200))
            }
            ("tools", 2) => {
                // Type "ws" into the palette, then pick the first match.
                for k in ["w", "s"] {
                    let ks = gpui::Keystroke { key: k.into(), key_char: Some(k.into()), modifiers: Default::default() };
                    self.handle_palette_key(&ks, cx);
                }
                Some(("palette-filtered", 200))
            }
            ("tools", 3) => {
                let enter = gpui::Keystroke { key: "enter".into(), key_char: None, modifiers: Default::default() };
                self.handle_palette_key(&enter, cx);
                for c in "auth epic".chars() {
                    let s = c.to_string();
                    let ks = gpui::Keystroke { key: s.clone(), key_char: Some(s), modifiers: Default::default() };
                    self.handle_palette_key(&ks, cx);
                }
                Some(("palette-asking", 200))
            }
            ("tools", 4) => {
                let enter = gpui::Keystroke { key: "enter".into(), key_char: None, modifiers: Default::default() };
                self.handle_palette_key(&enter, cx);
                self.fly_to_fit_all();
                Some(("workspace", 700))
            }
            ("tools", 5) => {
                // Lasso around the workers.
                let ws: Vec<(Point<f32>, Size<f32>)> = self.nodes.iter().filter(|n| self.role_of(n).as_deref() == Some("worker")).map(|n| (n.pos, n.shown_size())).collect();
                let (mut a, mut b) = (point(f32::MAX, f32::MAX), point(f32::MIN, f32::MIN));
                for (p, s) in ws {
                    a = point(a.x.min(p.x), a.y.min(p.y));
                    b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
                }
                let (cx_, cy) = ((a.x + b.x) / 2., (a.y + b.y) / 2.);
                let (rx, ry) = ((b.x - a.x) / 2. + 60., (b.y - a.y) / 2. + 60.);
                let points: Vec<Point<f32>> = (0..40)
                    .map(|k| {
                        let t = k as f32 / 40. * std::f32::consts::TAU;
                        point(cx_ + rx * t.cos() * (1. + 0.06 * (3. * t).sin()), cy + ry * t.sin())
                    })
                    .collect();
                self.select_in_lasso(&points);
                self.drag = Some(Drag::Lasso { points });
                Some(("lasso", 200))
            }
            ("tools", 6) => {
                // Drag the locked orchestrator down and left; its workers come along.
                self.drag = None;
                self.selected.clear();
                let i = self.node_named("orch")?;
                let mut moving: Vec<usize> = self.followers(i);
                moving.push(self.nodes[i].id);
                for n in self.nodes.iter_mut().filter(|n| moving.contains(&n.id)) {
                    n.pos = point(n.pos.x - 200., n.pos.y + 700.);
                }
                self.fly_to_fit_all();
                Some(("locked-move", 700))
            }
            ("tools", 7) => {
                // Cards minimize too.
                let card = self.nodes.iter().find(|n| n.card.is_some())?.id;
                self.toggle_minimize(card);
                Some(("card-minimized", 300))
            }
            ("browser", 0) => {
                // Give terminal-browser time to redraw at the app's cell size.
                self.fly_to_fit_all();
                Some(("fit", 4000))
            }
            ("browser", 1) => {
                let web = self.nodes.iter().find(|n| self.tags_of(n).iter().any(|t| t == "browser"))?.id;
                self.fly_to_node(web, cx);
                Some(("close", 2500))
            }
            ("browser", 2) => {
                // Zoomed out, the page scales with the node.
                self.camera.zoom *= 0.45;
                Some(("zoomed-out", 800))
            }
            ("cards", 0) => {
                // Two workspaces somewhere off to the right, one with the reviewer in it.
                self.camera.pos = point(1600., 0.);
                self.create_workspace("auth".into(), cx);
                self.camera.pos = point(2900., 600.);
                self.create_workspace("billing".into(), cx);
                let rev = self.node_named("rev")?;
                if let Some(r) = self.regions.last() {
                    self.nodes[rev].pos = point(r.pos.x + 60., r.pos.y + 80.);
                }
                self.fly_to_fit_all();
                Some(("start", 700))
            }
            ("cards", 1) => {
                // Resize a card as if by its grip, then select both cards and both workspaces.
                let ci = self.nodes.iter().position(|n| n.card.is_some())?;
                self.nodes[ci].size = size(380., 220.);
                self.nodes[ci].user_sized = true;
                self.save_layout(ci);
                self.selected = self.nodes.iter().filter(|n| n.card.is_some()).map(|n| n.id).collect();
                self.selected_regions = self.regions.iter().enumerate().filter(|(_, r)| r.editable()).map(|(k, _)| k).collect();
                Some(("mixed-selection", 300))
            }
            ("cards", 2) => {
                self.apply_arrangement(arrange::Arrangement::Row);
                Some(("gliding", 600))
            }
            ("cards", 3) => {
                self.fly_to_fit_all();
                Some(("arranged-row", 700))
            }
            ("cards", 4) => {
                self.clear_selection();
                let card = self.nodes.iter().find(|n| n.card.is_some())?.id;
                self.archive_cards(vec![card], cx);
                Some(("archived", 600))
            }
            ("arrange", 0) => {
                self.demo_fit_all(viewport);
                Some(("scattered", 300))
            }
            ("arrange", 1) => {
                // Select the workers as if ⇧-clicked.
                self.selected = self.nodes.iter().filter(|n| self.role_of(n).as_deref() == Some("worker")).map(|n| n.id).collect();
                Some(("selected", 300))
            }
            ("arrange", 2) => {
                self.apply_arrangement(arrange::Arrangement::Tidy);
                Some(("gliding", 120))
            }
            ("arrange", 3) => {
                self.demo_fit_all(viewport);
                Some(("tidy", 500))
            }
            ("arrange", 4) => {
                // Nothing selected, orchestrator focused: ⌘L 1 lines its workers up next to it.
                self.selected.clear();
                let orch = self.nodes[self.node_named("orch")?].id;
                self.set_focused_node(Some(orch));
                self.toggle_minimize_workers(orch);
                self.apply_arrangement(arrange::Arrangement::Column);
                Some(("settle", 500))
            }
            ("arrange", 5) => {
                self.demo_fit_all(viewport);
                Some(("workers-column", 300))
            }
            ("attention", 0) => {
                self.demo_fit_all(viewport);
                Some(("fit", 300))
            }
            ("attention", 1..=3) => {
                self.jump_to_next_attention(cx);
                Some(("jump", 500))
            }
            ("attention", 4) => {
                self.demo_fit_all(viewport);
                Some(("after", 400))
            }
            // BG_SHOT_SCENE=flat: the node chrome together: a workspace with
            // two terminals, one focused and one that needs you, and cards.
            ("flat", 0) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_workspace("api".into(), cx);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 520., c.y + 40.)), cx);
                self.add_card("yellow", "check the retry budget".into(), false, cx);
                self.add_card("blue", "- [x] schema\n- [ ] handlers\n- [ ] docs".into(), false, cx);
                Some(("made", 2500))
            }
            ("flat", 1) => {
                // The newest terminal needs you; the other one is focused.
                let terms: Vec<usize> = self.nodes.iter().filter(|n| n.addr.is_some() && n.card.is_none()).map(|n| n.id).collect();
                let (&needy, &other) = (terms.last()?, terms.first()?);
                let addr = self.nodes[self.node_index(needy)?].addr.clone()?;
                let s = self.state.clone()?;
                self.run(cx, async move { s.declare(&addr, Some(battleground_state::Declaration::NeedUser { why: "pick a migration".into() })).await }, |_, _, _| {});
                if other != needy {
                    self.set_focused_node(Some(other));
                }
                // The cards in a column right of the terminals.
                let right = self.nodes.iter().filter(|n| terms.contains(&n.id)).map(|n| n.pos.x + n.size.width).fold(f32::MIN, f32::max);
                let top = self.nodes.iter().filter(|n| terms.contains(&n.id)).map(|n| n.pos.y).fold(f32::MAX, f32::min);
                let cards: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].card.is_some()).collect();
                for (k, i) in cards.into_iter().enumerate() {
                    self.nodes[i].pos = point(right + 40., top + k as f32 * 150.);
                    self.save_layout(i);
                }
                self.fly_to_fit_all();
                Some(("fit", 2000))
            }
            ("flat", 2) => {
                let n = &self.nodes[self.nodes.iter().position(|n| n.addr.is_some() && n.card.is_none())?];
                self.camera = Camera { pos: point(n.pos.x - 330., n.pos.y - 60.), zoom: 1.0 };
                Some(("closeup", 600))
            }
            // BG_SHOT_SCENE=themes: the flat scene's content (a workspace,
            // a terminal printing the 16 colors, one that needs you, cards)
            // under each color scheme in turn, the palette open on Color
            // scheme…; then a close-up of the terminals, and Settings.
            ("themes", 0) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_workspace("api".into(), cx);
                let mut text = String::from("default text \x1b[1mbold\x1b[0m \x1b[7minverse\x1b[0m \x1b[2mdim\x1b[0m\n");
                let names = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"];
                for (i, n) in names.iter().enumerate() {
                    let ink = if i == 7 { "30;" } else { "" };
                    text.push_str(&format!("\x1b[3{i}m{n:<8}\x1b[0m \x1b[9{i}mbright {n:<8}\x1b[0m \x1b[{ink}4{i}m  {i}  \x1b[0m \x1b[{ink}10{i}m  {}  \x1b[0m\n", i + 8));
                }
                text.push_str("256: ");
                for i in [16, 52, 88, 124, 160, 196, 202, 208, 214, 220, 226, 232, 240, 248, 255] {
                    text.push_str(&format!("\x1b[48;5;{i}m  \x1b[0m"));
                }
                text.push('\n');
                let argv = vec!["/bin/sh".into(), "-c".into(), format!("printf '%s' '{text}'; exec cat")];
                let spec = battleground_hcclient::Spec { machine: battleground_hcclient::Machine::Local, argv, ..Default::default() };
                self.create(Some(point(c.x - 520., c.y - 420.)), spec, cx);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 520., c.y + 40.)), cx);
                self.add_card("yellow", "check the retry budget".into(), false, cx);
                self.add_card("blue", "- [x] schema\n- [ ] handlers\n- [ ] docs".into(), false, cx);
                self.add_card("red", "Blocked: don't touch".into(), false, cx);
                Some(("made", 3000))
            }
            ("themes", 1) => {
                let terms: Vec<usize> = self.nodes.iter().filter(|n| n.addr.is_some() && n.card.is_none()).map(|n| n.id).collect();
                let (&needy, &other) = (terms.last()?, terms.first()?);
                let addr = self.nodes[self.node_index(needy)?].addr.clone()?;
                let s = self.state.clone()?;
                self.run(cx, async move { s.declare(&addr, Some(battleground_state::Declaration::NeedUser { why: "pick a migration".into() })).await }, |_, _, _| {});
                if other != needy {
                    self.set_focused_node(Some(other));
                }
                let right = self.nodes.iter().filter(|n| terms.contains(&n.id)).map(|n| n.pos.x + n.size.width).fold(f32::MIN, f32::max);
                let top = self.nodes.iter().filter(|n| terms.contains(&n.id)).map(|n| n.pos.y).fold(f32::MAX, f32::min);
                let cards: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].card.is_some()).collect();
                for (k, i) in cards.into_iter().enumerate() {
                    self.nodes[i].pos = point(right + 40., top + k as f32 * 150.);
                    self.save_layout(i);
                }
                self.fly_to_fit_all();
                Some(("fit", 2000))
            }
            ("themes", k) if k >= 2 && k - 2 < crate::theme::names().len() => {
                let name = crate::theme::names()[k - 2].clone();
                self.palette = None;
                self.set_scheme(&name, true, cx);
                self.flight = None;
                // The 16 colors below the palette, the cards beside them.
                let n = &self.nodes[(0..self.nodes.len())
                    .filter(|&i| self.nodes[i].addr.is_some() && self.nodes[i].card.is_none())
                    .min_by(|&a, &b| self.nodes[a].pos.y.total_cmp(&self.nodes[b].pos.y))?];
                self.camera = Camera { pos: point(n.pos.x - 290. / 0.5, n.pos.y - 320. / 0.5), zoom: 0.5 };
                self.run_command(palette::Cmd::ColorScheme, String::new(), cx);
                Some((Box::leak(name.into_boxed_str()), 1500))
            }
            ("themes", k) if k - 2 == crate::theme::names().len() => {
                // The default again, then a close-up of the colors in Latte.
                self.palette = None;
                self.set_scheme("catppuccin-latte", false, cx);
                let n = &self.nodes[self.nodes.iter().position(|n| n.addr.is_some() && n.card.is_none())?];
                self.camera = Camera { pos: point(n.pos.x - 330., n.pos.y - 60.), zoom: 1.0 };
                Some(("latte-closeup", 800))
            }
            ("themes", k) if k - 3 == crate::theme::names().len() => {
                self.toggle_settings();
                Some(("latte-settings", 800))
            }
            ("themes", k) if k - 4 == crate::theme::names().len() => {
                self.fleet.settings_open = false;
                self.set_scheme("battleground-dark", true, cx);
                Some(("dark-closeup", 800))
            }
            // The state layer, first run: type, make things, move and resize them.
            // Projects: the Inbox with its shell; a project "alpha" with a
            // terminal and a workspace; back and forth (each canvas keeps its
            // camera); the Inbox's shell moved to alpha.
            ("projects", 0) => {
                eprintln!("projects: {}", self.projects_report());
                Some(("inbox", 1500))
            }
            ("projects", 1) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha-empty", 1500))
            }
            ("projects", 2) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 150.)), cx);
                self.camera.pos = point(-1300., -400.);
                self.create_workspace("api".into(), cx);
                self.camera.pos = point(0., 0.);
                Some(("alpha-made", 2500))
            }
            ("projects", 3) => {
                eprintln!("projects: {}", self.projects_report());
                // A camera to come back to.
                self.camera = Camera { pos: point(-700., -300.), zoom: 0.6 };
                self.switch_project(None, cx);
                Some(("inbox-again", 1200))
            }
            ("projects", 4) => {
                eprintln!("projects: {}", self.projects_report());
                let alpha = self.find_project("alpha").ok()??;
                self.switch_project(Some(alpha), cx);
                Some(("alpha-camera", 1200))
            }
            ("projects", 5) => {
                eprintln!("projects: {}", self.projects_report());
                self.switch_project(None, cx);
                let id = self.nodes.iter().find(|n| self.shown(n) && n.addr.is_some())?.id;
                let alpha = self.find_project("alpha").ok()?;
                self.move_node_to_project(id, alpha, cx);
                Some(("inbox-after-move", 2000))
            }
            ("projects", 6) => {
                eprintln!("projects: {}", self.projects_report());
                let alpha = self.find_project("alpha").ok()??;
                self.switch_project(Some(alpha), cx);
                self.fly_to_fit_all();
                Some(("alpha-with-moved", 1500))
            }
            ("projects", 7) => {
                eprintln!("projects: {}", self.projects_report());
                // The node menu's "Move to project ▸" on alpha's newest terminal.
                let id = self.nodes.iter().rev().find(|n| self.shown(n) && n.addr.is_some())?.id;
                let i = self.node_index(id)?;
                self.camera = Camera { pos: point(self.nodes[i].pos.x - 500., self.nodes[i].pos.y - 120.), zoom: 0.8 };
                self.open_project_menu(id);
                Some(("node-menu", 600))
            }
            ("projects", 8) => {
                self.node_menu = None;
                None
            }
            // Dragging sidebar rows: three projects, gamma dragged onto alpha
            // (real mouse events, see `scene_drag`); sideorder2, the next
            // start against the same core, shows the order kept.
            ("sideorder", 0) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha", 1200))
            }
            ("sideorder", 1) => {
                self.create_project("beta".into(), cx);
                Some(("beta", 1200))
            }
            ("sideorder", 2) => {
                self.create_project("gamma".into(), cx);
                Some(("before", 1500))
            }
            ("sideorder", 3) => {
                eprintln!("projects: {}", self.projects_report());
                // Rows: Inbox, alpha, beta, gamma (see the "before" frame).
                let row = |k: f32| point(80., sideorder::INBOX_ROW_Y + k * sideorder::PROJECT_ROW_H);
                self.scene_drag = Some((row(3.), row(1.)));
                Some(("dragged", 1500))
            }
            ("sideorder", 4) => {
                eprintln!("projects: {}", self.projects_report());
                None
            }
            ("sideorder2", 0) => Some(("restored", 3000)),
            ("sideorder2", 1) => {
                eprintln!("projects: {}", self.projects_report());
                None
            }
            // The next start against the same core: what came back.
            ("projects2", 0) => Some(("restored", 3000)),
            ("projects2", 1) => {
                eprintln!("projects: {}", self.projects_report());
                self.switch_project(None, cx);
                Some(("restored-inbox", 1200))
            }
            ("projects2", 2) => {
                eprintln!("projects: {}", self.projects_report());
                None
            }
            ("state", 0) => {
                self.demo_fit_all(viewport);
                eprintln!("scene: {}", self.scene_report());
                Some(("start", 1500))
            }
            ("state", 1) => {
                if let Some(s) = self.focused_terminal() {
                    self.terminals[s].commit_text("echo hello-from-t6", None);
                    let enter = Self::synth_key("enter", Some("\n"), false).keystroke;
                    self.terminals[s].key_down(&enter);
                }
                self.camera.pos = point(-200., 900.);
                self.create_workspace("made-here".into(), cx);
                self.camera.pos = point(0., 0.);
                self.add_card("yellow", "a note".into(), false, cx);
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + 500., c.y + 300.)), cx);
                Some(("made", 2000))
            }
            ("state", 2) => {
                // Move the first terminal into the new workspace, and resize it.
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let target = self.regions.iter().find(|r| r.label == "made-here").map(|r| point(r.pos.x + 60., r.pos.y + 60.));
                if let Some(p) = target {
                    self.nodes[i].pos = p;
                }
                if let NodeKind::Terminal { session } = self.nodes[i].kind {
                    self.terminals[session].resize(100, 20);
                    let (c, r) = self.terminals[session].grid_size();
                    self.nodes[i].size = self.terminal_node_size(c, r);
                }
                self.save_layout(i);
                self.demo_fit_all(viewport);
                Some(("moved", 2500))
            }
            ("state", 3) => {
                self.demo_fit_all(viewport);
                eprintln!("scene: {}", self.scene_report());
                Some(("end", 800))
            }
            // The state layer, next start: what came back.
            ("restored", 0) => {
                // For the shot only (not saved): the sidebar would cover the left.
                self.show_sidebar = false;
                self.show_minimap = false;
                self.demo_fit_all(viewport);
                Some(("restored", 3000))
            }
            ("restored", 1) => {
                self.demo_fit_all(viewport);
                eprintln!("scene: {}", self.scene_report());
                let todo = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }));
                if let Some(NodeKind::Card { body, .. }) = todo.map(|n| &n.kind) {
                    eprintln!("todo: {body:?}");
                }
                eprintln!(
                    "archived: {:?} minimized: {:?}",
                    self.archived_cards().iter().map(|c| c.data.text.clone()).collect::<Vec<_>>(),
                    self.nodes.iter().filter(|n| n.minimized).map(|n| n.title.clone()).collect::<Vec<_>>()
                );
                Some(("restored-fit", 500))
            }
            // Attention, ⌘J and the resume button (labels set from outside).
            ("attn", 0) => {
                self.show_sidebar = true;
                self.demo_fit_all(viewport);
                let att: Vec<String> = self
                    .nodes
                    .iter()
                    .filter_map(|n| {
                        let a = self.attention_of(n)?;
                        Some(format!("{}: {:?} needs_user={} label={:?}", n.addr.as_ref()?, a.state, a.needs_user, attention::state_label(a, |t| self.addr_name(t))))
                    })
                    .collect();
                eprintln!("attn: {att:?} queue={:?} offered={:?}", self.attention_queue().len(), self.offered);
                Some(("chips", 800))
            }
            ("attn", 1) => {
                self.jump_to_next_attention(cx);
                eprintln!("attn ⌘J: {}", self.status);
                Some(("jump", 800))
            }
            ("attn", 2) => {
                let a = self.offered.iter().next().cloned()?;
                self.resume(&a, true, cx);
                Some(("resume-clicked", 7000))
            }
            ("attn", 3) => {
                eprintln!("attn resume: {} offered={:?}", self.status, self.offered);
                Some(("after-resume", 300))
            }
            // Region move, minimize, todo card, archive, close.
            ("ops", 0) => {
                self.add_card("blue", cards::todo_from_input("alpha; beta"), false, cx);
                let k = self.regions.iter().position(|r| r.label == "made-here")?;
                let members = self.nodes_in_region(k);
                self.regions[k].pos.x += 100.;
                self.regions[k].pos.y += 50.;
                for id in &members {
                    if let Some(i) = self.node_index(*id) {
                        self.nodes[i].pos.x += 100.;
                        self.nodes[i].pos.y += 50.;
                    }
                }
                self.save_region(k);
                self.hold_nodes(&members);
                let t2 = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.id == "t2"))?.id;
                self.toggle_minimize(t2);
                Some(("moved-region", 1500))
            }
            ("ops", 1) => {
                let todo = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }))?.id;
                self.set_todo_item(todo, 0, true, cx);
                self.focused_node = Some(todo);
                self.add_todo_item("gamma".into(), cx);
                let note = self.nodes.iter().find(|n| n.title == "Note")?.id;
                self.archive_cards(vec![note], cx);
                let t3 = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.id == "t3"))?.addr.clone()?;
                self.close_terminal(t3, cx);
                Some(("cards", 2000))
            }
            ("ops", 2) => {
                eprintln!("scene: {}", self.scene_report());
                let todo = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }));
                if let Some(NodeKind::Card { body, .. }) = todo.map(|n| &n.kind) {
                    eprintln!("todo: {body:?}");
                }
                eprintln!("archived: {:?}", self.archived_cards().iter().map(|c| c.data.text.clone()).collect::<Vec<_>>());
                None
            }
            // The review's lost-layout case: move t1 into "auth", resize it,
            // minimize it, and quit at once (the way ⌘Q does).
            ("quitmove", k) if self.state.is_none() || !self.nodes.iter().any(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1") && matches!(n.kind, NodeKind::Terminal { .. })) => {
                (k < 40).then_some(("wait", 500))
            }
            ("quitmove", _) => {
                eprintln!("scene: {}", self.scene_report());
                let i = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1"))?;
                let id = self.nodes[i].id;
                let r = self.regions.iter().find(|r| r.label == "auth")?;
                self.nodes[i].pos = point(r.pos.x + 60., r.pos.y + 80.);
                self.save_layout(i);
                let i = self.node_index(id)?;
                if let NodeKind::Terminal { session } = self.nodes[i].kind {
                    self.terminals[session].resize(70, 18);
                    let (c, r) = self.terminals[session].grid_size();
                    self.nodes[i].size = self.terminal_node_size(c, r);
                }
                self.save_layout(i);
                self.toggle_minimize(id);
                // A card and a panel pref in the same breath.
                if let Some(note) = self.nodes.iter().find(|n| n.title == "Note").map(|n| n.id) {
                    self.archive_cards(vec![note], cx);
                }
                self.show_minimap = false;
                self.save_prefs(cx);
                eprintln!("quitmove: moved, resized to 70x18, minimized, archived the note, minimap off; quitting now ({} writes in flight)", self.writes.in_flight());
                None
            }
            // X1: a move to a machine whose link is slow, then a quit the way
            // the Dock does it (gpui's own, not `request_quit`). Waits for
            // the file named in BG_SCENE_GO (the script freezes the link first).
            ("dockquit", k) if self.fix_step < 2 => {
                let on_b = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| !a.machine.is_local()));
                let go = std::env::var_os("BG_SCENE_GO").is_some_and(|p| std::path::Path::new(&p).exists());
                let Some(i) = on_b.filter(|_| self.state.is_some()) else { return (k < 60).then_some(("wait", 500)) };
                if !go {
                    if self.fix_step == 0 {
                        self.fix_step = 1;
                        eprintln!("dockquit ready: {}", self.scene_report());
                    }
                    return (k < 120).then_some(("wait", 500));
                }
                self.nodes[i].pos = point(self.nodes[i].pos.x + 40., self.nodes[i].pos.y + 40.);
                self.save_layout(i);
                eprintln!("dockquit: moved {:?}; writes in flight: {:?}", self.nodes[i].addr, self.writes.describe());
                self.fix_step = 2;
                Some(("moved", 600))
            }
            ("dockquit", _) => {
                eprintln!("dockquit: after 600 ms, writes in flight: {:?} | {}", self.writes.describe(), self.status);
                // Not request_quit: this is what the Dock's Quit and a logout reach.
                cx.quit();
                None
            }
            // N-a: a picked machine goes when the machine does (the script runs `hc machine rm b`).
            ("pickgone", k) if self.fix_step == 0 => {
                if self.state.is_none() || !self.machines.get("b").and_then(|r| r.info.as_ref()).is_some_and(|m| m.usable()) {
                    return (k < 60).then_some(("wait", 500));
                }
                self.pick_machine(battleground_hcclient::Machine::Named("b".into()));
                self.fix_step = 1;
                eprintln!("pickgone picked: {:?} (status bar adds \" · new terminals → b\")", self.target_machine);
                Some(("picked", 500))
            }
            ("pickgone", k) => {
                if self.machines.contains_key("b") {
                    return (k < 120).then_some(("wait", 500));
                }
                eprintln!(
                    "pickgone N-a {}: after the machine went, pick = {:?}, current = {:?}",
                    if self.target_machine.is_none() { "PASS" } else { "FAIL" },
                    self.target_machine,
                    self.current_machine()
                );
                None
            }
            // N-b: a local nudge made while a slow machine's write is out stays where it was put.
            ("nudge", k) if self.fix_step < 2 => {
                let b = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| !a.machine.is_local()));
                let go = std::env::var_os("BG_SCENE_GO").is_some_and(|p| std::path::Path::new(&p).exists());
                let Some(b) = b.filter(|_| self.state.is_some()) else { return (k < 60).then_some(("wait", 500)) };
                if !go {
                    if self.fix_step == 0 {
                        self.fix_step = 1;
                        eprintln!("nudge ready: {}", self.scene_report());
                    }
                    return (k < 120).then_some(("wait", 500));
                }
                self.nodes[b].pos.x += 40.;
                self.save_layout(b);
                self.fix_step = 2;
                Some(("remote nudged", 700))
            }
            ("nudge", 0..=100) if self.fix_step == 2 => {
                let l = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| a.machine.is_local()))?;
                self.nodes[l].pos.x += 60.;
                self.nudged = Some(self.nodes[l].pos.x);
                self.save_layout(l);
                self.fix_step = 3;
                Some(("local nudged", 4500))
            }
            ("nudge", _) => {
                let l = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| a.machine.is_local()))?;
                eprintln!(
                    "nudge N-b {}: local node x {} (nudged to {:?}), writes in flight {:?}",
                    if Some(self.nodes[l].pos.x) == self.nudged { "PASS" } else { "FAIL" },
                    self.nodes[l].pos.x,
                    self.nudged,
                    self.writes.describe()
                );
                None
            }
            // The next start: what the note says (once).
            ("dockcheck", k) if self.state.is_none() => (k < 40).then_some(("wait", 500)),
            ("dockcheck", 0..=3) => Some(("settle", 500)),
            ("dockcheck", _) => {
                eprintln!("dockcheck: note = {:?}", self.note);
                None
            }
            // The next start: did all three come back?
            ("quitcheck", k) if self.state.is_none() || !self.nodes.iter().any(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1")) => (k < 40).then_some(("wait", 500)),
            ("quitcheck", 0..=3) => Some(("settle", 500)),
            ("quitcheck", _) => {
                eprintln!("scene: {}", self.scene_report());
                let n = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1"))?;
                let region = n.region.as_ref().and_then(|k| self.regions.iter().find(|r| &r.key == k)).map(|r| r.label.clone());
                let grid = n.saved.grid;
                let ok = region.as_deref() == Some("auth") && grid == Some((70, 18)) && n.minimized;
                eprintln!("B2 {}: t1 in {region:?}, grid {grid:?}, minimized {}", if ok { "PASS" } else { "FAIL" }, n.minimized);
                let archived: Vec<String> = self.archived_cards().iter().map(|c| c.data.text.clone()).collect();
                // quitmove archives the first "Note" card it finds.
                let ok = !archived.is_empty() && !self.show_minimap;
                eprintln!("B2 others {}: archived {archived:?}, minimap shown {}", if ok { "PASS" } else { "FAIL" }, self.show_minimap);
                None
            }
            // B1 and the smaller fixes, on a core joined to machine "b".
            ("fixcheck", k) if k < 40 && (self.state.is_none() || !self.machines.get("b").and_then(|r| r.info.as_ref()).is_some_and(|m| m.usable())) => Some(("wait", 500)),
            ("fixcheck", 0..=40) if self.fix_step == 0 => {
                self.fix_step = 1;
                eprintln!("fixcheck start: {}", self.scene_report());
                // N11: a plain child of a shown terminal is shown.
                let child = self.nodes.iter().find(|n| self.term_name(n).is_none() && self.record_of(n).is_some_and(|t| !t.labels.contains_key("bg")));
                eprintln!("N11 child shown: {:?}", child.and_then(|n| n.addr.as_ref()).map(|a| a.to_string()));
                // B1: pick b in the sidebar, then ⌘T (the palette's New terminal).
                self.pick_machine(battleground_hcclient::Machine::Named("b".into()));
                eprintln!("B1 picked: {} -> current {:?}", self.status, self.current_machine());
                self.run_command(palette::Cmd::NewTerminal, String::new(), cx);
                // And "+ terminal" on b's row.
                self.new_terminal_on(battleground_hcclient::Machine::Named("b".into()), cx);
                // N12: remove exited terminals.
                self.run_command(palette::Cmd::RemoveExited, String::new(), cx);
                eprintln!("N12: {}", self.status);
                Some(("made", 2500))
            }
            ("fixcheck", _) if self.fix_step == 1 => {
                self.fix_step = 2;
                let on_b = self.nodes.iter().filter(|n| n.addr.as_ref().is_some_and(|a| !a.machine.is_local())).count();
                eprintln!("B1 terminals on b: {on_b} | {}", self.scene_report());
                // A click on a local node: ⌘T follows it again.
                let local = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()))?.id;
                self.set_focused_node(Some(local));
                self.target_machine = None;
                eprintln!("B1 after focusing a local node: current {:?}", self.current_machine());
                // N10: a workspace around the unplaced nodes takes them.
                let (w, h) = self.last_viewport;
                let n = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()) && n.region.as_ref().is_none_or(|r| r.is_home()))?;
                let c = point(n.pos.x + n.shown_size().width / 2., n.pos.y + n.shown_size().height / 2.);
                self.camera = Camera { pos: point(c.x - w / 2., c.y - h / 2.), zoom: 1.0 };
                self.create_workspace("around".into(), cx);
                Some(("workspace", 2500))
            }
            ("fixcheck", _) if self.fix_step == 2 => {
                self.fix_step = 3;
                self.demo_fit_all(viewport);
                eprintln!("N10: {}", self.scene_report());
                Some(("end", 500))
            }
            // The connection fails (`Change::Failed`, as the state tells it):
            // the canvas stays, dimmed, and typing says why keys aren't sent.
            ("failed", k) if k < 40 && self.state.is_none() && self.fix_step == 0 => Some(("wait", 500)),
            ("failed", k) if k < 60 => {
                if self.fix_step == 0 {
                    self.fix_step = 1;
                    eprintln!("failed before: {}", self.scene_report());
                    self.on_changes(vec![battleground_state::Change::Failed { why: "scripted failure".into() }], cx);
                }
                let dimmed = self.regions.iter().filter(|r| matches!(r.access, Access::Dimmed(_))).count();
                eprintln!(
                    "failed {k}: state={} hc={} regions={} dimmed={dimmed} nodes={} status={:?}",
                    self.state.is_some(),
                    self.hc.is_some(),
                    self.regions.len(),
                    self.nodes.len(),
                    self.status
                );
                if self.fix_step == 1
                    && let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1" && a.machine.is_local()))
                {
                    self.fix_step = 2;
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    if let NodeKind::Terminal { session } = self.nodes[i].kind {
                        self.terminals[session].commit_text("echo while-down", None);
                    }
                    self.after_input();
                    eprintln!("failed: typed while down; status={:?}", self.status);
                }
                if self.state.is_some() && self.fix_step == 2 {
                    self.fix_step = 3;
                    eprintln!("failed after: {}", self.scene_report());
                }
                (self.fix_step < 3).then_some(("failed", 500))
            }
            // ⌘Q while a write to machine b is slow (its line frozen from outside).
            ("quitslow", k) if k < 40 && (self.state.is_none() || !self.machines.get("b").and_then(|r| r.info.as_ref()).is_some_and(|m| m.usable())) => Some(("wait", 500)),
            ("quitslow", _) if self.fix_step == 0 => {
                self.fix_step = 1;
                eprintln!("quitslow: FREEZE NOW");
                Some(("freeze", 1500))
            }
            ("quitslow", _) => {
                eprintln!("quitslow before: {}", self.scene_report());
                let i = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.to_string() == "b/t1"))?;
                self.nodes[i].pos = point(self.nodes[i].pos.x - 900., 3000.);
                self.save_layout(i);
                eprintln!("quitslow: moved b/t1 out to b's home; quitting ({} writes in flight)", self.writes.in_flight());
                None
            }
            // Put the first remote terminal into the workspace "made-here".
            ("placeb", 0) => {
                let i = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| !a.machine.is_local()))?;
                let r = self.regions.iter().find(|r| r.label == "made-here")?;
                self.nodes[i].pos = point(r.pos.x + 400., r.pos.y + 300.);
                self.save_layout(i);
                Some(("placed", 2500))
            }
            ("placeb", 1) => {
                eprintln!("scene: {}", self.scene_report());
                None
            }
            // The core restarts under the app: terminals come back and take typing.
            ("restart", k) if k < 24 => {
                let local: Vec<String> = self
                    .nodes
                    .iter()
                    .filter_map(|n| {
                        let a = n.addr.as_ref()?;
                        let kind = match &n.kind {
                            NodeKind::Terminal { .. } if self.links.contains_key(a) => "attached",
                            NodeKind::Terminal { .. } => "detached",
                            _ => "placeholder",
                        };
                        Some(format!("{a}:{kind}"))
                    })
                    .collect();
                eprintln!("restart {k}s: state={} {local:?} status={:?}", self.state.is_some(), self.status);
                if k == 23
                    && let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1"))
                    && let NodeKind::Terminal { session } = self.nodes[i].kind
                {
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    self.terminals[session].commit_text("echo after-restart", None);
                    let enter = Self::synth_key("enter", Some("\n"), false).keystroke;
                    self.terminals[session].key_down(&enter);
                    self.after_input();
                    eprintln!("restart: typed; status={:?}", self.status);
                }
                Some(("restart", 1000))
            }
            // Start-up with a slow machine: what is usable, second by second.
            ("watch", k) if k < 20 => {
                let local: Vec<String> = self
                    .nodes
                    .iter()
                    .filter(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()))
                    .map(|n| format!("{}:{}", n.addr.as_ref().map(|a| a.to_string()).unwrap_or_default(), matches!(n.kind, NodeKind::Terminal { .. })))
                    .collect();
                eprintln!("watch {k}s: state={} local attached={local:?} status={:?}", self.state.is_some(), self.status);
                if k == 1
                    && let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()) && matches!(n.kind, NodeKind::Terminal { .. }))
                    && let NodeKind::Terminal { session } = self.nodes[i].kind
                {
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    self.terminals[session].commit_text("echo typed-while-reading", None);
                    let enter = Self::synth_key("enter", Some("\n"), false).keystroke;
                    self.terminals[session].key_down(&enter);
                    self.after_input();
                    eprintln!("watch: typed into a local terminal; status={:?}", self.status);
                }
                Some(("watch", 1000))
            }
            // The node menu: rename a terminal, move it into a workspace, close it.
            ("nodemenu", 0) => {
                self.show_sidebar = false;
                self.show_minimap = false;
                self.demo_fit_all(viewport);
                Some(("start", 2500))
            }
            ("nodemenu", 1) => {
                self.camera.pos = point(1400., 0.);
                self.create_workspace("Inbox".into(), cx);
                self.camera.pos = point(0., 0.);
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y + 420.)), cx);
                Some(("made", 2500))
            }
            ("nodemenu", 2) => {
                self.demo_fit_all(viewport);
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.toggle_node_menu(id);
                eprintln!("nodemenu start: {}", self.scene_report());
                Some(("menu", 600))
            }
            ("nodemenu", 3) => {
                self.handle_menu_key(&Self::synth_key("enter", None, false).keystroke, false, cx);
                for ch in "api-server".chars() {
                    let c = ch.to_string();
                    self.handle_menu_key(&Self::synth_key(&c, Some(&c), false).keystroke, false, cx);
                }
                Some(("rename-typing", 400))
            }
            ("nodemenu", 4) => {
                self.handle_menu_key(&Self::synth_key("enter", None, false).keystroke, false, cx);
                Some(("renamed", 1500))
            }
            ("nodemenu", 5) => {
                let i = self.node_named("api-server");
                eprintln!("nodemenu renamed: node_named(api-server)={i:?} status={:?}", self.status);
                let a = self.nodes.iter().find_map(|n| n.addr.clone().filter(|_| self.term_name(n).as_deref() == Some("api-server")));
                if let (Some(c), Some(a)) = (self.hc.clone(), a) {
                    self.run(cx, async move { c.get(&a).await.map(|t| t.labels) }, |_, r, _| eprintln!("nodemenu core labels: {r:?}"));
                }
                self.run_command(palette::Cmd::MoveNode, String::new(), cx);
                Some(("move-menu", 500))
            }
            ("nodemenu", 6) => {
                self.handle_menu_key(&Self::synth_key("up", None, false).keystroke, false, cx);
                self.handle_menu_key(&Self::synth_key("enter", None, false).keystroke, false, cx);
                Some(("moved", 2500))
            }
            // ⌘W on a running program asks (its menu opens with Close
            // armed); a held ⌘W doesn't close; ⌘W again closes. A plain
            // shell at its prompt closes at once.
            ("nodemenu", 7) => {
                eprintln!("nodemenu moved: status={:?} {}", self.status, self.scene_report());
                if let (Some(s), Some(r)) = (self.state.clone(), self.regions.iter().find(|r| r.label == "Inbox").map(|r| r.key.clone())) {
                    self.run(cx, async move { s.client().doc_get(&r.machine, &r.doc()).await.map(|d| d.value["nodes"].clone()) }, |_, r, _| {
                        eprintln!("nodemenu Inbox document nodes: {r:?}")
                    });
                }
                self.demo_fit_all(viewport);
                let i = self.node_named("api-server")?;
                let (id, a) = (self.nodes[i].id, self.nodes[i].addr.clone()?);
                self.set_focused_node(Some(id));
                let c = self.hc.clone()?;
                self.run(cx, async move { c.send_text(&a, "less /etc/services", true).await }, |_, _, _| {});
                Some(("running", 2500))
            }
            ("nodemenu", 8) => {
                eprintln!("nodemenu before ⌘W: {}", self.scene_bare_shells());
                self.scene_cmd_w(false, cx);
                let armed = self.node_menu.as_ref().map(|m| m.node);
                eprintln!("nodemenu ⌘W on a running program: menu on {armed:?} status={:?}", self.status);
                Some(("cmdw-asks", 600))
            }
            ("nodemenu", 9) => {
                // Holding ⌘W repeats it: a repeat never confirms.
                self.scene_cmd_w(true, cx);
                eprintln!("nodemenu held ⌘W: menu still open={} {}", self.node_menu.is_some(), self.scene_report());
                self.scene_cmd_w(false, cx);
                eprintln!("nodemenu second ⌘W: menu open={} status={:?}", self.node_menu.is_some(), self.status);
                Some(("cmdw-closed", 2000))
            }
            ("nodemenu", 10) => {
                eprintln!("nodemenu closed: status={:?} {}", self.status, self.scene_report());
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                eprintln!("nodemenu before ⌘W on a shell: {}", self.scene_bare_shells());
                self.scene_cmd_w(false, cx);
                eprintln!("nodemenu ⌘W on a plain shell: menu open={} status={:?}", self.node_menu.is_some(), self.status);
                Some(("bare-closed", 2000))
            }
            ("nodemenu", 11) => {
                eprintln!("nodemenu bare shell closed: status={:?} {}", self.status, self.scene_report());
                None
            }
            // A terminal's own text size: bigger (box kept, grid refits), its
            // menu, maximized, back to the configured size.
            ("textsize", 0) => {
                self.show_minimap = false;
                self.demo_fit_all(viewport);
                Some(("start", 3000))
            }
            ("textsize", 1) => {
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let (id, a) = (self.nodes[i].id, self.nodes[i].addr.clone()?);
                self.set_focused_node(Some(id));
                let c = self.hc.clone()?;
                self.run(cx, async move { c.send_text(&a, "ls -la /usr/bin | head -30", true).await }, |_, _, _| {});
                let s = self.session_of(i)?;
                eprintln!("textsize before: grid {:?} size {:?}", self.terminals[s].grid_size(), self.nodes[i].size);
                Some(("before", 1500))
            }
            ("textsize", 2) => {
                let id = self.focused_node?;
                for _ in 0..4 {
                    self.step_text_size(id, windows::TextStep::Bigger);
                }
                let i = self.node_index(id)?;
                let s = self.session_of(i)?;
                eprintln!("textsize bigger: font {:?} grid {:?} size {:?} status {:?}", self.nodes[i].font, self.terminals[s].grid_size(), self.nodes[i].size, self.status);
                Some(("bigger", 2000))
            }
            ("textsize", 3) => {
                if let (Some(s), Some(r)) = (self.state.clone(), self.focused_node.and_then(|id| self.node_index(id)).and_then(|i| self.nodes[i].region.clone())) {
                    self.run(cx, async move { s.client().doc_get(&r.machine, &r.doc()).await.map(|d| d.value["nodes"].clone()) }, |_, r, _| {
                        eprintln!("textsize saved entry: {r:?}")
                    });
                }
                let id = self.focused_node?;
                self.toggle_node_menu(id);
                let rows = self.node_menu.as_ref().map(|m| m.node);
                eprintln!("textsize menu on {rows:?}");
                // Down to "Text size", then into it.
                self.handle_menu_key(&Self::synth_key("down", None, false).keystroke, false, cx);
                self.handle_menu_key(&Self::synth_key("right", None, false).keystroke, false, cx);
                Some(("menu", 500))
            }
            ("textsize", 4) => {
                self.node_menu = None;
                let id = self.focused_node?;
                self.toggle_maximize(id);
                Some(("maximized", 1200))
            }
            ("textsize", 5) => {
                let id = self.focused_node?;
                self.step_text_size(id, windows::TextStep::Smaller);
                Some(("maximized-smaller", 1200))
            }
            ("textsize", 6) => {
                let id = self.focused_node?;
                self.toggle_maximize(id);
                let i = self.node_index(id)?;
                let s = self.session_of(i)?;
                eprintln!("textsize restored: font {:?} grid {:?} size {:?}", self.nodes[i].font, self.terminals[s].grid_size(), self.nodes[i].size);
                Some(("restored", 1200))
            }
            ("textsize", 7) => {
                let id = self.focused_node?;
                self.step_text_size(id, windows::TextStep::Reset);
                let i = self.node_index(id)?;
                let s = self.session_of(i)?;
                eprintln!("textsize reset: font {:?} grid {:?} size {:?}", self.nodes[i].font, self.terminals[s].grid_size(), self.nodes[i].size);
                Some(("reset", 2000))
            }
            ("textsize", 8) => None,
            // The magic wand, the selection bar, Group, a workspace growing
            // around what is put in it, a sidebar row's menu, ⌘T in the
            // focused terminal's folder.
            // BG_SHOT_SCENE=nav: ⌥h/j/k/l around a 2×2 grid, and ⌘1/⌘2
            // bringing back the focus on each canvas.
            ("nav", 0) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha-empty", 1500))
            }
            ("nav", 1) => {
                for (x, y) in [(0., 0.), (900., 0.), (0., 650.), (900., 650.)] {
                    self.create_session(battleground_hcclient::Machine::Local, Some(point(x, y)), cx);
                }
                Some(("grid-made", 3000))
            }
            ("nav", 2) => {
                self.fly_to_fit_all();
                let tl = self.nodes.iter().filter(|n| self.shown(n)).min_by(|a, b| (a.pos.x + a.pos.y).total_cmp(&(b.pos.x + b.pos.y)))?.id;
                self.focus_and_reveal(tl);
                eprintln!("nav: {}", self.nav_report("start"));
                Some(("00-top-left", 1200))
            }
            ("nav", n @ 3..=7) => {
                let (key, name) = [("l", "01-alt-l"), ("j", "02-alt-j"), ("h", "03-alt-h"), ("k", "04-alt-k"), ("k", "05-alt-k-edge")][n - 3];
                let mut ks = Self::synth_key(key, Some(key), false).keystroke;
                ks.modifiers.alt = true;
                self.handle_nav_key(&ks, cx);
                eprintln!("nav: {}", self.nav_report(name));
                Some((name, 700))
            }
            ("nav", 8) => {
                // Over to the right column, then away to the Inbox and back.
                let mut ks = Self::synth_key("l", Some("l"), false).keystroke;
                ks.modifiers.alt = true;
                self.handle_nav_key(&ks, cx);
                self.switch_to_row(0, cx);
                eprintln!("nav: {}", self.nav_report("06-inbox"));
                Some(("06-inbox", 1200))
            }
            ("nav", 9) => {
                self.switch_to_row(1, cx);
                eprintln!("nav: {}", self.nav_report("07-back-to-alpha"));
                Some(("07-back-to-alpha", 1200))
            }
            ("nav", 10) => {
                let id = self.focused_node?;
                self.toggle_maximize(id);
                let mut ks = Self::synth_key("j", Some("j"), false).keystroke;
                ks.modifiers.alt = true;
                self.handle_nav_key(&ks, cx);
                eprintln!("nav: {} maximized={:?}", self.nav_report("08-maximized-alt-j"), self.maximized.as_ref().map(|m| m.node));
                Some(("08-maximized-alt-j", 1000))
            }
            ("nav", 11) => {
                self.restore_maximized();
                None
            }
            // BG_SHOT_SCENE=newfocus: a new terminal takes the focus once it
            // is attached and placed (the camera stays: it is on screen);
            // behind a maximized node it doesn't.
            ("newfocus", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                Some(("start", 1500))
            }
            ("newfocus", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                eprintln!("newfocus: {} cam={:?}", self.nav_report("before-first"), self.camera.pos);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 250., c.y - 300.)), cx);
                Some(("first", 3000))
            }
            ("newfocus", 2) => {
                eprintln!("newfocus: {} cam={:?}", self.nav_report("first"), self.camera.pos);
                let mut ks = Self::synth_key("t", Some("t"), false).keystroke;
                ks.modifiers.platform = true;
                self.handle_node_key(&ks, false, cx);
                Some(("cmd-t", 3000))
            }
            ("newfocus", 3) => {
                let newest = self.nodes.iter().filter(|n| self.shown(n) && matches!(n.kind, NodeKind::Terminal { .. })).map(|n| n.id).max();
                eprintln!("newfocus: {} newest-on-canvas={newest:?} cam={:?}", self.nav_report("cmd-t"), self.camera.pos);
                // Maximized, then a terminal made the palette's way (no restore).
                let id = self.focused_node?;
                self.toggle_maximize(id);
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 300., c.y - 200.)), cx);
                Some(("maximized-new", 3000))
            }
            ("newfocus", 4) => {
                let terms = self.nodes.iter().filter(|n| self.shown(n) && matches!(n.kind, NodeKind::Terminal { .. })).count();
                eprintln!("newfocus: {} maximized={:?} terminals-on-canvas={terms}", self.nav_report("maximized-new"), self.maximized.as_ref().map(|m| m.node));
                self.restore_maximized();
                None
            }
            ("wand", 0) => {
                self.show_minimap = false;
                self.demo_fit_all(viewport);
                Some(("start", 2500))
            }
            ("wand", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                for (dx, dy) in [(-700., -300.), (-50., -260.), (-380., 200.)] {
                    self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + dx, c.y + dy)), cx);
                }
                Some(("made", 3000))
            }
            ("wand", 2) => {
                self.demo_fit_all(viewport);
                // Paint across the first two terminals' headers.
                // From left of the leftmost terminal to the top one's header, curving.
                let terms: Vec<&Node> = self.nodes.iter().filter(|n| matches!(n.kind, NodeKind::Terminal { .. })).collect();
                let a = terms.iter().min_by(|p, q| p.pos.x.total_cmp(&q.pos.x))?;
                let b = terms.iter().max_by(|p, q| p.pos.x.total_cmp(&q.pos.x))?;
                let (from, to) = (point(a.pos.x - 60., a.pos.y + HEADER_H / 2. + 20.), point(b.pos.x + 120., b.pos.y + HEADER_H / 2.));
                self.set_focused_node(None);
                self.clear_selection();
                let trail: Vec<Point<f32>> =
                    (0..=24).map(|k| k as f32 / 24.).map(|t| point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t + (t * std::f32::consts::PI).sin() * 60.)).collect();
                for w in trail.windows(2) {
                    self.wand_touch(w[0], w[1]);
                }
                self.drag = Some(Drag::Wand { trail });
                eprintln!("wand: selected {} {}", self.selection_count(), self.scene_report());
                Some(("drag", 300))
            }
            ("wand", 3) => {
                self.drag = None;
                Some(("bar", 300))
            }
            ("wand", 4) => {
                let (a, _) = self.selection_bounds()?;
                self.toggle_selection_menu(point(a.x + 200., a.y - 10.));
                Some(("move-menu", 300))
            }
            ("wand", 5) => {
                self.node_menu = None;
                self.group_selection(cx);
                Some(("grouped", 3000))
            }
            ("wand", 6) => {
                let k = self.regions.iter().position(|r| r.label == "group 1")?;
                let before = (self.regions[k].pos, self.regions[k].size);
                // Drag a member past the right and bottom edges, as a mouse-up does.
                let id = *self.nodes_in_region(k).first()?;
                let i = self.node_index(id)?;
                self.nodes[i].pos = point(self.nodes[i].pos.x + 260., self.nodes[i].pos.y + 220.);
                self.save_layout(i);
                self.fit_after_drop(&[id]);
                eprintln!("wand grow: before {before:?} after {:?}", (self.regions[k].pos, self.regions[k].size));
                self.demo_fit_all(viewport);
                Some(("grown", 3000))
            }
            ("wand", 7) => {
                if let (Some(s), Some(r)) = (self.state.clone(), self.regions.iter().find(|r| r.label == "group 1").map(|r| r.key.clone())) {
                    self.run(cx, async move { s.client().doc_get(&r.machine, &r.doc()).await.map(|d| (d.value["rect"].clone(), d.value["nodes"].clone())) }, |_, r, _| {
                        eprintln!("wand group 1 document: {r:?}")
                    });
                }
                // A sidebar row's menu.
                let id = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Terminal { .. }))?.id;
                self.toggle_node_menu_at(id, point(panels::SIDEBAR_W + 4., 330.));
                Some(("sidebar-menu", 400))
            }
            ("wand", 8) => {
                self.node_menu = None;
                // cd somewhere in a terminal, focus it, then ⌘T.
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let (id, a) = (self.nodes[i].id, self.nodes[i].addr.clone()?);
                self.set_focused_node(Some(id));
                let c = self.hc.clone()?;
                self.run(cx, async move { c.send_text(&a, "cd /usr/share", true).await }, |_, r, _| eprintln!("wand cd: {r:?}"));
                Some(("cd", 1500))
            }
            ("wand", 9) => {
                self.run_command(palette::Cmd::NewTerminal, String::new(), cx);
                Some(("new-terminal", 3000))
            }
            ("wand", 10) => {
                let newest = self.records.values().max_by_key(|t| t.created_ms)?.clone();
                eprintln!("wand ⌘T: newest {} started in {:?}", newest.addr, newest.cwd);
                self.demo_fit_all(viewport);
                Some(("end", 500))
            }
            ("wand", 11) => None,
            // Cards typed into where they are; a lasso that only brushes panes.
            ("cards2", 0) => {
                self.show_minimap = false;
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 650., c.y - 150.)), cx);
                self.demo_fit_all(viewport);
                Some(("start", 3000))
            }
            ("cards2", 1) => {
                self.run_command(palette::Cmd::TodoCard, String::new(), cx);
                Some(("todo-made", 1500))
            }
            ("cards2", 2) => {
                let typed = |v: &mut Self, s: &str, cx: &mut Context<Self>| {
                    for ch in s.chars() {
                        let c = ch.to_string();
                        v.handle_card_edit_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                    }
                };
                eprintln!("cards2 editing: {:?}", self.card_edit.as_ref().map(|e| e.what));
                for item in ["write the handler", "tests", "docs"] {
                    typed(self, item, cx);
                    self.handle_card_edit_key(&Self::synth_key("enter", None, false).keystroke, cx);
                }
                typed(self, "ship i", cx);
                Some(("typing-items", 1500))
            }
            ("cards2", 3) => {
                self.handle_card_edit_key(&Self::synth_key("escape", None, false).keystroke, cx);
                // Change item 1's words, take item 2 out.
                let id = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }))?.id;
                self.edit_card(id, cardedit::Editing::Item(1), cx);
                for _ in 0..5 {
                    self.handle_card_edit_key(&Self::synth_key("backspace", None, false).keystroke, cx);
                }
                for ch in "unit tests".chars() {
                    let c = ch.to_string();
                    self.handle_card_edit_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                }
                Some(("editing-item", 400))
            }
            ("cards2", 4) => {
                self.handle_card_edit_key(&Self::synth_key("enter", None, false).keystroke, cx);
                let id = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }))?.id;
                self.remove_todo_item(id, 2, cx);
                Some(("edited-removed", 2000))
            }
            ("cards2", 5) => {
                if let Some(NodeKind::Card { body, .. }) = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. })).map(|n| &n.kind) {
                    eprintln!("cards2 todo body: {body:?}");
                }
                // ⌘B on the terminal.
                let t = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Terminal { .. }))?.id;
                self.set_focused_node(Some(t));
                self.add_card_then("red", hosts::BLOCKED_STAND_IN.into(), true, Some(cardedit::Editing::Body), cx);
                Some(("blocked-made", 1500))
            }
            ("cards2", 6) => {
                eprintln!("cards2 blocked editing: {:?}", self.card_edit.as_ref().map(|e| (e.what, e.text.clone())));
                for ch in "waiting on the schema PR".chars() {
                    let c = ch.to_string();
                    self.handle_card_edit_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                }
                Some(("blocked-typing", 400))
            }
            ("cards2", 7) => {
                self.handle_card_edit_key(&Self::synth_key("enter", None, false).keystroke, cx);
                Some(("blocked-saved", 2000))
            }
            ("cards2", 8) => {
                let blocked = self.nodes.iter().find(|n| n.title == "Blocked").and_then(|n| if let NodeKind::Card { body, .. } = &n.kind { Some(body.clone()) } else { None });
                eprintln!("cards2 blocked card: {blocked:?}");
                // A lasso stroke across the middle of both cards and the terminal, never closed.
                self.clear_selection();
                let ys: Vec<(f32, f32, f32)> =
                    self.nodes.iter().filter(|n| n.pin.is_none()).map(|n| (n.pos.x, n.pos.x + n.shown_size().width, n.pos.y + n.shown_size().height / 2.)).collect();
                let (x0, x1) = ys.iter().fold((f32::MAX, f32::MIN), |(a, b), &(l, r, _)| (a.min(l), b.max(r)));
                let ymid = ys.iter().map(|y| y.2).sum::<f32>() / ys.len().max(1) as f32;
                let points: Vec<Point<f32>> = (0..=30).map(|k| k as f32 / 30.).map(|t| point(x0 - 40. + (x1 - x0 + 80.) * t, ymid + (t * 9.).sin() * 120.)).collect();
                self.select_in_lasso(&points);
                eprintln!("cards2 lasso selected {} of {} unpinned", self.selection_count(), ys.len());
                self.drag = Some(Drag::Lasso { points });
                Some(("lasso", 300))
            }
            ("cards2", 9) => {
                self.drag = None;
                Some(("lasso-bar", 300))
            }
            ("cards2", 10) => None,
            // Text size on cards: a note, a todo and a blocked card pinned to
            // a terminal, at the default size, small (⌘−), large (⌘=, and the
            // todo by ⋯ → Text size), then one size each. `cardtext2` against
            // the same core reads the documents again in a new app.
            ("cardtext", 0) => {
                self.show_sidebar = false;
                self.show_minimap = false;
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 700., c.y - 100.)), cx);
                self.demo_fit_all(viewport);
                Some(("start", 3000))
            }
            ("cardtext", 1) => {
                let t = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Terminal { .. }))?.id;
                self.set_focused_node(Some(t));
                self.add_card("red", "waiting on the schema PR from the billing team".into(), true, cx);
                self.add_card("yellow", "Ask about the rollout window before Friday, and who signs off".into(), false, cx);
                self.add_card("blue", "[ ] wire the index\n[x] name rules\n[ ] tests for the new path".into(), false, cx);
                Some(("made", 2000))
            }
            ("cardtext", 2) => {
                // The two free cards side by side, right of the terminal.
                let t = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let (tx, ty, tw) = (self.nodes[t].pos.x, self.nodes[t].pos.y, self.nodes[t].size.width);
                let note = self.nodes.iter().position(|n| n.card.is_some() && n.pin.is_none() && matches!(n.kind, NodeKind::Card { todo: false, .. }))?;
                let todo = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }))?;
                self.nodes[note].pos = point(tx + tw + 60., ty);
                self.nodes[todo].pos = point(tx + tw + 300., ty);
                self.save_layout(note);
                self.save_layout(todo);
                self.set_focused_node(None);
                self.demo_fit_all(viewport);
                Some(("default", 2000))
            }
            ("cardtext", 3) => {
                for id in self.scene_cards()? {
                    for _ in 0..3 {
                        self.scene_cmd(id, "-", cx);
                    }
                }
                self.set_focused_node(None);
                self.fit_cards();
                self.demo_fit_all(viewport);
                Some(("small", 1500))
            }
            ("cardtext", 4) => {
                let [note, todo, blocked] = self.scene_cards()?;
                for id in [note, blocked] {
                    self.scene_cmd(id, "0", cx);
                    for _ in 0..7 {
                        self.scene_cmd(id, "=", cx);
                    }
                }
                // The todo by its menu: ⋯ → Text size ▸ → Bigger, to 24 pt too.
                self.set_focused_node(None);
                self.toggle_node_menu(todo);
                let key = |k: &str| gpui::Keystroke { key: k.into(), key_char: None, modifiers: Default::default() };
                self.handle_menu_key(&key("right"), false, cx);
                for _ in 0..10 {
                    self.handle_menu_key(&key("enter"), false, cx);
                }
                self.fit_cards();
                self.demo_fit_all(viewport);
                Some(("large-menu", 1500))
            }
            ("cardtext", 5) => {
                // Esc: all three large, the menu out of the way.
                let esc = gpui::Keystroke { key: "escape".into(), key_char: None, modifiers: Default::default() };
                self.handle_menu_key(&esc, false, cx);
                self.handle_menu_key(&esc, false, cx);
                Some(("large", 800))
            }
            ("cardtext", 6) => {
                // One each: the note small, the todo back to the configured size, the blocked one large.
                self.node_menu = None;
                let [note, todo, _] = self.scene_cards()?;
                self.scene_cmd(note, "0", cx);
                for _ in 0..3 {
                    self.scene_cmd(note, "-", cx);
                }
                self.scene_cmd(todo, "0", cx);
                self.set_focused_node(None);
                self.fit_cards();
                self.demo_fit_all(viewport);
                Some(("mixed", 2500))
            }
            ("cardtext", 7) => {
                self.scene_card_fonts("cardtext");
                None
            }
            ("cardtext2", 0) => {
                self.show_sidebar = false;
                self.show_minimap = false;
                self.demo_fit_all(viewport);
                Some(("read-again", 1000))
            }
            ("cardtext2", 1) => {
                self.scene_card_fonts("cardtext2");
                None
            }
            // Watch the canvas while a machine's line goes and comes back.
            ("link", k) if k < 40 => {
                if k == 0 {
                    self.demo_fit_all(viewport);
                }
                // Type into the remote terminal every step.
                if let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| !a.machine.is_local()))
                    && let NodeKind::Terminal { session } = self.nodes[i].kind
                {
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    self.terminals[session].commit_text(&format!("{k} "), None);
                    self.after_input();
                }
                if k % 5 == 0 {
                    eprintln!("scene {k}: {} | {}", self.status, self.scene_report());
                }
                Some(("link", 500))
            }
            _ => None,
        }
    }

    /// What the canvas holds, in one line (for scripted runs).
    fn splits_report(&mut self) -> String {
        let one = |v: &mut Self| {
            format!(
                "{} (sidebar {}, {} workspaces, cam ({:.0}, {:.0}) {:.2}{}{})",
                v.project_name(v.project.as_ref()),
                v.show_sidebar,
                v.regions.len(),
                v.camera.pos.x,
                v.camera.pos.y,
                v.camera.zoom,
                if v.flight.is_some() { " flying" } else { "" },
                match &v.board.open {
                    Some(m) => format!(", machine canvas {}", v.machine_label(m)),
                    None => String::new(),
                }
            )
        };
        let first = self.on_pane(false, one).unwrap_or_default();
        let second = self.on_pane(true, one);
        match &self.split {
            None => format!("no split · {first}"),
            Some(s) => {
                format!("{:?} {:.2} · first {first} · second {} · keyboard in the {}", s.dir, s.ratio, second.unwrap_or_default(), if s.second_active { "second" } else { "first" })
            }
        }
    }

    fn projects_report(&self) -> String {
        let shown: Vec<String> = self.nodes.iter().filter(|n| self.shown(n)).map(|n| n.addr.as_ref().map(|a| a.to_string()).unwrap_or_else(|| n.title.clone())).collect();
        let hidden = self.nodes.iter().filter(|n| !self.shown(n)).count();
        format!(
            "on {:?} · projects {:?} · workspaces {:?} · shown {shown:?} · hidden {hidden} · cam ({:.0}, {:.0}) zoom {:.2}",
            self.project_name(self.project.as_ref()),
            self.projects.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>(),
            self.regions.iter().map(|r| r.label.clone()).collect::<Vec<_>>(),
            self.camera.pos.x,
            self.camera.pos.y,
            self.camera.zoom
        )
    }

    /// The `cardtext` scene's note, todo and (pinned) blocked card.
    fn scene_cards(&self) -> Option<[usize; 3]> {
        let find = |f: &dyn Fn(&Node) -> bool| self.nodes.iter().find(|n| n.card.is_some() && f(n)).map(|n| n.id);
        let note = find(&|n| n.pin.is_none() && matches!(n.kind, NodeKind::Card { todo: false, .. }))?;
        let todo = find(&|n| matches!(n.kind, NodeKind::Card { todo: true, .. }))?;
        let blocked = find(&|n| n.pin.is_some())?;
        Some([note, todo, blocked])
    }

    /// ⌘`key` with node `id` focused, as `on_key_down` routes it.
    fn scene_cmd(&mut self, id: usize, key: &str, cx: &mut Context<Self>) {
        self.set_focused_node(Some(id));
        let ks = gpui::Keystroke { key: key.into(), key_char: Some(key.into()), modifiers: gpui::Modifiers { platform: true, ..Default::default() } };
        self.handle_node_key(&ks, false, cx);
    }

    /// Each card's text size as the documents say and as drawn, and its height.
    fn scene_card_fonts(&self, scene: &str) {
        for cv in self.card_data.values().flatten().filter(|c| !c.data.archived) {
            let node = self.nodes.iter().find(|n| n.card.as_ref() == Some(&cv.card));
            let words: String = cv.data.text.chars().take(18).collect();
            eprintln!(
                "{scene}: card {:?} {words:?}: document font {:?} w {:?} h {:?} · drawn font {:?} height {:?} pinned {}",
                cv.card.n,
                cv.data.font,
                cv.data.w,
                cv.data.h,
                node.and_then(|n| n.font),
                node.map(|n| n.size.height),
                node.is_some_and(|n| n.pin.is_some())
            );
        }
    }

    /// ⌘W, routed as `on_key_down` routes it (an open menu takes it).
    fn scene_cmd_w(&mut self, held: bool, cx: &mut Context<Self>) {
        let ks = gpui::Keystroke { key: "w".into(), key_char: Some("w".into()), modifiers: gpui::Modifiers { platform: true, ..Default::default() } };
        if self.node_menu.is_some() {
            self.handle_menu_key(&ks, held, cx);
        } else {
            self.handle_node_key(&ks, held, cx);
        }
    }

    /// Each terminal's name, whether it is a plain shell, and its foreground.
    fn scene_bare_shells(&self) -> String {
        let out: Vec<String> = self
            .nodes
            .iter()
            .filter_map(|n| n.addr.as_ref())
            .map(|a| match self.records.get(a) {
                Some(t) => format!(
                    "{}: bare_shell={} pid={:?} argv={:?} fg={:?}",
                    self.addr_name(a),
                    battleground_state::attention::is_bare_shell(t),
                    t.pid,
                    t.argv,
                    t.foreground.as_ref().map(|f| (f.pid, &f.name, &f.argv))
                ),
                None => format!("{a}: no record"),
            })
            .collect();
        out.join(" · ")
    }

    fn scene_report(&self) -> String {
        let nodes: Vec<String> = self
            .nodes
            .iter()
            .map(|n| {
                let what = match &n.kind {
                    NodeKind::Terminal { session } => {
                        let (c, r) = self.terminals[*session].grid_size();
                        format!("term {}x{}", c, r)
                    }
                    NodeKind::Card { .. } => "card".into(),
                    NodeKind::Placeholder { text } => format!("placeholder {text:?}"),
                    NodeKind::Source { node } => format!("source {node}"),
                };
                let down = n.addr.as_ref().and_then(|a| self.down_word(a)).map(|w| format!(" DOWN:{w}")).unwrap_or_default();
                let lost = n.addr.as_ref().and_then(|a| self.lost_keys.get(a)).map(|b| format!(" LOST:{}", b.0)).unwrap_or_default();
                format!(
                    "[{} {} at ({:.0},{:.0}) in {}{}{}{}]",
                    n.addr.as_ref().map(|a| a.to_string()).unwrap_or_else(|| n.title.clone()),
                    what,
                    n.pos.x,
                    n.pos.y,
                    n.region.as_ref().map(|r| r.to_string()).unwrap_or_else(|| "-".into()),
                    if n.auto { " auto" } else { "" },
                    down,
                    lost
                )
            })
            .collect();
        let regions: Vec<String> = self.regions.iter().map(|r| format!("{:?}@({:.0},{:.0} {:.0}x{:.0})", r.label, r.pos.x, r.pos.y, r.size.width, r.size.height)).collect();
        format!("state={} regions={regions:?} nodes={}", self.state.is_some(), nodes.join(" "))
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

/// A 1x1 PNG, for the `clipboard` scene.
#[cfg(feature = "screenshot")]
const SCENE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00,
    0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x56, 0xc7, 0x2f, 0x0d,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// The `ask` scene's answer: well over what the answer box shows (about
/// three thousand characters in paragraphs), so the shot shows the box saying
/// there is more to scroll to.
#[cfg(feature = "screenshot")]
fn ask_scene_answer() -> String {
    let mut s = String::from("Checkout p99 went from 180 ms to 1.4 s at 14:10, when the payments-gateway pool dropped from 40 to 8 connections after the 14:08 config roll.\n\n");
    for (k, what) in [
        "gateway wait time tracks the pool size",
        "cms-web and search are flat",
        "the retry rate doubled at 14:11",
        "no deploy touched checkout itself",
        "the 14:08 roll changed the pool key",
        "staging never got the roll",
    ]
    .iter()
    .enumerate()
    {
        s.push_str(&format!("Evidence {}: {what}. The query was a 5 minute window around 14:10, grouped by service and pool, compared with the same window a week ago; nothing else moved by more than noise.\n\n", k + 1));
    }
    s.push_str("Suggested next step: roll the pool setting back, then check why the roll changed it.\n\nLast line: this is the end of the answer.");
    s
}

/// The `offer` scene's file: a little over one fetched piece.
#[cfg(feature = "screenshot")]
fn scene_offer_bytes() -> Vec<u8> {
    (0..(battleground_hcclient::PIECE + 4321) as u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect()
}

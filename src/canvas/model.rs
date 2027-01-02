//! The canvas view's data: the node, region and drag types, the `CanvasView` struct,
//! its constructors, and the lookups (which node is where, which terminal has the keys).

use super::*;

pub(super) const HEADER_H: f32 = 28.0;
/// The hover group of a node's header: its buttons stay dim until it's hovered.
pub(super) const NODE_HEADER: &str = "node-header";
/// Height of the status bar along the bottom of the window, in pixels.
pub(super) const STATUS_H: f32 = 24.0;
/// Size of the resize grip in a terminal's bottom-right corner, in world units.
pub(super) const GRIP: f32 = 16.0;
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
    pub(super) fn new(id: usize, title: String, kind: NodeKind, pos: Point<f32>, size: Size<f32>, accent: crate::theme::Tone) -> Self {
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

    pub(super) fn held(&self, now: Instant) -> bool {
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

pub(super) const ENVELOPE_FLIGHT: std::time::Duration = std::time::Duration::from_millis(900);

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

pub(super) enum Drag {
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
    pub(super) camera: Camera,
    pub(super) flight: Option<CameraFlight>,
    pub(super) slots: [Option<Camera>; SLOT_COUNT],
    pub(super) nodes: Vec<Node>,
    pub(super) regions: Vec<Region>,
    pub(super) drag: Option<Drag>,
    pub(super) focus: FocusHandle,
    pub(super) status: String,
    pub(super) terminals: sessions::Sessions,
    /// Terminal cell size in world units.
    pub(super) cell: (f32, f32),
    /// Node id that receives keyboard input (if it's a terminal).
    pub(super) focused_node: Option<usize>,
    /// The user chose the focused node (click, ⌘J), as opposed to it being focused on launch.
    pub(super) user_focused: bool,
    /// Recomputed each frame: nodes with a red card on them.
    pub(super) parked: Vec<usize>,
    pub(super) envelopes: Vec<Envelope>,
    /// Fractional scroll lines not yet applied to a terminal.
    pub(super) scroll_accum: f32,
    /// A printable keystroke we declined in key_down; the text input handler
    /// usually delivers its text right after.
    pub(super) pending_keystroke: Option<Keystroke>,
    /// Uncommitted IME composition text.
    pub(super) marked_text: Option<String>,
    /// The terminal link ⌘ is held over (underlined; ⌘-click opens it).
    pub(super) link_hover: Option<links::LinkHover>,
    /// The pointer's last window position, for a modifier change without a move.
    pub(super) pointer: Point<Pixels>,
    pub(super) next_id: usize,
    /// The one connection, to this machine's herdr-core.
    pub(super) hc: Option<Arc<Client>>,
    /// The state documents, once read (`State::watch` can take a while
    /// when a machine is slow; local terminals work meanwhile).
    pub(super) state: Option<State>,
    /// The terminals read, by address.
    pub(super) records: HashMap<Addr, TerminalInfo>,
    /// The latest attention per terminal (from `Change::Attention`).
    pub(super) attn: HashMap<Addr, Attention>,
    pub(super) unread: HashMap<Addr, u32>,
    /// Terminals offered a resume (a button each).
    pub(super) offered: BTreeSet<Addr>,
    /// Attached terminals.
    pub(super) links: HashMap<Addr, hosts::TermLink>,
    pub(super) link_gen: u64,
    pub(super) attaching: HashSet<Addr>,
    /// When an attach last failed, so it isn't retried in a loop.
    pub(super) attach_failed: HashMap<Addr, Instant>,
    /// Terminals whose line is down right now (their stream said so).
    pub(super) down_terms: HashSet<Addr>,
    /// Typed bytes that may not have arrived (`LinkLost { maybe_lost }`).
    /// Typed bytes that may not have arrived, and when the line came back.
    pub(super) lost_keys: HashMap<Addr, (usize, Option<Instant>)>,
    /// Terminals whose offered files are being fetched now.
    pub(super) fetching: HashSet<Addr>,
    /// Where fetched files are saved: `~/Downloads`.
    pub(super) downloads: std::path::PathBuf,
    /// The status bar says keys were refused.
    pub(super) refused_shown: bool,
    /// Terminals closed here: not shown again while cleanup runs.
    pub(super) killed: HashSet<Addr>,
    /// Where new terminals made here go, until the documents say.
    pub(super) pending_pos: HashMap<Addr, Point<f32>>,
    /// The terminal made here last, and the focused node when it was asked
    /// for: it takes the focus once attached and placed, unless the focus
    /// moved or a click came first (`try_focus_new`).
    pub(super) focus_new: Option<(Addr, Option<usize>)>,
    /// State key → node id.
    pub(super) node_keys: HashMap<Key, usize>,
    /// Every machine hc has added, plus configured hosts it couldn't add.
    pub(super) machines: BTreeMap<String, hosts::MachineRow>,
    /// Each machine's cards (archived ones too), as last read.
    pub(super) card_data: HashMap<battleground_hcclient::Machine, Vec<CardView>>,
    /// The documents changed: rebuild the canvas from them before drawing.
    pub(super) canvas_dirty: bool,
    /// A shell was started on the first run.
    pub(super) created_default: bool,
    /// The camera as last written to `bg-view`, and when.
    pub(super) view_saved: (Camera, Instant),
    /// A camera write is scheduled.
    pub(super) camera_pending: bool,
    /// Writes made off the main thread report refusals here.
    pub(super) write_errors: async_channel::Sender<(Option<usize>, String)>,
    /// Writes in order per lane, and how many are in flight.
    pub(super) writes: writes::Writes,
    /// ⌘Q was pressed: quit once the writes are done.
    pub(super) quitting: Option<Instant>,
    /// When the writes were first seen done while quitting.
    pub(super) quit_settle: Option<Instant>,
    /// The first problem with the config file, kept on screen.
    pub(super) config_note: Option<String>,
    /// The machine picked in the sidebar: ⌘T and new agents go there
    /// (until a node is clicked).
    pub(super) target_machine: Option<battleground_hcclient::Machine>,
    /// New terminals always go here (the ⌘T pill on a MACHINES row; `bg-view`
    /// `new_terminals`), over the focused node's machine.
    pub(super) locked_machine: Option<battleground_hcclient::Machine>,
    /// The machine canvas on screen, and every machine's resource use (`machines.rs`).
    pub(super) board: machines::Board,
    /// The canvas as last read, drawn dimmed while the connection is back
    /// being made.
    pub(super) last_canvas: Option<battleground_state::Canvas>,
    /// A note to the user (the view's unsaved-at-quit line, a panic), until dismissed.
    pub(super) note: Option<String>,
    /// Panics already told in the note (`panics.rs`).
    pub(super) panics_told: u64,
    /// Terminals made before the documents were read, to place once they are.
    pub(super) place_later: HashMap<Addr, Point<f32>>,
    /// Configured hosts being added (one attempt or retry at a time each).
    pub(super) adding: HashSet<String>,
    /// Window size at the last render, in pixels.
    pub(super) last_viewport: (f32, f32),
    /// The node filling the window, and what to restore.
    pub(super) maximized: Option<windows::Maximized>,
    /// The keybinding overlay is open.
    pub(super) show_help: bool,
    /// Node ids picked with ⇧-click or ⇧-drag, for moving and arranging together.
    pub(super) selected: Vec<usize>,
    /// Selected workspaces (indices into `regions`).
    pub(super) selected_regions: Vec<usize>,
    /// Nodes on their way to a new spot after an arrangement.
    pub(super) glides: Vec<arrange::Glide>,
    /// ⌘L was pressed: the next key picks a layout.
    pub(super) layout_keys: bool,
    /// The ⌘K command palette, when open.
    pub(super) palette: Option<palette::Palette>,
    /// A node's ⋯ menu, when open.
    pub(super) node_menu: Option<nodemenu::NodeMenu>,
    /// A card being typed into.
    pub(super) card_edit: Option<cardedit::CardEdit>,
    /// A project's or workspace's sidebar menu, when open.
    pub(super) side_menu: Option<sidemenu::SideMenu>,
    /// A list to choose from (Add widget…, Start agent…), when open.
    pub(super) chooser: Option<choose::Chooser>,
    /// An archived card's ×, armed: a second click deletes it for good.
    pub(super) archived_confirm: crate::ui::confirm::Confirm<battleground_state::CardRef>,
    /// A project or workspace being renamed in its sidebar row.
    pub(super) side_rename: Option<sidemenu::SideRename>,
    /// A card made to be typed into, until it is on the canvas.
    pub(super) card_edit_pending: Option<(battleground_state::CardRef, cardedit::Editing)>,
    pub(super) show_sidebar: bool,
    /// The sidebar rows' order, as dragged (`bg-view` `sidebar_order`).
    pub(super) side_order: sideorder::SideOrder,
    /// What is folded in the sidebar (`bg-view` `sidebar_fold`).
    pub(super) side_fold: sidefold::SideFold,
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
    pub(super) scene_clip: (Option<ClipboardItem>, Vec<String>),
    pub(super) show_minimap: bool,
    /// Where the minimap was drawn last frame (for clicks on it).
    pub(super) minimap_xf: Option<panels::MinimapXf>,
    pub frame_stats: FrameStats,
    /// Sources and their nodes.
    pub(super) fleet: fleet::Fleet,
    /// The project on screen (`None`: the Inbox), and when it was picked.
    pub(super) project: Option<RegionKey>,
    pub(super) project_set_at: Instant,
    /// Every project, in sidebar order: (key, name).
    pub(super) projects: Vec<(RegionKey, String)>,
    /// Each canvas's last camera, by `projects::camera_key`.
    pub(super) cameras: HashMap<String, Camera>,
    /// The node last focused on each canvas (by `camera_key`), for ⌘1–⌘9.
    pub(super) canvas_focus: HashMap<String, usize>,
    /// "+ New project" was clicked: the name being typed.
    pub(super) naming_project: Option<String>,
    /// Terminals made here for a project, until their entry says where they are.
    pub(super) pending_project: HashMap<Addr, Option<RegionKey>>,
    /// `bg.project` labels written and not heard back yet (or failed), by
    /// terminal: not written again until the wanted label changes.
    pub(super) project_labels: HashMap<Addr, String>,
    /// Desk sources' decision cards (`desk.rs`).
    pub(super) desk: desk::Desk,
    /// Deploys sources' target cards and deployment nodes (`deploys.rs`).
    pub(super) deploys: deploys::Deploys,
    /// Their action buttons' state: armed, busy, the last replies (`deploys_act.rs`).
    pub(super) deploy_acts: deploys_act::DeployActs,
    /// The window split in two (`splits.rs`): the other split's fields.
    pub(super) split: Option<splits::Split>,
    /// Where the view's own split starts in the window, in pixels.
    pub(super) pane_origin: Point<f32>,
    /// The other split is being drawn: no keyboard focus, no overlays.
    pub(super) pane_inactive: bool,
    /// The whole window's size at the last render, in pixels.
    pub(super) window_px: (f32, f32),
    /// The headless tests' documents (`harness.rs`), read in place of a
    /// `State`'s (which needs a core).
    #[cfg(test)]
    pub(super) fixed_canvas: Option<battleground_state::Canvas>,
    /// The headless tests' writes not sent (no `State`), for them to
    /// assert on.
    #[cfg(test)]
    pub(super) unsent: Vec<writes::Unsent>,
    /// The headless tests' terminals attached offline (`attach_offline`):
    /// nothing in `links` stands behind them, so what asks whether a
    /// terminal is attached also looks here (`is_attached`).
    #[cfg(test)]
    pub(super) offline: HashSet<Addr>,
    /// Where a scripted scene is.
    #[cfg(feature = "screenshot")]
    pub(super) fix_step: usize,
    #[cfg(feature = "screenshot")]
    pub(super) nudged: Option<f32>,
}

/// Rough frame timing: intervals between renders, and time spent building the element tree.
#[derive(Default)]
pub struct FrameStats {
    pub(super) last: Option<std::time::Instant>,
    pub intervals_ms: Vec<f32>,
    pub render_ms: Vec<f32>,
    /// Terminal paint time (shaping + quads) of the previous frame, summed across terminals.
    pub paint_ms: Vec<f32>,
    pub(super) paint_acc: std::rc::Rc<std::cell::Cell<f32>>,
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

/// Where in a node a world point falls.
#[derive(PartialEq)]
pub(super) enum Zone {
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
    pub(super) fn bare(cx: &mut Context<Self>) -> Self {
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
    pub(super) fn terminal_node_size(&self, cols: u16, rows: u16) -> Size<f32> {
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

    pub(super) fn session_of(&self, node_index: usize) -> Option<usize> {
        match self.nodes[node_index].kind {
            NodeKind::Terminal { session } => Some(session),
            _ => None,
        }
    }

    pub(super) fn node_index(&self, id: usize) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == id)
    }

    pub(super) fn focused_terminal(&self) -> Option<usize> {
        self.node_index(self.focused_node?).and_then(|i| self.session_of(i))
    }

    /// The terminal keys and text go to: the focused one, only while it can
    /// be seen in the split with the keyboard (`hosts::takes_keys`).
    pub(super) fn typing_terminal(&self) -> Option<usize> {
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
    pub(super) fn set_focused_node(&mut self, id: Option<usize>) {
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

    pub(super) fn node_at(&self, world: Point<f32>) -> Option<usize> {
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

    pub(super) fn zone(&self, index: usize, world: Point<f32>) -> Zone {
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
    pub(super) fn grid_local(&self, index: usize, world: Point<f32>) -> (f32, f32) {
        let n = &self.nodes[index];
        let pad = terminal::padding() * self.text_scale(index);
        (world.x - n.pos.x - pad, world.y - n.pos.y - HEADER_H - pad)
    }
}

impl Focusable for CanvasView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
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
    pub(super) fn follow_pins(&mut self) {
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
    pub(super) fn parent_links(&self) -> Vec<(Point<f32>, Point<f32>, Hsla)> {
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

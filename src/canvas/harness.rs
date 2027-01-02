//! The headless harness: the real [`CanvasView`] in gpui's test platform,
//! with no core, no network and no window server.
//!
//! A test describes a canvas ([`Scene`]: projects, workspaces, terminals,
//! sources), opens it in a test window ([`Harness::new`]), sends keys and
//! clicks as the platform would, and asserts on what the view holds: the
//! focus, the canvas on screen, nodes' places, what a terminal was sent.
//! `docs/testing.md` ("Writing a harness test") says how to write one.
//!
//! What stands in for the core:
//!
//! - **The documents** are a fixed [`battleground_state::Canvas`] built
//!   from the scene, read by the same `sync_canvas` a `State`'s read goes
//!   through (`fixed_canvas` in `sync_from_state`). [`Harness::documents`]
//!   changes them, as another computer's write would.
//! - **Terminals** are offline (`TerminalSession::offline`, made in one
//!   place: [`offline_session`]): no program behind them. What they draw
//!   is what a test feeds them; what they would send their program is
//!   kept ([`Harness::sent`]). The records (`bg.name`, `bg.role`) are made
//!   from the scene.
//! - **Sources** are `battleground_source::StaticSource`s, started as a
//!   configured source is.
//!
//! What it doesn't do: send document writes. With no `State`, a write the
//! user makes (a move, a resize, a project) is refused with "still
//! reading". [`Harness::unsaved`] and [`Harness::move_target`] tell what
//! `save_layout` would write (through the same `layout_write`), and
//! [`Harness::new_workspaces`] the workspaces it would make (`unsent`, a
//! list only the tests keep, [`Harness::take_unsent`]); card writes are kept
//! there too, and [`Harness::confirm_cards`] applies them to the scene's cards
//! document as the core would. Other writes are not recorded yet.

use std::sync::Arc;

use battleground_hcclient::{Addr, Machine, TerminalInfo};
use battleground_source::{Source, StaticSource};
use battleground_state::attention::{Facts, World, attention};
use battleground_state::canvas::CardView;
use battleground_state::canvas::{Layout, NodeView, NodeWhat, RegionView};
use battleground_state::ops::{Cur, Edit, card_set};
use battleground_state::{Access, Canvas, CardChange, CardRef, Change, LayoutChange, NodeRef, RegionKey, doc::Rect, labels, resume};
use gpui::{Context, Entity, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};

use super::{CanvasView, HEADER_H, NodeKind};
use crate::terminal::TerminalSession;

/// The core id the scene's documents are on.
const CORE: &str = "c0ffee00c0ffee00c0ffee00c0ffee00";

/// The test window's size, in pixels (the screenshot scenes' size).
pub const WINDOW: (f32, f32) = (1200., 800.);

/// A canvas to open: what the documents and the terminal records say.
#[derive(Default)]
pub struct Scene {
    regions: Vec<RegionSpec>,
    terminals: Vec<Term>,
    sources: Vec<Arc<StaticSource>>,
    show: Option<String>,
    view: Option<serde_json::Value>,
    cards: Vec<Card>,
    entries: Vec<Entry>,
}

/// A project (no rect) or a workspace (a rect, and the project it is in).
struct RegionSpec {
    name: String,
    rect: Option<(f64, f64, f64, f64)>,
    project: Option<String>,
}

impl Scene {
    pub fn new() -> Self {
        Self::default()
    }

    /// A project (a canvas of its own, a row in the sidebar).
    pub fn project(mut self, name: &str) -> Self {
        self.regions.push(RegionSpec { name: name.into(), rect: None, project: None });
        self
    }

    /// A workspace (a box) at `x, y` sized `w × h`, in `project` (`None`:
    /// the Inbox).
    pub fn workspace(mut self, name: &str, (x, y, w, h): (f64, f64, f64, f64), project: Option<&str>) -> Self {
        self.regions.push(RegionSpec { name: name.into(), rect: Some((x, y, w, h)), project: project.map(String::from) });
        self
    }

    pub fn terminal(mut self, t: Term) -> Self {
        self.terminals.push(t);
        self
    }

    /// A source, connected, serving its model. The test keeps its own `Arc`
    /// to change the model later (`StaticSource::apply`).
    pub fn source(mut self, s: Arc<StaticSource>) -> Self {
        self.sources.push(s);
        self
    }

    /// A card (a note, a todo or a blocked card): free on the canvas, or
    /// pinned to a terminal. Its number is its place in the scene, from 1.
    pub fn card(mut self, c: Card) -> Self {
        self.cards.push(c);
        self
    }

    /// A source's entry in the documents (a widget, a thing placed on its own).
    pub fn entry(mut self, e: Entry) -> Self {
        self.entries.push(e);
        self
    }

    /// Open on this project's canvas (else the Inbox).
    pub fn show(mut self, project: &str) -> Self {
        self.show = Some(project.into());
        self
    }

    /// What `bg-view` holds at the start (the folds, the order, the project,
    /// the split: as an earlier start wrote them, `Harness::written_view`).
    pub fn view(mut self, view: serde_json::Value) -> Self {
        self.view = Some(view);
        self
    }

    /// The documents, as `State::canvas` would read them.
    pub fn canvas(&self) -> Canvas {
        let key = |name: &str| RegionKey::new(Machine::Local, format!("r-{name}"));
        let home = RegionKey::home(Machine::Local);
        let mut regions = vec![region(home.clone(), "home", Rect::HOME, true, Default::default())];
        for RegionSpec { name, rect, project } in &self.regions {
            let (rect, meta) = match (rect, project) {
                (None, _) => (Rect::HOME, battleground_state::canvas::project_meta()),
                (Some((x, y, w, h)), p) => {
                    let meta = p.iter().map(|p| (battleground_state::canvas::META_PROJECT.to_string(), format!("r-{p}"))).collect();
                    (Rect { x: *x, y: *y, w: *w, h: *h }, meta)
                }
            };
            regions.push(region(key(name), name, rect, false, meta));
        }
        for t in &self.terminals {
            let k = t.region.as_deref().map(key).unwrap_or_else(|| home.clone());
            let Some(r) = regions.iter_mut().find(|r| r.key == k) else { panic!("terminal {:?} is in {k:?}, which the scene doesn't have", t.name) };
            r.nodes.push(NodeView {
                r: NodeRef::terminal(CORE, t.id()),
                region: Some(k.clone()),
                pos: t.pos,
                layout: Layout { cols: t.grid.map(|g| g.0), rows: t.grid.map(|g| g.1), min: t.min.then_some(true), ..Default::default() },
                label: None,
                placed: 1,
                what: NodeWhat::Terminal(t.addr()),
            });
        }
        let mut pinned = Vec::new();
        for (n, c) in self.cards.iter().enumerate().filter(|(_, c)| c.pin.is_none()) {
            let Some(r) = regions.iter_mut().find(|r| r.key == home) else { panic!("no home") };
            r.nodes.push(c.node(n as u64 + 1, home.clone()));
        }
        for cv in card_views(&self.cards_doc()).into_iter().filter(|c| c.pinned_to.is_some()) {
            pinned.push(cv);
        }
        for e in &self.entries {
            let k = e.region();
            let Some(r) = regions.iter_mut().find(|r| r.key == k) else { panic!("{:?} is on {:?}, which the scene doesn't have", e.path, e.project) };
            r.nodes.push(e.node());
        }
        Canvas { regions, unplaced: Vec::new(), pinned }
    }

    /// The `bg-cards` document: card `k` of the scene is number `k + 1`.
    fn cards_doc(&self) -> serde_json::Value {
        let cards: serde_json::Map<String, serde_json::Value> = self.cards.iter().enumerate().map(|(k, c)| ((k + 1).to_string(), c.json(&self.terminals))).collect();
        serde_json::json!({ "bg": "cards", "v": 1, "next": self.cards.len() + 1, "cards": cards })
    }

    /// The terminals' records, as herdr-core would list them.
    fn records(&self) -> Vec<TerminalInfo> {
        self.terminals.iter().enumerate().map(|(k, t)| t.record(k, &self.terminals)).collect()
    }
}

/// The cards a `bg-cards` document holds, as `State::cards` reads them.
fn card_views(doc: &serde_json::Value) -> Vec<CardView> {
    let mut cards = battleground_state::doc::cards(doc);
    cards.sort_by_key(|c| c.n);
    cards.into_iter().map(|data| CardView { card: CardRef { machine: Machine::Local, n: data.n }, pinned_to: data.pin.as_ref().map(|p| Addr::local(p.t.clone())), data }).collect()
}

fn region(key: RegionKey, name: &str, rect: Rect, home: bool, meta: std::collections::BTreeMap<String, String>) -> RegionView {
    RegionView { key, home, name: name.into(), color: None, rect, meta, access: Access::Write, ms: 0, created_by: None, nodes: Vec::new() }
}

/// A terminal in a [`Scene`], named (`bg.name`): tests find it by name.
#[derive(Clone, Debug)]
pub struct Term {
    name: String,
    pos: Option<(f64, f64)>,
    grid: Option<(u16, u16)>,
    region: Option<String>,
    role: Option<String>,
    parent: Option<String>,
    fg: Option<Fg>,
    min: bool,
    /// The folder its shell is in (`None`: `/`).
    cwd: Option<String>,
    /// What its program said, as labels naming its pid.
    reports: Vec<Report>,
}

/// What a terminal's program (or its hooks) said: a label that names the
/// program's pid, so it is made with the record.
#[derive(Clone, Debug)]
enum Report {
    /// `bg.hook`: its hooks' last report.
    Hook { state: battleground_harness::State, kind: Option<String>, msg: Option<String>, ms: u64 },
    /// `bg.decl`: `bgr need-user`.
    NeedUser { why: String, ms: u64 },
    /// `bg.restore`: the command an earlier program left to be resumed.
    Restore(Vec<String>),
}

/// What a terminal's foreground is.
#[derive(Clone, Debug)]
enum Fg {
    Prompt,
    Running(String),
}

/// A terminal named `name`: placed automatically in the Inbox, at the
/// default grid, until told otherwise.
pub fn term(name: &str) -> Term {
    Term { name: name.into(), pos: None, grid: None, region: None, role: None, parent: None, fg: None, min: false, cwd: None, reports: Vec::new() }
}

impl Term {
    /// Its place on the canvas, in world units.
    pub fn at(mut self, x: f64, y: f64) -> Self {
        self.pos = Some((x, y));
        self
    }

    pub fn grid(mut self, cols: u16, rows: u16) -> Self {
        self.grid = Some((cols, rows));
        self
    }

    /// In this project or workspace (by name).
    pub fn inside(mut self, region: &str) -> Self {
        self.region = Some(region.into());
        self
    }

    /// `bg.role`: `orchestrator`, `worker`, ...
    pub fn role(mut self, role: &str) -> Self {
        self.role = Some(role.into());
        self
    }

    /// Started by the terminal named `parent` (an orchestrator's worker).
    pub fn child_of(mut self, parent: &str) -> Self {
        self.parent = Some(parent.into());
        self
    }

    pub fn minimized(mut self) -> Self {
        self.min = true;
        self
    }

    /// Its foreground program is its shell, at the prompt (closing it asks
    /// nothing). Without this or [`Self::running`] the record has no
    /// foreground, and closing it asks.
    pub fn at_prompt(mut self) -> Self {
        self.fg = Some(Fg::Prompt);
        self
    }

    /// A program (not its shell) running in the foreground.
    pub fn running(mut self, program: &str) -> Self {
        self.fg = Some(Fg::Running(program.into()));
        self
    }

    /// The folder its shell is in now (its record's, and its foreground's).
    pub fn cwd(mut self, dir: &str) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    /// Its agent's hooks reported `state` at `ms` (ms since the epoch),
    /// with a kind (`permission`, `question`, `error`) and a message:
    /// `bg.hook`, for the program running in it now.
    pub fn hook(mut self, state: battleground_harness::State, kind: Option<&str>, msg: Option<&str>, ms: u64) -> Self {
        self.reports.push(Report::Hook { state, kind: kind.map(String::from), msg: msg.map(String::from), ms });
        self
    }

    /// Its agent ran `bgr need-user <why>` at `ms` (`bg.decl`).
    pub fn needs_user(mut self, why: &str, ms: u64) -> Self {
        self.reports.push(Report::NeedUser { why: why.into(), ms });
        self
    }

    /// An earlier program in it left `argv` to be resumed (`bg.restore`):
    /// with [`Self::at_prompt`] (its shell is back), a resume is offered.
    pub fn resume_offered(mut self, argv: &[&str]) -> Self {
        self.reports.push(Report::Restore(argv.iter().map(|s| s.to_string()).collect()));
        self
    }

    /// Its herdr-core id: from its name, so a test's failure names it.
    fn id(&self) -> String {
        format!("t-{}", self.name)
    }

    fn addr(&self) -> Addr {
        Addr::local(self.id())
    }

    fn record(&self, k: usize, all: &[Term]) -> TerminalInfo {
        let mut labels = std::collections::BTreeMap::from([("bg".to_string(), "1".to_string()), ("bg.name".to_string(), self.name.clone())]);
        if let Some(r) = &self.role {
            labels.insert("bg.role".into(), r.clone());
        }
        let parent = self.parent.as_ref().map(|p| all.iter().find(|t| &t.name == p).unwrap_or_else(|| panic!("no terminal {p:?} in the scene")).id());
        let (cols, rows) = self.grid.unwrap_or(super::hosts::DEFAULT_GRID);
        let argv = vec!["/bin/zsh".to_string()];
        // A program runs in it (its pid) when it has a foreground or said something.
        let pid = (self.fg.is_some() || !self.reports.is_empty()).then_some(1000 + k as u64);
        let cwd = self.cwd.clone().unwrap_or_else(|| "/".into());
        let foreground = self.fg.as_ref().map(|f| match f {
            Fg::Prompt => battleground_hcclient::Foreground { pid: 1000 + k as u64, name: "zsh".into(), argv: argv.clone(), cwd: cwd.clone() },
            Fg::Running(p) => battleground_hcclient::Foreground { pid: 2000 + k as u64, name: p.clone(), argv: vec![p.clone()], cwd: cwd.clone() },
        });
        for r in &self.reports {
            let (key, value) = match r {
                Report::Hook { state, kind, msg, ms } => {
                    let status = battleground_harness::Status { state: *state, kind: kind.clone(), message: msg.clone() };
                    (labels::HOOK, labels::Hook { status, ms: *ms, pid }.to_label())
                }
                Report::NeedUser { why, ms } => (labels::DECL, need_user_label(why, *ms, pid)),
                Report::Restore(argv) => (labels::RESTORE, labels::Restore { argv: argv.clone(), cwd: None, pid: None }.to_label()),
            };
            labels.insert(key.into(), value);
        }
        TerminalInfo {
            addr: self.addr(),
            name: None,
            labels,
            argv,
            cwd,
            state: "live".into(),
            cols,
            rows,
            pid,
            title: String::new(),
            status: None,
            status_ms: None,
            foreground,
            exit_code: None,
            signal: None,
            reason: None,
            keep: false,
            created_ms: k as u64 + 1,
            finished_ms: None,
            parent,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: serde_json::Value::Null,
        }
    }
}

/// A card in a [`Scene`]: a note (yellow), a todo (blue) or a blocked card
/// (red), free or pinned to a terminal.
#[derive(Clone, Debug)]
pub struct Card {
    text: String,
    color: String,
    pos: Option<(f64, f64)>,
    pin: Option<(String, f64, f64)>,
}

/// A note card with this text.
pub fn card(text: &str) -> Card {
    Card { text: text.into(), color: "yellow".into(), pos: None, pin: None }
}

/// A todo card: `[ ] item` and `[x] item` lines.
pub fn todo(text: &str) -> Card {
    Card { color: "blue".into(), ..card(text) }
}

/// A blocked card, pinned to a terminal with `pinned_to`.
pub fn blocked(text: &str) -> Card {
    Card { color: "red".into(), ..card(text) }
}

impl Card {
    /// Its place on the canvas, in world units.
    pub fn at(mut self, x: f64, y: f64) -> Self {
        self.pos = Some((x, y));
        self
    }

    /// Pinned to the named terminal, at this offset from its corner.
    pub fn pinned_to(mut self, terminal: &str, dx: f64, dy: f64) -> Self {
        self.pin = Some((terminal.into(), dx, dy));
        self
    }

    /// Card number `n` as a node of the canvas, free in `region`.
    fn node(&self, n: u64, region: RegionKey) -> NodeView {
        NodeView {
            r: NodeRef::card(CORE, n),
            region: Some(region),
            pos: self.pos,
            layout: Layout::default(),
            label: None,
            placed: 1,
            what: NodeWhat::Card(CardRef { machine: Machine::Local, n }),
        }
    }

    /// Its entry in the `bg-cards` document.
    fn json(&self, terminals: &[Term]) -> serde_json::Value {
        let mut c = serde_json::json!({ "text": self.text, "color": self.color });
        if let Some((t, dx, dy)) = &self.pin {
            let t = terminals.iter().find(|x| &x.name == t).unwrap_or_else(|| panic!("no terminal {t:?} in the scene")).id();
            c["pin"] = serde_json::json!({ "t": t, "dx": dx, "dy": dy });
        }
        c
    }
}

/// A terminal with nothing behind it, for the harness's terminals: the one
/// place the harness makes one.
fn offline_session(cols: u16, rows: u16, cell_w: f32, cell_h: f32) -> TerminalSession {
    TerminalSession::offline(cols, rows, cell_w, cell_h).expect("an offline terminal")
}

impl CanvasView {
    /// The canvas view with no core: `scene`'s documents and records, its
    /// terminals offline and attached, its sources started. Nothing
    /// connects, and no thread that needs a core is started.
    pub(super) fn for_test(scene: &Scene, cx: &mut Context<Self>) -> Self {
        let mut v = Self::bare(cx);
        v.status.clear();
        for t in scene.records() {
            v.records.insert(t.addr.clone(), t);
        }
        v.card_data.insert(Machine::Local, card_views(&scene.cards_doc()));
        v.fixed_canvas = Some(scene.canvas());
        v.sync_from_state(cx);
        v.attach_offline();
        for s in &scene.sources {
            let s = s.clone();
            v.fleet.makers.push((s.name().to_string(), Arc::new(move || s.clone() as Arc<dyn Source>)));
        }
        match &scene.view {
            // As the first read of `bg-view` does: the sources not turned
            // off start, the HUD as it was left.
            Some(view) => v.apply_fleet_view(view, cx),
            None => {
                v.fleet.prefs_read = true;
                v.start_enabled_sources(cx);
            }
        }
        if let Some(p) = &scene.show {
            let k = v.projects.iter().position(|(_, n)| n == p).unwrap_or_else(|| panic!("no project {p:?} in the scene"));
            v.switch_to_row(k + 1, cx);
        }
        if let Some(view) = &scene.view {
            v.apply_view(view);
            v.apply_settings_view(view, cx);
            v.sync_from_state(cx);
        }
        v
    }

    /// Attach every terminal shown that isn't yet, offline, as an attach
    /// through herdr-core would (`attached`).
    fn attach_offline(&mut self) {
        let want: Vec<(Addr, usize)> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| !matches!(n.kind, NodeKind::Terminal { .. }))
            .filter_map(|(i, n)| Some((n.addr.clone()?, i)))
            .filter(|(a, _)| self.records.get(a).is_some_and(|t| t.is_live()))
            .collect();
        for (a, ni) in want {
            let (cols, rows) = self.wanted_grid(&a);
            let (cw, ch) = self.cell_of(ni);
            self.show_session(&a, ni, offline_session(cols, rows, cw, ch), (cols, rows));
            self.offline.insert(a);
        }
        self.try_focus_new();
    }
}

/// The canvas view in a test window, and the test's handle on it.
pub struct Harness<'a> {
    pub view: Entity<CanvasView>,
    pub cx: &'a mut VisualTestContext,
    /// The `bg-cards` document, as the scene made it and the writes
    /// [`Self::confirm_cards`] applied since.
    cards: serde_json::Value,
}

impl<'a> Harness<'a> {
    /// Open `scene` in a test window of [`WINDOW`]'s size, with the
    /// keyboard on the canvas, drawn once.
    pub fn new(cx: &'a mut TestAppContext, scene: Scene) -> Self {
        let window = cx.open_window(size(px(WINDOW.0), px(WINDOW.1)), |window, cx| {
            let v = CanvasView::for_test(&scene, cx);
            window.focus(&v.focus, cx);
            v
        });
        let view = window.root(cx).expect("the window's view");
        let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
        let mut h = Harness { view, cx, cards: scene.cards_doc() };
        h.draw();
        h
    }

    /// Run what is queued, and draw a frame (`render` runs; layout that
    /// depends on the window, such as the viewport, is then known).
    pub fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        self.cx.run_until_parked();
    }

    /// Keys as the platform sends them, space-separated:
    /// `"alt-l"`, `"cmd-k down enter"`. Then what they queued runs.
    pub fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.draw();
    }

    /// Text typed, as the platform delivers it (key, then text input).
    pub fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.draw();
    }

    /// Frame everything on the canvas on screen (as ⌘L F does), landed.
    pub fn fit_all(&mut self) {
        self.update(|v, _| v.fly_to_fit_all());
        self.land();
    }

    /// A left click at a world point of the canvas on screen. It must be
    /// on the canvas part of the window (not under the sidebar or the
    /// status bar): [`Self::fit_all`] first if it may not be.
    pub fn click_world(&mut self, x: f32, y: f32, modifiers: Modifiers) {
        let p = self.on_screen(x, y);
        self.cx.simulate_click(p, modifiers);
        self.draw();
    }

    /// A left-button drag through world points of the canvas on screen:
    /// down at the first, a move to each of the others, up at the last, as
    /// the platform sends them. Each must be on the canvas part of the
    /// window, as for [`Self::click_world`]. From the empty canvas it is
    /// the wand (with `Modifiers::alt()`, a lasso); from a header, a move.
    pub fn drag_world(&mut self, path: &[(f32, f32)], modifiers: Modifiers) {
        let Some(&(x, y)) = path.last() else { return };
        self.press_world(path, modifiers);
        self.release_world(x, y, modifiers);
    }

    /// The first half of [`Self::drag_world`]: the left button down at the
    /// first world point and moved to each of the others, still held (so a
    /// test can do something midway). [`Self::release_world`] lets it go.
    pub fn press_world(&mut self, path: &[(f32, f32)], modifiers: Modifiers) {
        let points: Vec<_> = path.iter().map(|&(x, y)| self.on_screen(x, y)).collect();
        let Some(&first) = points.first() else { return };
        self.cx.simulate_mouse_down(first, MouseButton::Left, modifiers);
        for &p in &points[1..] {
            self.cx.simulate_mouse_move(p, MouseButton::Left, modifiers);
        }
        self.draw();
    }

    /// The left button let go at a world point (the end of [`Self::press_world`]).
    pub fn release_world(&mut self, x: f32, y: f32, modifiers: Modifiers) {
        let p = self.on_screen(x, y);
        self.cx.simulate_mouse_up(p, MouseButton::Left, modifiers);
        self.draw();
    }

    /// Where a world point of the canvas on screen is in the window. It
    /// must be on the canvas part (not under the sidebar or the status bar).
    fn on_screen(&mut self, x: f32, y: f32) -> gpui::Point<gpui::Pixels> {
        let (p, free) = self.read(|v| {
            let s = v.camera.world_to_screen(point(x, y));
            let (w, h) = v.last_viewport;
            let free = s.x >= v.sidebar_width() && s.x < w && s.y >= 0. && s.y < h - super::STATUS_H;
            (point(px(s.x + v.pane_origin.x), px(s.y + v.pane_origin.y)), free)
        });
        assert!(free, "the world point ({x}, {y}) is not on the canvas on screen (at {p:?}): fit_all() first?");
        p
    }

    /// A left click in the middle of the named terminal's body.
    pub fn click(&mut self, name: &str) {
        self.click_with(name, Modifiers::default());
    }

    /// The same, with modifiers held.
    pub fn click_with(&mut self, name: &str, modifiers: Modifiers) {
        let (x, y, w, h) = self.rect(name);
        self.click_world(x + w / 2., y + HEADER_H + (h - HEADER_H) / 2., modifiers);
    }

    /// A click on the named terminal's header, left of its buttons
    /// (`Modifiers::shift()` picks it).
    pub fn click_header(&mut self, name: &str, modifiers: Modifiers) {
        let (x, y, w, _) = self.rect(name);
        self.click_world(x + w * 0.3, y + HEADER_H / 2., modifiers);
    }

    pub fn read<R>(&mut self, f: impl FnOnce(&CanvasView) -> R) -> R {
        self.cx.read(|cx| f(self.view.read(cx)))
    }

    /// Change the view directly (a step no key or click reaches), then
    /// let what it queued run.
    pub fn update<R>(&mut self, f: impl FnOnce(&mut CanvasView, &mut Context<CanvasView>) -> R) -> R {
        let r = self.cx.update(|_, cx| self.view.update(cx, f));
        self.draw();
        r
    }

    /// Change the documents (as another computer's write would) and let
    /// the view read them again. New terminals are attached offline.
    pub fn documents(&mut self, f: impl FnOnce(&mut Canvas)) {
        self.update(|v, cx| {
            if let Some(c) = v.fixed_canvas.as_mut() {
                f(c);
            }
            v.sync_from_state(cx);
            v.attach_offline();
        });
    }

    /// Finish the camera's flight now (flights are timed by the wall clock).
    pub fn land(&mut self) {
        self.update(|v, _| {
            if let Some(f) = v.flight.take() {
                v.camera = f.to();
            }
        });
    }

    /// Finish the camera's flight and every glide now (an arrangement, a
    /// fit: each node is saved as it lands), as if their time were up.
    pub fn settle(&mut self) {
        self.land();
        self.update(|v, _| v.finish_glides());
    }

    /// The node index of the terminal named `name`.
    fn index(v: &CanvasView, name: &str) -> usize {
        let card = |n: &super::Node| matches!(&n.kind, NodeKind::Card { body, .. } if body.starts_with(name));
        v.nodes
            .iter()
            .position(|n| v.term_name(n).as_deref() == Some(name))
            .or_else(|| v.nodes.iter().position(card))
            .unwrap_or_else(|| panic!("no terminal or card named {name:?} on the canvas"))
    }

    /// The node id of the terminal named `name`.
    pub fn id(&mut self, name: &str) -> usize {
        self.read(|v| v.nodes[Self::index(v, name)].id)
    }

    /// The name of the node with the keyboard focus (a terminal's
    /// `bg.name`, else its title).
    pub fn focused(&mut self) -> Option<String> {
        self.read(|v| {
            let n = &v.nodes[v.node_index(v.focused_node?)?];
            Some(v.term_name(n).unwrap_or_else(|| n.title.clone()))
        })
    }

    /// The canvas on screen: a project's name, or `Inbox`.
    pub fn canvas_name(&mut self) -> String {
        self.read(|v| v.project_name(v.project.as_ref()))
    }

    /// The named terminals on the canvas on screen, back to front.
    pub fn shown(&mut self) -> Vec<String> {
        self.read(|v| v.nodes.iter().filter(|n| v.shown(n)).filter_map(|n| v.term_name(n)).collect())
    }

    /// The source nodes on the canvas on screen, as `source:path`, back to front.
    pub fn source_nodes(&mut self) -> Vec<String> {
        self.read(|v| {
            v.nodes
                .iter()
                .filter(|n| v.shown(n))
                .filter_map(|n| match &n.kind {
                    NodeKind::Source { node } => Some(format!("{}:{}", node.source, node.path)),
                    _ => None,
                })
                .collect()
        })
    }

    /// The named terminals picked (⇧-click, the wand, a lasso).
    pub fn selected(&mut self) -> Vec<String> {
        self.read(|v| v.selected.iter().filter_map(|&id| v.node_index(id)).filter_map(|i| v.term_name(&v.nodes[i])).collect())
    }

    /// The terminal filling the window, if one does.
    pub fn maximized(&mut self) -> Option<String> {
        self.read(|v| {
            let i = v.node_index(v.maximized.as_ref()?.node)?;
            v.term_name(&v.nodes[i])
        })
    }

    /// The named terminal's place and size on the canvas (x, y, w, h), in
    /// world units, as drawn (minimized: its header).
    pub fn rect(&mut self, name: &str) -> (f32, f32, f32, f32) {
        self.read(|v| {
            let n = &v.nodes[Self::index(v, name)];
            let s = n.shown_size();
            (n.pos.x, n.pos.y, s.width, s.height)
        })
    }

    /// The status bar's line.
    pub fn status(&mut self) -> String {
        self.read(|v| v.status.clone())
    }

    /// Output from the named terminal's program (it draws it).
    pub fn feed(&mut self, name: &str, bytes: &[u8]) {
        self.update(|v, _| {
            let id = v.nodes[Self::index(v, name)].id;
            if let Some(t) = v.terminals.get_mut(id) {
                t.feed(bytes);
            }
        });
    }

    /// What the named terminal would have sent its program since the last
    /// call: keys, pastes, replies to queries.
    pub fn sent(&mut self, name: &str) -> Vec<u8> {
        self.read(|v| {
            let id = v.nodes[Self::index(v, name)].id;
            v.terminals.get(id).map(|t| t.take_sent()).unwrap_or_default()
        })
    }

    /// What `save_layout` would write for the named terminal (the same
    /// `layout_write` it asks): each field where the canvas differs from
    /// the documents, in the order it writes them. For a terminal or a free
    /// card, `pos` is a move (see [`Self::move_target`]); then `min`,
    /// `min-workers`, `lock-workers`, `font`, `grid` for a terminal, or
    /// `min`, `size`, `font` for a card. A pinned card never has `pos`: its
    /// place is `pin` (its offset from the terminal), first, then `min`,
    /// `size`, `font`.
    pub fn unsaved(&mut self, name: &str) -> Vec<&'static str> {
        self.read(|v| {
            let i = Self::index(v, name);
            let Some(key) = v.nodes[i].key.clone() else { return Vec::new() };
            let w = v.layout_write(i, &key);
            let mut out = Vec::new();
            if w.moved {
                out.push("pos");
            }
            out.extend(w.layout.iter().map(|c| match c {
                LayoutChange::Min(_) => "min",
                LayoutChange::MinWorkers(_) => "min-workers",
                LayoutChange::LockWorkers(_) => "lock-workers",
                LayoutChange::Font(_) => "font",
                LayoutChange::Size { .. } => "grid",
                _ => "other",
            }));
            out.extend(w.card.iter().flat_map(|(_, ch)| ch.iter()).map(|c| match c {
                CardChange::Min(_) => "min",
                CardChange::Size { .. } => "size",
                CardChange::Font(_) => "font",
                CardChange::PinOffset { .. } => "pin",
                _ => "other",
            }));
            out
        })
    }

    /// Where `save_layout` would move the named terminal, if it moved: the
    /// workspace under its middle (its name), else `home` (its machine's
    /// canvas), read from the documents as the real write reads them.
    pub fn move_target(&mut self, name: &str) -> Option<String> {
        self.read(|v| {
            let i = Self::index(v, name);
            let key = v.nodes[i].key.clone()?;
            if !v.layout_write(i, &key).moved {
                return None;
            }
            let (target, _, label) = v.drop_target_of(i, v.fixed_canvas.as_ref()?);
            Some(if target.is_home() { "home".into() } else { label.unwrap_or_else(|| target.id.clone()) })
        })
    }

    /// The workspaces the view would have made (and could not: no
    /// `State`), in order: each one's name and the terminals it would be
    /// made around, by name.
    pub fn new_workspaces(&mut self) -> Vec<(String, Vec<String>)> {
        self.read(|v| {
            v.unsent
                .iter()
                .filter_map(|u| match u {
                    super::writes::Unsent::Workspace { name, members, .. } => {
                        let names = members
                            .iter()
                            .filter_map(|r| v.node_by_key(&super::Key::Node(r.clone())))
                            .filter_map(|id| v.node_index(id))
                            .filter_map(|i| v.term_name(&v.nodes[i]))
                            .collect();
                        Some((name.clone(), names))
                    }
                    _ => None,
                })
                .collect()
        })
    }

    /// A card the core made (a `NewCard` write, as the documents would take
    /// it): the next number, free in its region or pinned, on the canvas.
    pub fn made_card(&mut self, c: Card) -> CardRef {
        let terminals = self.read(|v| v.records.values().filter_map(|t| t.labels.get("bg.name").map(|n| Term { name: n.clone(), ..term(n) })).collect::<Vec<_>>());
        let n = self.cards["next"].as_u64().unwrap_or(1);
        self.cards["next"] = (n + 1).into();
        self.cards["cards"][n.to_string()] = c.json(&terminals);
        let views = card_views(&self.cards);
        let key = RegionKey::home(Machine::Local);
        self.update(|v, cx| {
            if let Some(canvas) = v.fixed_canvas.as_mut() {
                match views.iter().find(|x| x.card.n == n).filter(|x| x.pinned_to.is_some()) {
                    Some(pinned) => canvas.pinned.push(pinned.clone()),
                    None => {
                        if let Some(r) = canvas.regions.iter_mut().find(|r| r.key == key) {
                            r.nodes.push(c.node(n, key.clone()));
                        }
                    }
                }
            }
            v.card_data.insert(Machine::Local, views);
            v.sync_from_state(cx);
        });
        CardRef { machine: Machine::Local, n }
    }

    /// The card writes the view made (`change_cards`), as the documents
    /// would take them: applied by the same `card_set` the core runs to the
    /// cards document, which the view then reads again. Returns what it
    /// applied, in order (a `None` change deletes the card). Other unsent
    /// writes stay.
    pub fn confirm_cards(&mut self) -> Vec<(CardRef, Option<CardChange>)> {
        let writes: Vec<(CardRef, Option<CardChange>)> = self.update(|v, _| {
            let (cards, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut v.unsent).into_iter().partition(|u| matches!(u, super::writes::Unsent::Cards(_)));
            v.unsent = rest;
            cards.into_iter().flat_map(|u| if let super::writes::Unsent::Cards(c) = u { c } else { Vec::new() }).collect()
        });
        for (c, ch) in &writes {
            match ch {
                Some(ch) => match card_set(Cur::new(1, &self.cards), c.n, ch, 1) {
                    Ok(Edit::Write(doc, ())) => self.cards = doc,
                    Ok(_) => {}
                    Err(e) => panic!("the core would refuse card {}: {e:?}", c.n),
                },
                None => {
                    if let Some(m) = self.cards["cards"].as_object_mut() {
                        m.remove(&c.n.to_string());
                    }
                }
            }
        }
        let views = card_views(&self.cards);
        self.update(|v, cx| {
            if let Some(canvas) = v.fixed_canvas.as_mut() {
                let shown = |n: u64| views.iter().any(|x| x.card.n == n && !x.data.archived);
                for r in &mut canvas.regions {
                    r.nodes.retain(|n| !matches!(&n.what, NodeWhat::Card(c) if !shown(c.n)));
                }
                canvas.pinned = views.iter().filter(|x| x.pinned_to.is_some() && !x.data.archived).cloned().collect();
            }
            v.card_data.insert(Machine::Local, views);
            v.sync_from_state(cx);
        });
        writes
    }

    /// Whether the canvas view has the window's keyboard focus.
    pub fn has_focus(&mut self) -> bool {
        let view = self.view.clone();
        self.cx.update(|window, cx| view.read(cx).focus_handle(cx).is_focused(window))
    }

    /// Every write the view made and could not send, in order (see `writes::Unsent`).
    pub fn unsent(&mut self) -> Vec<super::writes::Unsent> {
        self.read(|v| v.unsent.clone())
    }

    /// The same but the `bg-view` fields (they are kept for [`Self::written_view`]),
    /// and forgotten: what is sent after this call is what the next step wrote.
    pub fn take_unsent(&mut self) -> Vec<super::writes::Unsent> {
        self.update(|v, _| {
            let (views, rest) = std::mem::take(&mut v.unsent).into_iter().partition(|u| matches!(u, super::writes::Unsent::View { .. }));
            v.unsent = views;
            rest
        })
    }

    /// The `bg-view` fields written so far (the last write of each), as a
    /// document a next start reads: `Scene::view`.
    pub fn written_view(&mut self) -> serde_json::Value {
        self.read(|v| {
            let mut doc = serde_json::Map::new();
            for u in &v.unsent {
                if let super::writes::Unsent::View { key, value } = u {
                    doc.insert((*key).to_string(), value.clone());
                }
            }
            serde_json::Value::Object(doc)
        })
    }

    /// The documents after a project is made (as the core's answer to
    /// `create_project`, or another computer's write): it is in the list,
    /// on no canvas yet.
    pub fn add_project(&mut self, name: &str) {
        self.documents(|c| c.regions.push(region(RegionKey::new(Machine::Local, format!("r-{name}")), name, Rect::HOME, false, battleground_state::canvas::project_meta())));
    }

    /// A left click at a point of the window (pixels), where the sidebar
    /// and the panes are, not a world point.
    pub fn click_window(&mut self, x: f32, y: f32) {
        self.cx.simulate_click(point(px(x), px(y)), Modifiers::default());
        self.draw();
    }

    /// A left-button drag between two window points, as the platform sends
    /// it: down, eight moves, up.
    pub fn drag_window(&mut self, from: (f32, f32), to: (f32, f32)) {
        let at = |t: f32| point(px(from.0 + (to.0 - from.0) * t), px(from.1 + (to.1 - from.1) * t));
        self.cx.simulate_mouse_down(at(0.), MouseButton::Left, Modifiers::default());
        for i in 1..=8 {
            self.cx.simulate_mouse_move(at(i as f32 / 8.), MouseButton::Left, Modifiers::default());
        }
        self.cx.simulate_mouse_up(at(1.), MouseButton::Left, Modifiers::default());
        self.draw();
    }

    /// The documents after a workspace is made (the core's answer to a
    /// write in `unsent`): a box at `rect` (x, y, w, h), in `project`
    /// (`None`: the Inbox).
    pub fn add_workspace(&mut self, name: &str, (x, y, w, h): (f64, f64, f64, f64), project: Option<&str>) {
        self.documents(|c| {
            let meta = project.iter().map(|p| (battleground_state::canvas::META_PROJECT.to_string(), format!("r-{p}"))).collect();
            c.regions.push(region(region_key(name), name, Rect { x, y, w, h }, false, meta));
        });
    }

    /// The documents after a project or workspace is renamed.
    pub fn rename_region(&mut self, name: &str, to: &str) {
        self.documents(|c| {
            if let Some(r) = c.regions.iter_mut().find(|r| r.key == region_key(name)) {
                r.name = to.into();
            }
        });
    }

    /// The documents after a project or workspace is deleted: what was in
    /// it is on the Inbox's canvas.
    pub fn remove_region(&mut self, name: &str) {
        self.documents(|c| {
            let Some(at) = c.regions.iter().position(|r| r.key == region_key(name)) else { return };
            let gone = c.regions.remove(at);
            if let Some(home) = c.regions.iter_mut().find(|r| r.home) {
                home.nodes.extend(gone.nodes.into_iter().map(|n| NodeView { region: Some(home.key.clone()), ..n }));
            }
        });
    }

    /// The documents after a terminal is moved into a project or workspace
    /// (by name; `None`: out to the Inbox), where it is.
    pub fn move_terminal(&mut self, terminal: &str, into: Option<&str>) {
        let r = NodeRef::terminal(CORE, format!("t-{terminal}"));
        self.documents(|c| {
            let mut moved = None;
            for g in c.regions.iter_mut() {
                if let Some(at) = g.nodes.iter().position(|n| n.r == r) {
                    moved = Some(g.nodes.remove(at));
                }
            }
            let to = into.map(region_key).unwrap_or_else(|| RegionKey::home(Machine::Local));
            if let (Some(n), Some(g)) = (moved, c.regions.iter_mut().find(|g| g.key == to)) {
                g.nodes.push(NodeView { region: Some(to), ..n });
            }
        });
    }
}

/// The node reference of the terminal a [`Scene`] makes with this name (what a write names it by).
pub fn node_ref(terminal: &str) -> NodeRef {
    NodeRef::terminal(CORE, format!("t-{terminal}"))
}

/// The key of the project or workspace a [`Scene`] makes with this name.
pub fn region_key(name: &str) -> RegionKey {
    RegionKey::new(Machine::Local, format!("r-{name}"))
}

/// `bg.decl` as `bgr need-user <why>` writes it (`State::declare`), for the
/// program with this pid, at `ms`.
fn need_user_label(why: &str, ms: u64, pid: Option<u64>) -> String {
    labels::Decl { want: "user".into(), msg: why.into(), ms, until_ms: None, pid, turn: 0 }.to_label()
}

/// The attention, resume offers and the rest a `State` tells the view
/// (`Change`), made here from the terminals' records as the state makes
/// them: the same pure functions (`attention::attention` over each record's
/// `Facts`, `resume::offered`).
impl Harness<'_> {
    /// What the state would say now (`now`: ms since the epoch) about every
    /// terminal's attention and resume offer, handed to the view's own
    /// `on_changes` as the state's events are. Call it again after a label
    /// changes (`set_label`, `need_user`).
    pub fn attend(&mut self, now: u64) {
        self.update(|v, cx| {
            let grace_ms = battleground_state::Options::default().grace.as_millis() as u64;
            let mut world = World { grace_ms, ..World::default() };
            for t in v.records.values() {
                world.insert(Facts::of(t));
            }
            let mut batch = Vec::new();
            for t in v.records.values() {
                batch.push(Change::Attention { terminal: t.addr.clone(), attention: attention(&world, &t.addr, now) });
                batch.push(match resume::offered(t, None) {
                    Some(_) => Change::ResumeOffered { terminal: t.addr.clone() },
                    None => Change::ResumeWithdrawn { terminal: t.addr.clone() },
                });
            }
            v.on_changes(batch, cx);
        });
    }

    /// Events from the state, as it sends them (mail arrived, a resume done).
    pub fn changes(&mut self, batch: Vec<Change>) {
        self.update(|v, cx| v.on_changes(batch, cx));
    }

    /// A label on the named terminal's record changed (written by its
    /// hooks, `bgr`, or the app's own write once the core took it); empty
    /// clears it. `attend` then tells the view what follows.
    pub fn set_label(&mut self, name: &str, key: &str, value: &str) {
        let a = Addr::local(term(name).id());
        self.update(|v, _| {
            let t = v.records.get_mut(&a).unwrap_or_else(|| panic!("no terminal {name:?}"));
            match value {
                "" => t.labels.remove(key),
                _ => t.labels.insert(key.into(), value.into()),
            };
        });
    }

    /// The named terminal's agent ran `bgr need-user <why>` at `ms`.
    pub fn need_user(&mut self, name: &str, why: &str, ms: u64) {
        let a = Addr::local(term(name).id());
        let pid = self.read(|v| v.records.get(&a).and_then(|t| t.pid));
        self.set_label(name, labels::DECL, &need_user_label(why, ms, pid));
    }

    /// herdr-core's reply to the last terminal the view asked for (a
    /// `Create` in `unsent`, which it returns): a shell named `name`, at
    /// its prompt, in `dir`, handed to the view's own `created`. The view
    /// then writes its place (kept in `place_later`: `answer_place`). Which
    /// reaches the view first after that is a race in the app: the state
    /// listing the new terminal with no entry yet (`listed`), or its entry
    /// (`answer_place`).
    pub fn answer_create(&mut self, name: &str, dir: &str) -> super::writes::Unsent {
        let create = self.update(|v, _| {
            let k = v.unsent.iter().rposition(|u| matches!(u, super::writes::Unsent::Create { .. })).expect("the view asked for no terminal");
            v.unsent.remove(k)
        });
        let super::writes::Unsent::Create { pos, project, from, .. } = create.clone() else { unreachable!("a Create") };
        let t = term(name).at_prompt().cwd(dir);
        self.update(|v, cx| {
            let record = t.record(v.records.len(), &[]);
            v.created(record, pos, project, from, cx);
            v.sync_from_state(cx);
        });
        create
    }

    /// The state lists the named new terminal before its entry is written:
    /// unplaced (`State::canvas`), and attached offline as an attach
    /// through herdr-core would.
    pub fn listed(&mut self, name: &str) {
        let (r, a) = (node_ref(name), term(name).addr());
        self.update(|v, cx| {
            if let Some(c) = v.fixed_canvas.as_mut() {
                c.unplaced.push(NodeView { r, region: None, pos: None, layout: Layout::default(), label: None, placed: 0, what: NodeWhat::Terminal(a) });
            }
            v.sync_from_state(cx);
            v.attach_offline();
        });
    }

    /// The place the view wrote for a terminal it made (`place_new`, once
    /// the documents are read: `place_later`) lands: its entry, at that
    /// point, in the workspace there on the canvas it was made on (else that
    /// canvas), as `State::place` puts it; attached offline if it was not
    /// yet. Returns the region's name.
    pub fn answer_place(&mut self, name: &str) -> String {
        let (r, a) = (node_ref(name), term(name).addr());
        self.update(|v, cx| {
            let p = v.place_later.remove(&a).unwrap_or_else(|| panic!("no place of {name:?} waiting"));
            let project = v.pending_project.get(&a).cloned().unwrap_or_else(|| v.project.clone());
            let (w, h) = (super::hosts::DEFAULT_GRID.0 as f32 * v.cell.0, super::hosts::DEFAULT_GRID.1 as f32 * v.cell.1);
            let c = v.fixed_canvas.as_mut().expect("the scene's documents");
            let target = c.drop_target_in((p.x + w / 2.) as f64, (p.y + h / 2.) as f64, project.as_ref()).unwrap_or_else(|| RegionKey::home(Machine::Local));
            let listed = c.unplaced.iter().position(|n| n.what == NodeWhat::Terminal(a.clone())).map(|at| c.unplaced.remove(at));
            let node = listed.unwrap_or(NodeView { r, region: None, pos: None, layout: Layout::default(), label: None, placed: 0, what: NodeWhat::Terminal(a) });
            let node = NodeView { region: Some(target.clone()), pos: Some((p.x as f64, p.y as f64)), placed: 1, ..node };
            let region = c.regions.iter_mut().find(|r| r.key == target).expect("the target region");
            region.nodes.push(node);
            let label = region.name.clone();
            v.sync_from_state(cx);
            v.attach_offline();
            label
        })
    }
}

/// A source's entry in a [`Scene`]'s documents (`s/<source>/<path>`): a
/// widget (`fleet`, `widget/<id>`, with its frame and filter) or a thing
/// placed on its own (`agent/<name>`, `item/<id>`, `target/<name>`).
#[derive(Clone, Debug)]
pub struct Entry {
    source: String,
    path: String,
    project: Option<String>,
    at: (f64, f64),
    size: Option<(f64, f64)>,
    filter: Option<String>,
    /// A widget's pins: item path → offset from its corner.
    pins: Vec<(String, (f64, f64))>,
}

/// The entry of `source`'s `path`, at (0, 0) on the Inbox until told otherwise.
pub fn entry(source: &str, path: &str) -> Entry {
    Entry { source: source.into(), path: path.into(), project: None, at: (0., 0.), size: None, filter: None, pins: Vec::new() }
}

impl Entry {
    /// On this project's canvas.
    pub fn on(mut self, project: &str) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Where it is, in world units (a widget's or a card's corner; an
    /// agent's middle).
    pub fn at(mut self, x: f64, y: f64) -> Self {
        self.at = (x, y);
        self
    }

    /// A widget's frame, as the user sized it.
    pub fn size(mut self, w: f64, h: f64) -> Self {
        self.size = Some((w, h));
        self
    }

    /// A widget's filter.
    pub fn filter(mut self, f: &str) -> Self {
        self.filter = Some(f.into());
        self
    }

    /// A widget's pin: its item at `path` kept at (`x`, `y`) from the
    /// widget's corner (an agent: its middle), as `ItemAt` writes it.
    pub fn pin(mut self, path: &str, x: f64, y: f64) -> Self {
        self.pins.push((path.into(), (x, y)));
        self
    }

    /// Its path (`fleet`, `widget/<id>`, `agent/<name>`).
    pub fn path(&self) -> &str {
        &self.path
    }

    fn region(&self) -> RegionKey {
        self.project.as_deref().map(region_key).unwrap_or_else(|| RegionKey::home(Machine::Local))
    }

    fn node(&self) -> NodeView {
        NodeView {
            r: NodeRef::source(self.source.as_str(), self.path.as_str()),
            region: Some(self.region()),
            pos: Some(self.at),
            layout: Layout {
                w: self.size.map(|s| s.0),
                h: self.size.map(|s| s.1),
                filter: self.filter.clone(),
                items: self.pins.iter().enumerate().map(|(k, (p, (x, y)))| (p.clone(), battleground_state::doc::ItemPin { x: *x, y: *y, at: k as u64 + 1 })).collect(),
                ..Default::default()
            },
            label: None,
            placed: 1,
            what: NodeWhat::Source { source: self.source.clone(), path: self.path.clone() },
        }
    }
}

impl Harness<'_> {
    /// The documents after a source's entry is written (the core's answer
    /// to a `Place`, `Layout`, `AddWidget` or a move to a project): it is
    /// where `e` says, with its frame, filter and pins, and nowhere else.
    pub fn put_entry(&mut self, e: Entry) {
        let node = e.node();
        let k = e.region();
        self.documents(|c| {
            for r in c.regions.iter_mut() {
                r.nodes.retain(|n| n.r != node.r);
            }
            c.regions.iter_mut().find(|r| r.key == k).expect("the entry's region").nodes.push(node);
        });
    }
}

impl Harness<'_> {
    /// The pointer moved, no button down, to a world point of the canvas on
    /// screen (with `Modifiers::command()`: hovering a link).
    pub fn hover_world(&mut self, x: f32, y: f32, modifiers: Modifiers) {
        let p = self.on_screen(x, y);
        self.cx.simulate_mouse_move(p, None, modifiers);
        self.draw();
    }
}

//! The screenshot scenes (the `screenshot` feature): `BG_SHOT_SCENE=name`
//! runs one through `scene_step`, saving a frame after each step
//! (`just shot <scene>`). One file per family in `scenes/`; the inventory,
//! with each scene's fate as the headless tests take them over, is in
//! `docs/testing.md` ("The scenes").

use super::*;

mod dashboard;
mod focus;
mod io;
mod layout;
mod lifecycle;
mod looks;
mod nodes;
mod panes;
mod sidebar;
mod sources;

/// Synthetic keys for the `screenshot` feature's scenes.
impl CanvasView {
    fn synth_key(key: &str, ch: Option<&str>, control: bool) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke { key: key.into(), key_char: ch.map(Into::into), modifiers: gpui::Modifiers { control, ..Default::default() } },
            is_held: false,
            prefer_character_input: false,
        }
    }
}

impl CanvasView {
    /// Steps for `BG_SHOT_SCENE`. Returns (shot name, ms to wait before the shot).
    pub fn scene_step(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        cx.notify();
        match scene {
            "fleet" | "ask" | "fleetviz" | "fleetvizlive" | "fleetlive" | "desk" | "deploys" => self.scenes_sources(scene, step, viewport, cx),
            "widgets" | "widgets2" | "prefs" => self.scenes_dashboard(scene, step, viewport, cx),
            "sidemenu" | "sidefold" | "sidefold2" | "sideorder" | "sideorder2" | "projects" | "projects2" | "rings" | "machine" => self.scenes_sidebar(scene, step, viewport, cx),
            "splits" | "splits2" => self.scenes_panes(scene, step, viewport, cx),
            "sizes" | "arrange" | "windows" | "tools" | "wand" | "keys" | "agents" => self.scenes_layout(scene, step, viewport, cx),
            "nav" | "newfocus" | "attention" | "attn" | "mail" => self.scenes_focus(scene, step, viewport, cx),
            "cards" | "cards2" | "cardtext" | "cardtext2" | "flat" | "nodemenu" => self.scenes_nodes(scene, step, viewport, cx),
            "themes" | "glyphs" | "textsize" => self.scenes_looks(scene, step, viewport, cx),
            "clipboard" | "offer" | "links" | "browser" => self.scenes_io(scene, step, viewport, cx),
            "state" | "restored" | "ops" | "quitmove" | "quitcheck" | "dockquit" | "dockcheck" | "pickgone" | "nudge" | "fixcheck" | "failed" | "quitslow" | "placeb"
            | "restart" | "watch" | "link" => self.scenes_lifecycle(scene, step, viewport, cx),
            _ => None,
        }
    }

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

    pub fn status_line(&self) -> String {
        self.status.clone()
    }

    /// The node (index) of the terminal named `name`.
    fn node_named(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| self.term_name(n).as_deref() == Some(name))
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

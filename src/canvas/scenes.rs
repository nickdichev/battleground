//! The screenshot scenes (the `screenshot` feature): `BG_SHOT_SCENE=name`
//! runs one through `scene_step`, saving a frame after each step
//! (`just shot <scene>`). One file per family in `scenes/`; the inventory,
//! with each scene's fate as the headless tests take them over, is in
//! `docs/testing.md` ("The scenes").

use super::*;

mod dashboard;
mod focus;
mod io;
mod lifecycle;
mod looks;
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
            "sidemenu" | "sidefold" | "projects" | "machine" => self.scenes_sidebar(scene, step, viewport, cx),
            "splits" => self.scenes_panes(scene, step, viewport, cx),
            "newfocus" | "attention" | "attn" | "mail" => self.scenes_focus(scene, step, viewport, cx),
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

//! Screenshot scenes: widgets saved per canvas, and Settings' rows from `config.kdl`.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_dashboard(&mut self, scene: &str, step: usize, _viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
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
            _ => None,
        }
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
}

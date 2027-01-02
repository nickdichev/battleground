//! Screenshot scenes: widgets saved per canvas, and Settings' rows from `config.kdl`.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_dashboard(&mut self, scene: &str, step: usize, _viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // BG_SHOT_SCENE=widgets: the fleet's block saved per canvas.
            // On the Inbox first; a "Dashboard" project gets it; the Inbox
            // then has neither block nor HUD; an agent placed on its own;
            // the HUD collapsed; Settings, the source off and on again.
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
                // The first widget made narrow by its corner: its clusters wrap.
                let w = self.fleet.widgets.iter().find(|w| w.kind == widgets::WKind::Fleet && w.filter.is_empty())?.clone();
                let (pos, _, _) = self.widget_rect(&w)?;
                self.go_to_widget_node(w.node, cx);
                self.flight = None;
                self.drag = Some(Drag::WidgetResize { node: w.node });
                self.resize_widget_to(w.node, point(pos.x + 900., pos.y + 400.));
                self.drag = None;
                self.save_widget_extent(w.node);
                self.go_to_widget_node(w.node, cx);
                Some(("resized-narrow", 1500))
            }
            ("widgets", 17) => {
                // ⋯ → Filter… on the narrow one: only failures.
                let w = self.fleet.widgets.iter().find(|w| w.kind == widgets::WKind::Fleet && w.filter.is_empty())?.addr.clone();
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
            ("widgets2", 0) => {
                self.size_fleet_nodes();
                eprintln!(
                    "widgets2: {}",
                    self.fleet
                        .widgets
                        .iter()
                        .map(|w| format!(
                            "{} [{}] {:.0}×{:.0} on {}",
                            w.addr,
                            w.filter,
                            w.size.width,
                            w.size.height,
                            self.widget_rect(w).map(|r| self.project_name(r.2.as_ref())).unwrap_or_default()
                        ))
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

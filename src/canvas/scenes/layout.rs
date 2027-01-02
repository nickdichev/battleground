//! Screenshot scenes: picking and laying out nodes: sizes, arrangements, minimize and
//! maximize, the palette, the lasso and the wand.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_layout(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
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
            // The magic wand, the selection bar, Group, a workspace growing
            // around what is put in it, a sidebar row's menu, ⌘T in the
            // focused terminal's folder.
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
            _ => None,
        }
    }
}

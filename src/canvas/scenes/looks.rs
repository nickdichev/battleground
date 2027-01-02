//! Screenshot scenes: what text looks like: color schemes, glyphs, a terminal's text size.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_looks(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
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
            _ => None,
        }
    }
}

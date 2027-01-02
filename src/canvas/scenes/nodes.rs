//! Screenshot scenes: cards, and the node menu.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_nodes(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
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
            _ => None,
        }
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
}

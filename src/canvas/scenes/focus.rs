//! Screenshot scenes: the focus and attention: ⌥h/j/k/l, a new terminal's focus, ⌘J, mail.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_focus(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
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
            _ => None,
        }
    }
}

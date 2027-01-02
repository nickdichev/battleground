//! Screenshot scenes: the focus and attention: a new terminal's focus, ⌘J,
//! mail. (`nav` is a test now: `tests/nav.rs`.)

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

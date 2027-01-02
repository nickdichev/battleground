//! Screenshot scenes: the window split in two.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_panes(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // Splits: alpha (a terminal, a workspace) beside the Inbox; a
            // real click moves the keyboard; the divider dragged; stacked;
            // one split's sidebar hidden; closed and made again. splits2,
            // the next start against the same core, shows it kept.
            ("splits", 0) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha", 2000))
            }
            ("splits", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                self.create_workspace("api".into(), cx);
                Some(("alpha-made", 3000))
            }
            ("splits", 2) => {
                self.open_split(splits::Dir::Row, cx);
                self.switch_project(None, cx);
                eprintln!("splits: {}", self.splits_report());
                Some(("side-by-side", 1500))
            }
            ("splits", 3) => {
                // A click on the first split's empty canvas (right of its sidebar, above its minimap).
                let at = point(viewport.width * 0.25 + 40., 300.);
                self.scene_drag = Some((at, at));
                Some(("clicked-first", 800))
            }
            ("splits", 4) => {
                eprintln!("splits after click: {}", self.splits_report());
                let x = viewport.width / 2.;
                self.scene_drag = Some((point(x, 400.), point(viewport.width * 0.62, 400.)));
                Some(("divider-dragged", 1500))
            }
            ("splits", 5) => {
                eprintln!("splits after divider: {}", self.splits_report());
                self.open_split(splits::Dir::Column, cx);
                Some(("stacked", 1200))
            }
            ("splits", 6) => {
                self.show_sidebar = false;
                self.save_prefs(cx);
                Some(("sidebar-hidden", 1200))
            }
            ("splits", 7) => {
                eprintln!("splits stacked: {}", self.splits_report());
                self.close_split(cx);
                Some(("closed", 1200))
            }
            ("splits", 8) => {
                eprintln!("splits closed: {}", self.splits_report());
                self.open_split(splits::Dir::Row, cx);
                self.switch_project(None, cx);
                Some(("again", 2500))
            }
            ("splits", 9) => {
                eprintln!("splits again: {}", self.splits_report());
                // The machine canvas in the split with the keyboard only.
                self.open_machine(battleground_hcclient::Machine::Local);
                Some(("machine-in-split", 2500))
            }
            ("splits", 10) => {
                eprintln!("splits machine: {}", self.splits_report());
                self.close_machine();
                // An empty project in the second split (it has the keyboard).
                self.create_project("empty".into(), cx);
                Some(("empty-project", 2000))
            }
            ("splits", 11) => {
                // ⌘T in the first split, then ⌘] to the empty one before the
                // terminal is attached: it must not take the keys typed there.
                self.focus_split(false, cx);
                let mut ks = Self::synth_key("t", Some("t"), false).keystroke;
                ks.modifiers.platform = true;
                self.handle_node_key(&ks, false, cx);
                self.focus_split(true, cx);
                Some(("cmd-t-then-other", 3000))
            }
            ("splits", 12) => {
                let typing = self.typing_terminal().is_some();
                let first_terms = self.on_pane(false, |v| v.nodes.iter().filter(|n| v.shown(n) && n.addr.is_some()).count()).unwrap_or_default();
                eprintln!("splits race: {} · focus {:?} · keys reach a terminal {typing} · terminals in the first split {first_terms}", self.splits_report(), self.focused_node);
                None
            }
            ("splits2", 0) => Some(("restored", 3000)),
            ("splits2", 1) => {
                eprintln!("splits2: {}", self.splits_report());
                None
            }
            _ => None,
        }
    }

    /// What the canvas holds, in one line (for scripted runs).
    fn splits_report(&mut self) -> String {
        let one = |v: &mut Self| {
            format!(
                "{} (sidebar {}, {} workspaces, cam ({:.0}, {:.0}) {:.2}{}{})",
                v.project_name(v.project.as_ref()),
                v.show_sidebar,
                v.regions.len(),
                v.camera.pos.x,
                v.camera.pos.y,
                v.camera.zoom,
                if v.flight.is_some() { " flying" } else { "" },
                match &v.board.open {
                    Some(m) => format!(", machine canvas {}", v.machine_label(m)),
                    None => String::new(),
                }
            )
        };
        let first = self.on_pane(false, one).unwrap_or_default();
        let second = self.on_pane(true, one);
        match &self.split {
            None => format!("no split · {first}"),
            Some(s) => {
                format!("{:?} {:.2} · first {first} · second {} · keyboard in the {}", s.dir, s.ratio, second.unwrap_or_default(), if s.second_active { "second" } else { "first" })
            }
        }
    }
}

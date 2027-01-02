//! Screenshot scenes: the window split in two. What is left here is what
//! needs a terminal spawned: ⌘T, then ⌘] before the new terminal is
//! attached. The splits themselves are `tests/panes.rs`'s.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_panes(&mut self, scene: &str, step: usize, _viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // ⌘T in the first split (the Inbox), then ⌘] to the second, an
            // empty project, before the terminal is attached: the second
            // must not take the keys typed there.
            ("splits", 0) => {
                self.open_split(splits::Dir::Row, cx);
                self.create_project("empty".into(), cx);
                Some(("empty-project", 2000))
            }
            ("splits", 1) => {
                self.focus_split(false, cx);
                let mut ks = Self::synth_key("t", Some("t"), false).keystroke;
                ks.modifiers.platform = true;
                self.handle_node_key(&ks, false, cx);
                self.focus_split(true, cx);
                Some(("cmd-t-then-other", 3000))
            }
            ("splits", 2) => {
                let typing = self.typing_terminal().is_some();
                let first_terms = self.on_pane(false, |v| v.nodes.iter().filter(|n| v.shown(n) && n.addr.is_some()).count()).unwrap_or_default();
                eprintln!("splits race: {} · focus {:?} · keys reach a terminal {typing} · terminals in the first split {first_terms}", self.splits_report(), self.focused_node);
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

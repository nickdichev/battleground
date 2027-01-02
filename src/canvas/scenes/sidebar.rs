//! Screenshot scenes: the sidebar. What is left here is what the headless
//! tests (`tests/sidebar.rs`) can't reach: the view's own reaction to a
//! write that is sent (a project deleted while on it leaves for the
//! Inbox; a node or workspace moved off the canvas takes its focus,
//! selection and maximize with it), which is after the `State`, and the
//! machine board's sampling through herdr-core.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_sidebar(&mut self, scene: &str, step: usize, _viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // Deleting the project on screen from the sidebar: the view
            // goes to the Inbox and the row goes (the writes are
            // tests/sidebar.rs's).
            ("sidemenu", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                Some(("start", 2500))
            }
            ("sidemenu", 1) => {
                let p = self.project.clone()?;
                let at = point(panels::SIDEBAR_W + 4., 140.);
                self.side_delete_click(sidemenu::SideItem::Project(p.clone()), at, None, cx);
                self.side_delete_click(sidemenu::SideItem::Project(p), at, None, cx);
                Some(("project-deleted", 3000))
            }
            ("sidemenu", 2) => {
                eprintln!(
                    "sidemenu after project delete: on {:?} · projects {:?} · {}",
                    self.project_name(self.project.as_ref()),
                    self.projects.iter().map(|p| p.1.clone()).collect::<Vec<_>>(),
                    self.scene_report()
                );
                Some(("inbox", 500))
            }
            ("sidemenu", 3) => None,
            // BG_SHOT_SCENE=machine: terminals on two canvases, then this
            // machine's canvas with what runs there and its resource use
            // (sampled through herdr-core). Opening, closing and an
            // unreachable machine's board are tests/sidebar.rs's.
            ("machine", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                Some(("start", 2500))
            }
            ("machine", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                Some(("alpha-term", 2500))
            }
            ("machine", 2) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.switch_project(None, cx);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + 100., c.y)), cx);
                Some(("inbox-term", 2500))
            }
            ("machine", 3) => {
                self.open_machine(battleground_hcclient::Machine::Local);
                Some(("board", 7500))
            }
            ("machine", 4) => {
                let st = self.board.stats.get(&battleground_hcclient::Machine::Local);
                eprintln!(
                    "machine board: open {:?} · cpu samples {} · mem {:?} · procs {} · error {:?}",
                    self.board.open,
                    st.map_or(0, |s| s.cpu.len()),
                    st.and_then(|s| s.mem),
                    st.map_or(0, |s| s.procs.len()),
                    st.and_then(|s| s.error.clone())
                );
                self.close_machine();
                Some(("closed", 600))
            }
            ("machine", 5) => None,
            // Moving a workspace and a terminal to another project from the
            // sidebar: the view drops what moved off its canvas (focus,
            // selection, maximize). The folds and the order are
            // tests/sidebar.rs's.
            ("sidefold", 0) => {
                self.show_minimap = false;
                self.create_project("beta".into(), cx);
                Some(("beta", 1500))
            }
            ("sidefold", 1) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha", 1500))
            }
            ("sidefold", 2) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + 500., c.y - 100.)), cx);
                Some(("terminals", 3000))
            }
            ("sidefold", 3) => {
                self.create_workspace("api".into(), cx);
                Some(("start", 3000))
            }
            ("sidefold", 4) => {
                let key = self.regions.first()?.key.clone();
                // A terminal into it, to go along when it moves.
                let last = self.nodes.iter().rev().find(|n| n.addr.is_some() && n.project == self.project)?.id;
                self.move_node_to_region(last, key, cx);
                Some(("ws-open", 3000))
            }
            ("sidefold", 5) => {
                let term = self.nodes.iter().find(|n| n.addr.is_some() && n.project == self.project)?.id;
                self.side_carry(sideorder::Carry::Node(term), sideorder::Carry::Project(None), cx);
                let ws = self.regions.first()?.key.clone();
                // A member focused, selected and maximized: none of it stays here.
                let members: Vec<usize> = self.nodes_in_region(0).into_iter().filter(|&m| m != term).collect();
                eprintln!("sidefold: api holds {} · focus on one", members.len());
                if let Some(&m) = members.first() {
                    self.set_focused_node(Some(m));
                    self.selected = members.clone();
                    self.toggle_maximize(m);
                }
                let beta = self.projects.iter().find(|p| p.1 == "beta")?.0.clone();
                self.side_carry(sideorder::Carry::Workspace(ws), sideorder::Carry::Project(Some(beta)), cx);
                Some(("dropped", 3000))
            }
            ("sidefold", 6) => {
                eprintln!("sidefold: on {:?} · {} · regions here {}", self.project_name(self.project.as_ref()), self.projects_report(), self.regions.len(),);
                eprintln!("sidefold: after the move · focus {:?} · selected {} · maximized {}", self.focused_node, self.selected.len(), self.maximized.is_some());
                None
            }
            // Projects: a project "alpha" with a terminal; the Inbox's
            // shell moved to alpha (the view takes it off the Inbox at
            // once). Switching, cameras and the node menu are
            // tests/sidebar.rs's.
            ("projects", 0) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha-empty", 1500))
            }
            ("projects", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 150.)), cx);
                Some(("alpha-made", 2500))
            }
            ("projects", 2) => {
                eprintln!("projects: {}", self.projects_report());
                self.switch_project(None, cx);
                let id = self.nodes.iter().find(|n| self.shown(n) && n.addr.is_some())?.id;
                let alpha = self.find_project("alpha").ok()?;
                self.move_node_to_project(id, alpha, cx);
                Some(("inbox-after-move", 2000))
            }
            ("projects", 3) => {
                eprintln!("projects: {}", self.projects_report());
                let alpha = self.find_project("alpha").ok()??;
                self.switch_project(Some(alpha), cx);
                self.fly_to_fit_all();
                Some(("alpha-with-moved", 1500))
            }
            ("projects", 4) => {
                eprintln!("projects: {}", self.projects_report());
                None
            }
            _ => None,
        }
    }

    fn projects_report(&self) -> String {
        let shown: Vec<String> = self.nodes.iter().filter(|n| self.shown(n)).map(|n| n.addr.as_ref().map(|a| a.to_string()).unwrap_or_else(|| n.title.clone())).collect();
        let hidden = self.nodes.iter().filter(|n| !self.shown(n)).count();
        format!(
            "on {:?} · projects {:?} · workspaces {:?} · shown {shown:?} · hidden {hidden} · cam ({:.0}, {:.0}) zoom {:.2}",
            self.project_name(self.project.as_ref()),
            self.projects.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>(),
            self.regions.iter().map(|r| r.label.clone()).collect::<Vec<_>>(),
            self.camera.pos.x,
            self.camera.pos.y,
            self.camera.zoom
        )
    }
}

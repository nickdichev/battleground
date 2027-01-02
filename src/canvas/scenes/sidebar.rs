//! Screenshot scenes: the sidebar: projects and workspaces made, renamed, deleted, folded
//! and ordered; the machine rings; a machine's canvas.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_sidebar(&mut self, scene: &str, step: usize, _viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // Renaming and deleting a workspace and a project from the sidebar.
            ("sidemenu", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                Some(("start", 2500))
            }
            ("sidemenu", 1) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 100.)), cx);
                self.create_workspace("api".into(), cx);
                Some(("made", 3000))
            }
            ("sidemenu", 2) => {
                let key = self.regions.first()?.key.clone();
                self.toggle_side_menu(sidemenu::SideItem::Workspace(key), point(panels::SIDEBAR_W + 4., 300.), None);
                Some(("ws-menu", 400))
            }
            ("sidemenu", 3) => {
                let key = self.regions.first()?.key.clone();
                self.start_side_rename(sidemenu::SideItem::Workspace(key));
                for _ in 0..3 {
                    self.handle_side_rename_key(&Self::synth_key("backspace", None, false).keystroke, cx);
                }
                for ch in "billing".chars() {
                    let c = ch.to_string();
                    self.handle_side_rename_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                }
                Some(("ws-renaming", 400))
            }
            ("sidemenu", 4) => {
                self.handle_side_rename_key(&Self::synth_key("enter", None, false).keystroke, cx);
                Some(("ws-renamed", 2000))
            }
            ("sidemenu", 5) => {
                eprintln!("sidemenu after ws rename: {}", self.scene_report());
                let key = self.regions.first()?.key.clone();
                let at = point(panels::SIDEBAR_W + 4., 300.);
                self.side_delete_click(sidemenu::SideItem::Workspace(key), at, None, cx);
                Some(("ws-delete-armed", 400))
            }
            ("sidemenu", 6) => {
                let key = self.regions.first()?.key.clone();
                self.side_delete_click(sidemenu::SideItem::Workspace(key), point(panels::SIDEBAR_W + 4., 300.), None, cx);
                Some(("ws-deleted", 2500))
            }
            ("sidemenu", 7) => {
                eprintln!("sidemenu after ws delete: {}", self.scene_report());
                let p = self.project.clone()?;
                self.start_side_rename(sidemenu::SideItem::Project(p));
                for ch in " 2".chars() {
                    let c = ch.to_string();
                    self.handle_side_rename_key(&Self::synth_key(&c, Some(&c), false).keystroke, cx);
                }
                Some(("project-renaming", 400))
            }
            ("sidemenu", 8) => {
                self.handle_side_rename_key(&Self::synth_key("enter", None, false).keystroke, cx);
                Some(("project-renamed", 2000))
            }
            ("sidemenu", 9) => {
                eprintln!("sidemenu projects: {:?}", self.projects.iter().map(|p| p.1.clone()).collect::<Vec<_>>());
                let p = self.project.clone()?;
                let at = point(panels::SIDEBAR_W + 4., 140.);
                self.side_delete_click(sidemenu::SideItem::Project(p.clone()), at, None, cx);
                self.side_delete_click(sidemenu::SideItem::Project(p), at, None, cx);
                Some(("project-deleted", 3000))
            }
            ("sidemenu", 10) => {
                eprintln!(
                    "sidemenu after project delete: on {:?} · projects {:?} · {}",
                    self.project_name(self.project.as_ref()),
                    self.projects.iter().map(|p| p.1.clone()).collect::<Vec<_>>(),
                    self.scene_report()
                );
                Some(("inbox", 500))
            }
            ("sidemenu", 11) => None,
            // BG_SHOT_SCENE=machine: terminals on two canvases, then this
            // machine's canvas with what runs there and its resource use.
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
            ("machine", 5) => {
                // A configured machine hc can't reach: its board says why, not "sampling…".
                self.machines.insert("gone".into(), hosts::MachineRow { configured: true, ..Default::default() });
                self.open_machine(battleground_hcclient::Machine::named("gone"));
                Some(("unreachable", 3500))
            }
            ("machine", 6) => {
                let gone = battleground_hcclient::Machine::named("gone");
                eprintln!("machine unreachable: sampled {} · reason {:?}", self.board.stats.contains_key(&gone), self.unsampled_reason(&gone));
                None
            }
            // The sidebar's machine rings, lined up whatever the names: faked
            // machines and samples (calm, busy, full, no disk), and the Inbox
            // row's count in the projects' column.
            ("rings", 0) => {
                self.show_minimap = false;
                self.create_project("alpha".into(), cx);
                self.create_session(battleground_hcclient::Machine::Local, None, cx);
                Some(("start", 2500))
            }
            ("rings", 1) => {
                use battleground_hcclient::{Compat, Link, Machine, MachineInfo};
                let fake = [("local", 0.12, 0.45, Some(0.3)), ("devbox", 0.55, 0.78, Some(0.62)), ("a-much-longer-name", 0.97, 0.93, Some(0.95)), ("nas", 0.02, 0.2, None)];
                for (name, cpu, mem, disk) in fake {
                    let m = if name == "local" {
                        Machine::Local
                    } else {
                        let info = MachineInfo {
                            name: name.into(),
                            host: name.into(),
                            id: String::new(),
                            version: String::new(),
                            compat: Compat::Ok,
                            link: Link::Connected,
                            target: name.into(),
                            via: false,
                            session: None,
                            temporary: false,
                        };
                        self.machines.insert(name.into(), hosts::MachineRow { info: Some(info), ..Default::default() });
                        Machine::named(name)
                    };
                    let gb = 1u64 << 30;
                    let frac = |f: f64| ((f * 100.) as u64 * gb / 100, gb);
                    let st = self.board.stats.entry(m).or_default();
                    st.cpu = [cpu * 0.6, cpu].into_iter().collect();
                    st.mem = Some(frac(mem));
                    st.disk = disk.map(frac);
                    st.ncpu = 8;
                    st.os = "Linux".into();
                }
                Some(("rings", 400))
            }
            ("rings", 2) => None,
            // Folding and moving the sidebar's levels: a workspace opened to
            // what is in it, sections and an agent group folded, a section
            // moved, a section's menu, a terminal dropped on the Inbox and a
            // workspace on another project. sidefold2, the next start
            // against the same core, shows what was kept.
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
                self.toggle_fold(&sidefold::workspace_fold(&key), cx);
                // A terminal into it, to go along when it moves.
                let last = self.nodes.iter().rev().find(|n| n.addr.is_some() && n.project == self.project)?.id;
                self.move_node_to_region(last, key, cx);
                Some(("ws-open", 3000))
            }
            ("sidefold", 5) => {
                let folds = [(sidefold::section_fold("machines").0, true), (sidefold::section_fold("projects").0, true)];
                self.set_folds(&folds, cx);
                let shown: sideorder::Shown = std::rc::Rc::new(sidefold::SECTIONS.iter().map(|s| s.0.to_string()).collect());
                let mut place = sideorder::SideDrag::new("sections", "sections", "agents".into(), "AGENTS");
                place.shown = shown;
                self.side_nudge(&place, isize::MIN, cx);
                Some(("folded", 800))
            }
            ("sidefold", 6) => {
                let shown: sideorder::Shown = std::rc::Rc::new(vec!["agents".into(), "projects".into(), "machines".into(), "workspaces".into()]);
                let mut place = sideorder::SideDrag::new("sections", "sections", "agents".into(), "AGENTS");
                place.shown = shown;
                self.toggle_side_menu(sidemenu::SideItem::Section("agents"), point(panels::SIDEBAR_W + 4., 20.), Some(place));
                Some(("section-menu", 500))
            }
            ("sidefold", 7) => {
                self.side_menu = None;
                // Unfold projects to see the drops land.
                self.set_folds(&[(sidefold::section_fold("projects").0, false)], cx);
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
            ("sidefold", 8) => {
                eprintln!(
                    "sidefold: on {:?} · {} · regions here {} · fold {} · order {}",
                    self.project_name(self.project.as_ref()),
                    self.projects_report(),
                    self.regions.len(),
                    self.side_fold.to_json(),
                    self.side_order.to_json()
                );
                eprintln!("sidefold: after the move · focus {:?} · selected {} · maximized {}", self.focused_node, self.selected.len(), self.maximized.is_some());
                None
            }
            ("sidefold2", 0) => Some(("restored", 3000)),
            ("sidefold2", 1) => {
                eprintln!("sidefold2: {} · fold {} · order {}", self.projects_report(), self.side_fold.to_json(), self.side_order.to_json());
                None
            }
            // Projects: the Inbox with its shell; a project "alpha" with a
            // terminal and a workspace; back and forth (each canvas keeps its
            // camera); the Inbox's shell moved to alpha.
            ("projects", 0) => {
                eprintln!("projects: {}", self.projects_report());
                Some(("inbox", 1500))
            }
            ("projects", 1) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha-empty", 1500))
            }
            ("projects", 2) => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 200., c.y - 150.)), cx);
                self.camera.pos = point(-1300., -400.);
                self.create_workspace("api".into(), cx);
                self.camera.pos = point(0., 0.);
                Some(("alpha-made", 2500))
            }
            ("projects", 3) => {
                eprintln!("projects: {}", self.projects_report());
                // A camera to come back to.
                self.camera = Camera { pos: point(-700., -300.), zoom: 0.6 };
                self.switch_project(None, cx);
                Some(("inbox-again", 1200))
            }
            ("projects", 4) => {
                eprintln!("projects: {}", self.projects_report());
                let alpha = self.find_project("alpha").ok()??;
                self.switch_project(Some(alpha), cx);
                Some(("alpha-camera", 1200))
            }
            ("projects", 5) => {
                eprintln!("projects: {}", self.projects_report());
                self.switch_project(None, cx);
                let id = self.nodes.iter().find(|n| self.shown(n) && n.addr.is_some())?.id;
                let alpha = self.find_project("alpha").ok()?;
                self.move_node_to_project(id, alpha, cx);
                Some(("inbox-after-move", 2000))
            }
            ("projects", 6) => {
                eprintln!("projects: {}", self.projects_report());
                let alpha = self.find_project("alpha").ok()??;
                self.switch_project(Some(alpha), cx);
                self.fly_to_fit_all();
                Some(("alpha-with-moved", 1500))
            }
            ("projects", 7) => {
                eprintln!("projects: {}", self.projects_report());
                // The node menu's "Move to project ▸" on alpha's newest terminal.
                let id = self.nodes.iter().rev().find(|n| self.shown(n) && n.addr.is_some())?.id;
                let i = self.node_index(id)?;
                self.camera = Camera { pos: point(self.nodes[i].pos.x - 500., self.nodes[i].pos.y - 120.), zoom: 0.8 };
                self.open_project_menu(id);
                Some(("node-menu", 600))
            }
            ("projects", 8) => {
                self.node_menu = None;
                None
            }
            // Dragging sidebar rows: three projects, gamma dragged onto alpha
            // (real mouse events, see `scene_drag`); sideorder2, the next
            // start against the same core, shows the order kept.
            ("sideorder", 0) => {
                self.create_project("alpha".into(), cx);
                Some(("alpha", 1200))
            }
            ("sideorder", 1) => {
                self.create_project("beta".into(), cx);
                Some(("beta", 1200))
            }
            ("sideorder", 2) => {
                self.create_project("gamma".into(), cx);
                Some(("before", 1500))
            }
            ("sideorder", 3) => {
                eprintln!("projects: {}", self.projects_report());
                // Rows: Inbox, alpha, beta, gamma (see the "before" frame).
                let row = |k: f32| point(80., sideorder::INBOX_ROW_Y + k * sideorder::PROJECT_ROW_H);
                self.scene_drag = Some((row(3.), row(1.)));
                Some(("dragged", 1500))
            }
            ("sideorder", 4) => {
                eprintln!("projects: {}", self.projects_report());
                None
            }
            ("sideorder2", 0) => Some(("restored", 3000)),
            ("sideorder2", 1) => {
                eprintln!("projects: {}", self.projects_report());
                None
            }
            // The next start against the same core: what came back.
            ("projects2", 0) => Some(("restored", 3000)),
            ("projects2", 1) => {
                eprintln!("projects: {}", self.projects_report());
                self.switch_project(None, cx);
                Some(("restored-inbox", 1200))
            }
            ("projects2", 2) => {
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

//! Screenshot scenes: the core under the app: what is saved and comes back at the next
//! start, quitting with writes in flight, slow and lost machines, the
//! connection failing, a restart. Several wait for a script outside
//! (`BG_SCENE_GO`, `hc machine rm`).

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_lifecycle(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // The state layer, first run: type, make things, move and resize them.
            ("state", 0) => {
                self.demo_fit_all(viewport);
                eprintln!("scene: {}", self.scene_report());
                Some(("start", 1500))
            }
            ("state", 1) => {
                if let Some(s) = self.focused_terminal() {
                    self.terminals[s].commit_text("echo hello-from-t6", None);
                    let enter = Self::synth_key("enter", Some("\n"), false).keystroke;
                    self.terminals[s].key_down(&enter);
                }
                self.camera.pos = point(-200., 900.);
                self.create_workspace("made-here".into(), cx);
                self.camera.pos = point(0., 0.);
                self.add_card("yellow", "a note".into(), false, cx);
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x + 500., c.y + 300.)), cx);
                Some(("made", 2000))
            }
            ("state", 2) => {
                // Move the first terminal into the new workspace, and resize it.
                let i = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let target = self.regions.iter().find(|r| r.label == "made-here").map(|r| point(r.pos.x + 60., r.pos.y + 60.));
                if let Some(p) = target {
                    self.nodes[i].pos = p;
                }
                if let NodeKind::Terminal { session } = self.nodes[i].kind {
                    self.terminals[session].resize(100, 20);
                    let (c, r) = self.terminals[session].grid_size();
                    self.nodes[i].size = self.terminal_node_size(c, r);
                }
                self.save_layout(i);
                self.demo_fit_all(viewport);
                Some(("moved", 2500))
            }
            ("state", 3) => {
                self.demo_fit_all(viewport);
                eprintln!("scene: {}", self.scene_report());
                Some(("end", 800))
            }
            // The state layer, next start: what came back.
            ("restored", 0) => {
                // For the shot only (not saved): the sidebar would cover the left.
                self.show_sidebar = false;
                self.show_minimap = false;
                self.demo_fit_all(viewport);
                Some(("restored", 3000))
            }
            ("restored", 1) => {
                self.demo_fit_all(viewport);
                eprintln!("scene: {}", self.scene_report());
                let todo = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }));
                if let Some(NodeKind::Card { body, .. }) = todo.map(|n| &n.kind) {
                    eprintln!("todo: {body:?}");
                }
                eprintln!(
                    "archived: {:?} minimized: {:?}",
                    self.archived_cards().iter().map(|c| c.data.text.clone()).collect::<Vec<_>>(),
                    self.nodes.iter().filter(|n| n.minimized).map(|n| n.title.clone()).collect::<Vec<_>>()
                );
                Some(("restored-fit", 500))
            }
            // Region move, minimize, todo card, archive, close.
            ("ops", 0) => {
                self.add_card("blue", cards::todo_from_input("alpha; beta"), false, cx);
                let k = self.regions.iter().position(|r| r.label == "made-here")?;
                let members = self.nodes_in_region(k);
                self.regions[k].pos.x += 100.;
                self.regions[k].pos.y += 50.;
                for id in &members {
                    if let Some(i) = self.node_index(*id) {
                        self.nodes[i].pos.x += 100.;
                        self.nodes[i].pos.y += 50.;
                    }
                }
                self.save_region(k);
                self.hold_nodes(&members);
                let t2 = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.id == "t2"))?.id;
                self.toggle_minimize(t2);
                Some(("moved-region", 1500))
            }
            ("ops", 1) => {
                let todo = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }))?.id;
                self.set_todo_item(todo, 0, true, cx);
                self.focused_node = Some(todo);
                self.add_todo_item("gamma".into(), cx);
                let note = self.nodes.iter().find(|n| n.title == "Note")?.id;
                self.archive_cards(vec![note], cx);
                let t3 = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.id == "t3"))?.addr.clone()?;
                self.close_terminal(t3, cx);
                Some(("cards", 2000))
            }
            ("ops", 2) => {
                eprintln!("scene: {}", self.scene_report());
                let todo = self.nodes.iter().find(|n| matches!(n.kind, NodeKind::Card { todo: true, .. }));
                if let Some(NodeKind::Card { body, .. }) = todo.map(|n| &n.kind) {
                    eprintln!("todo: {body:?}");
                }
                eprintln!("archived: {:?}", self.archived_cards().iter().map(|c| c.data.text.clone()).collect::<Vec<_>>());
                None
            }
            // The review's lost-layout case: move t1 into "auth", resize it,
            // minimize it, and quit at once (the way ⌘Q does).
            ("quitmove", k) if self.state.is_none() || !self.nodes.iter().any(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1") && matches!(n.kind, NodeKind::Terminal { .. })) => {
                (k < 40).then_some(("wait", 500))
            }
            ("quitmove", _) => {
                eprintln!("scene: {}", self.scene_report());
                let i = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1"))?;
                let id = self.nodes[i].id;
                let r = self.regions.iter().find(|r| r.label == "auth")?;
                self.nodes[i].pos = point(r.pos.x + 60., r.pos.y + 80.);
                self.save_layout(i);
                let i = self.node_index(id)?;
                if let NodeKind::Terminal { session } = self.nodes[i].kind {
                    self.terminals[session].resize(70, 18);
                    let (c, r) = self.terminals[session].grid_size();
                    self.nodes[i].size = self.terminal_node_size(c, r);
                }
                self.save_layout(i);
                self.toggle_minimize(id);
                // A card and a panel pref in the same breath.
                if let Some(note) = self.nodes.iter().find(|n| n.title == "Note").map(|n| n.id) {
                    self.archive_cards(vec![note], cx);
                }
                self.show_minimap = false;
                self.save_prefs(cx);
                eprintln!("quitmove: moved, resized to 70x18, minimized, archived the note, minimap off; quitting now ({} writes in flight)", self.writes.in_flight());
                None
            }
            // X1: a move to a machine whose link is slow, then a quit the way
            // the Dock does it (gpui's own, not `request_quit`). Waits for
            // the file named in BG_SCENE_GO (the script freezes the link first).
            ("dockquit", k) if self.fix_step < 2 => {
                let on_b = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| !a.machine.is_local()));
                let go = std::env::var_os("BG_SCENE_GO").is_some_and(|p| std::path::Path::new(&p).exists());
                let Some(i) = on_b.filter(|_| self.state.is_some()) else { return (k < 60).then_some(("wait", 500)) };
                if !go {
                    if self.fix_step == 0 {
                        self.fix_step = 1;
                        eprintln!("dockquit ready: {}", self.scene_report());
                    }
                    return (k < 120).then_some(("wait", 500));
                }
                self.nodes[i].pos = point(self.nodes[i].pos.x + 40., self.nodes[i].pos.y + 40.);
                self.save_layout(i);
                eprintln!("dockquit: moved {:?}; writes in flight: {:?}", self.nodes[i].addr, self.writes.describe());
                self.fix_step = 2;
                Some(("moved", 600))
            }
            ("dockquit", _) => {
                eprintln!("dockquit: after 600 ms, writes in flight: {:?} | {}", self.writes.describe(), self.status);
                // Not request_quit: this is what the Dock's Quit and a logout reach.
                cx.quit();
                None
            }
            // N-a: a picked machine goes when the machine does (the script runs `hc machine rm b`).
            ("pickgone", k) if self.fix_step == 0 => {
                if self.state.is_none() || !self.machines.get("b").and_then(|r| r.info.as_ref()).is_some_and(|m| m.usable()) {
                    return (k < 60).then_some(("wait", 500));
                }
                self.pick_machine(battleground_hcclient::Machine::Named("b".into()));
                self.fix_step = 1;
                eprintln!("pickgone picked: {:?} (status bar adds \" · new terminals → b\")", self.target_machine);
                Some(("picked", 500))
            }
            ("pickgone", k) => {
                if self.machines.contains_key("b") {
                    return (k < 120).then_some(("wait", 500));
                }
                eprintln!(
                    "pickgone N-a {}: after the machine went, pick = {:?}, current = {:?}",
                    if self.target_machine.is_none() { "PASS" } else { "FAIL" },
                    self.target_machine,
                    self.current_machine()
                );
                None
            }
            // N-b: a local nudge made while a slow machine's write is out stays where it was put.
            ("nudge", k) if self.fix_step < 2 => {
                let b = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| !a.machine.is_local()));
                let go = std::env::var_os("BG_SCENE_GO").is_some_and(|p| std::path::Path::new(&p).exists());
                let Some(b) = b.filter(|_| self.state.is_some()) else { return (k < 60).then_some(("wait", 500)) };
                if !go {
                    if self.fix_step == 0 {
                        self.fix_step = 1;
                        eprintln!("nudge ready: {}", self.scene_report());
                    }
                    return (k < 120).then_some(("wait", 500));
                }
                self.nodes[b].pos.x += 40.;
                self.save_layout(b);
                self.fix_step = 2;
                Some(("remote nudged", 700))
            }
            ("nudge", 0..=100) if self.fix_step == 2 => {
                let l = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| a.machine.is_local()))?;
                self.nodes[l].pos.x += 60.;
                self.nudged = Some(self.nodes[l].pos.x);
                self.save_layout(l);
                self.fix_step = 3;
                Some(("local nudged", 4500))
            }
            ("nudge", _) => {
                let l = self.nodes.iter().position(|n| matches!(n.kind, NodeKind::Terminal { .. }) && n.addr.as_ref().is_some_and(|a| a.machine.is_local()))?;
                eprintln!(
                    "nudge N-b {}: local node x {} (nudged to {:?}), writes in flight {:?}",
                    if Some(self.nodes[l].pos.x) == self.nudged { "PASS" } else { "FAIL" },
                    self.nodes[l].pos.x,
                    self.nudged,
                    self.writes.describe()
                );
                None
            }
            // The next start: what the note says (once).
            ("dockcheck", k) if self.state.is_none() => (k < 40).then_some(("wait", 500)),
            ("dockcheck", 0..=3) => Some(("settle", 500)),
            ("dockcheck", _) => {
                eprintln!("dockcheck: note = {:?}", self.note);
                None
            }
            // The next start: did all three come back?
            ("quitcheck", k) if self.state.is_none() || !self.nodes.iter().any(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1")) => (k < 40).then_some(("wait", 500)),
            ("quitcheck", 0..=3) => Some(("settle", 500)),
            ("quitcheck", _) => {
                eprintln!("scene: {}", self.scene_report());
                let n = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1"))?;
                let region = n.region.as_ref().and_then(|k| self.regions.iter().find(|r| &r.key == k)).map(|r| r.label.clone());
                let grid = n.saved.grid;
                let ok = region.as_deref() == Some("auth") && grid == Some((70, 18)) && n.minimized;
                eprintln!("B2 {}: t1 in {region:?}, grid {grid:?}, minimized {}", if ok { "PASS" } else { "FAIL" }, n.minimized);
                let archived: Vec<String> = self.archived_cards().iter().map(|c| c.data.text.clone()).collect();
                // quitmove archives the first "Note" card it finds.
                let ok = !archived.is_empty() && !self.show_minimap;
                eprintln!("B2 others {}: archived {archived:?}, minimap shown {}", if ok { "PASS" } else { "FAIL" }, self.show_minimap);
                None
            }
            // B1 and the smaller fixes, on a core joined to machine "b".
            ("fixcheck", k) if k < 40 && (self.state.is_none() || !self.machines.get("b").and_then(|r| r.info.as_ref()).is_some_and(|m| m.usable())) => Some(("wait", 500)),
            ("fixcheck", 0..=40) if self.fix_step == 0 => {
                self.fix_step = 1;
                eprintln!("fixcheck start: {}", self.scene_report());
                // N11: a plain child of a shown terminal is shown.
                let child = self.nodes.iter().find(|n| self.term_name(n).is_none() && self.record_of(n).is_some_and(|t| !t.labels.contains_key("bg")));
                eprintln!("N11 child shown: {:?}", child.and_then(|n| n.addr.as_ref()).map(|a| a.to_string()));
                // B1: pick b in the sidebar, then ⌘T (the palette's New terminal).
                self.pick_machine(battleground_hcclient::Machine::Named("b".into()));
                eprintln!("B1 picked: {} -> current {:?}", self.status, self.current_machine());
                self.run_command(palette::Cmd::NewTerminal, String::new(), cx);
                // And "+ terminal" on b's row.
                self.new_terminal_on(battleground_hcclient::Machine::Named("b".into()), cx);
                // N12: remove exited terminals.
                self.run_command(palette::Cmd::RemoveExited, String::new(), cx);
                eprintln!("N12: {}", self.status);
                Some(("made", 2500))
            }
            ("fixcheck", _) if self.fix_step == 1 => {
                self.fix_step = 2;
                let on_b = self.nodes.iter().filter(|n| n.addr.as_ref().is_some_and(|a| !a.machine.is_local())).count();
                eprintln!("B1 terminals on b: {on_b} | {}", self.scene_report());
                // A click on a local node: ⌘T follows it again.
                let local = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()))?.id;
                self.set_focused_node(Some(local));
                self.target_machine = None;
                eprintln!("B1 after focusing a local node: current {:?}", self.current_machine());
                // N10: a workspace around the unplaced nodes takes them.
                let (w, h) = self.last_viewport;
                let n = self.nodes.iter().find(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()) && n.region.as_ref().is_none_or(|r| r.is_home()))?;
                let c = point(n.pos.x + n.shown_size().width / 2., n.pos.y + n.shown_size().height / 2.);
                self.camera = Camera { pos: point(c.x - w / 2., c.y - h / 2.), zoom: 1.0 };
                self.create_workspace("around".into(), cx);
                Some(("workspace", 2500))
            }
            ("fixcheck", _) if self.fix_step == 2 => {
                self.fix_step = 3;
                self.demo_fit_all(viewport);
                eprintln!("N10: {}", self.scene_report());
                Some(("end", 500))
            }
            // The connection fails (`Change::Failed`, as the state tells it):
            // the canvas stays, dimmed, and typing says why keys aren't sent.
            ("failed", k) if k < 40 && self.state.is_none() && self.fix_step == 0 => Some(("wait", 500)),
            ("failed", k) if k < 60 => {
                if self.fix_step == 0 {
                    self.fix_step = 1;
                    eprintln!("failed before: {}", self.scene_report());
                    self.on_changes(vec![battleground_state::Change::Failed { why: "scripted failure".into() }], cx);
                }
                let dimmed = self.regions.iter().filter(|r| matches!(r.access, Access::Dimmed(_))).count();
                eprintln!(
                    "failed {k}: state={} hc={} regions={} dimmed={dimmed} nodes={} status={:?}",
                    self.state.is_some(),
                    self.hc.is_some(),
                    self.regions.len(),
                    self.nodes.len(),
                    self.status
                );
                if self.fix_step == 1
                    && let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1" && a.machine.is_local()))
                {
                    self.fix_step = 2;
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    if let NodeKind::Terminal { session } = self.nodes[i].kind {
                        self.terminals[session].commit_text("echo while-down", None);
                    }
                    self.after_input();
                    eprintln!("failed: typed while down; status={:?}", self.status);
                }
                if self.state.is_some() && self.fix_step == 2 {
                    self.fix_step = 3;
                    eprintln!("failed after: {}", self.scene_report());
                }
                (self.fix_step < 3).then_some(("failed", 500))
            }
            // ⌘Q while a write to machine b is slow (its line frozen from outside).
            ("quitslow", k) if k < 40 && (self.state.is_none() || !self.machines.get("b").and_then(|r| r.info.as_ref()).is_some_and(|m| m.usable())) => Some(("wait", 500)),
            ("quitslow", _) if self.fix_step == 0 => {
                self.fix_step = 1;
                eprintln!("quitslow: FREEZE NOW");
                Some(("freeze", 1500))
            }
            ("quitslow", _) => {
                eprintln!("quitslow before: {}", self.scene_report());
                let i = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.to_string() == "b/t1"))?;
                self.nodes[i].pos = point(self.nodes[i].pos.x - 900., 3000.);
                self.save_layout(i);
                eprintln!("quitslow: moved b/t1 out to b's home; quitting ({} writes in flight)", self.writes.in_flight());
                None
            }
            // Put the first remote terminal into the workspace "made-here".
            ("placeb", 0) => {
                let i = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| !a.machine.is_local()))?;
                let r = self.regions.iter().find(|r| r.label == "made-here")?;
                self.nodes[i].pos = point(r.pos.x + 400., r.pos.y + 300.);
                self.save_layout(i);
                Some(("placed", 2500))
            }
            ("placeb", 1) => {
                eprintln!("scene: {}", self.scene_report());
                None
            }
            // The core restarts under the app: terminals come back and take typing.
            ("restart", k) if k < 24 => {
                let local: Vec<String> = self
                    .nodes
                    .iter()
                    .filter_map(|n| {
                        let a = n.addr.as_ref()?;
                        let kind = match &n.kind {
                            NodeKind::Terminal { .. } if self.links.contains_key(a) => "attached",
                            NodeKind::Terminal { .. } => "detached",
                            _ => "placeholder",
                        };
                        Some(format!("{a}:{kind}"))
                    })
                    .collect();
                eprintln!("restart {k}s: state={} {local:?} status={:?}", self.state.is_some(), self.status);
                if k == 23
                    && let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.id == "t1"))
                    && let NodeKind::Terminal { session } = self.nodes[i].kind
                {
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    self.terminals[session].commit_text("echo after-restart", None);
                    let enter = Self::synth_key("enter", Some("\n"), false).keystroke;
                    self.terminals[session].key_down(&enter);
                    self.after_input();
                    eprintln!("restart: typed; status={:?}", self.status);
                }
                Some(("restart", 1000))
            }
            // Start-up with a slow machine: what is usable, second by second.
            ("watch", k) if k < 20 => {
                let local: Vec<String> = self
                    .nodes
                    .iter()
                    .filter(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()))
                    .map(|n| format!("{}:{}", n.addr.as_ref().map(|a| a.to_string()).unwrap_or_default(), matches!(n.kind, NodeKind::Terminal { .. })))
                    .collect();
                eprintln!("watch {k}s: state={} local attached={local:?} status={:?}", self.state.is_some(), self.status);
                if k == 1
                    && let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| a.machine.is_local()) && matches!(n.kind, NodeKind::Terminal { .. }))
                    && let NodeKind::Terminal { session } = self.nodes[i].kind
                {
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    self.terminals[session].commit_text("echo typed-while-reading", None);
                    let enter = Self::synth_key("enter", Some("\n"), false).keystroke;
                    self.terminals[session].key_down(&enter);
                    self.after_input();
                    eprintln!("watch: typed into a local terminal; status={:?}", self.status);
                }
                Some(("watch", 1000))
            }
            // Watch the canvas while a machine's line goes and comes back.
            ("link", k) if k < 40 => {
                if k == 0 {
                    self.demo_fit_all(viewport);
                }
                // Type into the remote terminal every step.
                if let Some(i) = self.nodes.iter().position(|n| n.addr.as_ref().is_some_and(|a| !a.machine.is_local()))
                    && let NodeKind::Terminal { session } = self.nodes[i].kind
                {
                    let id = self.nodes[i].id;
                    self.set_focused_node(Some(id));
                    self.terminals[session].commit_text(&format!("{k} "), None);
                    self.after_input();
                }
                if k % 5 == 0 {
                    eprintln!("scene {k}: {} | {}", self.status, self.scene_report());
                }
                Some(("link", 500))
            }
            _ => None,
        }
    }
}

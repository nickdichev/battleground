//! Making terminals and cards: a login shell, an agent, a browser or a card, where they
//! go and which takes the focus, and the machine a new thing goes on.

use std::collections::BTreeMap;

use battleground_config::ShellCwd;
use battleground_hcclient::{Addr, Machine, Spec, TerminalInfo};
use battleground_state::attention::LOGIN_SHELL;
use battleground_state::launch::{AgentLaunch, ParentKind, agent_spec};
use battleground_state::{self as st, NewCard};
use gpui::{Context, Point, point};
use serde_json::Value;

use super::hosts::{CARD_SIZE, DEFAULT_GRID};
use super::{CanvasView, writes};
use crate::remote;

/// What [`CanvasView::create_or`] does when herdr-core could not start the terminal.
type CreateFailed = Box<dyn FnOnce(&mut CanvasView, String)>;

/// How Claude's hooks run `bgr` on the machine the agent starts on: the `bgr`
/// built next to the app here, the one on `PATH` elsewhere.
fn agent_hook_command(m: &Machine, agent: &[String]) -> String {
    let name = battleground_harness::for_argv(agent).name();
    let exe = m.is_local().then(|| std::env::current_exe().ok()).flatten().map(|p| p.with_file_name("bgr")).filter(|p| p.exists());
    match exe {
        Some(p) => format!("{} hook {name}", battleground_state::launch::shell_word(&p.display().to_string())),
        None => format!("bgr hook {name}"),
    }
}

/// The terminal the app starts for an agent: the same path as `bgr spawn`
/// (hooks, the prompt's place, a worker's note and the resume record), inside
/// the user's login shell, and a worker's parent named by id.
fn app_agent_spec(
    m: Machine,
    agent: Vec<String>,
    prompt: String,
    name: String,
    role: &str,
    parent: Option<Addr>,
    cwd: Option<String>,
) -> Result<Spec, battleground_state::launch::LaunchError> {
    let hook_command = agent_hook_command(&m, &agent);
    let launch = AgentLaunch {
        machine: m,
        argv: agent,
        prompt: Some(prompt),
        cwd,
        name: Some(name),
        role: Some(role.to_string()),
        parent,
        parent_kind: ParentKind::Of,
        hook_command: Some(hook_command),
        login_shell: true,
        ..Default::default()
    };
    agent_spec(launch).map(|(spec, _, warnings)| {
        // What `bgr spawn` prints on stderr (a `--settings` in the config's
        // `agent` passed without Battleground's hooks), the app logs.
        for w in warnings {
            eprintln!("agent launch: {}", battleground_state::clean(&w));
        }
        spec
    })
}

impl CanvasView {
    // ----- making things -----

    /// A login shell on `m`, at `pos` (`None`: placed automatically).
    pub(super) fn create_session(&mut self, m: Machine, pos: Option<Point<f32>>, cx: &mut Context<Self>) {
        let argv: Vec<String> = match &crate::settings::get().shell {
            // The configured shell is this machine's; other machines use their own.
            Some(shell) if m.is_local() => vec![shell.clone(), "-l".into()],
            _ => LOGIN_SHELL.iter().map(|s| s.to_string()).collect(),
        };
        // `shell cwd=`. Home: `create` gives a local one $HOME, and another
        // machine's shell starts in its own home.
        match crate::settings::get().shell_cwd {
            ShellCwd::Home => self.create(pos, Spec { machine: m, argv, ..Default::default() }, cx),
            ShellCwd::Project => {
                // The project's folder is this machine's: elsewhere, home.
                let cwd = m.is_local().then(|| self.project_dir()).flatten();
                self.create(pos, Spec { machine: m, argv, cwd, ..Default::default() }, cx);
            }
            ShellCwd::Focused => {
                // In the folder the focused terminal is in now, when it is on
                // that machine. Asked fresh: a `cd` in its shell sends no event.
                let focused = self.focused_node.and_then(|id| self.node_index(id)).and_then(|i| self.record_of(&self.nodes[i])).filter(|t| t.addr.machine == m);
                let Some(t) = focused else {
                    self.create(pos, Spec { machine: m, argv, ..Default::default() }, cx);
                    return;
                };
                let (addr, known) = (t.addr.clone(), cwd_of(t));
                let Some(c) = self.hc.clone() else {
                    // Not connected: `create` says so and starts nothing (the
                    // headless tests keep what it would have started).
                    self.create(pos, Spec { machine: m, argv, cwd: known, ..Default::default() }, cx);
                    return;
                };
                // Onto the canvas on screen now (the keyboard may move to the other split meanwhile).
                let project = self.project.clone();
                self.run(cx, async move { c.get(&addr).await }, move |v, r, cx| {
                    let cwd = r.ok().as_ref().and_then(cwd_of).or(known);
                    v.create_on(project, pos, Spec { machine: m, argv, cwd, ..Default::default() }, None, cx);
                });
            }
        }
    }

    /// The project on screen's folder (`project NAME dir=…`), by its name
    /// (exactly, else ignoring case).
    pub(super) fn project_dir(&self) -> Option<String> {
        let name = self.project_name(self.project.as_ref());
        let dirs = &crate::settings::get().projects;
        let p = dirs.iter().find(|p| p.name == name).or_else(|| dirs.iter().find(|p| p.name.eq_ignore_ascii_case(&name)))?;
        Some(battleground_config::expand_home(&p.dir))
    }

    /// Start a terminal. `pos` None: place it like an agent's spawn (next
    /// to its parent, if it has one).
    pub(super) fn create(&mut self, pos: Option<Point<f32>>, spec: Spec, cx: &mut Context<Self>) {
        let project = self.project.clone();
        self.create_on(project, pos, spec, None, cx);
    }

    /// [`create`](Self::create), and `failed` gets the reason (already
    /// cleaned) if herdr-core could not start it (a program not installed).
    pub(super) fn create_or(&mut self, pos: Option<Point<f32>>, spec: Spec, failed: impl FnOnce(&mut Self, String) + 'static, cx: &mut Context<Self>) {
        let project = self.project.clone();
        self.create_on(project, pos, spec, Some(Box::new(failed)), cx);
    }

    /// Start a terminal; one placed at `pos` goes on `project`'s canvas (the
    /// one on screen when it was asked for).
    fn create_on(&mut self, project: Option<st::RegionKey>, pos: Option<Point<f32>>, mut spec: Spec, failed: Option<CreateFailed>, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::Create { machine: spec.machine.clone(), argv: spec.argv.clone(), cwd: spec.cwd.clone(), pos, project, from: self.focused_node });
            self.status = "Not connected to herdr-core yet".into();
            return;
        };
        if let Some(w) = spec.machine.on().and_then(|m| remote::link_word(self.hc.as_ref().and_then(|c| c.machine(m)).as_ref())) {
            self.status = format!("{} is {w}", self.machine_label(&spec.machine));
            return;
        }
        // Marks terminals Battleground made, so it lists and cleans up only these.
        spec.labels.insert("bg".into(), "1".into());
        // A shell comes back in the same folder if the program is lost (crash, reboot).
        spec.keep = true;
        // Agents talk with mail, not hc's notes; workers outlive their orchestrator.
        spec.no_notify = true;
        spec.outlive_parent = true;
        spec.size.get_or_insert(DEFAULT_GRID);
        // The last one: terminal-browser asks the terminal whether it can show
        // Kitty images. herdr-core answers for us and says no, though we draw them.
        for (k, v) in [("TERM", "xterm-256color"), ("COLORTERM", "truecolor"), ("TERM_PROGRAM", "battleground"), ("PIXEL_SKIP_GRAPHICS_CHECK", "1")] {
            spec.env.entry(k.into()).or_insert_with(|| v.into());
        }
        if spec.machine.is_local() {
            spec.cwd = spec.cwd.or_else(|| std::env::var("HOME").ok());
            // `bgr` is built next to the app.
            if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
                let path = std::env::var("PATH").unwrap_or_default();
                spec.env.entry("PATH".into()).or_insert_with(|| format!("{}:{path}", dir.display()));
            }
        }
        // The focus it was asked for from: if that changes first, it stays.
        let from = self.focused_node;
        self.run(cx, async move { c.create(&spec).await }, move |v, r, cx| match r {
            Ok(t) => v.created(t, pos, project, from, cx),
            Err(e) => {
                let why = remote::clean(&e.to_string());
                v.status = format!("start: {why}");
                if let Some(failed) = failed {
                    failed(v, why);
                }
            }
        });
    }

    /// herdr-core started a terminal `create_on` asked for: `pos` and
    /// `project` are where it was asked for, `from` the focus then.
    pub(super) fn created(&mut self, t: TerminalInfo, pos: Option<Point<f32>>, project: Option<st::RegionKey>, from: Option<usize>, cx: &mut Context<Self>) {
        let a = t.addr.clone();
        self.records.insert(a.clone(), t);
        // It takes the focus once it is attached and placed (the
        // attach may have won the race; the placing comes later),
        // unless `terminal focus-new=#false`.
        if crate::settings::get().focus_new {
            self.focus_new = Some((a.clone(), from));
        }
        if let Some(p) = pos {
            self.pending_project.insert(a.clone(), project);
            self.pending_pos.insert(a.clone(), p);
            self.place_new(a, p, cx);
        }
        self.try_focus_new();
        self.canvas_dirty = true;
    }
    /// The terminal made here last takes the focus (and comes on screen)
    /// once it is attached and placed: not before its position and project
    /// are applied, or the camera would go to where it was first drawn.
    /// One that can't take the keys then (on another canvas, minimized,
    /// behind a maximized node) doesn't, and the focus stays where it is;
    /// so does a focus moved since (a click, the palette, a key).
    pub(super) fn try_focus_new(&mut self) {
        // Judged in the split with the keyboard (a sync can run while the
        // other split's fields are swapped in).
        if !self.has_keyboard() {
            return;
        }
        let Some((a, from)) = self.focus_new.clone() else { return };
        let node = self.terminal_node(&a).and_then(|id| self.node_index(id));
        let seen = NewFocusSeen {
            focus_moved: self.focused_node != from,
            node: node.is_some(),
            attached: self.is_attached(&a),
            placed: !self.pending_pos.contains_key(&a) && !self.pending_project.contains_key(&a),
            shown: node.is_some_and(|i| self.shown(&self.nodes[i])),
            minimized: node.is_some_and(|i| self.nodes[i].minimized),
            behind_maximized: node.is_some_and(|i| self.maximized.as_ref().is_some_and(|m| m.node != self.nodes[i].id)),
        };
        match new_focus(&seen) {
            NewFocus::Wait => {}
            NewFocus::Drop => self.focus_new = None,
            NewFocus::Focus => {
                self.focus_new = None;
                // As if clicked: a `done` in it counts as seen.
                let id = self.nodes[node.expect("Focus needs the node")].id;
                self.focus_and_reveal(id);
            }
        }
    }

    /// Give a terminal made here a real entry where it was put.
    pub(super) fn place_new(&mut self, a: Addr, p: Point<f32>, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            // Placed once the documents are read (`watching`).
            self.place_later.insert(a, p);
            return;
        };
        let Some(r) = s.node_of(&a) else { return };
        let (w, h) = (DEFAULT_GRID.0 as f32 * self.cell.0, DEFAULT_GRID.1 as f32 * self.cell.1);
        let center = (p.x as f64 + w as f64 / 2., p.y as f64 + h as f64 / 2.);
        // Into the project it was made in (the one on screen then).
        let project = self.pending_project.get(&a).cloned().unwrap_or_else(|| self.project.clone());
        let lanes = [writes::node_lane(&r), writes::FLUSH_LANE.to_string()];
        self.run_write(
            cx,
            format!("the place of {a}"),
            &lanes,
            async move {
                let target = s.canvas().drop_target_in(center.0, center.1, project.as_ref()).unwrap_or_else(|| st::RegionKey::home(a.machine.clone()));
                s.place(&r, &target, Some((p.x as f64, p.y as f64))).await
            },
            |v, r, _| {
                if let Err(e) = r {
                    v.status = format!("Not placed: {}", remote::clean(&e.to_string()));
                }
            },
        );
    }

    /// Start Claude Code in a login shell on `m` (Start agent ▸ picks it).
    /// With an orchestrator on `m` focused, the new agent is its worker and
    /// goes next to it; otherwise it goes in the middle of the view.
    pub(super) fn start_agent_on(&mut self, orchestrator: bool, prompt: String, m: Machine, cx: &mut Context<Self>) {
        self.start_agent_at(orchestrator, prompt, None, m, cx);
    }

    /// An agent on this machine working in `dir`, on its own (no parent).
    pub(super) fn start_agent_in(&mut self, prompt: String, dir: String, cx: &mut Context<Self>) {
        self.start_agent_at(false, prompt, Some(dir), Machine::Local, cx);
    }

    fn start_agent_at(&mut self, orchestrator: bool, prompt: String, dir: Option<String>, m: Machine, cx: &mut Context<Self>) {
        if self.hc.is_none() {
            self.status = "No herdr-core (not connected yet)".into();
            return;
        }
        let focused = self.focused_node.and_then(|id| self.node_index(id)).map(|ni| &self.nodes[ni]);
        let focused_rec = focused.filter(|n| n.addr.as_ref().is_some_and(|a| a.machine == m)).and_then(|n| self.record_of(n)).cloned();
        let parent = focused_rec.as_ref().filter(|t| dir.is_none() && !orchestrator && t.labels.get("bg.role").map(String::as_str) == Some("orchestrator")).map(|t| t.addr.clone());
        let role = if orchestrator {
            "orchestrator"
        } else if parent.is_some() {
            "worker"
        } else {
            "agent"
        };
        let count = self.records.values().filter(|t| t.addr.machine == m && t.labels.get("bg.role").map(String::as_str) == Some(role)).count();
        let short = match role {
            "orchestrator" => "orch",
            r => r,
        };
        let agent = crate::settings::get().agent.clone();
        let name = format!("{short}-{}", count + 1);
        // Work where it was asked to, else where the focused agent works.
        let cwd = dir.or_else(|| focused_rec.and_then(|t| t.foreground.map(|f| f.cwd).filter(|p| !p.is_empty()).or(Some(t.cwd)).filter(|p| !p.is_empty())));
        let spec = match app_agent_spec(m, agent, prompt, name.clone(), role, parent.clone(), cwd) {
            Ok(spec) => spec,
            Err(e) => {
                self.status = format!("Not started: {e}");
                return;
            }
        };
        let pos = if parent.is_some() {
            None
        } else {
            let (w, h) = self.last_viewport;
            let c = self.camera.screen_to_world(point(w / 2., h / 2.));
            Some(point(c.x - 300., c.y - 200.))
        };
        self.status = format!("Starting {role} {name}…");
        self.create(pos, spec, cx);
    }

    /// Open terminal-browser in a new node. It always runs on this machine:
    /// it needs a local, headed session (over ssh it lags). When a node on
    /// another machine is focused, its network requests go through that
    /// machine (`--ssh`), so `localhost:3000` is the remote agent's dev server.
    pub(super) fn start_browser(&mut self, url: String, cx: &mut Context<Self>) {
        if self.hc.is_none() {
            self.status = "No herdr-core (not connected yet)".into();
            return;
        }
        let url = match url.trim() {
            "" => crate::settings::get().browser.home.clone(),
            u if u.chars().all(|c| c.is_ascii_digit()) => format!("localhost:{u}"),
            u => u.to_string(),
        };
        let remote = self.focused_node.and_then(|id| self.node_index(id)).and_then(|ni| self.nodes[ni].addr.clone()).and_then(|a| a.machine.on().map(String::from));
        // The ssh destination: from the config, else the one hc dials.
        let dest = remote.and_then(|m| {
            self.machines
                .get(&m)
                .and_then(|r| r.ssh.clone())
                .or_else(|| self.hc.as_ref().and_then(|c| c.machine(&m)).filter(|i| !i.via && !i.target.is_empty()).map(|i| (i.target, None)))
        });
        let (via, port) = match dest {
            Some((d, p)) => (Some(d), p),
            None => (None, None),
        };
        let mut argv =
            vec!["/bin/sh".to_string(), "-c".into(), r#"exec "${SHELL:-/bin/sh}" -lc 'exec terminal-browser open "$@"' terminal-browser "$@""#.into(), "sh".into(), url.clone()];
        if let Some(target) = &via {
            argv.extend(["--ssh".to_string(), target.clone()]);
        }
        let count = self.records.values().filter(|t| t.labels.get("bg.tags").is_some_and(|g| g.split(',').any(|x| x == "browser"))).count();
        let b = &crate::settings::get().browser;
        let mut labels = BTreeMap::new();
        labels.insert("bg.name".to_string(), format!("browser-{}", count + 1));
        labels.insert("bg.tags".to_string(), "browser".to_string());
        let spec = Spec { machine: Machine::Local, argv, labels, size: Some((b.cols, b.rows)), ..Default::default() };
        let (w, h) = self.last_viewport;
        let c = self.camera.screen_to_world(point(w / 2., h / 2.));
        self.status = match (via, port) {
            // terminal-browser's --ssh takes user@host only.
            (Some(t), Some(p)) => {
                format!("Opening {url} (through {}; its port {} isn't passed: terminal-browser takes no port, so set it in ~/.ssh/config)…", remote::clean(&t), remote::clean(&p))
            }
            (Some(t), None) => format!("Opening {url} (through {})…", remote::clean(&t)),
            (None, _) => format!("Opening {url}…"),
        };
        self.create(Some(point(c.x - 480., c.y - 300.)), spec, cx);
    }

    /// A card: pinned to the focused terminal when `pin` (and one is focused),
    /// else in the middle of the view.
    pub(super) fn add_card(&mut self, color: &str, text: String, pin: bool, cx: &mut Context<Self>) {
        self.add_card_then(color, text, pin, None, cx);
    }

    /// A new card; `then`: start typing into it once it is on the canvas.
    pub(super) fn add_card_then(&mut self, color: &str, text: String, pin: bool, then: Option<super::cardedit::Editing>, cx: &mut Context<Self>) {
        let target = if pin { self.focused_node.and_then(|id| self.node_index(id)).and_then(|ni| self.nodes[ni].addr.clone()) } else { None };
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(super::writes::Unsent::NewCard { color: color.into(), text: text.clone(), pinned_to: target.clone(), then });
            self.status = "Not connected to herdr-core yet".into();
            return;
        };
        let mut new = NewCard { text, color: color.into(), size: Some((CARD_SIZE.0 as f64, CARD_SIZE.1 as f64)), ..Default::default() };
        let on = match &target {
            Some(a) => {
                // New pins fan out above the node's top-right corner.
                let anchor = self.terminal_node(a).and_then(|id| self.node_index(id));
                let (aw, k) =
                    anchor.map(|ai| (self.nodes[ai].size.width, self.nodes.iter().filter(|n| n.pin.is_some_and(|p| p.anchor == self.nodes[ai].id)).count())).unwrap_or((600., 0));
                let dx = aw - CARD_SIZE.0 - 12. - k as f32 * (CARD_SIZE.0 + 10.);
                new.pin = Some((a.id.clone(), dx as f64, (-CARD_SIZE.1 + 8.) as f64));
                a.machine.clone()
            }
            None => {
                let (vw, vh) = self.last_viewport;
                let p = self.camera.screen_to_world(point(vw / 2. - CARD_SIZE.0 / 2., vh / 2. - CARD_SIZE.1 / 2.));
                let center = (p.x as f64 + CARD_SIZE.0 as f64 / 2., p.y as f64 + CARD_SIZE.1 as f64 / 2.);
                let r = s.canvas().drop_target_in(center.0, center.1, self.project.as_ref()).unwrap_or_else(|| st::RegionKey::home(Machine::Local));
                let m = r.machine.clone();
                new.region = Some((r, Some((p.x as f64, p.y as f64))));
                m
            }
        };
        self.run_write(cx, "a card", &[], async move { s.add_card(&on, new).await }, move |v, r, cx| match r {
            Ok(card) => {
                if let Some(what) = then {
                    v.edit_when_made(card, what);
                    v.start_pending_edit(cx);
                }
            }
            Err(e) => {
                v.status = format!("card: {}", remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    pub(super) fn remove_node(&mut self, node_id: usize) {
        if let Some(ni) = self.node_index(node_id) {
            if self.focused_node == Some(node_id) {
                self.set_focused_node(None);
            }
            if self.maximized.as_ref().is_some_and(|m| m.node == node_id) {
                self.restore_maximized();
            }
            self.selected.retain(|&id| id != node_id);
            self.drag = None;
            // Its terminal session goes with it (emulator, scrollback, images).
            let n = super::sessions::take_node(&mut self.nodes, &mut self.terminals, ni);
            if let Some(k) = &n.key {
                self.node_keys.remove(k);
            }
            if let Some(a) = &n.addr {
                self.links.remove(a);
                #[cfg(test)]
                self.offline.remove(a);
            }
        }
    }

    /// The machine a new thing should go on: the one picked in the
    /// sidebar (until a node is clicked), else the focused node's, else the
    /// one whose region is under the view center, else this machine.
    pub(super) fn current_machine(&self) -> Machine {
        if let Some(m) = &self.target_machine {
            return m.clone();
        }
        // Locked: there, while hc still knows that machine.
        if let Some(m) = self.locked_machine.as_ref().filter(|m| m.on().is_none_or(|n| self.machines.contains_key(n))) {
            return m.clone();
        }
        let focused = self.focused_node.and_then(|id| self.node_index(id));
        let (w, h) = self.last_viewport;
        let c = self.camera.screen_to_world(point(w / 2., h / 2.));
        focused
            .and_then(|ni| self.nodes[ni].addr.as_ref().map(|a| a.machine.clone()).or_else(|| self.nodes[ni].card.as_ref().map(|c| c.machine.clone())))
            .or_else(|| self.regions.iter().rev().find(|r| super::workspaces::contains(r, c)).map(|r| r.key.machine.clone()))
            .unwrap_or(Machine::Local)
    }

    /// The ⌘T pill on a MACHINES row: new terminals always go to that
    /// machine (`None`: back to following the focused node). Saved in
    /// `bg-view` as `new_terminals`.
    pub(super) fn lock_machine(&mut self, m: Option<Machine>, cx: &mut Context<Self>) {
        self.status = match &m {
            Some(m) => format!("New terminals and agents: always on {} (click its ⌘T again to follow the focused node)", self.machine_label(m)),
            None => "New terminals and agents: on the focused node's machine".into(),
        };
        self.locked_machine = m.clone();
        self.target_machine = None;
        let v = match &m {
            None => Value::Null,
            Some(Machine::Local) => Value::from("local"),
            Some(Machine::Named(n)) => Value::from(n.as_str()),
        };
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::View { key: "new_terminals", value: v });
            return;
        };
        self.run_write(cx, "the view", &[writes::VIEW_LANE.to_string()], async move { s.set_view("new_terminals", v).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("Not saved: {}", remote::clean(&e.to_string()));
            }
        });
    }

    /// A MACHINES row clicked: new terminals and agents go there.
    pub(super) fn pick_machine(&mut self, m: Machine) {
        self.status = format!("⌘T and new agents go to {} until you focus a node", self.machine_label(&m));
        self.target_machine = Some(m);
    }

    /// "+ terminal" on a MACHINES row: a shell there, in the middle of the view.
    pub(super) fn new_terminal_on(&mut self, m: Machine, cx: &mut Context<Self>) {
        let (w, h) = self.last_viewport;
        let c = self.camera.screen_to_world(point(w / 2., h / 2.));
        self.target_machine = Some(m.clone());
        self.create_session(m, Some(point(c.x - 300., c.y - 200.)), cx);
    }
}

/// What a new terminal's pending focus does now (`try_focus_new`).
#[derive(Debug, PartialEq)]
pub(super) enum NewFocus {
    /// Not attached or not placed yet.
    Wait,
    Focus,
    /// It can't take the keys: the focus stays where it is.
    Drop,
}

/// What `try_focus_new` sees of the new terminal.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct NewFocusSeen {
    /// The focus is no longer where it was when the terminal was asked for.
    pub focus_moved: bool,
    pub node: bool,
    pub attached: bool,
    pub placed: bool,
    pub shown: bool,
    pub minimized: bool,
    pub behind_maximized: bool,
}

pub(super) fn new_focus(s: &NewFocusSeen) -> NewFocus {
    if s.focus_moved {
        NewFocus::Drop
    } else if !(s.node && s.attached && s.placed) {
        NewFocus::Wait
    } else if !s.shown || s.minimized || s.behind_maximized {
        NewFocus::Drop
    } else {
        NewFocus::Focus
    }
}

/// Where a terminal is now: its foreground program's folder, else the one it
/// started in.
fn cwd_of(t: &TerminalInfo) -> Option<String> {
    t.foreground.as_ref().map(|f| f.cwd.clone()).filter(|p| !p.is_empty()).or_else(|| Some(t.cwd.clone())).filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use battleground_hcclient as hc;

    /// What the app starts for a worker: the login shell around what
    /// `bgr spawn` would start, the parent named by id, Battleground's hooks,
    /// the prompt before the user's flags, the note and the resume record.
    #[test]
    fn the_app_starts_a_worker_through_the_shared_launch() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let spec =
            app_agent_spec(Machine::Local, s(&["claude", "--model", "opus"]), "  fix it \n".into(), "worker-1".into(), "worker", Some(Addr::local("t3")), Some("/work".into()))
                .unwrap();
        assert_eq!(spec.argv[..2], s(&["/bin/sh", "-c"])[..]);
        assert_eq!(spec.argv[3], "sh");
        let prog = &spec.argv[4..];
        assert_eq!(prog[0], "claude");
        assert_eq!(prog[1], "--settings");
        assert!(prog[2].contains("hook claude"), "{}", prog[2]);
        assert_eq!(prog[3], "--append-system-prompt");
        assert!(prog[4].contains("started by terminal t3") && prog[4].ends_with(battleground_harness::TRUST_LINE));
        assert_eq!(prog[5], "fix it");
        assert_eq!(prog[6..], s(&["--model", "opus"])[..]);
        assert_eq!(spec.parent, hc::Parent::Of(Addr::local("t3")));
        assert_eq!((spec.cwd.as_deref(), spec.keep, spec.outlive_parent), (Some("/work"), true, true));
        assert_eq!((spec.labels["bg.role"].as_str(), spec.labels["bg.name"].as_str()), ("worker", "worker-1"));
        assert_eq!(spec.env[battleground_harness::ENV_LAUNCH_PROGRAM], "claude");
        assert!(spec.env.contains_key(battleground_harness::ENV_LAUNCH_FLAGS));
    }

    #[test]
    fn the_app_refuses_an_empty_agent_command() {
        assert!(app_agent_spec(Machine::Local, vec![], "hi".into(), "agent-1".into(), "agent", None, None).is_err());
    }

    /// A new terminal waits for its attach and its placing, in either order,
    /// and then takes the focus.
    #[test]
    fn new_focus_waits_for_attach_and_place_in_either_order() {
        let ready = NewFocusSeen { node: true, attached: true, placed: true, shown: true, ..Default::default() };
        // The attach first (it usually wins): the node is still unplaced.
        assert_eq!(new_focus(&NewFocusSeen { placed: false, shown: false, ..ready }), NewFocus::Wait);
        // `create`'s answer first: no node yet, then a node not attached.
        assert_eq!(new_focus(&NewFocusSeen { node: false, attached: false, placed: false, shown: false, ..ready }), NewFocus::Wait);
        assert_eq!(new_focus(&NewFocusSeen { attached: false, ..ready }), NewFocus::Wait);
        assert_eq!(new_focus(&ready), NewFocus::Focus);
    }

    /// One that can't take the keys, or a focus moved since, leaves the focus alone.
    #[test]
    fn new_focus_drops_when_it_cant_take_the_keys() {
        let ready = NewFocusSeen { node: true, attached: true, placed: true, shown: true, ..Default::default() };
        for s in [
            NewFocusSeen { shown: false, ..ready },
            NewFocusSeen { minimized: true, ..ready },
            NewFocusSeen { behind_maximized: true, ..ready },
            NewFocusSeen { focus_moved: true, ..ready },
            // Moved while it still waits: dropped, not held.
            NewFocusSeen { focus_moved: true, attached: false, placed: false, ..ready },
        ] {
            assert_eq!(new_focus(&s), NewFocus::Drop, "{s:?}");
        }
    }
}

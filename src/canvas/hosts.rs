//! Terminals in herdr-core, on this machine and on the machines it reaches.
//! They outlive the app: on launch it attaches to what hc has, and the
//! first paint of each restores its screen.
//!
//! One connection, to this machine's core. Its terminals are listed and
//! attached at once; `State::watch` (which reads every machine's documents
//! and can take a while when one is slow) comes after, and its changes
//! keep the canvas current: terminals, cards and regions made by agents
//! through `bgr` appear live.

use std::collections::BTreeMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_config::ShellCwd;
use battleground_hcclient::{self as hc, Addr, Client, Machine, MachineInfo, Output, Spec, TerminalInfo};
use battleground_state::{self as st, Attention, Change, NewCard, Shown, State};
use battleground_transport::Transports;
use gpui::{ClipboardItem, Context, Hsla, Keystroke, Point, point, rgb};
use serde_json::{Value, json};

use super::{CanvasView, Key, NodeKind, writes};
use crate::remote::{self, HcPty, HostPlan};
use crate::terminal::{CopyRequest, TerminalSession};
use crate::theme;

pub const DEFAULT_GRID: (u16, u16) = (90, 26);
const RETRY: Duration = Duration::from_secs(3);
const ADD_RETRY: Duration = Duration::from_secs(60);
pub const CARD_SIZE: (f32, f32) = (200., 84.);

// Run the host user's own login shell, whatever it is (shared with
// `is_bare_shell`, which knows what it `exec`s).
use battleground_state::attention::LOGIN_SHELL;
use battleground_state::launch::{AgentLaunch, ParentKind, agent_spec};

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

/// Whether a terminal whose program just ended has its pane closed: only with
/// `on-exit="close"`, and only for a plain shell. An agent or a role stays as
/// "exited", and so does a terminal with no record (missing is not proof it
/// is a plain shell).
fn closes_when_finished(on_exit: battleground_config::OnExit, rec: Option<&TerminalInfo>) -> bool {
    on_exit == battleground_config::OnExit::Close && rec.is_some_and(|t| !st::attention::keeps_pane_when_exited(t))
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

/// The status line after a machine is refreshed: its line now and, when it
/// can't be used, what to do (`label` is cleaned already).
fn link_line(label: &str, info: Option<&MachineInfo>, problem: Option<&str>) -> String {
    match (info, remote::link_word(info), problem) {
        (None, _, _) => format!("{label}: not added to herdr-core"),
        (Some(_), None, _) => format!("{label}: connected"),
        (Some(_), Some(w), Some(p)) => format!("{label}: {w} · {}", remote::clean(p)),
        (Some(_), Some(w), None) => format!("{label}: {w}"),
    }
}

pub fn card_color(c: &str) -> Hsla {
    theme::card_tone(c).hsla()
}

fn card_title(c: &str) -> &'static str {
    match c {
        "red" => "Blocked",
        "green" => "Done",
        "blue" => "Todo",
        _ => "Note",
    }
}

/// A card's header text; todo cards show how many items are done.
pub fn card_heading(c: &str, text: &str) -> String {
    if c != "blue" {
        return card_title(c).into();
    }
    let items = st::ops::items(text);
    let done = items.iter().filter(|i| i.0).count();
    format!("Todo {done}/{}", items.len())
}

/// Color for a role chip. Known roles get fixed colors; others are hashed.
pub fn role_color(role: &str) -> Hsla {
    let t = theme::t();
    let c = match role {
        "orchestrator" => t.role_orchestrator,
        "worker" => t.role_worker,
        "reviewer" => t.role_reviewer,
        _ if t.role_other.is_empty() => t.accent,
        _ => t.role_other[role.bytes().map(|b| b as usize).sum::<usize>() % t.role_other.len()],
    };
    rgb(c).into()
}

/// One machine, as the sidebar lists it.
#[derive(Default)]
pub struct MachineRow {
    /// As hc reports it (`None`: not added, or removed).
    pub info: Option<MachineInfo>,
    /// One line with what to do, when it can't be used.
    pub problem: Option<String>,
    /// From the user's config.
    pub configured: bool,
    /// Its ssh destination and port, from the config (the browser's `--ssh`).
    pub ssh: Option<(String, Option<String>)>,
}

/// An attached terminal: its input side, and the generation its reader
/// task checks (a reattach starts a new one).
pub struct TermLink {
    pub pty: Rc<HcPty>,
    pub epoch: u64,
    /// Dropping it stops the reader, which detaches the terminal.
    _stop: async_channel::Sender<()>,
}

impl Drop for TermLink {
    fn drop(&mut self) {
        self.pty.detach();
    }
}

impl CanvasView {
    /// Run `fut` on a background thread, then `done` with its result here.
    pub(super) fn run<R: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        fut: impl Future<Output = R> + Send + 'static,
        done: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let ex = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let r = ex.spawn(fut).await;
            let _ = this.update(cx, |v, cx| {
                done(v, r, cx);
                v.sync_if_dirty(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Like [`Self::run`], after a pause.
    fn later(&self, cx: &mut Context<Self>, wait: Duration, then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |v, cx| {
                then(v, cx);
                v.sync_if_dirty(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn init_hosts(&mut self, cx: &mut Context<Self>) {
        if self.config_note.is_none() {
            self.status = "Connecting to herdr-core…".into();
        }
        cx.on_app_quit(|v: &mut Self, cx| v.on_quit(cx)).detach();
        self.connect(cx);
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        self.run(cx, Client::connect(hc::Options::local(Transports::new())), |v, r, cx| match r {
            Ok(c) => v.connected(Arc::new(c), cx),
            Err(e) => {
                v.status = format!("herdr-core: {} (is `hc` on PATH?); trying again", remote::clean(&e.to_string()));
                v.later(cx, RETRY, |v, cx| v.connect(cx));
            }
        });
    }

    fn connected(&mut self, c: Arc<Client>, cx: &mut Context<Self>) {
        self.hc = Some(c.clone());
        if self.config_note.is_none() || self.status.starts_with("herdr-core:") {
            self.status = "Connected to herdr-core · reading the canvas…".into();
        }
        // This machine's terminals at once: they work while the state is read.
        let c2 = c.clone();
        self.run(cx, async move { c2.list().await }, |v, r, cx| {
            if let Ok(l) = r {
                v.early_terminals(l.terminals, cx);
            }
        });
        self.ensure_hosts(cx);
        self.start_stats(cx);
        self.start_watch(c, cx);
    }

    /// Before the state is read: show and attach this machine's
    /// terminals, unplaced; start a shell on the first run.
    fn early_terminals(&mut self, list: Vec<TerminalInfo>, cx: &mut Context<Self>) {
        if self.state.is_some() {
            return;
        }
        let local: Vec<TerminalInfo> = list.into_iter().filter(|t| t.addr.machine.is_local()).collect();
        let ours = local.iter().filter(|t| t.labels.get("bg").is_some_and(|v| v == "1")).map(|t| t.addr.clone()).collect();
        let shown = shown_terminals(local.iter(), ours);
        if !local.iter().any(|t| t.is_live() && shown.contains(&t.addr)) && !self.created_default && self.last_canvas.is_none() {
            self.created_default = true;
            self.create_session(Machine::Local, None, cx);
        }
        for t in local {
            self.records.insert(t.addr.clone(), t);
        }
        self.canvas_dirty = true;
    }

    fn start_watch(&mut self, c: Arc<Client>, cx: &mut Context<Self>) {
        let c2 = c.clone();
        // Layout is flushed by the app (`flush_layout_soon`), so quitting knows of every write.
        // The app is the one client that relays `bg-sync` between machines.
        let o = st::Options { debounce: writes::NEVER, relay: true, ..Default::default() };
        self.run(cx, async move { State::watch(c2, o).await }, move |v, r, cx| match r {
            Ok((state, events)) => v.watching(state, events, cx),
            Err(e) => {
                v.status = format!("reading the canvas: {}; trying again", remote::clean(&e.to_string()));
                v.later(cx, RETRY, move |v, cx| v.start_watch(c, cx));
            }
        });
    }

    fn watching(&mut self, state: State, events: st::Events, cx: &mut Context<Self>) {
        let now = st_now();
        self.records = state.terminals().into_iter().map(|t| (t.addr.clone(), t)).collect();
        // The first values; `Change::Attention` and the rest keep them current.
        for a in self.records.keys() {
            self.attn.insert(a.clone(), state.attention(a, now));
            self.unread.insert(a.clone(), state.unread(a));
            if state.resume_offered(a) {
                self.offered.insert(a.clone());
            }
        }
        self.state = Some(state.clone());
        self.canvas_dirty = true;
        // Terminals made here before the documents were read.
        for (a, p) in std::mem::take(&mut self.place_later) {
            self.place_new(a, p, cx);
        }
        if self.status.starts_with("Connected to herdr-core") {
            self.status = "Click a terminal to type · scroll or drag to pan · pinch to zoom · ⌘/ for all keys".into();
        }
        cx.spawn(async move |this, cx| {
            while let Some(first) = events.recv().await {
                let mut batch = vec![first];
                while let Some(c) = events.try_recv() {
                    batch.push(c);
                }
                if this.update(cx, |v, cx| v.on_changes(batch, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        self.refresh_machines(cx);
        let s = state.clone();
        self.run(cx, async move { s.view().await }, |v, r, cx| {
            if let Ok(view) = r {
                v.apply_view(&view);
                v.apply_settings_view(&view, cx);
                v.apply_theme_view(&view, cx);
                v.apply_fleet_view(&view, cx);
                // Left by a quit that outran its writes (any app on this
                // core: only a starting app reads or clears it, so a
                // running one never shows or loses another's).
                if let Some(line) = unsaved_note(&view) {
                    v.add_note(line);
                    if let Some(s) = v.state.clone() {
                        v.run_write(cx, "the view", &[writes::VIEW_LANE.to_string()], async move { s.set_view(UNSAVED_KEY, Value::Null).await }, |_, _, _| {});
                    }
                }
            }
        });
        self.refresh_cards(Machine::Local, cx);
    }

    /// The camera and panels from `bg-view`.
    pub(super) fn apply_view(&mut self, view: &Value) {
        // These are the first split's (a split made before they were read
        // stays, on top).
        if self.second_active() {
            self.swap_pane();
        }
        if let Some(b) = view.get("minimap").and_then(Value::as_bool) {
            self.show_minimap = b;
        }
        if let Some(b) = view.get("sidebar").and_then(Value::as_bool) {
            self.show_sidebar = b;
        }
        if let Some(v) = view.get("new_terminals") {
            self.locked_machine = match v.as_str() {
                Some("local") => Some(Machine::Local),
                Some(n) if !n.is_empty() => Some(Machine::Named(n.into())),
                _ => None,
            };
        }
        let c = &view["camera"];
        if let (Some(x), Some(y), Some(z)) = (c["x"].as_f64(), c["y"].as_f64(), c["zoom"].as_f64())
            && x.is_finite()
            && y.is_finite()
            && z.is_finite()
            && z > 0.
        {
            self.camera.pos = point(x as f32, y as f32);
            self.camera.zoom = (z as f32).clamp(crate::camera::MIN_ZOOM, crate::camera::MAX_ZOOM);
            self.view_saved = (self.camera, Instant::now());
        }
        self.apply_project_view(view);
        self.apply_split_view(view);
        self.apply_side_order(view);
        self.apply_side_fold(view);
    }

    /// The camera into `bg-view`, at most once a second.
    pub(super) fn save_camera_soon(&mut self, cx: &mut Context<Self>) {
        if self.state.is_none() || self.camera_pending || self.maximized.is_some() || self.view_saved.0 == self.camera {
            return;
        }
        self.camera_pending = true;
        let wait = Duration::from_secs(1).saturating_sub(self.view_saved.1.elapsed());
        // This split's camera, whichever split has the keyboard by then.
        let second = self.second_active();
        self.later(cx, wait, move |v, cx| {
            // A split closed meanwhile: the one left (which may be this one).
            if v.on_pane(second, |v| v.save_camera_now(cx)).is_none() {
                v.save_camera_now(cx);
            }
        });
    }

    fn save_camera_now(&mut self, cx: &mut Context<Self>) {
        self.camera_pending = false;
        if self.state.is_none() || self.maximized.is_some() || self.view_saved.0 == self.camera {
            return;
        }
        // The second split's camera is in `split`.
        if self.second_active() {
            self.save_split(cx);
            return;
        }
        self.write_camera(cx);
    }

    /// The first split's camera into `bg-view`, now.
    pub(super) fn write_camera(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        self.view_saved = (self.camera, Instant::now());
        let cam = self.camera;
        self.run_write(cx, "the view", &[writes::VIEW_LANE.to_string()], async move { s.set_view("camera", camera_json(cam)).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("View not saved: {}", remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    /// minimap and sidebar into `bg-view`.
    pub(super) fn save_prefs(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if self.second_active() {
                self.save_split(cx);
            } else {
                self.unsent.push(writes::Unsent::View { key: "minimap", value: self.show_minimap.into() });
                self.unsent.push(writes::Unsent::View { key: "sidebar", value: self.show_sidebar.into() });
            }
            self.status = super::sync::STILL_READING.into();
            return;
        };
        // The second split's panels are in `split`.
        if self.second_active() {
            self.save_split(cx);
            return;
        }
        let (m, b) = (self.show_minimap, self.show_sidebar);
        self.run_write(
            cx,
            "the view",
            &[writes::VIEW_LANE.to_string()],
            async move {
                s.set_view("minimap", m.into()).await?;
                s.set_view("sidebar", b.into()).await
            },
            |v, r, _| {
                if let Err(e) = r {
                    v.status = format!("View not saved: {}", remote::clean(&e.to_string()));
                    v.stop_quitting();
                }
            },
        );
    }

    /// A line for the dismissable box (under any already there).
    pub(super) fn add_note(&mut self, line: String) {
        self.note = Some(match self.note.take() {
            Some(n) => format!("{n}\n{line}"),
            None => line,
        });
    }

    /// On quit: what is still being written is noted first (the app may
    /// be cut off), then the queued layout and the camera, within gpui's
    /// quit timeout. The Dock's Quit and a logout come only here.
    fn on_quit(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let s = self.state.clone();
        let what = self.writes.describe();
        let moved = |v: &mut Self| (v.camera != v.view_saved.0 && v.maximized.is_none()).then_some(v.camera);
        let cam = self.on_pane(false, moved).flatten();
        let split = self.on_pane(true, moved).flatten().map(|_| self.split_json());
        cx.background_executor().spawn(async move {
            if let Some(s) = s {
                if !what.is_empty() {
                    // Joined with another app's note, if it left one unread.
                    let mut all = s.view().await.ok().map(|v| unsaved_list(&v)).unwrap_or_default();
                    all.extend(what);
                    all.dedup();
                    #[cfg(feature = "screenshot")]
                    eprintln!("quit: unsaved noted: {all:?}");
                    let _ = s.set_view(UNSAVED_KEY, json!({"ms": st_now(), "what": all})).await;
                }
                let _ = s.flush().await;
                if let Some(cam) = cam {
                    let _ = s.set_view("camera", camera_json(cam)).await;
                }
                if let Some(split) = split {
                    let _ = s.set_view("split", split).await;
                }
            }
        })
    }

    // ----- machines -----

    /// Configured hosts become hc machines, added when missing. Nothing is
    /// ever installed on a host.
    fn ensure_hosts(&mut self, cx: &mut Context<Self>) {
        for plan in HostPlan::configured() {
            let row = self.machines.entry(plan.name.clone()).or_default();
            row.configured = true;
            row.ssh = plan.ssh.clone();
            // One attempt (or retry chain) per host, across reconnects.
            if self.adding.insert(plan.name.clone()) {
                self.ensure_host(plan, cx);
            }
        }
    }

    fn ensure_host(&mut self, plan: HostPlan, cx: &mut Context<Self>) {
        self.add_host(plan, true, cx);
    }

    /// Add a configured host unless hc has it. `chain`: this is the host's
    /// one attempt or retry chain (it owns `adding` and tries again later);
    /// otherwise a single extra try now (a refresh while a retry waits).
    fn add_host(&mut self, plan: HostPlan, chain: bool, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else {
            // Not connected: `connected` starts it again.
            if chain {
                self.adding.remove(&plan.name);
            }
            return;
        };
        let name = plan.name.clone();
        let reach = plan.reach.clone();
        self.run(
            cx,
            async move {
                match reach {
                    Ok((reach, session)) => c.ensure_machine(&name, &reach, session.as_deref()).await.map_err(Ok),
                    // Can't be added by the app; fine if hc has it already.
                    Err(why) => match c.machines().await {
                        Ok(ms) => ms.into_iter().find(|m| m.name == name).map(hc::Ensured::Existing).ok_or(Err(why)),
                        Err(e) => Err(Ok(e)),
                    },
                }
            },
            move |v, r, cx| {
                let row = v.machines.entry(plan.name.clone()).or_default();
                let with_note = |line: String| match &plan.note {
                    Some(n) => format!("{line} {n}"),
                    None => line,
                };
                let mut retry = false;
                match r {
                    Ok(e) => {
                        let info = e.machine().clone();
                        row.problem = remote::machine_problem(&info).map(with_note);
                        if let hc::Ensured::Added(_) = e {
                            v.status = format!("Added {} to herdr-core", plan.name);
                        } else if !chain {
                            v.status = link_line(&remote::clean(&plan.name), Some(&info), row.problem.as_deref());
                        }
                        row.info = Some(info);
                    }
                    Err(Err(why)) => {
                        let line = format!("{}: {why}", plan.name);
                        if !chain {
                            v.status = remote::clean(&line);
                        }
                        row.problem = Some(line);
                    }
                    Err(Ok(e)) => {
                        let line = with_note(remote::add_problem(&plan.name, &e));
                        row.problem = Some(line.clone());
                        v.status = line;
                        retry = remote::add_retries(&e);
                    }
                }
                if chain && retry {
                    v.later(cx, ADD_RETRY, move |v, cx| v.ensure_host(plan, cx));
                } else if chain {
                    v.adding.remove(&plan.name);
                }
                v.canvas_dirty = true;
            },
        );
    }

    /// A machine menu's "Refresh connection": ask hc for the machine's line
    /// now and say it, rather than wait for the next change. A configured
    /// host that isn't added is tried again at once (not after the minute a
    /// retry waits). Its terminals may attach again and its cards and
    /// meter are read again. hc reconnects on its own; this only reads.
    pub(super) fn refresh_machine(&mut self, m: Machine, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else {
            self.status = "Not connected to herdr-core yet: trying again".into();
            return;
        };
        let Machine::Named(name) = m.clone() else { return };
        let label = remote::clean(&name);
        self.status = format!("{label}: refreshing…");
        self.attach_failed.retain(|a, _| a.machine != m);
        if let Some(st) = self.board.stats.get_mut(&m) {
            st.error = None;
        }
        let not_added = self.machines.get(&name).is_some_and(|r| r.configured && r.info.is_none());
        if not_added && let Some(plan) = HostPlan::configured().into_iter().find(|p| p.name == name) {
            // A chain already waiting to retry keeps its turn; this is one more try.
            let chain = self.adding.insert(name);
            self.add_host(plan, chain, cx);
            return;
        }
        self.run(cx, async move { c.machines().await }, move |v, r, cx| match r {
            Ok(ms) => {
                let info = ms.into_iter().find(|i| i.name == name);
                let usable = info.as_ref().is_some_and(MachineInfo::usable);
                v.set_machine(&name, info.clone());
                let problem = v.machines.get(&name).and_then(|r| r.problem.clone());
                v.status = link_line(&label, info.as_ref(), problem.as_deref());
                if usable {
                    v.refresh_cards(Machine::Named(name), cx);
                }
            }
            Err(e) => v.status = format!("{label}: not refreshed: {}", remote::clean(&e.to_string())),
        });
    }

    fn refresh_machines(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else { return };
        self.run(cx, async move { c.machines().await }, |v, r, cx| {
            let Ok(ms) = r else { return };
            for m in ms {
                let name = m.name.clone();
                v.set_machine(&name, Some(m));
                v.refresh_cards(Machine::Named(name), cx);
            }
        });
    }

    fn set_machine(&mut self, name: &str, info: Option<MachineInfo>) {
        let row = self.machines.entry(name.to_string()).or_default();
        if let Some(m) = &info {
            row.problem = remote::machine_problem(m).or_else(|| row.problem.take().filter(|_| !m.usable() && row.info.is_none()));
        }
        row.info = info;
        if !row.configured && row.info.is_none() {
            self.machines.remove(name);
            // A pick of a machine that is gone goes with it.
            if self.target_machine.as_ref().and_then(|m| m.on()) == Some(name) {
                self.target_machine = None;
            }
        }
        self.canvas_dirty = true;
    }

    /// How a terminal's machine reads when it can't take input: `None`
    /// when it can.
    pub(super) fn down_word(&self, a: &Addr) -> Option<&'static str> {
        if self.hc.is_none() {
            return Some("reconnecting…");
        }
        let name = a.machine.on()?;
        let info = self.hc.as_ref().and_then(|c| c.machine(name)).or_else(|| self.machines.get(name).and_then(|r| r.info.clone()));
        match remote::link_word(info.as_ref()) {
            None if self.down_terms.contains(a) => Some("reconnecting…"),
            w => w,
        }
    }

    /// The name to show for a machine.
    pub(super) fn machine_label(&self, m: &Machine) -> String {
        match m {
            Machine::Local => "local".into(),
            Machine::Named(n) => remote::clean(n),
        }
    }

    // ----- changes from the documents -----

    pub(super) fn on_changes(&mut self, batch: Vec<Change>, cx: &mut Context<Self>) {
        for c in batch {
            match c {
                Change::Regions { .. } | Change::Region { .. } => self.canvas_dirty = true,
                Change::Cards { machine } => self.refresh_cards(machine, cx),
                Change::Mail { to, from, .. } => {
                    let from = from.and_then(|f| self.terminal_node(&f));
                    if let Some(to) = self.terminal_node(&to) {
                        self.envelopes.push(super::Envelope { from, to, start: Instant::now() });
                    }
                }
                Change::Mailbox { terminal, unread } => {
                    self.unread.insert(terminal, unread);
                }
                Change::Attention { terminal, attention } => self.on_attention(terminal, attention, cx),
                Change::ResumeOffered { terminal } => {
                    self.offered.insert(terminal);
                }
                Change::ResumeWithdrawn { terminal } => {
                    self.offered.remove(&terminal);
                }
                Change::Restored { terminal, result } => {
                    self.status = match result {
                        Ok(()) => format!("Resumed in {terminal}"),
                        Err(e) => format!("Resume in {terminal}: {}; it is a shell in the last folder", remote::clean(&e.to_string())),
                    }
                }
                Change::Terminal { addr, change } => self.on_terminal(addr, change, cx),
                Change::Machine { name, link } => {
                    let info = self.hc.as_ref().and_then(|c| c.machine(&name));
                    let usable = info.as_ref().is_some_and(|m| m.usable());
                    let gone = link.is_none();
                    self.set_machine(&name, if gone { None } else { info });
                    if usable {
                        // Its terminals can be attached again, its cards read.
                        self.attach_failed.retain(|a, _| a.machine.on() != Some(name.as_str()));
                        self.refresh_cards(Machine::Named(name), cx);
                    }
                }
                Change::WriteFailed { what, error } => {
                    // "layout of <node key>": named as the canvas names it.
                    let of = what.strip_prefix("layout of ").map(st::NodeRef::parse);
                    // A widget's (its frame, filter or pins): what was
                    // written to it is no longer drawn over the documents.
                    let widget = of.as_ref().is_some_and(|r| self.fleet.cfg_pending.remove(r).is_some());
                    let what = match of.map(Key::Node).and_then(|k| self.node_by_key(&k)).and_then(|id| self.node_index(id)) {
                        Some(i) => format!("the layout of {}", self.nodes[i].addr.as_ref().map(|a| self.addr_name(a)).unwrap_or_else(|| self.nodes[i].title.clone())),
                        None => remote::clean(&what),
                    };
                    self.status = format!("Not saved: {what}: {}", remote::clean(&error.to_string()));
                    #[cfg(feature = "screenshot")]
                    eprintln!("write refused: {}", self.status);
                    self.release_holds();
                    if widget {
                        self.relayout_widgets();
                    }
                    self.stop_quitting();
                }
                Change::Resynced => {
                    if let Some(s) = &self.state {
                        self.records = s.terminals().into_iter().map(|t| (t.addr.clone(), t)).collect();
                    }
                    self.refresh_cards(Machine::Local, cx);
                    let named: Vec<String> = self.machines.iter().filter(|(_, r)| r.info.as_ref().is_some_and(|m| m.usable())).map(|(n, _)| n.clone()).collect();
                    for n in named {
                        self.refresh_cards(Machine::Named(n), cx);
                    }
                    self.canvas_dirty = true;
                }
                Change::View { value } => self.on_view_open(&value, cx),
                Change::Failed { why } => {
                    self.status = format!("herdr-core: {}; connecting again", remote::clean(&why));
                    self.state = None;
                    self.hc = None;
                    self.links.clear();
                    // The harness's stand-in for the state is its fixed canvas: it goes with
                    // the state, and is what the state last read.
                    #[cfg(test)]
                    {
                        self.last_canvas = self.fixed_canvas.take();
                    }
                    // Drawn from the last read, dimmed, until it is read again.
                    self.canvas_dirty = true;
                    self.later(cx, RETRY, |v, cx| v.connect(cx));
                }
                Change::Ended { why } => {
                    // The watch thread is gone (a panic is in the panic log
                    // too): nothing follows the documents now. The state
                    // stays (its lock recovers from a panic), so edits, the
                    // camera and quit's flush and wait still write straight
                    // to hc, and fail visibly if hc is gone too. Terminals
                    // stay attached. Only a restart reads the documents
                    // again (a retry could panic again).
                    self.status = format!("The canvas stopped updating ({}); restart Battleground", remote::clean(&why));
                    self.add_note(self.status.clone());
                    self.canvas_dirty = true;
                }
            }
        }
        self.sync_if_dirty(cx);
        cx.notify();
    }

    fn on_attention(&mut self, a: Addr, att: Attention, cx: &mut Context<Self>) {
        // Finished while the user is looking at it: already seen.
        let looking = self.user_focused && self.focused_node.is_some_and(|id| self.node_index(id).is_some_and(|i| self.nodes[i].addr.as_ref() == Some(&a)));
        let seen = looking && att.needs_user && att.state == Shown::Done;
        self.attn.insert(a.clone(), att);
        if seen && let Some(s) = self.state.clone() {
            let lanes = [writes::terminal_lane(&a)];
            self.run_write(cx, "what you have seen", &lanes, async move { s.mark_seen(&a).await }, |_, _, _| {});
        }
    }

    fn on_terminal(&mut self, addr: Addr, change: hc::Change, cx: &mut Context<Self>) {
        match change {
            hc::Change::Created(t) => {
                self.records.insert(addr, *t);
                self.canvas_dirty = true;
            }
            hc::Change::Restarted(t) => {
                // A kept terminal came back (a new program): attach again.
                self.records.insert(addr.clone(), *t);
                self.links.remove(&addr);
                self.down_terms.remove(&addr);
                self.attach_failed.remove(&addr);
                self.canvas_dirty = true;
            }
            hc::Change::Removed => {
                // The record goes once the state agrees it is gone (it may
                // ask hc first: a machine taken off says `removed` too).
                self.links.remove(&addr);
                if self.state.as_ref().is_none_or(|s| !s.terminals().iter().any(|t| t.addr == addr)) {
                    self.records.remove(&addr);
                }
                self.canvas_dirty = true;
            }
            hc::Change::Labels(l) => {
                if let Some(t) = self.records.get_mut(&addr) {
                    t.labels = l;
                }
            }
            hc::Change::Title(s) => {
                if let Some(t) = self.records.get_mut(&addr) {
                    t.title = s;
                }
            }
            hc::Change::Size { cols, rows } => {
                if let Some(t) = self.records.get_mut(&addr) {
                    (t.cols, t.rows) = (cols, rows);
                }
            }
            hc::Change::Status(s) => {
                if let Some(t) = self.records.get_mut(&addr) {
                    t.status = s;
                }
            }
            hc::Change::Foreground(f) => {
                if let Some(t) = self.records.get_mut(&addr) {
                    t.foreground = f;
                }
            }
            hc::Change::Finished(x) => {
                if let Some(t) = self.records.get_mut(&addr) {
                    t.state = "finished".into();
                    (t.exit_code, t.signal, t.reason, t.finished_ms) = (x.exit_code, x.signal, x.reason, x.finished_ms);
                }
                self.canvas_dirty = true;
                // Its program ended (e.g. `exit` in a shell): a plain shell's pane goes,
                // as ⌘W would. An agent's or a role's stays as "exited" until
                // closed, and so does any when `terminal on-exit="keep"`.
                if closes_when_finished(crate::settings::get().on_exit, self.records.get(&addr)) && self.terminal_node(&addr).is_some() {
                    self.close_terminal(addr, cx);
                }
            }
            hc::Change::Lost(_) | hc::Change::Other { .. } => {}
        }
    }

    /// Read a machine's cards (archived ones too) for drawing.
    pub(super) fn refresh_cards(&mut self, m: Machine, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        let m2 = m.clone();
        self.run(cx, async move { s.cards(&m2, true).await }, move |v, r, _| {
            if let Ok(cards) = r {
                v.card_data.insert(m, cards);
                v.sync_archived_confirm();
                v.canvas_dirty = true;
            }
        });
    }

    // ----- attached terminals -----

    /// Attach a terminal (its first paint is the screen as it is).
    pub(super) fn attach(&mut self, addr: Addr, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else { return };
        if !self.attaching.insert(addr.clone()) {
            return;
        }
        let (cols, rows) = self.wanted_grid(&addr);
        let a = addr.clone();
        self.run(cx, async move { c.attach(&a, cols, rows).await }, move |v, r, cx| v.attached(addr, (cols, rows), r, cx));
    }

    fn attached(&mut self, addr: Addr, (cols, rows): (u16, u16), r: Result<hc::Terminal, hc::Error>, cx: &mut Context<Self>) {
        self.attaching.remove(&addr);
        let term = match r {
            Ok(t) => Arc::new(t),
            Err(e) => {
                self.attach_failed.insert(addr.clone(), Instant::now());
                // A retry seconds later doesn't take the focus.
                if self.focus_new.as_ref().is_some_and(|f| f.0 == addr) {
                    self.focus_new = None;
                }
                if !matches!(e, hc::Error::NotFound { .. }) && !e.is_unreachable() {
                    self.status = format!("attach {addr}: {}", remote::clean(&e.to_string()));
                }
                self.canvas_dirty = true;
                // Tried again after the pause, even if nothing else happens.
                self.later(cx, Duration::from_secs(5) + Duration::from_millis(100), |v, _| v.canvas_dirty = true);
                return;
            }
        };
        // It is attached: an earlier failure's line is stale.
        if self.status.starts_with(&format!("attach {addr}:")) {
            self.status.clear();
        }
        let Some(ni) = self.terminal_node(&addr).and_then(|id| self.node_index(id)) else { return };
        if self.killed.contains(&addr) {
            return;
        }
        let pty = Rc::new(HcPty::new(term.clone()));
        let (cw, ch) = self.cell_of(ni);
        let session = match TerminalSession::new(pty.clone(), cols, rows, cw, ch, false) {
            Ok(s) => s,
            Err(e) => {
                self.status = format!("terminal: {e:#}");
                return;
            }
        };
        self.show_session(&addr, ni, session, (cols, rows));
        self.link_gen += 1;
        let epoch = self.link_gen;
        let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
        self.links.insert(addr.clone(), TermLink { pty, epoch, _stop: stop_tx });
        self.try_focus_new();
        self.down_terms.remove(&addr);
        // Output on the main thread, batching what has queued up so a
        // burst becomes one redraw.
        cx.spawn(async move |this, cx| {
            loop {
                let first = futures_lite::future::or(async { term.recv().await }, async {
                    let _ = stop_rx.recv().await;
                    None
                })
                .await;
                let Some(first) = first else { break };
                let mut batch = vec![first];
                while batch.len() < 256
                    && let Some(o) = term.try_recv()
                {
                    batch.push(o);
                }
                let ended = batch.iter().any(|o| matches!(o, Output::Ended(_)));
                if this.update(cx, |v, cx| v.on_output(&addr, epoch, batch, cx)).is_err() || ended {
                    break;
                }
            }
        })
        .detach();
    }

    /// A terminal's session is ready: it becomes node `ni`'s body, the node
    /// takes its grid's size, and it takes the focus if nothing has it.
    /// The headless tests attach their offline terminals through it too.
    pub(super) fn show_session(&mut self, addr: &Addr, ni: usize, session: TerminalSession, (cols, rows): (u16, u16)) {
        // Keyed by the node's id: this replaces (and frees) any session it had.
        let id = self.nodes[ni].id;
        self.terminals.insert(id, session);
        self.nodes[ni].kind = NodeKind::Terminal { session: id };
        if self.maximized.as_ref().is_none_or(|m| m.node != self.nodes[ni].id) {
            self.nodes[ni].size = self.grid_node_size(ni, cols, rows);
        }
        // Nothing has the focus: this terminal takes it, if it can be seen
        // where the keys are typed (not one shown only in the other split).
        let seen = IdleFocusSeen {
            focus_empty: self.focused_node.is_none(),
            pending_here: self.focus_new.as_ref().is_some_and(|f| &f.0 == addr),
            placed: !self.pending_pos.contains_key(addr) && !self.pending_project.contains_key(addr),
            can_take_keys: self.can_take_keys(ni),
        };
        if takes_idle_focus(&seen) {
            let id = self.nodes[ni].id;
            self.set_focused_node(Some(id));
        }
    }

    fn on_output(&mut self, addr: &Addr, epoch: u64, batch: Vec<Output>, cx: &mut Context<Self>) {
        let Some(link) = self.links.get(addr).filter(|l| l.epoch == epoch) else { return };
        let pty = link.pty.clone();
        let Some(ni) = self.terminal_node(addr).and_then(|id| self.node_index(id)) else { return };
        let NodeKind::Terminal { session: s } = self.nodes[ni].kind else { return };
        // Plain output for a body nobody sees asks for no frame.
        let mut quiet = batch.iter().all(|o| matches!(o, Output::Data(_)));
        let title_before = quiet.then(|| self.terminals[s].title());
        let mut data: Vec<u8> = Vec::new();
        for o in batch {
            if let Output::Data(b) = o {
                data.extend_from_slice(&b);
                continue;
            }
            if !data.is_empty() {
                self.terminals[s].feed(&std::mem::take(&mut data));
            }
            match o {
                Output::Data(_) => {}
                // Attached again after a reconnect: a fresh first paint follows.
                Output::Restored => {
                    let (cols, rows) = self.terminals[s].grid_size();
                    let (cw, ch) = self.cell_of(ni);
                    if let Ok(mut t) = TerminalSession::new(pty.clone(), cols, rows, cw, ch, false) {
                        // Still the focused one: its program may go on copying.
                        t.set_focus(self.focused_terminal() == Some(s));
                        self.terminals[s] = t;
                    }
                }
                Output::LinkLost { maybe_lost } => {
                    self.down_terms.insert(addr.clone());
                    if maybe_lost > 0 {
                        let had = self.lost_keys.get(addr).map_or(0, |l| l.0);
                        self.lost_keys.insert(addr.clone(), (had.max(maybe_lost), None));
                        self.status = format!("{}: line lost; the last {maybe_lost} typed bytes may not have arrived", self.machine_label(&addr.machine));
                    }
                }
                Output::LinkBack => {
                    self.down_terms.remove(addr);
                    if let Some(l) = self.lost_keys.get_mut(addr) {
                        l.1 = Some(Instant::now());
                    }
                }
                // Another viewer resized it: follow, without resizing it back.
                Output::Resize { cols, rows } => {
                    let t = &mut self.terminals[s];
                    pty.quietly(|| t.resize(cols, rows));
                    let (c, r) = self.terminals[s].grid_size();
                    if self.maximized.as_ref().is_none_or(|m| m.node != self.nodes[ni].id) {
                        self.nodes[ni].size = self.grid_node_size(ni, c, r);
                    }
                }
                Output::Ended(x) => {
                    self.terminals[s].feed(&[]);
                    self.links.remove(addr);
                    if let Some(t) = self.records.get_mut(addr) {
                        t.state = "finished".into();
                        // A late or missed `Finished`: keep what it said, fill the gaps.
                        (t.exit_code, t.signal, t.reason, t.finished_ms) =
                            (t.exit_code.or(x.exit_code), t.signal.or(x.signal), t.reason.take().or(x.reason), t.finished_ms.or(x.finished_ms));
                    }
                }
            }
        }
        if !data.is_empty() {
            self.terminals[s].feed(&data);
        }
        match self.terminals[s].take_copy() {
            Some(CopyRequest::Text(text)) => {
                quiet = false;
                self.status = format!("Copied {} chars from {addr}", text.chars().count());
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Some(CopyRequest::Refused) => {
                quiet = false;
                self.status = format!("{addr} tried to copy: only the focused terminal can");
            }
            None => {}
        }
        // A minimized node still shows its title: a new one needs a frame.
        if quiet && title_before.is_some_and(|t| t != self.terminals[s].title()) {
            quiet = false;
        }
        if !quiet || self.body_seen_anywhere(ni) {
            cx.notify();
        }
    }

    /// Node `ni`'s terminal body is drawn in a split: the view's own or the other one.
    pub(super) fn body_seen_anywhere(&mut self, ni: usize) -> bool {
        let mut seen = vec![self.body_seen(ni)];
        if self.split.is_some() {
            let other = !self.second_active();
            seen.extend(self.on_pane(other, |v| v.body_seen(ni)));
        }
        output_needs_frame(&seen)
    }

    /// What the view's own split shows of node `ni`.
    fn body_seen(&self, ni: usize) -> BodySeen {
        let n = &self.nodes[ni];
        BodySeen {
            shown: self.shown(n),
            minimized: n.minimized,
            behind_maximized: self.maximized.as_ref().is_some_and(|m| m.node != n.id),
            board: self.board.open.is_some(),
            on_screen: on_screen(&self.camera, n.pos, n.shown_size(), self.last_viewport),
        }
    }

    /// After typing into the focused terminal: say why keys weren't sent,
    /// or clear a lost-keys note once typing goes through again.
    pub(super) fn after_input(&mut self) {
        let Some(a) = self.focused_node.and_then(|id| self.node_index(id)).and_then(|i| self.nodes[i].addr.clone()) else { return };
        let Some(l) = self.links.get(&a) else {
            match self.records.get(&a) {
                Some(t) if !t.is_live() => self.status = "The program has ended (⌘W removes it)".into(),
                _ => {
                    self.status = format!("{} isn't attached yet (reconnecting): keys not sent", self.addr_name(&a));
                    self.refused_shown = true;
                }
            }
            return;
        };
        if let Some(e) = l.pty.take_refused() {
            self.status = remote::refused_line(&e);
            self.refused_shown = true;
        } else if l.pty.take_sent() > 0 && self.down_word(&a).is_none() {
            if self.refused_shown {
                self.refused_shown = false;
                self.status = format!("{} is back: typing goes through again", self.machine_label(&a.machine));
            }
            // The note stays a moment after the line is back, so it is seen;
            // typing after that means the user has moved on.
            if self.lost_keys.get(&a).is_some_and(|l| l.1.is_some_and(|t| t.elapsed() > Duration::from_secs(5))) {
                self.lost_keys.remove(&a);
            }
        }
    }

    /// The grid to attach a terminal at: as it was laid out, else as hc
    /// runs it (unless that is hc's unwatched default), else the default.
    pub(super) fn wanted_grid(&self, a: &Addr) -> (u16, u16) {
        let node = self.terminal_node(a).and_then(|id| self.node_index(id)).map(|i| &self.nodes[i]);
        if let Some(n) = node
            && let NodeKind::Terminal { session } = n.kind
        {
            return self.terminals[session].grid_size();
        }
        if let Some(g) = node.and_then(|n| n.saved.grid) {
            return g;
        }
        match self.records.get(a).map(|t| (t.cols, t.rows)) {
            Some((c, r)) if c >= 10 && r >= 3 && (c, r) != (200, 120) => (c, r),
            _ => DEFAULT_GRID,
        }
    }

    /// Node id of a terminal's node, if it's on the canvas.
    pub(super) fn terminal_node(&self, a: &Addr) -> Option<usize> {
        self.nodes.iter().find(|n| n.addr.as_ref() == Some(a)).map(|n| n.id)
    }

    // ----- what a terminal says about itself -----

    pub(super) fn record_of(&self, n: &super::Node) -> Option<&TerminalInfo> {
        self.records.get(n.addr.as_ref()?)
    }

    /// `bg.name`, if set.
    pub(super) fn term_name(&self, n: &super::Node) -> Option<String> {
        self.record_of(n)?.labels.get("bg.name").filter(|s| !s.is_empty()).map(|s| remote::clean(s))
    }

    pub(super) fn role_of(&self, n: &super::Node) -> Option<String> {
        self.record_of(n)?.labels.get("bg.role").filter(|s| !s.is_empty()).map(|s| remote::clean(s))
    }

    pub(super) fn tags_of(&self, n: &super::Node) -> Vec<String> {
        self.record_of(n).and_then(|t| t.labels.get("bg.tags")).map(|t| t.split(',').filter(|s| !s.is_empty()).map(remote::clean).collect()).unwrap_or_default()
    }

    /// The terminal that started this one (hc's `parent`, as this machine reads it).
    pub(super) fn parent_of(&self, n: &super::Node) -> Option<Addr> {
        Addr::parse(self.record_of(n)?.parent.as_deref()?)
    }

    pub(super) fn attention_of(&self, n: &super::Node) -> Option<&Attention> {
        self.attn.get(n.addr.as_ref()?)
    }

    /// A terminal's name for messages: `bg.name`, else its address.
    pub(super) fn addr_name(&self, a: &Addr) -> String {
        self.records.get(a).and_then(|t| t.labels.get("bg.name")).filter(|s| !s.is_empty()).map(|s| remote::clean(s)).unwrap_or_else(|| a.to_string())
    }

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

    /// Attached: in `links`, or (the headless tests) attached offline.
    pub(super) fn is_attached(&self, a: &Addr) -> bool {
        #[cfg(test)]
        if self.offline.contains(a) {
            return true;
        }
        self.links.contains_key(a)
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
    fn place_new(&mut self, a: Addr, p: Point<f32>, cx: &mut Context<Self>) {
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

    /// The user saw this node: a counted `done` becomes idle.
    pub(super) fn mark_seen(&mut self, node_id: usize, cx: &mut Context<Self>) {
        self.source_seen(node_id);
        let Some(a) = self.node_index(node_id).and_then(|i| self.nodes[i].addr.clone()) else { return };
        let counted = self.attn.get(&a).is_some_and(|x| x.needs_user && x.state == Shown::Done);
        if !counted {
            return;
        }
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::Seen(a));
            return;
        };
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "what you have seen", &lanes, async move { s.mark_seen(&a).await }, |_, _, _| {});
    }

    /// Dismiss an agent's `bgr need-user`.
    pub(super) fn dismiss_need_user(&mut self, a: &Addr, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        let a = a.clone();
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "a dismissed request", &lanes, async move { s.declare(&a, None).await }, |v, r, _| {
            v.status = match r {
                Ok(()) => "Dismissed".into(),
                Err(e) => format!("dismiss: {}", remote::clean(&e.to_string())),
            }
        });
    }

    /// A click on a resume button: type the saved command (`go`), or dismiss it.
    pub(super) fn resume(&mut self, a: &Addr, go: bool, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::Resume { addr: a.clone(), go });
            return;
        };
        let a = a.clone();
        self.status = if go { format!("Resuming in {a}…") } else { "Resume dismissed".into() };
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "a resume", &lanes, async move { s.resume(&a, go).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("resume: {}", remote::clean(&e.to_string()));
            }
        });
    }

    /// "Resume all" on one machine.
    pub(super) fn resume_all(&mut self, m: Machine, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        self.status = format!("Resuming every offered terminal on {}…", self.machine_label(&m));
        self.run_write(cx, "a resume", &[], async move { s.resume_all(&m).await }, |v, r, _| {
            v.status = match r {
                Ok(done) => {
                    let failed = done.iter().filter(|(_, r)| r.is_err()).count();
                    format!("Resumed {} terminal(s){}", done.len() - failed, if failed > 0 { format!(", {failed} failed") } else { String::new() })
                }
                Err(e) => format!("resume all: {}", remote::clean(&e.to_string())),
            }
        });
    }

    /// ⌘T: new terminal on the focused node's machine (or this one).
    /// ⌘W: close the focused node as its × does: a running program asks
    /// first (its menu opens with Close armed; ⌘W again closes), a plain
    /// shell or an exited terminal goes at once, a card is archived.
    /// ⌘B: drop a red "blocked" card on the focused terminal.
    /// ⌘J: jump to the next node that needs you.
    /// ⌘M / ⌘↩ / ⌘⇧M: minimize, maximize, minimize the focused node's workers.
    /// ⌘= / ⌘− / ⌘0: the focused terminal's or card's text size.
    /// ⌘D / ⌘⇧D / ⌘⇧W / ⌘[ ⌘]: split side by side, stacked, close a split,
    /// move between them.
    /// ⌘/: keybindings.
    pub(super) fn handle_node_key(&mut self, ks: &Keystroke, held: bool, cx: &mut Context<Self>) -> bool {
        let m = &ks.modifiers;
        if !m.platform || m.control || m.alt {
            return false;
        }
        let fid = self.focused_node;
        match (ks.key.as_str(), m.shift) {
            ("/", false) => self.show_help = !self.show_help,
            ("k", false) => self.toggle_palette(),
            ("\\", false) => {
                self.show_sidebar = !self.show_sidebar;
                self.save_prefs(cx);
            }
            ("l", false) => {
                self.layout_keys = true;
                self.status = "Layout: V column · H row · G grid · 1–9 columns · S same size · = − larger, smaller · F fit to view · O reflow · Esc cancel".into();
            }
            ("m", false) => {
                if let Some(id) = fid {
                    self.toggle_minimize(id);
                }
            }
            ("m", true) => {
                if let Some(id) = fid {
                    self.toggle_minimize_workers(id);
                }
            }
            ("enter", false) => {
                if let Some(id) = fid {
                    self.toggle_maximize(id);
                }
            }
            (d, false) if d.len() == 1 && ("1"..="9").contains(&d) => {
                let k = d.parse::<usize>().unwrap_or(1) - 1;
                self.switch_to_row(k, cx);
            }
            ("f", true) => {
                let on = !self.hud_here();
                self.set_hud_here(on, cx);
            }
            ("d", false) => self.open_split(super::splits::Dir::Row, cx),
            ("d", true) => self.open_split(super::splits::Dir::Column, cx),
            ("w", true) => self.close_split(cx),
            ("[", false) => self.focus_split(false, cx),
            ("]", false) => self.focus_split(true, cx),
            (",", false) => self.toggle_settings(),
            ("=" | "+", _) | ("-", false) | ("0", false) => {
                let step = match ks.key.as_str() {
                    "-" => super::windows::TextStep::Smaller,
                    "0" => super::windows::TextStep::Reset,
                    _ => super::windows::TextStep::Bigger,
                };
                match fid.filter(|&id| self.node_index(id).is_some_and(|i| self.session_of(i).is_some() || self.nodes[i].card.is_some())) {
                    Some(id) => self.step_text_size(id, step),
                    None => self.status = "Focus a terminal or card to change its text size".into(),
                }
            }
            // Asking keeps a maximized node as it is: only closing it leaves
            // the full-window view (`close_node`). A run needs no core.
            ("w", false) if self.hc.is_some() || fid.and_then(|id| self.node_index(id)).is_some_and(|i| self.source_node_of(&self.nodes[i]).is_some_and(|a| a.kind() == "run")) => {
                self.close_key(held, cx);
            }
            (_, true) => return false,
            _ if self.hc.is_none() => return false,
            _ => return self.handle_host_key(ks, cx),
        }
        cx.notify();
        true
    }

    /// ⌘T, ⌘J, ⌘B: keys that need herdr-core.
    fn handle_host_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        if self.maximized.is_some() {
            // Leave the full-window view before acting on the canvas.
            self.restore_maximized();
        }
        let focused = self.focused_node.and_then(|id| self.node_index(id));
        match ks.key.as_str() {
            "t" => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                let m = self.current_machine();
                self.create_session(m, Some(point(c.x - 300., c.y - 200.)), cx);
            }
            "j" => self.jump_to_next_attention(cx),
            "b" => {
                let pin = focused.is_some_and(|ni| self.nodes[ni].addr.is_some());
                // Typed into at once: the reason.
                self.add_card_then("red", BLOCKED_STAND_IN.into(), pin, Some(super::cardedit::Editing::Body), cx);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// End a terminal's program and remove it from hc.
    pub(super) fn close_terminal(&mut self, a: Addr, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else {
            #[cfg(test)]
            self.unsent.push(super::writes::Unsent::Close(a));
            return;
        };
        let a2 = a.clone();
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(
            cx,
            format!("closing {a}"),
            &lanes,
            async move {
                match c.kill(&a2).await {
                    Ok(_) | Err(hc::Error::NotFound { .. }) => {}
                    Err(e) => return Err(e),
                }
                match c.remove(&a2).await {
                    Ok(()) | Err(hc::Error::NotFound { .. }) => Ok(()),
                    Err(e) => Err(e),
                }
            },
            move |v, r, _| match r {
                Ok(()) => {
                    v.killed.insert(a.clone());
                    if let Some(id) = v.terminal_node(&a) {
                        v.remove_node(id);
                    }
                }
                Err(e) => v.status = format!("close {a}: {}", remote::clean(&e.to_string())),
            },
        );
    }

    /// Every terminal whose program has ended: closed like ⌘W.
    pub(super) fn remove_exited(&mut self, cx: &mut Context<Self>) {
        let ended: Vec<Addr> = self.nodes.iter().filter_map(|n| n.addr.clone()).filter(|a| self.records.get(a).is_some_and(|t| !t.is_live())).collect();
        self.status = match ended.len() {
            0 => "No exited terminals".into(),
            n => format!("Removing {n} exited terminal(s)…"),
        };
        for a in ended {
            self.close_terminal(a, cx);
        }
    }

    /// The archived cards, newest first, with their machine.
    pub(super) fn archived_cards(&self) -> Vec<&st::CardView> {
        let mut all: Vec<&st::CardView> = self.card_data.values().flatten().filter(|c| c.data.archived).collect();
        all.sort_by_key(|c| std::cmp::Reverse(c.data.ms));
        all
    }

    /// A key a node has (for lookups by key).
    pub(super) fn node_by_key(&self, k: &Key) -> Option<usize> {
        self.node_keys.get(k).copied().filter(|id| self.node_index(*id).is_some())
    }
}

/// The terminals Battleground shows from a listing: the ones it shows
/// already, and any terminal started by one of them, at any depth (an
/// orchestrator's plain `hc run`).
/// `shown` starts as the ones shown already.
pub(super) fn shown_terminals<'a>(all: impl Iterator<Item = &'a TerminalInfo> + Clone, mut shown: std::collections::HashSet<Addr>) -> std::collections::HashSet<Addr> {
    loop {
        let more: Vec<Addr> =
            all.clone().filter(|t| !shown.contains(&t.addr) && t.parent.as_deref().and_then(Addr::parse).is_some_and(|p| shown.contains(&p))).map(|t| t.addr.clone()).collect();
        if more.is_empty() {
            return shown;
        }
        shown.extend(more);
    }
}

pub(super) fn camera_json(c: crate::camera::Camera) -> Value {
    json!({"x": c.pos.x as f64, "y": c.pos.y as f64, "zoom": c.zoom as f64})
}

/// `bg-view` field: what was still being saved when the app was closed.
const UNSAVED_KEY: &str = "unsaved_at_quit";

fn unsaved_list(view: &Value) -> Vec<String> {
    view[UNSAVED_KEY]["what"].as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

/// The note for the next start, if the last quit left one.
fn unsaved_note(view: &Value) -> Option<String> {
    let what = unsaved_list(view);
    if what.is_empty() {
        return view
            .get(UNSAVED_KEY)
            .filter(|v| !v.is_null())
            .map(|_| "Battleground was closed while it was still saving. Check your last changes; they may not have been saved.".into());
    }
    Some(format!("Battleground was closed while it was still saving: {}. Check them; they may not have been saved.", what.join(", ")))
}

fn st_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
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

/// What decides whether a node takes keys typed now (`can_take_keys`).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct KeysSeen {
    /// The view's own fields are the split with the keyboard's.
    pub keyboard: bool,
    /// On the canvas that split shows.
    pub shown: bool,
    pub minimized: bool,
    pub behind_maximized: bool,
    /// A machine canvas covers that split.
    pub board: bool,
}

/// Keys go only to a node that can be seen where they're typed.
pub(super) fn takes_keys(s: &KeysSeen) -> bool {
    s.keyboard && s.shown && !s.minimized && !s.behind_maximized && !s.board
}

/// What one split shows of a node, for deciding whether its output needs a frame.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct BodySeen {
    /// On the canvas that split shows.
    pub shown: bool,
    pub minimized: bool,
    pub behind_maximized: bool,
    /// A machine canvas covers that split.
    pub board: bool,
    /// Inside that split's viewport (`on_screen`).
    pub on_screen: bool,
}

/// The node's terminal body is drawn in that split.
pub(super) fn body_drawn(s: &BodySeen) -> bool {
    s.shown && !s.minimized && !s.behind_maximized && !s.board && s.on_screen
}

/// Output that changes only a terminal's own screen needs a frame when its
/// body is drawn in at least one split. A body that comes back into view
/// (scrolled, un-minimized, project or split changed) is drawn from the
/// terminal's current state: its `dirty` flag stays set until it is drawn,
/// and whatever brought it back asks for that frame.
pub(super) fn output_needs_frame(splits: &[BodySeen]) -> bool {
    splits.iter().any(body_drawn)
}

/// A box at `pos` of `size` (world units) touches a viewport of `(w, h)`
/// pixels seen through `cam`. The render loop culls with the same rule.
pub(super) fn on_screen(cam: &crate::camera::Camera, pos: Point<f32>, size: gpui::Size<f32>, (vw, vh): (f32, f32)) -> bool {
    let p = cam.world_to_screen(pos);
    let (w, h) = (size.width * cam.zoom, size.height * cam.zoom);
    !(p.x > vw || p.y > vh || p.x + w < 0. || p.y + h < 0.)
}

/// What an attached terminal sees when it might take an empty focus.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct IdleFocusSeen {
    /// Nothing has the focus.
    pub focus_empty: bool,
    /// It is the terminal made here last, whose focus `try_focus_new` decides.
    pub pending_here: bool,
    /// Its place and project are applied (`shown` means something).
    pub placed: bool,
    pub can_take_keys: bool,
}

/// An attached terminal takes an empty focus only if it can take the keys there.
pub(super) fn takes_idle_focus(s: &IdleFocusSeen) -> bool {
    s.focus_empty && !s.pending_here && s.placed && s.can_take_keys
}

/// A blocked card's text until a reason is typed (Esc keeps it).
pub const BLOCKED_STAND_IN: &str = "Don't touch";

/// Where a terminal is now: its foreground program's folder, else the one it
/// started in.
fn cwd_of(t: &TerminalInfo) -> Option<String> {
    t.foreground.as_ref().map(|f| f.cwd.clone()).filter(|p| !p.is_empty()).or_else(|| Some(t.cwd.clone())).filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn finished(argv: &[&str], role: Option<&str>) -> TerminalInfo {
        let mut t = TerminalInfo {
            addr: Addr::local("t1"),
            name: None,
            labels: Default::default(),
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: String::new(),
            state: "finished".into(),
            cols: 80,
            rows: 24,
            pid: None,
            title: String::new(),
            status: None,
            status_ms: None,
            foreground: None,
            exit_code: Some(0),
            signal: None,
            reason: None,
            keep: true,
            created_ms: 0,
            finished_ms: None,
            parent: None,
            die_with_parent: false,
            turn: 0,
            reported: false,
            raw: Value::Null,
        };
        if let Some(r) = role {
            t.labels.insert("bg.role".into(), r.into());
        }
        t
    }

    /// The `Finished` handler's one decision: only a known plain shell closes,
    /// and only with `on-exit="close"`.
    #[test]
    fn a_finished_terminal_closes_only_as_a_known_plain_shell() {
        use battleground_config::OnExit::{Close, Keep};
        let shell = finished(&["/bin/zsh", "-l"], None);
        let agent = finished(&["claude"], None);
        let worker = finished(&["/bin/sh", "-c", "make"], Some("worker"));
        assert!(closes_when_finished(Close, Some(&shell)));
        assert!(!closes_when_finished(Close, Some(&agent)));
        assert!(!closes_when_finished(Close, Some(&worker)));
        assert!(!closes_when_finished(Close, None), "an unknown record is kept");
        for r in [Some(&shell), Some(&agent), Some(&worker), None] {
            assert!(!closes_when_finished(Keep, r));
        }
    }

    /// A refresh says the machine's line now, and what to do when it is down.
    #[test]
    fn a_refreshed_machine_says_its_line() {
        assert_eq!(link_line("box", None, None), "box: not added to herdr-core");
        let mut m = MachineInfo {
            name: "box".into(),
            host: "box".into(),
            id: "x".into(),
            version: "0.1.23".into(),
            compat: hc::Compat::Ok,
            link: hc::Link::Connected,
            target: "box".into(),
            via: false,
            session: None,
            temporary: false,
        };
        assert_eq!(link_line("box", Some(&m), None), "box: connected");
        m.link = hc::Link::Unreachable { since_ms: None, why: None };
        assert_eq!(link_line("box", Some(&m), None), "box: unreachable");
        m.link = hc::Link::NeedsLogin { why: None };
        assert_eq!(link_line("box", Some(&m), Some("run\x1b[31m it")), "box: needs a login · run[31m it");
    }

    /// Keys reach only a node seen where they're typed: not one on the other
    /// split's canvas, minimized, behind a maximized node or under a machine canvas.
    #[test]
    fn keys_reach_only_a_node_seen_in_the_keyboard_split() {
        let here = KeysSeen { keyboard: true, shown: true, ..Default::default() };
        assert!(takes_keys(&here));
        for s in [
            KeysSeen { shown: false, ..here },
            KeysSeen { keyboard: false, ..here },
            KeysSeen { minimized: true, ..here },
            KeysSeen { behind_maximized: true, ..here },
            KeysSeen { board: true, ..here },
        ] {
            assert!(!takes_keys(&s), "{s:?}");
        }
    }

    /// Output asks for a frame only when the terminal's body is drawn in a
    /// split: not off screen, minimized, behind a maximized node, under a
    /// machine canvas or on another project, in both splits.
    #[test]
    fn output_asks_for_a_frame_only_for_a_body_drawn_somewhere() {
        let drawn = BodySeen { shown: true, on_screen: true, ..Default::default() };
        assert!(output_needs_frame(&[drawn]));
        for hidden in [
            BodySeen { shown: false, ..drawn },
            BodySeen { on_screen: false, ..drawn },
            BodySeen { minimized: true, ..drawn },
            BodySeen { behind_maximized: true, ..drawn },
            BodySeen { board: true, ..drawn },
        ] {
            assert!(!output_needs_frame(&[hidden]), "{hidden:?}");
            assert!(!output_needs_frame(&[hidden, hidden]), "{hidden:?} in both splits");
            // Seen in the other split: it still draws.
            assert!(output_needs_frame(&[hidden, drawn]), "{hidden:?}, drawn in the other");
            assert!(output_needs_frame(&[drawn, hidden]), "drawn, {hidden:?} in the other");
        }
        assert!(!output_needs_frame(&[]));
    }

    /// The viewport rule the render loop culls with, at the edges and zoomed.
    #[test]
    fn a_box_is_on_screen_when_it_touches_the_viewport() {
        use crate::camera::Camera;
        use gpui::size;
        let cam = Camera { pos: point(100., 100.), zoom: 0.5 };
        let (vp, s) = ((800., 600.), size(200., 100.));
        assert!(on_screen(&cam, point(100., 100.), s, vp));
        assert!(on_screen(&cam, point(-50., 100.), s, vp), "its right edge reaches into the viewport");
        assert!(!on_screen(&cam, point(-200., 100.), s, vp), "left of the viewport");
        assert!(!on_screen(&cam, point(100., 100. + 1300.), s, vp), "below it");
        assert!(!on_screen(&cam, point(100. + 1700., 100.), s, vp), "right of it");
        assert!(on_screen(&cam, point(100. + 1500., 100.), s, vp), "inside on the right");
    }

    /// ⌘T in split A, then ⌘] to an empty split B before the attach: the new
    /// terminal (shown only in A) doesn't take B's empty focus.
    #[test]
    fn an_attach_takes_an_empty_focus_only_where_it_can_be_seen() {
        let ok = IdleFocusSeen { focus_empty: true, pending_here: false, placed: true, can_take_keys: true };
        assert!(takes_idle_focus(&ok));
        for s in [
            // Shown only in the split without the keyboard (or minimized, …).
            IdleFocusSeen { can_take_keys: false, ..ok },
            // Its project isn't applied yet.
            IdleFocusSeen { placed: false, ..ok },
            // Something has the focus.
            IdleFocusSeen { focus_empty: false, ..ok },
            // `try_focus_new` decides for the terminal made here last.
            IdleFocusSeen { pending_here: true, ..ok },
        ] {
            assert!(!takes_idle_focus(&s), "{s:?}");
        }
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

    /// The note for the next start: what was open, or nothing once cleared.
    #[test]
    fn unsaved_note_reads_back() {
        assert_eq!(unsaved_note(&json!({"camera": {}})), None);
        assert_eq!(unsaved_note(&json!({"unsaved_at_quit": null})), None);
        let v = json!({"unsaved_at_quit": {"ms": 1, "what": ["the move of b/t1", "a card"]}});
        let n = unsaved_note(&v).unwrap();
        assert!(n.contains("the move of b/t1, a card") && n.contains("may not have been saved"), "{n}");
        assert_eq!(unsaved_list(&v).len(), 2);
    }
}

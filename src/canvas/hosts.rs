//! Terminal nodes backed by battleground-daemon sessions, on this machine
//! and on remote hosts. Sessions outlive the app: on launch we list what
//! each daemon has and reattach, restoring screens from VT snapshots.
//!
//! The app also subscribes to each daemon's change events, so sessions and
//! cards created by agents through `bgr` appear on the canvas live.

use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use battleground_proto::{AgentState, Card, CardColor, CardId, ClientMsg, CreateSpec, DaemonMsg, SessionId, SessionInfo};
use gpui::{Context, Hsla, Keystroke, Point, point, rgb, size};

use super::{CanvasView, Node, NodeKind, Pin, Region};
use crate::remote::{Connection, HostEvent, HostSpec, Layout, RemotePty};
use crate::terminal::TerminalSession;

const DEFAULT_GRID: (u16, u16) = (90, 26);
const RECONNECT_AFTER: Duration = Duration::from_secs(2);
pub const CARD_SIZE: (f32, f32) = (200., 84.);

/// Run the host user's own login shell, whatever it is.
const LOGIN_SHELL: [&str; 3] = ["/bin/sh", "-c", "exec \"${SHELL:-/bin/sh}\" -l"];

/// A JSON array of strings (the app has no JSON library).
fn json_strings(items: &[String]) -> String {
    let quoted: Vec<String> = items
        .iter()
        .map(|s| {
            let mut q = String::from('"');
            for ch in s.chars() {
                match ch {
                    '"' => q.push_str("\\\""),
                    '\\' => q.push_str("\\\\"),
                    c if (c as u32) < 0x20 => q.push_str(&format!("\\u{:04x}", c as u32)),
                    c => q.push(c),
                }
            }
            q.push('"');
            q
        })
        .collect();
    format!("[{}]", quoted.join(","))
}

fn host_color(i: usize) -> Hsla {
    const COLORS: [u32; 5] = [0x89b4fa, 0xcba6f7, 0xfab387, 0x94e2d5, 0xf5c2e7];
    rgb(COLORS[i % COLORS.len()]).into()
}

pub fn card_color(c: CardColor) -> Hsla {
    rgb(match c {
        CardColor::Red => 0xf38ba8,
        CardColor::Yellow => 0xf9e2af,
        CardColor::Green => 0xa6e3a1,
        CardColor::Blue => 0x89b4fa,
    })
    .into()
}

fn card_title(c: CardColor) -> &'static str {
    match c {
        CardColor::Red => "Blocked",
        CardColor::Yellow => "Note",
        CardColor::Green => "Done",
        CardColor::Blue => "Todo",
    }
}

/// A card's header text; todo cards show how many items are done.
fn card_heading(c: CardColor, text: &str) -> String {
    if c != CardColor::Blue {
        return card_title(c).into();
    }
    let items = battleground_proto::todo_items(text);
    let done = items.iter().filter(|i| i.0).count();
    format!("Todo {done}/{}", items.len())
}

/// Color for a role chip. Known roles get fixed colors; others are hashed.
pub fn role_color(role: &str) -> Hsla {
    let c = match role {
        "orchestrator" => 0xf9e2af,
        "worker" => 0x94e2d5,
        "reviewer" => 0xcba6f7,
        _ => {
            const OTHER: [u32; 4] = [0xfab387, 0xf5c2e7, 0x89dceb, 0xb4befe];
            OTHER[role.bytes().map(|b| b as usize).sum::<usize>() % OTHER.len()]
        }
    };
    rgb(c).into()
}

pub struct Host {
    pub spec: HostSpec,
    conn: Option<Connection>,
    /// Bumped on every (re)connect so events from a dead connection are ignored.
    generation: u64,
    pub(super) region: usize,
    /// Daemon session id → node id.
    nodes: HashMap<SessionId, usize>,
    /// Latest info for every session the daemon has told us about.
    infos: HashMap<SessionId, SessionInfo>,
    /// Sessions we sent `Attach` for and haven't got a snapshot from yet.
    attaching: HashSet<SessionId>,
    /// Positions for sessions we asked to create (`Created` replies arrive in order).
    pending_creates: VecDeque<Option<Point<f32>>>,
    /// Positions for sessions not yet attached (from saved meta or creation).
    pending_pos: HashMap<SessionId, Layout>,
    /// Daemon card id → (node id, session it's pinned to).
    cards: HashMap<CardId, (usize, Option<SessionId>)>,
    /// Archived cards (not on the canvas), newest first.
    pub(super) archived: Vec<Card>,
    /// Nodes waiting for their parent's node before they can be placed.
    unplaced: HashSet<SessionId>,
    created_default: bool,
}

impl CanvasView {
    pub(super) fn init_hosts(&mut self, cx: &mut Context<Self>) {
        let specs: Vec<HostSpec> = std::iter::once(HostSpec::local()).chain(HostSpec::configured()).collect();
        for (i, spec) in specs.into_iter().enumerate() {
            let region = if i == 0 {
                0
            } else {
                self.regions.push(Region {
                    label: spec.name.clone(),
                    pos: point(40. + i as f32 * 1300., 30.),
                    size: size(1200., 700.),
                    color: host_color(i),
                    user: None,
                });
                self.regions.len() - 1
            };
            self.hosts.push(Host {
                spec,
                conn: None,
                generation: 0,
                region,
                nodes: HashMap::new(),
                infos: HashMap::new(),
                attaching: HashSet::new(),
                pending_creates: VecDeque::new(),
                pending_pos: HashMap::new(),
                cards: HashMap::new(),
                archived: Vec::new(),
                unplaced: HashSet::new(),
                created_default: false,
            });
            self.connect_host(i, cx);
        }
    }

    fn connect_host(&mut self, i: usize, cx: &mut Context<Self>) {
        let h = &mut self.hosts[i];
        h.generation += 1;
        let generation = h.generation;
        match Connection::open(&h.spec) {
            Ok((conn, rx)) => {
                conn.send(ClientMsg::Subscribe);
                h.conn = Some(conn);
                h.attaching.clear();
                self.regions[h.region].label = format!("{} · connecting…", h.spec.name);
                cx.spawn(async move |this, cx| {
                    while let Ok(ev) = rx.recv().await {
                        let closed = matches!(ev, HostEvent::Closed(_));
                        let ok = this.update(cx, |v, cx| v.on_host_event(i, generation, ev, cx));
                        if ok.is_err() || closed {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(e) => {
                self.regions[h.region].label = format!("{} · {e:#}", h.spec.name);
                self.schedule_reconnect(i, cx);
            }
        }
        cx.notify();
    }

    fn schedule_reconnect(&mut self, i: usize, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let timer = cx.background_executor().clone();
            timer.timer(RECONNECT_AFTER).await;
            let _ = this.update(cx, |v, cx| v.connect_host(i, cx));
        })
        .detach();
    }

    pub(super) fn send(&self, host: usize, msg: ClientMsg) {
        if let Some(c) = &self.hosts[host].conn {
            c.send(msg);
        }
    }

    fn remote_terminal(&mut self, host: usize, id: SessionId) -> Option<&mut TerminalSession> {
        let node_id = *self.hosts[host].nodes.get(&id)?;
        let ni = self.node_index(node_id)?;
        let ti = self.session_of(ni)?;
        self.terminals.get_mut(ti)
    }

    fn attach(&mut self, i: usize, id: SessionId) {
        if self.hosts[i].attaching.insert(id) {
            self.send(i, ClientMsg::Attach { id });
        }
    }

    /// Node id of a session's terminal node, if it's on the canvas.
    pub(super) fn session_node(&self, host: usize, id: SessionId) -> Option<usize> {
        self.hosts.get(host)?.nodes.get(&id).copied()
    }

    fn on_host_event(&mut self, i: usize, generation: u64, ev: HostEvent, cx: &mut Context<Self>) {
        if self.hosts[i].generation != generation {
            return;
        }
        let name = self.hosts[i].spec.name.clone();
        match ev {
            HostEvent::Closed(reason) => {
                self.hosts[i].conn = None;
                let region = self.hosts[i].region;
                self.regions[region].label = format!("{name} · disconnected, retrying");
                self.status = format!("{name}: connection lost ({reason})");
                let ids: Vec<usize> = self.hosts[i].nodes.values().copied().collect();
                for nid in ids {
                    if let Some(ni) = self.node_index(nid) {
                        self.nodes[ni].badge = Some(format!("{name} · offline"));
                    }
                }
                self.schedule_reconnect(i, cx);
            }
            HostEvent::Msg(DaemonMsg::Hello { hostname, .. }) => {
                let region = self.hosts[i].region;
                self.regions[region].label = format!("{name} · {hostname}");
            }
            HostEvent::Msg(DaemonMsg::Sessions(list)) => {
                let live: Vec<SessionId> = list.iter().map(|s| s.id).collect();
                for info in &list {
                    if !self.hosts[i].nodes.contains_key(&info.id)
                        && let Some(layout) = Layout::decode(&info.meta)
                    {
                        self.hosts[i].pending_pos.insert(info.id, layout);
                    }
                    self.hosts[i].infos.insert(info.id, info.clone());
                    self.attach(i, info.id);
                }
                // Sessions that ended while we were disconnected.
                let gone: Vec<SessionId> =
                    self.hosts[i].nodes.keys().filter(|id| !live.contains(id)).copied().collect();
                for id in gone {
                    self.forget_session(i, id);
                }
                // First run on this machine: start a shell.
                if list.is_empty() && i == 0 && !self.hosts[i].created_default {
                    self.hosts[i].created_default = true;
                    let region = &self.regions[self.hosts[i].region];
                    let pos = point(region.pos.x + 40., region.pos.y + 230.);
                    self.create_session(i, pos);
                }
            }
            HostEvent::Msg(DaemonMsg::Created { id }) => {
                if let Some(Some(pos)) = self.hosts[i].pending_creates.pop_front() {
                    self.hosts[i].pending_pos.insert(id, Layout { from_app: true, ..Layout::at(pos.x, pos.y) });
                }
                self.attach(i, id);
            }
            HostEvent::Msg(DaemonMsg::SessionChanged(info)) => {
                let id = info.id;
                if let Some(ni) = self.hosts[i].nodes.get(&id).and_then(|nid| self.node_index(*nid)) {
                    self.nodes[ni].info = Some(info.clone());
                    // Finished while the user is looking at it: already seen.
                    if info.attention.state == AgentState::Done && self.user_focused && self.focused_node == Some(self.nodes[ni].id) {
                        self.send(i, ClientMsg::MarkSeen { id });
                    }
                } else if !self.hosts[i].pending_pos.contains_key(&id)
                    && let Some(layout) = Layout::decode(&info.meta)
                {
                    self.hosts[i].pending_pos.insert(id, layout);
                }
                self.hosts[i].infos.insert(id, info);
                // A session someone else (an agent, via `bg spawn`) created.
                if !self.hosts[i].nodes.contains_key(&id) {
                    self.attach(i, id);
                }
            }
            HostEvent::Msg(DaemonMsg::SessionRemoved { id }) => self.forget_session(i, id),
            HostEvent::Msg(DaemonMsg::Snapshot { id, cols, rows, data }) => {
                self.hosts[i].attaching.remove(&id);
                self.install_snapshot(i, id, cols, rows, &data);
            }
            HostEvent::Msg(DaemonMsg::Output { id, data }) => {
                if let Some(t) = self.remote_terminal(i, id) {
                    t.feed(&data);
                }
            }
            HostEvent::Msg(DaemonMsg::Exited { id }) => {
                if let Some(t) = self.remote_terminal(i, id) {
                    t.feed(&[]);
                }
            }
            HostEvent::Msg(DaemonMsg::Cards(cards)) => self.sync_cards(i, cards),
            HostEvent::Msg(DaemonMsg::MailSent(sent)) => {
                for m in sent {
                    let from = m.from.and_then(|f| self.session_node(i, f));
                    if let Some(to) = self.session_node(i, m.to) {
                        self.envelopes.push(super::Envelope { from, to, start: std::time::Instant::now() });
                    }
                }
            }
            HostEvent::Msg(DaemonMsg::Error { message }) => {
                self.status = format!("{name}: {message}");
            }
            HostEvent::Msg(
                DaemonMsg::Pong { .. } | DaemonMsg::Screen { .. } | DaemonMsg::CardCreated { .. } | DaemonMsg::Mail(_),
            ) => {}
        }
        cx.notify();
    }

    fn forget_session(&mut self, i: usize, id: SessionId) {
        self.hosts[i].unplaced.remove(&id);
        self.hosts[i].infos.remove(&id);
        self.hosts[i].attaching.remove(&id);
        if let Some(nid) = self.hosts[i].nodes.remove(&id) {
            self.remove_node(nid);
        }
    }

    /// Where a new session's node goes when it has no saved position: to the
    /// right of the session that spawned it, below its siblings. `None` while
    /// the parent's node hasn't arrived yet (snapshots come in any order).
    fn default_pos(&self, i: usize, id: SessionId) -> Option<Point<f32>> {
        let info = self.hosts[i].infos.get(&id);
        if let Some(parent) = info.and_then(|s| s.parent)
            && self.hosts[i].infos.contains_key(&parent)
        {
            let pi = self.session_node(i, parent).and_then(|nid| self.node_index(nid))?;
            let p = &self.nodes[pi];
            let y = self
                .nodes
                .iter()
                .filter(|n| {
                    n.remote.is_some_and(|(h, s)| h == i && s != id)
                        && n.info.as_ref().and_then(|s| s.parent) == Some(parent)
                        && !self.hosts[i].unplaced.contains(&n.remote.unwrap().1)
                })
                .map(|n| n.pos.y + n.shown_size().height + 40.)
                .fold(p.pos.y, f32::max);
            return Some(point(p.pos.x + p.size.width + 80., y));
        }
        let region = &self.regions[self.hosts[i].region];
        let k = self.hosts[i].nodes.len() as f32;
        Some(point(region.pos.x + 40. + 30. * k, region.pos.y + 60. + 30. * k))
    }

    /// Place nodes that were waiting for their parent's node.
    fn place_unplaced(&mut self, i: usize) {
        loop {
            let ready = self.hosts[i].unplaced.iter().copied().find_map(|id| Some((id, self.default_pos(i, id)?)));
            let Some((id, pos)) = ready else { break };
            self.hosts[i].unplaced.remove(&id);
            if let Some(ni) = self.session_node(i, id).and_then(|nid| self.node_index(nid)) {
                self.nodes[ni].pos = pos;
                self.apply_worker_default(ni);
                self.save_layout(ni);
            }
        }
    }

    /// (Re)build a node's terminal from a daemon snapshot. A fresh libghostty
    /// terminal replays the snapshot bytes, then live output continues.
    fn install_snapshot(&mut self, i: usize, id: SessionId, cols: u16, rows: u16, data: &[u8]) {
        let Some(conn) = &self.hosts[i].conn else { return };
        let backend = Rc::new(RemotePty { tx: conn.sender(), id });
        let (cw, ch) = self.cell;
        let mut session = match TerminalSession::new(backend, cols, rows, cw, ch, false) {
            Ok(s) => s,
            Err(e) => {
                self.status = format!("terminal: {e:#}");
                return;
            }
        };
        session.feed(data);
        let name = self.hosts[i].spec.name.clone();
        let info = self.hosts[i].infos.get(&id).cloned();
        let existing = self.hosts[i].nodes.get(&id).and_then(|nid| self.node_index(*nid));
        let node_size = self.terminal_node_size(cols, rows);
        match existing {
            Some(ni) => {
                if let Some(ti) = self.session_of(ni) {
                    self.terminals[ti] = session;
                }
                self.nodes[ni].size = node_size;
                self.nodes[ni].badge = Some(name);
                self.nodes[ni].info = info;
            }
            None => {
                let ti = self.terminals.len();
                self.terminals.push(session);
                let saved = self.hosts[i].pending_pos.remove(&id);
                let placed = saved.map(|l| point(l.x, l.y)).or_else(|| self.default_pos(i, id));
                if placed.is_none() {
                    self.hosts[i].unplaced.insert(id);
                }
                let pos = placed.unwrap_or_else(|| point(self.regions[self.hosts[i].region].pos.x + 40., self.regions[self.hosts[i].region].pos.y + 60.));
                let nid = self.next_id;
                self.next_id += 1;
                let mut node =
                    Node::new(nid, format!("session {id}"), NodeKind::Terminal { session: ti }, pos, node_size, rgb(0xa6e3a1).into());
                node.badge = Some(name);
                node.remote = Some((i, id));
                node.info = info;
                let laid_out = saved.filter(|l| l.from_app);
                if let Some(l) = laid_out {
                    node.minimized = l.minimized;
                    node.minimize_workers = l.minimize_workers;
                    node.lock_workers = l.lock_workers;
                }
                self.nodes.push(node);
                self.hosts[i].nodes.insert(id, nid);
                let ni = self.nodes.len() - 1;
                if laid_out.is_none() {
                    self.apply_worker_default(ni);
                }
                if laid_out.is_none() && placed.is_some() {
                    self.save_layout(ni);
                }
                self.place_unplaced(i);
                if self.focused_node.is_none() {
                    self.set_focused_node(Some(nid));
                }
                self.repin_cards(i);
            }
        }
    }

    /// A login shell at `pos`.
    pub(super) fn create_session(&mut self, host: usize, pos: Point<f32>) {
        let spec = match &crate::settings::get().shell {
            // The configured shell is this machine's; other hosts use their .
            Some(shell) if host == 0 => CreateSpec { program: shell.clone(), args: vec!["-l".into()], ..Default::default() },
            _ => CreateSpec {
                program: LOGIN_SHELL[0].into(),
                args: LOGIN_SHELL[1..].iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            },
        };
        self.create(host, Some(pos), spec);
    }

    /// Ask the daemon for a session. `pos` None: place it like an agent's
    /// spawn (next to its parent, if it has one).
    fn create(&mut self, host: usize, pos: Option<Point<f32>>, mut spec: CreateSpec) {
        if self.hosts[host].conn.is_none() {
            self.status = format!("{} is offline", self.hosts[host].spec.name);
            return;
        }
        if spec.cols == 0 || spec.rows == 0 {
            (spec.cols, spec.rows) = DEFAULT_GRID;
        }
        if let Some(p) = pos {
            spec.meta = Layout { from_app: true, ..Layout::at(p.x, p.y) }.encode();
        }
        self.hosts[host].pending_creates.push_back(pos);
        self.send(host, ClientMsg::Create(spec));
    }

    /// Start Claude Code in a login shell. With an orchestrator focused, the
    /// new agent is its worker and goes next to it; otherwise it goes in the
    /// middle of the view.
    pub(super) fn start_agent(&mut self, orchestrator: bool, prompt: String) {
        if self.hosts.is_empty() {
            self.status = "No daemon (BG_NO_DAEMON is set)".into();
            return;
        }
        let host = self.current_host();
        let focused = self.focused_node.and_then(|id| self.node_index(id)).map(|ni| &self.nodes[ni]);
        let focused_info = focused.filter(|n| n.remote.is_some_and(|(h, _)| h == host)).and_then(|n| n.info.clone());
        let parent = focused_info
            .as_ref()
            .filter(|s| !orchestrator && s.role.as_deref() == Some("orchestrator"))
            .map(|s| s.id);
        let role = if orchestrator { "orchestrator" } else if parent.is_some() { "worker" } else { "agent" };
        let count = self.hosts[host].infos.values().filter(|s| s.role.as_deref() == Some(role)).count();
        let short = match role {
            "orchestrator" => "orch",
            r => r,
        };
        // With Battleground's hooks (state, mail, resume after a daemon restart)
        // when `bgr` is on PATH; the daemon puts it there.
        // The inner script runs in the user's login shell (their PATH). It adds
        // the hooks for Claude when `bgr` is on PATH (the daemon puts it there).
        const OUTER: &str = r#"s=$1; shift; exec "${SHELL:-/bin/sh}" -lc "$s" bg-agent "$@""#;
        const INNER: &str = r#"c=$1; shift; if [ "${c##*/}" = claude ] && s=$(bgr hook claude --print-settings 2>/dev/null); then exec "$c" --settings "$s" "$@"; else exec "$c" "$@"; fi"#;
        let agent = &crate::settings::get().agent;
        let mut args = vec!["-c".to_string(), OUTER.into(), "sh".into(), INNER.into()];
        args.extend(agent.iter().cloned());
        // Claude's flags, so its resume command after a daemon restart keeps them.
        let env = match agent[0].rsplit('/').next() {
            Some("claude") => vec![(battleground_proto::ENV_CLAUDE_FLAGS.to_string(), json_strings(&agent[1..]))],
            _ => Vec::new(),
        };
        if !prompt.trim().is_empty() {
            args.push(prompt.trim().to_string());
        }
        let spec = CreateSpec {
            program: "/bin/sh".into(),
            args,
            name: format!("{short}-{}", count + 1),
            role: Some(role.into()),
            parent,
            env,
            // Work where the focused agent works.
            cwd: focused_info.map(|s| s.pwd).filter(|p| !p.is_empty()),
            ..Default::default()
        };
        let pos = if parent.is_some() {
            None
        } else {
            let (w, h) = self.last_viewport;
            let c = self.camera.screen_to_world(point(w / 2., h / 2.));
            Some(point(c.x - 300., c.y - 200.))
        };
        self.status = format!("Starting {role} {}…", spec.name);
        self.create(host, pos, spec);
    }

    /// Open terminal-browser in a new node. It always runs on this machine:
    /// it needs a local, headed session (over ssh it lags). When a node on a
    /// remote host is focused, its network requests go through that host
    /// (`--ssh`), so `localhost:3000` is the remote agent's dev server.
    pub(super) fn start_browser(&mut self, url: String) {
        if self.hosts.is_empty() {
            self.status = "No daemon (BG_NO_DAEMON is set)".into();
            return;
        }
        let url = match url.trim() {
            "" => crate::settings::get().browser.home.clone(),
            u if u.chars().all(|c| c.is_ascii_digit()) => format!("localhost:{u}"),
            u => u.to_string(),
        };
        let remote = self
            .focused_node
            .and_then(|id| self.node_index(id))
            .and_then(|ni| self.nodes[ni].remote)
            .map(|(h, _)| h)
            .filter(|&h| h != 0)
            .map(|h| &self.hosts[h].spec);
        let link = remote.and_then(|s| s.link_id()).map(str::to_string);
        let via = match &link {
            Some(_) => remote.map(|s| s.name.clone()),
            None => remote.and_then(|s| s.ssh_target()).map(str::to_string),
        };
        let args = match &link {
            // iroh host: this session runs its own SOCKS proxy whose connections
            // are made on that host, and the browser goes through it. Needs a
            // terminal-browser that takes --socks-port.
            Some(id) => vec!["-c".to_string(), r#"exec "${SHELL:-/bin/sh}" -lc '
                id=$1; shift
                f=$(mktemp); battleground-link socks "$id" > "$f" & socks=$!
                trap "kill $socks 2>/dev/null; rm -f $f" EXIT
                while [ ! -s "$f" ]; do kill -0 $socks 2>/dev/null || { echo "battleground-link socks failed"; sleep 5; exit 1; }; sleep 0.1; done
                terminal-browser open "$@" --socks-port="$(head -1 "$f")"' terminal-browser "$@""#.to_string(), "sh".into(), id.clone(), url.clone()],
            None => {
                let mut args = vec!["-c".to_string(), r#"exec "${SHELL:-/bin/sh}" -lc 'exec terminal-browser open "$@"' terminal-browser "$@""#.to_string(), "sh".into(), url.clone()];
                if let Some(target) = &via {
                    args.extend(["--ssh".to_string(), target.clone()]);
                }
                args
            }
        };
        let count = self.hosts[0].infos.values().filter(|s| s.tags.iter().any(|t| t == "browser")).count();
        let spec = CreateSpec {
            program: "/bin/sh".into(),
            args,
            cols: crate::settings::get().browser.cols,
            rows: crate::settings::get().browser.rows,
            name: format!("browser-{}", count + 1),
            tags: vec!["browser".into()],
            ..Default::default()
        };
        let (w, h) = self.last_viewport;
        let c = self.camera.screen_to_world(point(w / 2., h / 2.));
        self.status = match via {
            Some(t) => format!("Opening {url} (through {t})…"),
            None => format!("Opening {url}…"),
        };
        self.create(0, Some(point(c.x - 480., c.y - 300.)), spec);
    }

    /// A card: pinned to the focused terminal when `pin` (and one is focused),
    /// else in the middle of the view.
    pub(super) fn add_card(&mut self, color: CardColor, text: String, pin: bool) {
        if self.hosts.is_empty() {
            self.status = "No daemon (BG_NO_DAEMON is set)".into();
            return;
        }
        let target = if pin { self.focused_node.and_then(|id| self.node_index(id)).and_then(|ni| self.nodes[ni].remote) } else { None };
        let host = target.map(|(h, _)| h).unwrap_or_else(|| self.current_host());
        self.send(host, ClientMsg::AddCard { text, color, session: target.map(|(_, id)| id), author: None, meta: String::new() });
    }


    /// Persist a node's position in the daemon so it comes back on reattach.
    /// Pinned cards store their offset from the node they follow.
    pub(super) fn save_layout(&mut self, node_index: usize) {
        let n = &self.nodes[node_index];
        let minimized = n.minimized;
        let card_size = Some((n.size.width, n.size.height));
        if let Some((host, id)) = n.remote {
            let layout = Layout {
                x: n.pos.x,
                y: n.pos.y,
                minimized: n.minimized,
                minimize_workers: n.minimize_workers,
                lock_workers: n.lock_workers,
                from_app: true,
                size: None,
            };
            self.send(host, ClientMsg::SetMeta { id, meta: layout.encode() });
        }
        if let Some((host, id)) = n.card {
            let anchor = n.pin.and_then(|p| self.node_index(p.anchor).map(|ai| (ai, p)));
            let meta = match anchor {
                Some((ai, mut pin)) => {
                    let a = self.nodes[ai].pos;
                    pin.offset = point(n.pos.x - a.x, n.pos.y - a.y);
                    self.nodes[node_index].pin = Some(pin);
                    Layout { minimized, from_app: true, size: card_size, ..Layout::at(pin.offset.x, pin.offset.y) }.encode()
                }
                None => Layout { minimized: n.minimized, from_app: true, size: card_size, ..Layout::at(n.pos.x, n.pos.y) }.encode(),
            };
            self.send(host, ClientMsg::SetCardMeta { id, meta });
        }
    }

    /// Make the canvas's cards for host `i` match the daemon's list.
    fn sync_cards(&mut self, i: usize, cards: Vec<Card>) {
        let (mut archived, cards): (Vec<Card>, Vec<Card>) = cards.into_iter().partition(|c| c.archived);
        archived.reverse();
        self.hosts[i].archived = archived;
        let live: HashSet<CardId> = cards.iter().map(|c| c.id).collect();
        let gone: Vec<CardId> = self.hosts[i].cards.keys().filter(|id| !live.contains(id)).copied().collect();
        for id in gone {
            if let Some((nid, _)) = self.hosts[i].cards.remove(&id) {
                self.remove_node(nid);
            }
        }
        for card in cards {
            let author = card
                .author
                .and_then(|a| self.hosts[i].infos.get(&a))
                .map(|s| if s.name.is_empty() { format!("session {}", s.id) } else { s.name.clone() });
            if let Some(ni) = self.hosts[i].cards.get(&card.id).and_then(|(nid, _)| self.node_index(*nid)) {
                let n = &mut self.nodes[ni];
                n.title = card_heading(card.color, &card.text);
                n.kind = NodeKind::Card { todo: card.color == CardColor::Blue, body: card.text };
                n.accent = card_color(card.color);
                n.badge = author;
                continue;
            }
            let nid = self.next_id;
            self.next_id += 1;
            let layout = Layout::decode(&card.meta);
            let saved = layout.map(|l| point(l.x, l.y));
            let (w, h) = layout.and_then(|l| l.size).unwrap_or(CARD_SIZE);
            let pos = match (card.session, saved) {
                (None, Some(p)) => p,
                (None, None) => {
                    let (vw, vh) = self.last_viewport;
                    self.camera.screen_to_world(point(vw / 2. - w / 2., vh / 2. - h / 2.))
                }
                // Pinned: placed by `repin_cards`.
                (Some(_), _) => point(0., 0.),
            };
            let mut node = Node::new(
                nid,
                card_heading(card.color, &card.text),
                NodeKind::Card { todo: card.color == CardColor::Blue, body: card.text },
                pos,
                size(w, h),
                card_color(card.color),
            );
            node.badge = author;
            node.card = Some((i, card.id));
            node.minimized = layout.is_some_and(|l| l.minimized);
            if let (Some(_), Some(offset)) = (card.session, saved) {
                node.pin = Some(Pin { anchor: usize::MAX, offset });
            }
            self.nodes.push(node);
            self.hosts[i].cards.insert(card.id, (nid, card.session));
        }
        self.repin_cards(i);
    }

    /// Attach pinned cards to their session's node once it exists. New pins
    /// fan out above the node's top-right corner.
    fn repin_cards(&mut self, i: usize) {
        let cards: Vec<(usize, SessionId)> =
            self.hosts[i].cards.values().filter_map(|(nid, s)| Some((*nid, (*s)?))).collect();
        let mut fanned: HashMap<usize, usize> = HashMap::new();
        for (nid, sid) in cards {
            let (Some(ci), Some(anchor)) = (self.node_index(nid), self.session_node(i, sid)) else { continue };
            let Some(ai) = self.node_index(anchor) else { continue };
            let k = fanned.entry(anchor).or_default();
            match &mut self.nodes[ci].pin {
                Some(p) if p.anchor == anchor => {}
                Some(p) if p.anchor == usize::MAX => p.anchor = anchor,
                _ => {
                    let aw = self.nodes[ai].size.width;
                    let offset = point(aw - CARD_SIZE.0 - 12. - *k as f32 * (CARD_SIZE.0 + 10.), -CARD_SIZE.1 + 8.);
                    self.nodes[ci].pin = Some(Pin { anchor, offset });
                    *k += 1;
                }
            }
        }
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
            self.nodes.remove(ni);
        }
    }

    /// The host a new thing should go on: the focused node's, else the one
    /// whose region is under the view center, else this machine.
    pub(super) fn current_host(&self) -> usize {
        let focused = self.focused_node.and_then(|id| self.node_index(id));
        let (w, h) = self.last_viewport;
        let c = self.camera.screen_to_world(point(w / 2., h / 2.));
        focused
            .and_then(|ni| self.nodes[ni].remote.or(self.nodes[ni].card).map(|(h, _)| h))
            .or_else(|| {
                self.hosts.iter().position(|host| {
                    let r = &self.regions[host.region];
                    c.x >= r.pos.x && c.x <= r.pos.x + r.size.width && c.y >= r.pos.y && c.y <= r.pos.y + r.size.height
                })
            })
            .unwrap_or(0)
    }

    /// ⌘T: new terminal on the focused node's host (or this machine).
    /// ⌘W: close the focused terminal (kills its session) or card.
    /// ⌘B: drop a red "blocked" card on the focused terminal.
    /// ⌘J: jump to the next node that needs you.
    /// ⌘M / ⌘↩ / ⌘⇧M: minimize, maximize, minimize the focused node's workers.
    /// ⌘/: keybindings.
    pub(super) fn handle_node_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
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
                self.save_prefs();
            }
            ("l", false) => {
                self.layout_keys = true;
                self.status = "Layout: V column · H row · G tidy grid · 1–9 that many columns · Esc cancel".into();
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
            (_, true) => return false,
            _ if self.hosts.is_empty() => return false,
            _ => return self.handle_host_key(ks, cx),
        }
        cx.notify();
        true
    }

    /// ⌘T, ⌘W, ⌘J, ⌘B: keys that need a daemon connection.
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
                let host = self.current_host();
                self.create_session(host, point(c.x - 300., c.y - 200.));
            }
            "w" => {
                let Some(ni) = focused else { return true };
                let nid = self.nodes[ni].id;
                if self.nodes[ni].card.is_some() {
                    // Cards are archived, not deleted (restore them from the agents panel).
                    self.archive_cards(vec![nid]);
                    cx.notify();
                    return true;
                }
                if let Some((host, id)) = self.nodes[ni].remote {
                    self.send(host, ClientMsg::Kill { id });
                    self.hosts[host].nodes.remove(&id);
                }
                self.remove_node(nid);
            }
            "j" => self.jump_to_next_attention(cx),
            "b" => {
                let target = focused.and_then(|ni| self.nodes[ni].remote);
                let host = target.map(|(h, _)| h).unwrap_or_else(|| self.current_host());
                self.send(
                    host,
                    ClientMsg::AddCard {
                        text: "Blocked: don't touch".into(),
                        color: CardColor::Red,
                        session: target.map(|(_, id)| id),
                        author: None,
                        meta: String::new(),
                    },
                );
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}

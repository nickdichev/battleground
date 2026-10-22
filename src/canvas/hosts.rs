//! Terminal nodes backed by battleground-daemon sessions, on this machine
//! and on remote hosts. Sessions outlive the app: on launch we list what
//! each daemon has and reattach, restoring screens from VT snapshots.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use battleground_proto::{ClientMsg, DaemonMsg, SessionId};
use gpui::{Context, Hsla, Keystroke, Point, point, rgb, size};

use super::{CanvasView, Node, NodeKind, Region};
use crate::remote::{Connection, HostEvent, HostSpec, RemotePty, decode_meta, encode_meta};
use crate::terminal::TerminalSession;

const DEFAULT_GRID: (u16, u16) = (90, 26);
const RECONNECT_AFTER: Duration = Duration::from_secs(2);

/// Run the host user's own login shell, whatever it is.
const LOGIN_SHELL: [&str; 3] = ["/bin/sh", "-c", "exec \"${SHELL:-/bin/sh}\" -l"];

fn host_color(i: usize) -> Hsla {
    const COLORS: [u32; 5] = [0x89b4fa, 0xcba6f7, 0xfab387, 0x94e2d5, 0xf5c2e7];
    rgb(COLORS[i % COLORS.len()]).into()
}

pub struct Host {
    pub spec: HostSpec,
    conn: Option<Connection>,
    /// Bumped on every (re)connect so events from a dead connection are ignored.
    generation: u64,
    region: usize,
    /// Daemon session id → node id.
    nodes: HashMap<SessionId, usize>,
    /// Positions for sessions we asked to create (`Created` replies arrive in order).
    pending_creates: VecDeque<Point<f32>>,
    /// Positions for sessions not yet attached (from saved meta or creation).
    pending_pos: HashMap<SessionId, Point<f32>>,
    created_default: bool,
}

impl CanvasView {
    pub(super) fn init_hosts(&mut self, cx: &mut Context<Self>) {
        let specs: Vec<HostSpec> = std::iter::once(HostSpec::local()).chain(HostSpec::from_env()).collect();
        for (i, spec) in specs.into_iter().enumerate() {
            let region = if i == 0 {
                0
            } else {
                self.regions.push(Region {
                    label: spec.name.clone(),
                    pos: point(40. + i as f32 * 1300., 30.),
                    size: size(1200., 700.),
                    color: host_color(i),
                });
                self.regions.len() - 1
            };
            self.hosts.push(Host {
                spec,
                conn: None,
                generation: 0,
                region,
                nodes: HashMap::new(),
                pending_creates: VecDeque::new(),
                pending_pos: HashMap::new(),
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
                h.conn = Some(conn);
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

    fn send(&self, host: usize, msg: ClientMsg) {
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
                        && let Some((x, y)) = decode_meta(&info.meta)
                    {
                        self.hosts[i].pending_pos.insert(info.id, point(x, y));
                    }
                    self.send(i, ClientMsg::Attach { id: info.id });
                }
                // Sessions that ended while we were disconnected.
                let gone: Vec<(SessionId, usize)> = self.hosts[i]
                    .nodes
                    .iter()
                    .filter(|(id, _)| !live.contains(id))
                    .map(|(id, nid)| (*id, *nid))
                    .collect();
                for (id, nid) in gone {
                    self.hosts[i].nodes.remove(&id);
                    self.remove_node(nid);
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
                if let Some(pos) = self.hosts[i].pending_creates.pop_front() {
                    self.hosts[i].pending_pos.insert(id, pos);
                }
                self.send(i, ClientMsg::Attach { id });
            }
            HostEvent::Msg(DaemonMsg::Snapshot { id, cols, rows, data }) => {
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
            HostEvent::Msg(DaemonMsg::Error { message }) => {
                self.status = format!("{name}: {message}");
            }
            HostEvent::Msg(DaemonMsg::Pong { .. }) => {}
        }
        cx.notify();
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
        let existing = self.hosts[i].nodes.get(&id).and_then(|nid| self.node_index(*nid));
        let node_size = self.terminal_node_size(cols, rows);
        match existing {
            Some(ni) => {
                if let Some(ti) = self.session_of(ni) {
                    self.terminals[ti] = session;
                }
                self.nodes[ni].size = node_size;
                self.nodes[ni].badge = Some(name);
            }
            None => {
                let ti = self.terminals.len();
                self.terminals.push(session);
                let pos = self.hosts[i].pending_pos.remove(&id).unwrap_or_else(|| {
                    let region = &self.regions[self.hosts[i].region];
                    let k = self.hosts[i].nodes.len() as f32;
                    point(region.pos.x + 40. + 30. * k, region.pos.y + 60. + 30. * k)
                });
                let nid = self.next_id;
                self.next_id += 1;
                self.nodes.push(Node {
                    id: nid,
                    title: format!("session {id}"),
                    kind: NodeKind::Terminal { session: ti },
                    pos,
                    size: node_size,
                    accent: rgb(0xa6e3a1).into(),
                    badge: Some(name),
                    remote: Some((i, id)),
                });
                self.hosts[i].nodes.insert(id, nid);
                if self.focused_node.is_none() {
                    self.set_focused_node(Some(nid));
                }
            }
        }
    }

    fn create_session(&mut self, host: usize, pos: Point<f32>) {
        if self.hosts[host].conn.is_none() {
            self.status = format!("{} is offline", self.hosts[host].spec.name);
            return;
        }
        let (cols, rows) = DEFAULT_GRID;
        self.hosts[host].pending_creates.push_back(pos);
        self.send(
            host,
            ClientMsg::Create {
                program: LOGIN_SHELL[0].into(),
                args: LOGIN_SHELL[1..].iter().map(|s| s.to_string()).collect(),
                cols,
                rows,
                meta: encode_meta(pos.x, pos.y),
            },
        );
    }

    /// Persist a node's position in the daemon so it comes back on reattach.
    pub(super) fn save_layout(&mut self, node_index: usize) {
        let n = &self.nodes[node_index];
        if let Some((host, id)) = n.remote {
            self.send(host, ClientMsg::SetMeta { id, meta: encode_meta(n.pos.x, n.pos.y) });
        }
    }

    fn remove_node(&mut self, node_id: usize) {
        if let Some(ni) = self.node_index(node_id) {
            if self.focused_node == Some(node_id) {
                self.set_focused_node(None);
            }
            self.drag = None;
            self.nodes.remove(ni);
        }
    }

    /// ⌘T: new terminal on the focused node's host (or this machine).
    /// ⌘W: close the focused terminal (kills its session).
    pub(super) fn handle_node_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let m = &ks.modifiers;
        if !m.platform || m.control || m.alt || m.shift || self.hosts.is_empty() {
            return false;
        }
        let focused = self.focused_node.and_then(|id| self.node_index(id));
        match ks.key.as_str() {
            "t" => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                // The focused terminal's host, else the host whose region is under the view center.
                let host = focused
                    .and_then(|ni| self.nodes[ni].remote)
                    .map(|(h, _)| h)
                    .or_else(|| {
                        self.hosts.iter().position(|host| {
                            let r = &self.regions[host.region];
                            c.x >= r.pos.x
                                && c.x <= r.pos.x + r.size.width
                                && c.y >= r.pos.y
                                && c.y <= r.pos.y + r.size.height
                        })
                    })
                    .unwrap_or(0);
                let pos = point(c.x - 300., c.y - 200.);
                self.create_session(host, pos);
            }
            "w" => {
                let Some(ni) = focused else { return true };
                let nid = self.nodes[ni].id;
                if let Some((host, id)) = self.nodes[ni].remote {
                    self.send(host, ClientMsg::Kill { id });
                    self.hosts[host].nodes.remove(&id);
                }
                self.remove_node(nid);
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}

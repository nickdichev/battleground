//! Node window controls: minimize (header only), maximize (fill the window),
//! an orchestrator's "minimize its workers" setting, and the keybinding help.

use gpui::{AnyElement, Context, Hsla, MouseButton, MouseDownEvent, Size, div, prelude::*, px, rgb, size};

use super::{CanvasView, HEADER_H, STATUS_H};
use crate::camera::Camera;
use crate::terminal;

/// What to put back when a maximized node is restored.
pub struct Maximized {
    pub node: usize,
    camera: Camera,
    size: Size<f32>,
    grid: Option<(u16, u16)>,
    /// Window size the node was last fitted to.
    viewport: (f32, f32),
}

/// Shown by `?` / ⌘/. Keep in step with the key handlers.
pub const KEYS: &[(&str, &[(&str, &str)])] = &[
    (
        "Canvas",
        &[
            ("scroll · drag empty space", "pan"),
            ("pinch · ⌘-scroll · wheel", "zoom"),
            ("F1–F4 · Ctrl+F1–F4", "recall · save a camera spot"),
        ],
    ),
    (
        "Nodes",
        &[
            ("click", "focus (type into a terminal)"),
            ("drag header · corner", "move · resize (terminals and cards)"),
            ("⌘M · – (+ restores)", "minimize to the header"),
            ("⌘↩ · □ · double-click header", "maximize to the window"),
            ("⌘⇧M · ▼ workers", "minimize this node's workers, now and new ones"),
            ("🔒 in an orchestrator's header", "its workers move when you drag it"),
            ("⇧-click header or workspace label · ⇧-drag a lasso", "select agents, cards and workspaces (drag one to move them all)"),
            ("⌘L then V · H · G · 1–9", "arrange the selection: column · row · tidy grid · N columns"),
            ("⌘T", "new terminal"),
            ("⌘W", "close (ends the session); on a card, archive it"),
            ("📥 · 🗑 in a card's header", "archive (restore from the agents panel) · delete"),
            ("click a todo item's box", "tick it (⌘K → Add item adds one)"),
            ("⌘B", "park: red \"don't touch\" card"),
        ],
    ),
    ("Agents", &[("⌘J", "jump to the next node that needs you"), ("⌘\\", "agents panel: workspaces, blocked, done, working")]),
    (
        "Workspaces",
        &[
            ("drag its label · its corner", "move it with the nodes inside · resize"),
            ("click · drag the minimap", "move the camera there"),
        ],
    ),
    ("Terminal", &[("⌘C · ⌘V · ⌘A", "copy · paste · select all")]),
    ("App", &[("⌘K", "command palette: 1–9 run the numbered rows"), ("? (no terminal focused) · ⌘/", "this help"), ("⌘Q", "quit")]),
];

impl CanvasView {
    pub(super) fn toggle_minimize(&mut self, node_id: usize) {
        if self.maximized.as_ref().is_some_and(|m| m.node == node_id) {
            self.restore_maximized();
        }
        let Some(ni) = self.node_index(node_id) else { return };
        self.nodes[ni].minimized = !self.nodes[ni].minimized;
        self.save_layout(ni);
    }

    pub(super) fn toggle_maximize(&mut self, node_id: usize) {
        if let Some(m) = &self.maximized {
            let same = m.node == node_id;
            self.restore_maximized();
            if same {
                return;
            }
        }
        let Some(ni) = self.node_index(node_id) else { return };
        if self.nodes[ni].minimized {
            self.nodes[ni].minimized = false;
            self.save_layout(ni);
        }
        let grid = self.session_of(ni).map(|s| self.terminals[s].grid_size());
        self.maximized = Some(Maximized { node: node_id, camera: self.camera, size: self.nodes[ni].size, grid, viewport: (0., 0.) });
        self.flight = None;
        self.drag = None;
        // Bring to front and focus.
        let node = self.nodes.remove(ni);
        self.nodes.push(node);
        self.set_focused_node(Some(node_id));
        self.user_focused = true;
        self.fit_maximized();
    }

    /// Size the maximized node (and its terminal grid) to the window.
    /// Called again whenever the window size changes.
    pub(super) fn fit_maximized(&mut self) {
        let viewport = self.last_viewport;
        let Some(m) = &mut self.maximized else { return };
        m.viewport = viewport;
        let node = m.node;
        let Some(ni) = self.node_index(node) else {
            self.maximized = None;
            return;
        };
        let (vw, vh) = viewport;
        let h = vh - STATUS_H;
        if let Some(s) = self.session_of(ni) {
            let cols = ((vw - 2. * terminal::padding()) / self.cell.0).floor().max(10.) as u16;
            let rows = ((h - HEADER_H - 2. * terminal::padding()) / self.cell.1).floor().max(3.) as u16;
            self.terminals[s].resize(cols, rows);
        }
        self.nodes[ni].size = size(vw, h);
        self.camera = Camera { pos: self.nodes[ni].pos, zoom: 1.0 };
    }

    pub(super) fn maximized_viewport_changed(&self) -> bool {
        self.maximized.as_ref().is_some_and(|m| m.viewport != self.last_viewport)
    }

    pub(super) fn restore_maximized(&mut self) {
        let Some(m) = self.maximized.take() else { return };
        self.camera = m.camera;
        let Some(ni) = self.node_index(m.node) else { return };
        self.nodes[ni].size = m.size;
        if let (Some(s), Some((cols, rows))) = (self.session_of(ni), m.grid) {
            self.terminals[s].resize(cols, rows);
            let (cols, rows) = self.terminals[s].grid_size();
            self.nodes[ni].size = self.terminal_node_size(cols, rows);
        }
    }

    /// Node indices of the sessions this node's session spawned.
    pub(super) fn workers_of(&self, ni: usize) -> Vec<usize> {
        let Some((host, id)) = self.nodes[ni].remote else { return Vec::new() };
        (0..self.nodes.len())
            .filter(|&k| {
                self.nodes[k].remote.is_some_and(|(h, _)| h == host)
                    && self.nodes[k].info.as_ref().and_then(|s| s.parent) == Some(id)
            })
            .collect()
    }

    /// Turn "minimize workers" on or off for a node, and apply it to the
    /// workers it already has.
    pub(super) fn toggle_minimize_workers(&mut self, node_id: usize) {
        let Some(ni) = self.node_index(node_id) else { return };
        let on = !self.nodes[ni].minimize_workers;
        self.nodes[ni].minimize_workers = on;
        self.save_layout(ni);
        let workers = self.workers_of(ni);
        for &k in &workers {
            if self.maximized.as_ref().is_some_and(|m| m.node == self.nodes[k].id) {
                self.restore_maximized();
            }
            self.nodes[k].minimized = on;
            self.save_layout(k);
        }
        self.status = format!(
            "{} workers{}",
            if on { "Minimizing" } else { "Showing" },
            if on { ", including new ones" } else { "" }
        );
    }

    /// A node the app is laying out for the first time: start it minimized
    /// if the session that spawned it minimizes its workers.
    pub(super) fn apply_worker_default(&mut self, ni: usize) {
        // Orchestrators carry their workers along by default.
        if self.nodes[ni].info.as_ref().and_then(|s| s.role.as_deref()) == Some("orchestrator") {
            self.nodes[ni].lock_workers = true;
        }
        let Some((host, _)) = self.nodes[ni].remote else { return };
        let Some(parent) = self.nodes[ni].info.as_ref().and_then(|s| s.parent) else { return };
        let on = self
            .session_node(host, parent)
            .and_then(|nid| self.node_index(nid))
            .is_some_and(|pi| self.nodes[pi].minimize_workers);
        if on {
            self.nodes[ni].minimized = true;
        }
    }

    /// Header buttons: the workers toggle (on nodes that have or may spawn
    /// workers), minimize, and maximize.
    pub(super) fn header_controls(&self, i: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let n = &self.nodes[i];
        let id = n.id;
        let maximized = self.maximized.as_ref().is_some_and(|m| m.node == id);
        let button = |text: String, active: bool| {
            div()
                .flex_none()
                .px(px(5. * z))
                .rounded(px(4. * z))
                .text_size(px(12. * z))
                .text_color(if active { Hsla::from(rgb(0xf9e2af)) } else { Hsla::from(rgb(0xa6adc8)) })
                .cursor_pointer()
                .hover(|d| d.bg(Hsla::from(rgb(0x45475a)).opacity(0.8)))
                .child(text)
        };
        let mut out = Vec::new();
        let mut add = |label: String, active: bool, action: fn(&mut CanvasView, usize)| {
            out.push(
                button(label, active)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        action(v, id);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        };
        let workers = self.workers_of(i).len();
        let is_orchestrator = n.info.as_ref().and_then(|s| s.role.as_deref()) == Some("orchestrator");
        if workers > 0 || is_orchestrator || n.minimize_workers || n.lock_workers {
            let on = n.minimize_workers;
            let label = format!("{} {workers} worker{}", if on { "▶" } else { "▼" }, if workers == 1 { "" } else { "s" });
            add(label, on, |v, id| v.toggle_minimize_workers(id));
            let lock = if n.lock_workers { "🔒" } else { "🔓" };
            add(lock.into(), n.lock_workers, |v, id| v.toggle_lock_workers(id));
        }
        if n.card.is_some() {
            add("📥".into(), false, |v, id| v.archive_cards(vec![id]));
            add("🗑".into(), false, |v, id| v.delete_cards(vec![id]));
        }
        add(if n.minimized { "+".into() } else { "–".into() }, false, |v, id| v.toggle_minimize(id));
        add(if maximized { "❐".into() } else { "□".into() }, maximized, |v, id| v.toggle_maximize(id));
        out
    }

    /// Lock or unlock a node's workers to it: locked, they move when it moves.
    pub(super) fn toggle_lock_workers(&mut self, node_id: usize) {
        let Some(ni) = self.node_index(node_id) else { return };
        let on = !self.nodes[ni].lock_workers;
        self.nodes[ni].lock_workers = on;
        self.save_layout(ni);
        self.status = if on { "Workers now move with this node".into() } else { "Workers move on their own".into() };
    }

    /// Everything that moves with a node: its workers if it's locked, their
    /// workers if they're locked, and so on.
    pub(super) fn followers(&self, ni: usize) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        let mut stack = vec![ni];
        while let Some(k) = stack.pop() {
            if !self.nodes[k].lock_workers {
                continue;
            }
            for w in self.workers_of(k) {
                let id = self.nodes[w].id;
                if w != ni && !out.contains(&id) {
                    out.push(id);
                    stack.push(w);
                }
            }
        }
        out
    }


    pub(super) fn render_help(&self) -> AnyElement {
        let key_color: Hsla = rgb(0xf9e2af).into();
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(rgb(0x11111b)).opacity(0.55))
            .child(
                div()
                    .w(px(560.))
                    .p_4()
                    .rounded(px(10.))
                    .bg(rgb(0x181825))
                    .border_1()
                    .border_color(rgb(0x45475a))
                    .shadow_lg()
                    .text_size(px(13.))
                    .text_color(rgb(0xcdd6f4))
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(div().text_size(px(15.)).child("Keys"))
                            .child(div().text_color(rgb(0x6c7086)).child("Esc or ? to close")),
                    )
                    .children(KEYS.iter().map(|(section, rows)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_size(px(11.)).text_color(rgb(0x89b4fa)).child(section.to_uppercase()))
                            .children(rows.iter().map(|(keys, what)| {
                                div()
                                    .flex()
                                    .gap_3()
                                    .child(div().w(px(210.)).flex_none().text_color(key_color).child(*keys))
                                    .child(div().child(*what))
                            }))
                    })),
            )
            .into_any_element()
    }
}

//! Screen-space panels over the canvas: the agents sidebar (workspaces, and
//! agents grouped by what they need) and the minimap.

use battleground_proto::AgentState;
use gpui::{
    AnyElement, Bounds, Context, Hsla, MouseButton, MouseDownEvent, Point, Window, canvas, div, fill, point, prelude::*,
    px, rgb, size,
};

use super::{CanvasView, STATUS_H, attention, hosts};
use crate::camera::{Camera, CameraFlight};

pub const SIDEBAR_W: f32 = 270.0;
const MINIMAP: (f32, f32) = (240., 160.);
const MINIMAP_MARGIN: f32 = 12.0;

/// How the minimap maps to the world, from the last render.
#[derive(Clone, Copy)]
pub struct MinimapXf {
    /// Screen position of the minimap's top-left corner.
    origin: Point<f32>,
    /// World point drawn at that corner.
    world: Point<f32>,
    scale: f32,
}

impl MinimapXf {
    fn to_world(self, screen: Point<f32>) -> Point<f32> {
        point(self.world.x + (screen.x - self.origin.x) / self.scale, self.world.y + (screen.y - self.origin.y) / self.scale)
    }
}

/// One agent row in the sidebar.
struct Row {
    node: usize,
    name: String,
    role: Option<String>,
    detail: String,
    state: AgentState,
}

impl CanvasView {
    /// Width the sidebar takes from the canvas (0 when hidden).
    pub(super) fn sidebar_width(&self) -> f32 {
        if self.show_sidebar && self.maximized.is_none() { SIDEBAR_W } else { 0. }
    }

    /// A camera showing this world rectangle in the part of the window the
    /// panels leave free.
    pub(super) fn framing(&self, origin: Point<f32>, size: (f32, f32)) -> Camera {
        let left = self.sidebar_width();
        let (vw, vh) = self.last_viewport;
        let mut cam = Camera::framing(origin, size, (vw - left, vh - STATUS_H), 1.0);
        cam.pos.x -= left / cam.zoom;
        cam
    }

    /// Fly to every node and workspace.
    pub(super) fn fly_to_fit_all(&mut self) {
        let rects = self
            .nodes
            .iter()
            .map(|n| (n.pos, n.shown_size()))
            .chain(self.regions.iter().filter(|r| r.user.is_some()).map(|r| (r.pos, r.size)));
        let (mut a, mut b) = (point(f32::MAX, f32::MAX), point(f32::MIN, f32::MIN));
        for (p, s) in rects {
            a = point(a.x.min(p.x), a.y.min(p.y));
            b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
        }
        if a.x > b.x {
            return;
        }
        let target = self.framing(point(a.x - 40., a.y - 40.), (b.x - a.x + 80., b.y - a.y + 80.));
        self.flight = Some(CameraFlight::new(self.camera, target));
    }

    /// Center the camera on a world point (minimap clicks).
    fn center_on(&mut self, world: Point<f32>) {
        let left = self.sidebar_width();
        let (vw, vh) = self.last_viewport;
        let z = self.camera.zoom;
        self.flight = None;
        self.camera.pos = point(world.x - (left + (vw - left) / 2.) / z, world.y - (vh - STATUS_H) / 2. / z);
    }

    /// Mouse down or drag at a screen point on the minimap.
    pub(super) fn minimap_drag(&mut self, screen: Point<f32>) {
        if let Some(xf) = self.minimap_xf {
            self.center_on(xf.to_world(screen));
        }
    }

    fn agent_rows(&self) -> Vec<Row> {
        self.nodes
            .iter()
            .filter_map(|n| {
                let s = n.info.as_ref()?;
                let name = if s.name.is_empty() { format!("session {}", s.id) } else { s.name.clone() };
                let detail = s.attention.message.clone().filter(|m| !m.is_empty()).unwrap_or_else(|| s.title.clone());
                Some(Row { node: n.id, name, role: s.role.clone(), detail, state: s.attention.state })
            })
            .collect()
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.sidebar_width() == 0. {
            return None;
        }
        let dim: Hsla = rgb(0x6c7086).into();
        let text: Hsla = rgb(0xcdd6f4).into();
        let rows = self.agent_rows();
        let header = |title: String, color: Hsla| {
            div().pt_3().pb_1().px_3().text_size(px(11.)).text_color(color).child(title)
        };

        // Workspaces: host areas and user-made ones, with what's inside.
        let workspaces = self.regions.iter().enumerate().map(|(k, r)| {
            let inside = self.nodes_in_region(k);
            let agents = rows.iter().filter(|row| inside.contains(&row.node)).count();
            let blocked = rows.iter().filter(|row| inside.contains(&row.node) && row.state == AgentState::Blocked).count();
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .cursor_pointer()
                .hover(|d| d.bg(rgb(0x313244)))
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.fly_to_region(k);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(div().size(px(8.)).flex_none().rounded(px(2.)).bg(r.color))
                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(text).child(r.label.clone()))
                .when(blocked > 0, |d| d.child(div().text_color(rgb(0xf38ba8)).child(format!("{blocked} blocked"))))
                .child(div().text_color(dim).child(format!("{agents}")))
        });

        let group = |title: &str, states: &[AgentState], color: Hsla| {
            let items: Vec<&Row> = rows.iter().filter(|r| states.contains(&r.state)).collect();
            (title.to_string(), color, items)
        };
        let groups = [
            group("BLOCKED", &[AgentState::Blocked], rgb(0xf38ba8).into()),
            group("DONE", &[AgentState::Done], rgb(0x89b4fa).into()),
            group("WORKING", &[AgentState::Working], rgb(0xa6e3a1).into()),
            group("IDLE", &[AgentState::Idle], dim),
            group("NO STATUS", &[AgentState::Unknown], dim),
        ];
        let mut agent_els: Vec<AnyElement> = Vec::new();
        for (title, color, items) in groups {
            if items.is_empty() {
                continue;
            }
            agent_els.push(header(format!("{title} · {}", items.len()), color).into_any_element());
            for row in items {
                let node = row.node;
                let focused = self.focused_node == Some(node);
                let dot = attention::state_color(row.state).unwrap_or(dim);
                agent_els.push(
                    div()
                        .flex()
                        .flex_col()
                        .px_3()
                        .py_1()
                        .cursor_pointer()
                        .when(focused, |d| d.bg(rgb(0x313244)))
                        .hover(|d| d.bg(rgb(0x313244)))
                        .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.fly_to_node(node);
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(div().size(px(8.)).flex_none().rounded_full().bg(dot))
                                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(text).child(row.name.clone()))
                                .children(row.role.clone().map(|r| {
                                    div()
                                        .px_1()
                                        .rounded(px(3.))
                                        .text_size(px(10.))
                                        .bg(hosts::role_color(&r).opacity(0.85))
                                        .text_color(rgb(0x11111b))
                                        .child(r)
                                })),
                        )
                        .when(!row.detail.is_empty(), |d| {
                            d.child(
                                div()
                                    .pl(px(16.))
                                    .text_size(px(11.))
                                    .text_color(dim)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(row.detail.clone()),
                            )
                        })
                        .into_any_element(),
                );
            }
        }
        if rows.is_empty() {
            agent_els.push(div().px_3().py_2().text_color(dim).child("No sessions yet. ⌘K → Start agent").into_any_element());
        }

        Some(
            div()
                .id("sidebar")
                .absolute()
                .top_0()
                .left_0()
                .bottom(px(STATUS_H))
                .w(px(SIDEBAR_W))
                .overflow_y_scroll()
                .bg(rgb(0x181825))
                .border_r_1()
                .border_color(rgb(0x313244))
                .text_size(px(12.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .px_3()
                        .pt_3()
                        .text_size(px(13.))
                        .text_color(text)
                        .child("Battleground")
                        .child(div().text_color(dim).child("⌘K · ⌘\\")),
                )
                .child(header("WORKSPACES".into(), rgb(0x89b4fa).into()))
                .children(workspaces)
                .children(agent_els)
                .children(self.render_archived(cx))
                .into_any_element(),
        )
    }

    /// Bottom-right overview of the whole canvas: workspaces, nodes colored by
    /// what they need, and the current view. Click or drag to move the camera.
    pub(super) fn render_minimap(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.show_minimap || self.maximized.is_some() {
            self.minimap_xf = None;
            return None;
        }
        let (vw, vh) = self.last_viewport;
        let left = self.sidebar_width();
        let view_a = self.camera.screen_to_world(point(left, 0.));
        let view_b = self.camera.screen_to_world(point(vw, vh - STATUS_H));
        let parked = &self.parked;
        let nodes: Vec<(Point<f32>, gpui::Size<f32>, Hsla, bool)> = self
            .nodes
            .iter()
            .map(|n| {
                let state = n.info.as_ref().map(|s| s.attention.state);
                let color = state
                    .filter(|s| s.needs_user() && !parked.contains(&n.id))
                    .and_then(attention::state_color)
                    .or_else(|| state.filter(|s| *s == AgentState::Working).and_then(attention::state_color))
                    .unwrap_or(n.accent.opacity(0.7));
                (n.pos, n.shown_size(), color, self.focused_node == Some(n.id))
            })
            .collect();
        let regions: Vec<(Point<f32>, gpui::Size<f32>, Hsla)> = self.regions.iter().map(|r| (r.pos, r.size, r.color)).collect();
        let (mut a, mut b) = (view_a, view_b);
        for (p, s) in nodes.iter().map(|n| (n.0, n.1)).chain(regions.iter().map(|r| (r.0, r.1))) {
            a = point(a.x.min(p.x), a.y.min(p.y));
            b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
        }
        let pad = 8.;
        let scale = ((MINIMAP.0 - 2. * pad) / (b.x - a.x)).min((MINIMAP.1 - 2. * pad) / (b.y - a.y));
        // Center the content in the minimap.
        let used = ((b.x - a.x) * scale, (b.y - a.y) * scale);
        let origin = point(vw - MINIMAP.0 - MINIMAP_MARGIN, vh - STATUS_H - MINIMAP.1 - MINIMAP_MARGIN);
        let inner = point(origin.x + (MINIMAP.0 - used.0) / 2., origin.y + (MINIMAP.1 - used.1) / 2.);
        let xf = MinimapXf { origin: inner, world: a, scale };
        self.minimap_xf = Some(xf);
        let paint = move |_: Bounds<gpui::Pixels>, _: (), window: &mut Window, _: &mut gpui::App| {
            let to = |p: Point<f32>| point(px(xf.origin.x + (p.x - xf.world.x) * xf.scale), px(xf.origin.y + (p.y - xf.world.y) * xf.scale));
            let rect = |p: Point<f32>, s: gpui::Size<f32>| Bounds::new(to(p), size(px((s.width * xf.scale).max(2.)), px((s.height * xf.scale).max(2.))));
            for &(p, s, c) in &regions {
                window.paint_quad(fill(rect(p, s), c.opacity(0.12)));
            }
            for &(p, s, c, focused) in &nodes {
                let r = rect(p, s);
                window.paint_quad(fill(r, c));
                if focused {
                    window.paint_quad(gpui::outline(r, Hsla::from(rgb(0xffffff)), gpui::BorderStyle::Solid));
                }
            }
            let view = rect(view_a, gpui::Size { width: view_b.x - view_a.x, height: view_b.y - view_a.y });
            window.paint_quad(gpui::outline(view, Hsla::from(rgb(0xcdd6f4)).opacity(0.8), gpui::BorderStyle::Solid));
        };
        Some(
            div()
                .absolute()
                .left(px(origin.x))
                .top(px(origin.y))
                .w(px(MINIMAP.0))
                .h(px(MINIMAP.1))
                .rounded(px(8.))
                .bg(Hsla::from(rgb(0x11111b)).opacity(0.85))
                .border_1()
                .border_color(rgb(0x45475a))
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    v.minimap_drag(point(ev.position.x.into(), ev.position.y.into()));
                    v.drag = Some(super::Drag::Minimap);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(canvas(|_, _, _| {}, paint).absolute().size_full())
                .into_any_element(),
        )
    }
}

/// True if a screen point is over a panel (so canvas clicks there are ignored).
pub fn is_over(view: &CanvasView, screen: Point<f32>) -> bool {
    let (vw, vh) = view.last_viewport;
    if screen.x < view.sidebar_width() {
        return true;
    }
    view.minimap_xf.is_some()
        && screen.x >= vw - MINIMAP.0 - MINIMAP_MARGIN
        && screen.x <= vw - MINIMAP_MARGIN
        && screen.y >= vh - STATUS_H - MINIMAP.1 - MINIMAP_MARGIN
        && screen.y <= vh - STATUS_H - MINIMAP_MARGIN
}

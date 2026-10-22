//! The infinite canvas: camera, nodes, dragging, and camera hotkeys.

use gpui::{
    App, Bounds, Context, FocusHandle, Focusable, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Point, ScrollDelta, ScrollWheelEvent, Size, Window,
    canvas, div, fill, point, prelude::*, px, rgb, size,
};

use crate::camera::{Camera, CameraFlight};

const HEADER_H: f32 = 28.0;
const SLOT_COUNT: usize = 4;

pub enum NodeKind {
    Card { body: String },
}

pub struct Node {
    pub title: String,
    pub kind: NodeKind,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub accent: Hsla,
}

/// A colored background area that groups nodes (Kinopio-style box).
pub struct Region {
    pub label: String,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub color: Hsla,
}

enum Drag {
    /// Moving a node; `grab` is the cursor's offset from the node origin, in world units.
    Node { index: usize, grab: Point<f32> },
    /// Panning by dragging empty canvas.
    Pan { last: Point<f32> },
}

pub struct CanvasView {
    camera: Camera,
    flight: Option<CameraFlight>,
    slots: [Option<Camera>; SLOT_COUNT],
    nodes: Vec<Node>,
    regions: Vec<Region>,
    drag: Option<Drag>,
    focus: FocusHandle,
    status: String,
}

fn to_f32(p: Point<gpui::Pixels>) -> Point<f32> {
    point(p.x.into(), p.y.into())
}

impl CanvasView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let nodes = vec![
            Node {
                title: "Todo".into(),
                kind: NodeKind::Card {
                    body: "☐ prove gpui canvas\n☐ embed libghostty\n☐ camera hotkeys".into(),
                },
                pos: point(80., 80.),
                size: size(240., 140.),
                accent: rgb(0xf9e2af).into(),
            },
            Node {
                title: "Sticky".into(),
                kind: NodeKind::Card { body: "drag me by the header".into() },
                pos: point(380., 120.),
                size: size(200., 120.),
                accent: rgb(0xf38ba8).into(),
            },
        ];
        let regions = vec![Region {
            label: "battleground".into(),
            pos: point(40., 30.),
            size: size(1100., 640.),
            color: rgb(0x89b4fa).into(),
        }];
        Self {
            camera: Camera::default(),
            flight: None,
            slots: [None; SLOT_COUNT],
            nodes,
            regions,
            drag: None,
            focus: cx.focus_handle(),
            status: "F1–F4 recall camera · Ctrl+F1–F4 save · scroll/drag to pan · pinch or ⌘-scroll to zoom".into(),
        }
    }

    fn node_at(&self, world: Point<f32>) -> Option<usize> {
        // Topmost first.
        self.nodes.iter().rposition(|n| {
            world.x >= n.pos.x
                && world.x <= n.pos.x + n.size.width
                && world.y >= n.pos.y
                && world.y <= n.pos.y + n.size.height
        })
    }

    fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.flight = None;
        let screen = to_f32(ev.position);
        let world = self.camera.screen_to_world(screen);
        match self.node_at(world) {
            Some(i) => {
                // Bring to front.
                let node = self.nodes.remove(i);
                self.nodes.push(node);
                let i = self.nodes.len() - 1;
                let n = &self.nodes[i];
                let in_header = world.y - n.pos.y <= HEADER_H;
                if in_header {
                    self.drag = Some(Drag::Node {
                        index: i,
                        grab: point(world.x - n.pos.x, world.y - n.pos.y),
                    });
                }
            }
            None => self.drag = Some(Drag::Pan { last: screen }),
        }
        cx.notify();
    }

    fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let screen = to_f32(ev.position);
        match &mut self.drag {
            Some(Drag::Node { index, grab }) => {
                let world = self.camera.screen_to_world(screen);
                self.nodes[*index].pos = point(world.x - grab.x, world.y - grab.y);
                cx.notify();
            }
            Some(Drag::Pan { last }) => {
                let (dx, dy) = (screen.x - last.x, screen.y - last.y);
                *last = screen;
                self.camera.pan_screen(dx, dy);
                cx.notify();
            }
            None => {}
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    fn on_scroll(&mut self, ev: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.flight = None;
        let anchor = to_f32(ev.position);
        match ev.delta {
            ScrollDelta::Pixels(d) => {
                let (dx, dy): (f32, f32) = (d.x.into(), d.y.into());
                if ev.modifiers.platform || ev.modifiers.control {
                    self.camera.zoom_at(anchor, (dy * 0.01).exp());
                } else {
                    self.camera.pan_screen(dx, dy);
                }
            }
            // Mouse wheel: zoom.
            ScrollDelta::Lines(d) => self.camera.zoom_at(anchor, (d.y * 0.1).exp()),
        }
        cx.notify();
    }

    fn on_pinch(&mut self, ev: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.flight = None;
        self.camera.zoom_at(to_f32(ev.position), 1.0 + ev.delta);
        cx.notify();
    }

    /// Camera hotkeys. Returns true if the key was handled.
    fn handle_camera_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        let slot = match ks.key.as_str() {
            "f1" => 0,
            "f2" => 1,
            "f3" => 2,
            "f4" => 3,
            _ => return false,
        };
        if ks.modifiers.control {
            self.slots[slot] = Some(self.camera);
            self.status = format!(
                "Saved camera F{} at ({:.0}, {:.0}) zoom {:.2}",
                slot + 1,
                self.camera.pos.x,
                self.camera.pos.y,
                self.camera.zoom
            );
        } else if let Some(target) = self.slots[slot] {
            self.flight = Some(CameraFlight::new(self.camera, target));
            self.status = format!("Jumped to camera F{}", slot + 1);
        } else {
            self.status = format!("Camera F{} is empty (Ctrl+F{} to save)", slot + 1, slot + 1);
        }
        cx.notify();
        true
    }

    fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.handle_camera_key(ev, cx) {
            cx.stop_propagation();
        }
    }

    fn render_region(&self, r: &Region) -> impl IntoElement {
        let z = self.camera.zoom;
        let p = self.camera.world_to_screen(r.pos);
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(r.size.width * z))
            .h(px(r.size.height * z))
            .rounded(px(12. * z))
            .bg(r.color.opacity(0.08))
            .border_1()
            .border_color(r.color.opacity(0.35))
            .p(px(10. * z))
            .text_size(px(16. * z))
            .text_color(r.color)
            .child(r.label.clone())
    }

    fn render_node(&self, n: &Node) -> impl IntoElement {
        let z = self.camera.zoom;
        let p = self.camera.world_to_screen(n.pos);
        let body = match &n.kind {
            NodeKind::Card { body } => div()
                .p(px(10. * z))
                .flex()
                .flex_col()
                .children(body.lines().map(|l| div().child(l.to_string()))),
        };
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(n.size.width * z))
            .h(px(n.size.height * z))
            .rounded(px(8. * z))
            .bg(rgb(0x313244))
            .border_1()
            .border_color(n.accent.opacity(0.6))
            .shadow_md()
            .overflow_hidden()
            .text_size(px(13. * z))
            .text_color(rgb(0xcdd6f4))
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(HEADER_H * z))
                    .px(px(10. * z))
                    .flex()
                    .items_center()
                    .bg(n.accent.opacity(0.25))
                    .child(n.title.clone()),
            )
            .child(body)
    }
}

impl Focusable for CanvasView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Paint a dot grid that thins out as you zoom out.
fn paint_grid(bounds: Bounds<gpui::Pixels>, cam: Camera, window: &mut Window) {
    let mut step = 40.0;
    while step * cam.zoom < 18.0 {
        step *= 2.0;
    }
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    let tl = cam.screen_to_world(point(0., 0.));
    let start_x = (tl.x / step).floor() * step;
    let start_y = (tl.y / step).floor() * step;
    let dot = (1.5 * cam.zoom.sqrt()).max(1.0);
    let color: Hsla = rgb(0x45475a).into();
    let mut y = start_y;
    while (y - cam.pos.y) * cam.zoom < h {
        let mut x = start_x;
        while (x - cam.pos.x) * cam.zoom < w {
            let s = cam.world_to_screen(point(x, y));
            window.paint_quad(fill(
                Bounds::new(point(px(s.x), px(s.y)), size(px(dot), px(dot))),
                color,
            ));
            x += step;
        }
        y += step;
    }
}

impl Render for CanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(flight) = &self.flight {
            let (cam, done) = flight.sample();
            self.camera = cam;
            if done {
                self.flight = None;
            } else {
                window.request_animation_frame();
            }
        }
        let cam = self.camera;
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(0x1e1e2e))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll_wheel(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch))
            .child(
                canvas(|_, _, _| {}, move |bounds, _, window, _| paint_grid(bounds, cam, window))
                    .absolute()
                    .size_full(),
            )
            .children(self.regions.iter().map(|r| self.render_region(r)))
            .children(self.nodes.iter().map(|n| self.render_node(n)))
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .px_3()
                    .py_1()
                    .bg(rgb(0x11111b))
                    .text_xs()
                    .text_color(rgb(0xa6adc8))
                    .child(format!(
                        "{}    [cam ({:.0}, {:.0}) zoom {:.2}]",
                        self.status, cam.pos.x, cam.pos.y, cam.zoom
                    )),
            )
    }
}

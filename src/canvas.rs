//! The infinite canvas: camera, nodes, dragging, and camera hotkeys.

use gpui::{
    App, Bounds, Context, FocusHandle, Focusable, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PinchEvent, Point, ScrollDelta, ScrollWheelEvent, Size, Window,
    canvas, div, fill, point, prelude::*, px, rgb, size,
};

use crate::camera::{Camera, CameraFlight};
use crate::terminal::{self, TerminalSession};

const HEADER_H: f32 = 28.0;
const SLOT_COUNT: usize = 4;

pub enum NodeKind {
    Card { body: String },
    /// Index into `CanvasView::terminals`.
    Terminal { session: usize },
}

pub struct Node {
    pub id: usize,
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
    terminals: Vec<TerminalSession>,
    /// Node id that receives keyboard input (if it's a terminal).
    focused_node: Option<usize>,
    /// Fractional scroll lines not yet applied to a terminal.
    scroll_accum: f32,
    next_id: usize,
    pub frame_stats: FrameStats,
}

/// Rough frame timing: intervals between renders, and time spent building the element tree.
#[derive(Default)]
pub struct FrameStats {
    last: Option<std::time::Instant>,
    pub intervals_ms: Vec<f32>,
    pub render_ms: Vec<f32>,
    /// Terminal paint time (shaping + quads) of the previous frame, summed across terminals.
    pub paint_ms: Vec<f32>,
    paint_acc: std::rc::Rc<std::cell::Cell<f32>>,
}

#[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
impl FrameStats {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn summary(&self) -> String {
        fn pct(v: &[f32], p: f32) -> f32 {
            if v.is_empty() {
                return 0.;
            }
            let mut s = v.to_vec();
            s.sort_by(|a, b| a.total_cmp(b));
            s[((s.len() - 1) as f32 * p) as usize]
        }
        format!(
            "frames={} interval p50={:.1}ms p95={:.1}ms | render() p50={:.2}ms p95={:.2}ms | terminal paint p50={:.2}ms p95={:.2}ms",
            self.intervals_ms.len(),
            pct(&self.intervals_ms, 0.5),
            pct(&self.intervals_ms, 0.95),
            pct(&self.render_ms, 0.5),
            pct(&self.render_ms, 0.95),
            pct(&self.paint_ms, 0.5),
            pct(&self.paint_ms, 0.95)
        )
    }
}

fn to_f32(p: Point<gpui::Pixels>) -> Point<f32> {
    point(p.x.into(), p.y.into())
}

impl CanvasView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let nodes = vec![
            Node {
                id: 0,
                title: "Todo".into(),
                kind: NodeKind::Card {
                    body: "☐ prove gpui canvas\n☐ embed libghostty\n☐ camera hotkeys".into(),
                },
                pos: point(80., 80.),
                size: size(240., 140.),
                accent: rgb(0xf9e2af).into(),
            },
            Node {
                id: 1,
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

        let mut view = Self {
            camera: Camera::default(),
            flight: None,
            slots: [None; SLOT_COUNT],
            nodes,
            regions,
            drag: None,
            focus: cx.focus_handle(),
            status: "F1–F4 recall camera · Ctrl+F1–F4 save · scroll/drag to pan · pinch or ⌘-scroll to zoom · click a terminal to type".into(),
            terminals: Vec::new(),
            focused_node: Some(2),
            scroll_accum: 0.,
            next_id: 3,
            frame_stats: FrameStats::default(),
        };

        // One live terminal running the user's shell.
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let title = format!("zsh · local · {shell}");
        view.add_terminal(2, title, point(80., 260.), (90, 26), &shell, &["-l"], cx);

        // Stress test: BG_STRESS=N adds N terminals with constant colored output.
        let stress: usize =
            std::env::var("BG_STRESS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
        let script = r#"i=0; while :; do i=$((i+1)); printf '\033[3%dm%06d \033[1mbusy agent output\033[0m \033[4%dm  \033[0m %s\n' $((i%7+1)) $i $((i%7+1)) "$(date +%T)"; done"#;
        for k in 0..stress {
            let id = view.next_id;
            view.next_id += 1;
            let pos = point(1200. + (k % 6) as f32 * 780., (k / 6) as f32 * 520.);
            view.add_terminal(id, format!("stress {k}"), pos, (90, 26), "/bin/sh", &["-c", script], cx);
        }
        view
    }

    /// Spawn `program` in a PTY and add it to the canvas as a terminal node.
    #[allow(clippy::too_many_arguments)]
    fn add_terminal(
        &mut self,
        id: usize,
        title: String,
        pos: Point<f32>,
        (cols, rows): (u16, u16),
        program: &str,
        args: &[&str],
        cx: &mut Context<Self>,
    ) {
        let (cell_w, cell_h) = terminal_cell_size(cx);
        let (session, rx) = match TerminalSession::spawn(program, args, cols, rows, cell_w, cell_h) {
            Ok(x) => x,
            Err(e) => {
                eprintln!("failed to start terminal: {e:#}");
                return;
            }
        };
        let index = self.terminals.len();
        self.terminals.push(session);
        self.nodes.push(Node {
            id,
            title,
            kind: NodeKind::Terminal { session: index },
            pos,
            size: size(
                cols as f32 * cell_w + 2. * terminal::PADDING,
                rows as f32 * cell_h + 2. * terminal::PADDING + HEADER_H,
            ),
            accent: rgb(0xa6e3a1).into(),
        });
        // Feed PTY output into the terminal on the main thread, batching
        // whatever has queued up so a burst becomes one redraw.
        cx.spawn(async move |this, cx| {
            while let Ok(mut chunk) = rx.recv().await {
                let mut eof = chunk.is_empty();
                while !eof && let Ok(more) = rx.try_recv() {
                    eof = more.is_empty();
                    chunk.extend_from_slice(&more);
                }
                let ok = this.update(cx, |view, cx| {
                    let t = &mut view.terminals[index];
                    t.feed(&chunk);
                    if eof {
                        t.feed(&[]);
                    }
                    cx.notify();
                });
                if ok.is_err() || eof {
                    break;
                }
            }
        })
        .detach();
    }

    fn focused_terminal(&self) -> Option<usize> {
        let id = self.focused_node?;
        self.nodes.iter().find(|n| n.id == id).and_then(|n| match n.kind {
            NodeKind::Terminal { session } => Some(session),
            _ => None,
        })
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
                self.focused_node = Some(n.id);
                let in_header = world.y - n.pos.y <= HEADER_H;
                if in_header {
                    self.drag = Some(Drag::Node {
                        index: i,
                        grab: point(world.x - n.pos.x, world.y - n.pos.y),
                    });
                }
            }
            None => {
                self.focused_node = None;
                self.drag = Some(Drag::Pan { last: screen });
            }
        }
        cx.notify();
    }

    /// If the cursor is over the focused terminal, scroll its scrollback instead of the canvas.
    fn scroll_terminal(&mut self, ev: &ScrollWheelEvent) -> bool {
        if ev.modifiers.platform || ev.modifiers.control {
            return false;
        }
        let Some(session) = self.focused_terminal() else { return false };
        let world = self.camera.screen_to_world(to_f32(ev.position));
        let over = self.node_at(world).map(|i| self.nodes[i].id) == self.focused_node;
        if !over {
            return false;
        }
        let line_h = terminal::BASE_FONT_SIZE * terminal::LINE_HEIGHT_FACTOR * self.camera.zoom;
        let lines = match ev.delta {
            ScrollDelta::Pixels(d) => f32::from(d.y) / line_h,
            ScrollDelta::Lines(d) => d.y * 3.,
        };
        self.scroll_accum += lines;
        let whole = self.scroll_accum.trunc();
        self.scroll_accum -= whole;
        if whole != 0. {
            // Scrolling content down (positive delta) means moving the viewport up.
            self.terminals[session].scroll(-(whole as isize));
        }
        true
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
        if self.scroll_terminal(ev) {
            cx.notify();
            return;
        }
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
            return;
        }
        if let Some(session) = self.focused_terminal()
            && self.terminals[session].key_down(&ev.keystroke)
        {
            cx.stop_propagation();
            cx.notify();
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

    fn render_node(&mut self, i: usize) -> gpui::AnyElement {
        let z = self.camera.zoom;
        let focused = self.focused_node == Some(self.nodes[i].id);
        let body = match self.nodes[i].kind {
            NodeKind::Card { ref body } => div()
                .p(px(10. * z))
                .flex()
                .flex_col()
                .children(body.lines().map(|l| div().child(l.to_string())))
                .into_any_element(),
            NodeKind::Terminal { session } => {
                let frame = self.terminals[session].frame();
                let paint_acc = self.frame_stats.paint_acc.clone();
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        let t = std::time::Instant::now();
                        terminal::paint_frame(&frame, bounds, z, focused, window, cx);
                        paint_acc.set(paint_acc.get() + t.elapsed().as_secs_f32() * 1000.);
                    },
                )
                .flex_1()
                .w_full()
                .into_any_element()
            }
        };
        let n = &self.nodes[i];
        let p = self.camera.world_to_screen(n.pos);
        let border = if focused { n.accent } else { n.accent.opacity(0.6) };
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(n.size.width * z))
            .h(px(n.size.height * z))
            .rounded(px(8. * z))
            .bg(rgb(0x313244))
            .border_1()
            .border_color(border)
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
            .into_any_element()
    }
}

impl Focusable for CanvasView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Terminal cell size in world units (at zoom 1.0).
fn terminal_cell_size(cx: &App) -> (f32, f32) {
    let ts = cx.text_system();
    let font_size = px(terminal::BASE_FONT_SIZE);
    let id = ts.resolve_font(&terminal::term_font());
    let w = ts.advance(id, font_size, 'M').map(|s| f32::from(s.width)).unwrap_or(8.0);
    (w, terminal::BASE_FONT_SIZE * terminal::LINE_HEIGHT_FACTOR)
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
        let render_start = std::time::Instant::now();
        if let Some(last) = self.frame_stats.last {
            self.frame_stats.intervals_ms.push(last.elapsed().as_secs_f32() * 1000.);
            let painted = self.frame_stats.paint_acc.replace(0.);
            self.frame_stats.paint_ms.push(painted);
        }
        self.frame_stats.last = Some(render_start);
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
        let mut node_elements = Vec::with_capacity(self.nodes.len());
        let vp = window.viewport_size();
        let (vw, vh): (f32, f32) = (vp.width.into(), vp.height.into());
        for i in 0..self.nodes.len() {
            // Cull nodes that are entirely off screen.
            let n = &self.nodes[i];
            let p = cam.world_to_screen(n.pos);
            let (w, h) = (n.size.width * cam.zoom, n.size.height * cam.zoom);
            if p.x > vw || p.y > vh || p.x + w < 0. || p.y + h < 0. {
                continue;
            }
            node_elements.push(self.render_node(i));
        }
        self.frame_stats.render_ms.push(render_start.elapsed().as_secs_f32() * 1000.);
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
            .children(node_elements)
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

/// Scripted demo steps used by the `screenshot` feature to exercise the canvas headlessly.
#[cfg(feature = "screenshot")]
impl CanvasView {
    fn synth_key(key: &str, ch: Option<&str>, control: bool) -> KeyDownEvent {
        KeyDownEvent {
            keystroke: gpui::Keystroke {
                key: key.into(),
                key_char: ch.map(Into::into),
                modifiers: gpui::Modifiers { control, ..Default::default() },
            },
            is_held: false,
            prefer_character_input: false,
        }
    }

    pub fn demo_step(&mut self, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) {
        let center = point(viewport.width / 2., viewport.height / 2.);
        match step {
            // Save the starting view to F1, type a command, move the sticky, zoom out.
            1 => {
                self.handle_camera_key(&Self::synth_key("f1", None, true), cx);
                if let Some(s) = self.focused_terminal() {
                    let cmd = "printf '\\033[1;32mhello\\033[0m from \\033[35mlibghostty\\033[0m in %s\\n' $TERM";
                    for c in cmd.chars() {
                        let (k, t) = match c {
                            ' ' => ("space".to_string(), " ".to_string()),
                            c => (c.to_ascii_lowercase().to_string(), c.to_string()),
                        };
                        let shift = !c.is_ascii_lowercase() && !c.is_ascii_digit() && c != ' ';
                        let mut ev = Self::synth_key(&k, Some(&t), false);
                        ev.keystroke.modifiers.shift = shift && c.is_ascii_uppercase();
                        self.terminals[s].key_down(&ev.keystroke);
                    }
                    self.terminals[s].key_down(&Self::synth_key("enter", Some("\n"), false).keystroke);
                }
                if let Some(n) = self.nodes.iter_mut().find(|n| n.id == 1) {
                    n.pos = point(900., 160.);
                }
                self.camera.zoom_at(center, 0.55);
            }
            // Jump back to F1 (animated).
            2 => {
                self.handle_camera_key(&Self::synth_key("f1", None, false), cx);
            }
            // Zoom way in on the terminal.
            3 => {
                self.camera.zoom_at(point(200., 420.), 2.2);
            }
            _ => {}
        }
        cx.notify();
    }
}

#[cfg(feature = "screenshot")]
impl CanvasView {
    /// Point the camera so every node fits in the viewport.
    pub fn demo_fit_all(&mut self, viewport: Size<f32>) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for n in &self.nodes {
            x0 = x0.min(n.pos.x);
            y0 = y0.min(n.pos.y);
            x1 = x1.max(n.pos.x + n.size.width);
            y1 = y1.max(n.pos.y + n.size.height);
        }
        let zoom = (viewport.width / (x1 - x0)).min(viewport.height / (y1 - y0)) * 0.95;
        self.camera = Camera { pos: point(x0 - 20., y0 - 20.), zoom };
    }

    pub fn demo_set_camera(&mut self, pos: Point<f32>, zoom: f32) {
        self.camera = Camera { pos, zoom };
    }
}

//! How the fleet looks (`docs/design/fleet-viz.md`, after the approved
//! mockups in `docs/design/fleet-node-mockups/`): agents as dots, chips or
//! cards by zoom; the regions with their clusters and KPI row; the run
//! node; the docked HUD and the failure toasts. Everything here reads the
//! [`FleetViz`](viz::FleetViz) computed once per change (`fleet.rs`) and paints; strips
//! and heat grids are quads in a `canvas`, not elements.

use battleground_source::viz::{self, AgentViz, Bar, Cell, Class, State};
use battleground_source::{NodeAddr, text};
use gpui::{
    AnyElement, BorderStyle, Bounds, Context, CursorStyle, FontWeight, Hsla, IntoElement, MouseButton, MouseDownEvent, ParentElement, ScrollDelta, ScrollEvent, Styled, canvas,
    div, fill, point, prelude::*, px, quad, rgb, size,
};

use super::fleet::{self, FAR, Level, NEAR, level};
use super::{CanvasView, STATUS_H};
use crate::theme::Tone;

use crate::terminal::Mono as _;
use crate::ui::chip::{Chip, Look};
use crate::ui::icon_button::IconButton;
use crate::ui::text::{TextSize, TextStyle as _};

/// The fleet's names for the app's colour tokens (`theme.rs`), read from the scheme on screen.
pub mod pal {
    use crate::theme;
    pub fn canvas() -> u32 {
        theme::t().bg
    }
    pub fn panel() -> u32 {
        theme::t().surface
    }
    pub fn panel2() -> u32 {
        theme::t().surface_hi
    }
    pub fn line() -> u32 {
        theme::t().border
    }
    pub fn text() -> u32 {
        theme::t().text
    }
    pub fn dim() -> u32 {
        theme::t().text_dim
    }
    pub fn faint() -> u32 {
        theme::t().text_faint
    }
    pub fn ok() -> u32 {
        theme::t().ok
    }
    pub fn fail() -> u32 {
        theme::t().err
    }
    pub fn timeout() -> u32 {
        theme::t().warn
    }
    pub fn run() -> u32 {
        theme::t().info
    }
    pub fn accent() -> u32 {
        theme::t().accent
    }
    /// A run's trace: the terminal background.
    pub fn term() -> u32 {
        theme::t().background
    }
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

pub fn class_tone(k: Class) -> Tone {
    match k {
        Class::Ok => Tone::Ok,
        Class::Fail => Tone::Err,
        Class::Timeout => Tone::Warn,
        Class::Interrupted => Tone::TextDim,
        Class::Running => Tone::Info,
        Class::Other => Tone::TextFaint,
    }
}

pub fn class_color(k: Class) -> Hsla {
    class_tone(k).hsla()
}

pub fn state_tone(s: State) -> Tone {
    match s {
        State::Live => Tone::Info,
        State::NeedsYou => Tone::Err,
        State::Last(k) => class_tone(k),
        State::Idle => Tone::TextFaint,
    }
}

pub fn state_color(s: State) -> Hsla {
    state_tone(s).hsla()
}

/// An agent's size on screen (px) at a zoom: dot, chip, or card (which
/// grows a little as you zoom further in).
pub fn form_px(zoom: f32) -> (f32, f32) {
    match level(zoom) {
        Level::Far => (20., 20.),
        Level::Mid => (150., 50.),
        Level::Near => {
            let k = card_scale(zoom);
            (262. * k, 222. * k)
        }
    }
}

pub fn card_scale(zoom: f32) -> f32 {
    (zoom / NEAR).clamp(1.0, 1.8)
}

/// A state dot (flat: its colour says it all).
fn dot(s: State, d: f32) -> gpui::Div {
    div().flex_none().size(px(d)).rounded_full().bg(state_color(s))
}

/// Run bars along a baseline: colour by outcome, height by duration over
/// the timeout (at least `min_h` px).
fn strip_canvas(bars: Vec<Bar>, w: f32, h: f32, min_h: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            let (x, y) = (b.origin.x, b.origin.y);
            let (bw, bh): (f32, f32) = (b.size.width.into(), b.size.height.into());
            window.paint_quad(fill(Bounds::new(point(x, y + px(bh - 1.)), size(px(bw), px(1.))), c(pal::line())));
            for bar in &bars {
                let hh = (min_h + bar.h * (bh - min_h)).min(bh);
                let wd = ((bar.x1 - bar.x0) * bw).max(1.6);
                let bx = (bar.x0 * bw).min(bw - wd);
                window.paint_quad(fill(Bounds::new(point(x + px(bx), y + px(bh - hh)), size(px(wd), px(hh))), class_color(bar.class)));
            }
        },
    )
    .w(px(w))
    .h(px(h))
}

/// The 7 × 24 heat grid: worst outcome per hour, opacity by count, future
/// cells outlined.
fn heat_canvas(cells: Vec<Option<Cell>>, now_i: usize, cell: f32, gap: f32) -> impl IntoElement {
    let w = 24. * cell + 23. * gap;
    let h = 7. * cell + 6. * gap;
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            for (i, cl) in cells.iter().enumerate() {
                let (row, col) = (i / 24, i % 24);
                let o = point(b.origin.x + px(col as f32 * (cell + gap)), b.origin.y + px(row as f32 * (cell + gap)));
                let r = Bounds::new(o, size(px(cell), px(cell)));
                let radius = px((cell * 0.22).max(1.));
                if i > now_i {
                    window.paint_quad(quad(r, radius, gpui::transparent_black(), px(1.), c(pal::text()).opacity(0.06), BorderStyle::Dashed));
                    continue;
                }
                let bg = match cl {
                    Some(cl) => class_color(cl.worst).opacity(0.45 + 0.55 * (cl.n as f32 / 3.).min(1.)),
                    None => c(pal::text()).opacity(0.04),
                };
                window.paint_quad(quad(r, radius, bg, px(0.), gpui::transparent_black(), BorderStyle::Solid));
            }
        },
    )
    .w(px(w))
    .h(px(h))
}

/// `pr·backend` for `pr-review-backend` (a clustered name), else the name.
fn short_name(name: &str, clustered: bool) -> String {
    match name.rsplit_once('-') {
        Some((p, rest)) if clustered => format!("{}·{rest}", p.split('-').next().unwrap_or(p)),
        _ => name.to_string(),
    }
}

impl CanvasView {
    /// An agent node, drawn by zoom level: a dot, a chip, or a card.
    pub(super) fn render_agent_node(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let n = &self.nodes[i];
        let p = self.camera.world_to_screen(n.pos);
        let (w, h) = (n.size.width * z, n.size.height * z);
        let Some(addr) = self.source_node_of(n).cloned() else { return div().into_any_element() };
        let id = n.id;
        if super::widgets::is_widget_path(&addr.path) {
            // A widget (its node is the whole frame): drawn by its frame;
            // here only the ⋯ in its strip.
            return div()
                .absolute()
                .left(px(p.x))
                .top(px(p.y))
                .w(px(w))
                .h(px(fleet::LABEL_H.min(n.size.height) * z))
                .flex()
                .items_center()
                .justify_end()
                .pr(px(10. * z))
                .child(self.agent_menu_button(id, (13. * z).clamp(9., 18.), cx))
                .into_any_element();
        }
        let Some(a) = self.fleet.viz.get(&addr.source).and_then(|v| v.agent(&addr.path).cloned()) else {
            // Placed, and no longer listed by its source.
            return div()
                .absolute()
                .left(px(p.x))
                .top(px(p.y))
                .w(px(w))
                .h(px(h))
                .rounded(px(6.))
                .bg(c(pal::panel()))
                .border_1()
                .border_color(c(pal::line()))
                .px(px(6.))
                .flex()
                .items_center()
                .gap(px(4.))
                .overflow_hidden()
                .mono()
                .text_style(TextSize::Tiny)
                .text_color(c(pal::faint()))
                .child(div().flex_1().min_w_0().truncate().child(format!("{} · not listed", crate::remote::clean(&n.title))))
                .when(level(z) != Level::Far, |d| d.child(self.agent_menu_button(id, 12., cx)))
                .into_any_element();
        };
        let focused = self.focused_node == Some(n.id) || self.selected.contains(&n.id);
        let down = self.fleet_source(&addr.source).is_none_or(|s| !matches!(s.status(), battleground_source::Status::Connected));
        let attn = a.needs.is_some() && self.source_attention(n).is_some();
        let root = div().absolute().left(px(p.x)).top(px(p.y)).w(px(w)).h(px(h)).when(down, |d| d.opacity(0.45));
        let el = match level(z) {
            Level::Far => {
                let col = state_color(a.state);
                let mut d = div().size_full().rounded_full().bg(col).border_2().border_color(c(pal::canvas()));
                if attn {
                    d = d.border_color(c(pal::fail()).opacity(0.6));
                }
                if focused {
                    d = d.border_color(c(pal::accent()));
                }
                root.child(d).when(attn && a.fails24 > 0, |r| {
                    r.child(
                        div()
                            .absolute()
                            .right(px(-10.))
                            .top(px(-10.))
                            .px(px(4.))
                            .rounded(px(8.))
                            .bg(c(pal::fail()))
                            .text_color(c(crate::theme::t().on_color))
                            .mono()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(9.5))
                            .line_height(px(15.))
                            .child(a.fails24.to_string()),
                    )
                })
            }
            Level::Mid => root.child(self.agent_chip(&a, attn, focused)).child(div().absolute().top(px(4.)).right(px(4.)).child(self.agent_menu_button(id, 12., cx))),
            Level::Near => root
                .child(self.agent_card(&addr, &a, attn, focused, card_scale(z), cx))
                .child(div().absolute().top(px(6.)).right(px(6.)).child(self.agent_menu_button(id, (12. * card_scale(z)).max(11.), cx))),
        };
        el.into_any_element()
    }

    /// ⋯ on an agent or a block's header: its node menu (move to a
    /// workspace or project).
    fn agent_menu_button(&self, id: usize, fs: f32, cx: &mut Context<Self>) -> AnyElement {
        let open = self.node_menu.as_ref().is_some_and(|m| m.node == id);
        IconButton::new("⋯")
            .scale(fs / 12.)
            .active(open)
            .build()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.toggle_node_menu(id);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    fn agent_border(a: &AgentViz, attn: bool, focused: bool) -> Hsla {
        if focused {
            c(pal::accent())
        } else if attn {
            c(pal::fail()).opacity(0.7)
        } else if a.state == State::Live {
            c(pal::run()).opacity(0.55)
        } else {
            c(pal::line())
        }
    }

    fn agent_chip(&self, a: &AgentViz, attn: bool, focused: bool) -> gpui::Div {
        let border = Self::agent_border(a, attn, focused);
        div()
            .size_full()
            .bg(c(pal::panel()))
            .border_1()
            .border_color(border)
            .rounded(px(8.))
            .px(px(8.))
            .py(px(6.))
            .flex()
            .flex_col()
            .gap(px(5.))
            .overflow_hidden()
            .child(
                div().flex().items_center().gap(px(6.)).h(px(15.)).child(dot(if attn && a.state != State::Live { State::NeedsYou } else { a.state }, 8.)).child(
                    div().flex_1().min_w_0().truncate().mono().font_weight(FontWeight::SEMIBOLD).text_style(TextSize::Small).text_color(c(pal::text())).child(a.name.clone()),
                ),
            )
            .child(strip_canvas(a.strip24.clone(), 132., 16., 3.))
    }

    fn agent_card(&self, addr: &NodeAddr, a: &AgentViz, attn: bool, focused: bool, k: f32, cx: &mut Context<Self>) -> gpui::Div {
        let border = Self::agent_border(a, attn, focused);
        let s = |v: f32| px(v * k);
        let mono = |size: TextSize, col: u32| div().mono().text_scaled(size, k).text_color(c(col)).whitespace_nowrap();
        let inner = 238. * k;
        let foot_row = |l: gpui::Div, r: gpui::Div| div().flex().justify_between().gap(s(8.)).child(l.min_w_0().truncate()).child(r.flex_none());
        let footer: gpui::Div = match &a.live {
            Some(l) => {
                let elapsed = (fleet::now_secs() - l.started).max(0.0);
                let pct = (elapsed / l.timeout).clamp(0.0, 1.0) as f32;
                let bar = if pct > 0.8 { pal::timeout() } else { pal::run() };
                div()
                    .flex()
                    .flex_col()
                    .gap(s(4.))
                    .child(foot_row(
                        mono(TextSize::Meta, pal::run()).child(
                            l.tool.as_ref().map(|t| format!("▸ {t}")).unwrap_or_else(|| if l.turn > 0 { format!("turn {} · thinking", l.turn) } else { "starting…".into() }),
                        ),
                        mono(TextSize::Meta, pal::dim()).child(format!("t{} · {}", l.turn, viz::fmt_dur(elapsed))),
                    ))
                    .child(div().h(s(4.)).w_full().rounded(s(3.)).bg(c(pal::panel2())).child(div().h_full().w(px(inner * pct)).rounded(s(3.)).bg(c(bar))))
                    .child(foot_row(
                        mono(TextSize::Meta, pal::dim()).child(format!("{}{}", l.subject, if l.more > 0 { format!(" · +{} more", l.more) } else { String::new() })),
                        mono(TextSize::Meta, pal::dim()).child(l.cost.map(|c| format!("${c:.2}")).unwrap_or_default()),
                    ))
            }
            None => {
                let last = match &a.last {
                    Some(l) => div().flex().gap(s(5.)).child(mono(TextSize::Meta, 0).text_color(class_color(l.class)).child(l.class.glyph())).child(
                        mono(TextSize::Meta, pal::dim()).child(format!("{} ago{}", viz::short(l.ago), l.duration.map(|d| format!(" · {}", viz::short(d))).unwrap_or_default())),
                    ),
                    None => mono(TextSize::Meta, pal::dim()).child("no runs"),
                };
                let rate = a.rate7d().map(|r| format!("7d {:.0}% · {}", r * 100., a.runs7d)).unwrap_or_else(|| "7d —".into());
                let second = if attn {
                    foot_row(mono(TextSize::Meta, pal::fail()).child(format!("{} failed · needs you", a.fails24.max(1))), mono(TextSize::Meta, pal::dim()).child(a.next.clone()))
                } else {
                    foot_row(mono(TextSize::Meta, pal::faint()).child(a.model.trim_start_matches("claude-").to_string()), mono(TextSize::Meta, pal::faint()).child(a.next.clone()))
                };
                div().flex().flex_col().gap(s(3.)).child(foot_row(last, mono(TextSize::Meta, pal::dim()).child(rate))).child(second)
            }
        };
        let open = addr.clone();
        let cell = ((inner - 14. * k - 23. * 2.) / 24.).max(3.);
        div()
            .size_full()
            .bg(c(pal::panel()))
            .border_1()
            .border_color(border)
            .rounded(s(10.))
            .pt(s(11.))
            .pb(s(10.))
            .px(s(12.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(7.))
                    .h(s(18.))
                    .child(dot(if attn && a.state != State::Live { State::NeedsYou } else { a.state }, 9. * k))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .mono()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_scaled(TextSize::Lead, k)
                            .text_color(c(pal::text()))
                            .child(a.name.clone()),
                    )
                    .child(Chip::new(a.trigger.clone(), c(pal::dim()), Look::Tag).zoom(k).build().flex_shrink_0().max_w(px(120. * k)).truncate()),
            )
            .child(div().mt(s(8.)).child(strip_canvas(a.strip24.clone(), inner, 30. * k, 5. * k)))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .mt(s(2.))
                    .child(mono(TextSize::Tiny, pal::faint()).child("−24h"))
                    .child(mono(TextSize::Tiny, pal::faint()).child("−12h"))
                    .child(mono(TextSize::Tiny, pal::faint()).child("now")),
            )
            .child(div().mt(s(6.)).cursor_pointer().child(footer).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    // The live run, else the one that needs you, else the latest.
                    if let Some(n) = v.fleet.nodes.get(&open).and_then(|id| v.node_index(*id)).map(|i| &v.nodes[i])
                        && let Some(run) = v.agent_run_to_open(n)
                    {
                        v.open_run_and_fly(&run, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            ))
            .child(
                div()
                    .mt(s(8.))
                    .flex()
                    .gap(px(2.))
                    .child(
                        div().w(s(12.)).flex().flex_col().gap(px(2.)).children(
                            a.heat_days
                                .iter()
                                .map(|d| div().h(px(cell)).flex().items_center().mono().text_size(px((cell + 1.5).min(9.5 * k))).text_color(c(pal::faint())).child(d.to_string())),
                        ),
                    )
                    .child(heat_canvas(a.heat.clone(), a.heat_now, cell, 2.)),
            )
    }

    /// The widgets on this canvas, under the nodes: each frame (its node's
    /// size), its header strip (label, summary, a fleet's KPI row), a
    /// fleet's cluster boxes, and the resize grip in its corner.
    pub(super) fn render_fleet_regions(&mut self) -> Vec<AnyElement> {
        self.layout_fleet_boxes();
        let z = self.camera.zoom;
        let lvl = level(z);
        let accent = c(pal::accent());
        let mut out = Vec::new();
        let resizing = match self.drag {
            Some(super::Drag::Resize { index, .. }) => self.nodes.get(index).map(|n| n.id),
            _ => None,
        };
        for w in &self.fleet.widgets {
            let Some((pos, sz, project)) = self.widget_rect(w) else { continue };
            if project != self.project {
                continue;
            }
            let picked = self.focused_node == Some(w.node) || self.selected.contains(&w.node) || resizing == Some(w.node);
            let p = self.camera.world_to_screen(pos);
            let mut region = div()
                .absolute()
                .left(px(p.x))
                .top(px(p.y))
                .w(px(sz.width * z))
                .h(px(sz.height * z))
                .rounded(px(14. * z))
                .bg(c(pal::canvas()).opacity(if w.down { 0.35 } else { 0.7 }))
                .border_1()
                .border_color(accent.opacity(if picked { 0.8 } else { 0.3 }))
                .flex()
                .flex_col()
                .overflow_hidden();
            region = region.child(
                div()
                    .h(px(fleet::LABEL_H * z))
                    .flex_none()
                    .px(px(14. * z))
                    .pr(px(40. * z))
                    .flex()
                    .items_center()
                    .gap(px(10. * z))
                    .mono()
                    .text_size(px((13. * z).max(9.)))
                    .overflow_hidden()
                    // What it is, its filter as chips, what needs you; the
                    // connection only when it is down.
                    .child(div().flex_none().text_color(if w.down { c(pal::fail()) } else { accent }).child(crate::remote::clean(&w.title)))
                    .children(super::widgets::filter_chips(&w.filter, (11. * z).max(8.)))
                    .children(w.summary.iter().map(|(t, col)| div().flex_none().text_color(c(*col)).child(t.clone())))
                    .when(w.down, |d| d.child(div().min_w_0().truncate().text_color(c(pal::fail())).child(crate::remote::clean(&w.status)))),
            );
            if lvl != Level::Far
                && let Some(k) = &w.kpis
            {
                region = region.child(kpi_row(k, z));
            }
            if let Some(e) = &w.empty {
                region = region.child(div().px(px(14. * z)).pt(px(20. * z)).mono().text_scaled(TextSize::Title, z).text_color(c(pal::faint())).child(e.clone()));
            }
            // The corner's grip (`Zone::Grip`: a mouse-down there starts `Drag::Resize`).
            region = region.child(super::grip(z));
            out.push(region.into_any_element());
            for cb in self.fleet.cluster_boxes.get(&w.addr).into_iter().flatten() {
                let q = self.camera.world_to_screen(cb.pos);
                let fs = (11. * z).clamp(8., 16.);
                out.push(
                    div()
                        .absolute()
                        .left(px(q.x))
                        .top(px(q.y))
                        .w(px(cb.size.width * z))
                        .h(px(cb.size.height * z))
                        .rounded(px(12. * z))
                        .border_1()
                        .border_dashed()
                        .border_color(accent.opacity(0.35))
                        .bg(accent.opacity(0.035))
                        .child(
                            div()
                                .absolute()
                                .left(px(10. * z))
                                .top(px(-fs * 0.7))
                                .px(px(6.))
                                .bg(c(pal::canvas()))
                                .flex()
                                .gap(px(6.))
                                .mono()
                                .text_size(px(fs))
                                .whitespace_nowrap()
                                .child(div().text_color(accent).child(cb.label.clone()))
                                .when(cb.live > 0, |d| d.child(div().text_color(c(pal::run())).child(format!("· {} live", cb.live))))
                                .when(cb.needs > 0, |d| d.child(div().text_color(c(pal::fail())).child(format!("· {} ✗", cb.needs)))),
                        )
                        .into_any_element(),
                );
            }
        }
        out
    }

    /// A run node's body (the mockups' F): header line, the trace streaming,
    /// meters, actions and the step-in command.
    pub(super) fn source_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let n = &self.nodes[i];
        let id = n.id;
        let u = |v: f32| px(v * z);
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col)).whitespace_nowrap();
        let Some(addr) = self.source_node_of(n).cloned() else { return div().into_any_element() };
        if addr.kind() == "item" {
            return self.item_body(i, cx);
        }
        if matches!(addr.kind(), "target" | "deployment") {
            return self.deploy_body(i, cx);
        }
        if addr.kind() == "alert" {
            return self.alert_body(i, cx);
        }
        let Some(m) = self.fleet_model(&addr.source) else { return div().into_any_element() };
        let Some(r) = m.runs.get(&addr.path) else {
            return div().flex_1().p(u(14.)).child(mono(TextSize::Body, pal::dim()).child("loading the run (run:<id> join)…")).into_any_element();
        };
        // Borrowed from the model as of the last update: no copies per frame.
        let agent = m.agents.get(&r.agent_path());
        let empty = battleground_source::Trace::default();
        let trace = m.trace_of(&r.id).unwrap_or(&empty);
        let events = m.events.get(&r.id);
        let class = viz::class(&r.outcome, r.failure_reason.as_deref());
        let running = r.is_running();
        let now = fleet::now_secs();
        let started = r.started();
        let ended = text::num(&r.ended_at);
        let elapsed = (ended.unwrap_or(now) - started).max(0.0);
        let timeout = self.fleet.open_runs.iter().find(|o| o.node == id).map_or(viz::DEFAULT_TIMEOUT, |o| o.timeout);
        let pct = (elapsed / timeout).clamp(0.0, 1.0) as f32;
        let live = r.live.clone().unwrap_or_default();
        let turns = trace.turns.max(r.turns.unwrap_or(0)).max(live.turn.unwrap_or(0));
        let (tin, tout) = live.tokens.as_ref().map_or((trace.tokens_in, trace.tokens_out), |t| (t.input.max(trace.tokens_in), t.out.max(trace.tokens_out)));
        let cost = r.cost_usd.or(live.cost_usd).or(trace.cost_usd);
        // A run an operator asked for (⌘K → Ask agent…) is not the agent's usual trigger.
        let asked = r.trigger_kind.as_deref() == Some("operator");
        let subject = r.subjects.first().map(viz::subject_label).unwrap_or_else(|| if asked { "asked".into() } else { agent.map(viz::trigger_label).unwrap_or_default() });
        let host = r.host.clone().or_else(|| agent.and_then(|a| a.host.clone())).unwrap_or_default();
        let session = r.session_id.clone().unwrap_or_else(|| "-".into());
        let st = if running { State::Live } else { State::Last(class) };

        // Left: the title line, meta, and the trace.
        let outcome_chip = if running {
            Chip::new("live", c(pal::run()), Look::Tag).zoom(z).build()
        } else {
            Chip::new(format!("{} {}", class.glyph(), class.word()), class_color(class), Look::Tag).zoom(z).build()
        };
        let meta = format!(
            "{host} · {subject} · started {} · session {session}",
            text::time(started + self.fleet.tz_offset as f64)[11..16].to_string() + if self.fleet.tz_offset == 0 { "Z" } else { "" }
        );
        let row_h = 18.;
        // An ask's answer sits under the trace; the trace gives it the room.
        let answer: Option<std::sync::Arc<Vec<String>>> = r.answer.as_deref().map(|a| self.fleet.answers.rows(&addr, a, ANSWER_COLS)).filter(|l| !l.is_empty());
        let answer_h = if answer.is_some() { ANSWER_H + 10. } else { 0. };
        let trace_h = fleet::RUN_H - 28. - 24. - 22. - 20. - 18. - if r.attention.is_some() { 18. } else { 0. } - answer_h;
        let rows = ((trace_h / row_h) as usize).max(3);
        let mut shown: Vec<&battleground_source::Event> = events.map(|ev| ev.iter().rev().take(rows).collect()).unwrap_or_default();
        shown.reverse();
        let fade = shown.len().min(4);
        let trace_rows = shown.iter().enumerate().map(|(k, e)| {
            let (label, col) = match e.kind.as_str() {
                "tool" => (format!("▸ {}", e.tool.clone().unwrap_or_else(|| e.summary.clone())), pal::run()),
                "tool_done" if e.is_error == Some(true) => (format!("✗ error {}", e.tool.clone().unwrap_or_default()), pal::fail()),
                "tool_done" => (format!("✓ {}", e.tool.clone().unwrap_or_else(|| e.summary.clone())), pal::ok()),
                "turn" => (e.turn.map(|t| format!("turn {t}")).unwrap_or_else(|| e.summary.clone()), pal::accent()),
                "result" if e.is_error != Some(true) => (e.summary.clone(), pal::ok()),
                "result" | "error" => (e.summary.clone(), pal::fail()),
                _ => (e.summary.clone(), pal::faint()),
            };
            let off = e.at().map(|t| format!("+{}", viz::fmt_dur(t - started))).unwrap_or_default();
            let opacity = if shown.len() >= rows && k < fade { 0.25 + 0.2 * k as f32 } else { 1.0 };
            div()
                .h(u(row_h))
                .flex()
                .items_center()
                .gap(u(10.))
                .opacity(opacity)
                .child(div().flex_none().size(u(10.)).rounded_full().bg(c(col)).border_2().border_color(c(pal::panel())))
                .child(mono(TextSize::Body, pal::faint()).w(u(62.)).flex_none().text_right().child(off))
                .child(mono(TextSize::Body, pal::dim()).w(u(66.)).flex_none().child(e.kind.clone()))
                .child(mono(TextSize::Body, pal::text()).flex_1().min_w_0().truncate().child(crate::remote::clean(&label)))
        });
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(u(8.))
                    .h(u(22.))
                    .child(dot(st, 9. * z))
                    .child(div().mono().font_weight(FontWeight::SEMIBOLD).text_scaled(TextSize::Head, z).text_color(c(pal::text())).whitespace_nowrap().child(r.agent.clone()))
                    .child(Chip::new(format!("run {}", fleet::short_run(&r.id)), c(pal::dim()), Look::Tag).zoom(z).build())
                    .child(outcome_chip),
            )
            .child(mono(TextSize::Small, pal::dim()).mt(u(3.)).truncate().child(crate::remote::clean(&meta)))
            .children(r.attention.as_ref().map(|a| mono(TextSize::Small, pal::fail()).mt(u(3.)).truncate().child(crate::remote::clean(&format!("{}: {}", a.reason, a.text)))))
            .child(
                div()
                    .mt(u(10.))
                    .flex_1()
                    .relative()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .overflow_hidden()
                    .child(div().absolute().left(u(4.5)).top_0().bottom_0().w(px(1.)).bg(c(pal::line())))
                    .when(shown.is_empty(), |d| {
                        d.child(mono(TextSize::Body, pal::faint()).child(if self.fleet.models.get(&addr.source).is_some_and(|m| m.trace_of(&r.id).is_none()) {
                            "no events yet"
                        } else {
                            ""
                        }))
                    })
                    .children(trace_rows),
            )
            .children(answer.map(|lines| {
                let note = if r.answer_truncated == Some(true) { " · cut short by the source" } else { "" };
                let n = lines.len();
                // More rows than the box shows: the wheel scrolls them once the node is selected.
                let more = if n > ANSWER_ROWS {
                    let hint = if self.focused_node == Some(id) { "scroll for the rest" } else { "select the node, then scroll for the rest" };
                    format!(" · {n} lines · {hint}")
                } else {
                    String::new()
                };
                let top = self.answer_top(&addr, n);
                let row_h = u(ANSWER_ROW);
                div()
                    .mt(u(10.))
                    .flex_none()
                    .h(u(ANSWER_H))
                    .bg(c(pal::panel2()))
                    .rounded(u(8.))
                    .px(u(10.))
                    .py(u(7.))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(mono(TextSize::Caption, pal::dim()).h(u(ANSWER_HEAD)).flex_none().child(format!("answer{note}{more}")))
                    // Only the rows in view are built, so a 64 KiB answer costs what a short one does.
                    .children(lines.iter().skip(top).take(ANSWER_ROWS).map(|l| mono(TextSize::Body, pal::text()).h(row_h).flex_none().child(l.clone())))
            }));

        // Right: meters, actions, the command, the note.
        let meter = |k: &str, v: AnyElement| {
            div().flex_1().min_w_0().bg(c(pal::panel2())).rounded(u(8.)).px(u(10.)).py(u(7.)).child(mono(TextSize::Caption, pal::dim()).child(k.to_string())).child(v)
        };
        let big = move |t: String, col: Hsla| div().mono().font_weight(FontWeight::SEMIBOLD).text_size(px(17. * z)).text_color(col).whitespace_nowrap().child(t);
        let bar_col = if pct > 0.8 { pal::timeout() } else { pal::run() };
        let elapsed_meter = div()
            .bg(c(pal::panel2()))
            .rounded(u(8.))
            .px(u(10.))
            .py(u(7.))
            .child(mono(TextSize::Caption, pal::dim()).child(format!("elapsed / timeout {}", viz::fmt_dur(timeout))))
            .child(big(viz::fmt_dur(elapsed), if running { c(pal::run()) } else { c(pal::text()) }))
            .child(div().mt(u(5.)).h(u(4.)).w_full().rounded(u(3.)).bg(c(pal::canvas())).child(div().h_full().w(gpui::relative(pct)).rounded(u(3.)).bg(c(bar_col))));
        let tools = if trace.tool_errors > 0 { format!("{} · {}✗", trace.tools, trace.tool_errors) } else { trace.tools.to_string() };
        let tokens = div().flex().gap(u(6.)).child(big(viz::kilo(tin), c(pal::text()))).child(big(format!("/ {}", viz::kilo(tout)), c(pal::dim())));
        let has_step_in = agent.is_some_and(|a| a.actions.iter().any(|x| x == "step_in"));
        let pinned = self.fleet.open_runs.iter().any(|o| o.node == id && o.pinned);
        let held = self.fleet.pending_spawn.as_ref().filter(|(nid, ..)| *nid == id).map(|(_, _, s)| battleground_source::text::command(&s.argv));
        let btn = move |label: &str, primary: bool, enabled: bool| {
            div()
                .flex_none()
                .px(u(10.))
                .py(u(4.))
                .rounded(u(6.))
                .border_1()
                .border_color(c(if primary { pal::run() } else { pal::line() }))
                .bg(c(if primary { pal::run() } else { pal::panel2() }))
                .text_scaled(TextSize::Body, z)
                .text_color(c(if primary { crate::theme::t().on_color } else { pal::text() }))
                .when(primary, |d| d.font_weight(FontWeight::SEMIBOLD))
                .when(!enabled, |d| d.opacity(0.45))
                .when(enabled, |d| d.cursor_pointer())
                .whitespace_nowrap()
                .child(label.to_string())
        };
        let mut acts: Vec<AnyElement> = Vec::new();
        if has_step_in {
            acts.push(
                btn("Step in", true, true)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.source_action(id, "step_in", cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
        acts.push(
            btn(if pinned { "Pinned" } else { "Pin to canvas" }, false, true)
                .when(pinned, |d| d.border_color(c(pal::accent())).text_color(c(pal::accent())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.toggle_pin_run(id);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        );
        acts.push(btn("Send…", false, false).into_any_element());
        acts.push(btn("Cancel", false, false).into_any_element());
        let mut held_acts: Vec<AnyElement> = Vec::new();
        if held.is_some() {
            for (label, confirm) in [("Run here", true), ("Dismiss", false)] {
                held_acts.push(
                    btn(label, false, true)
                        .when(confirm, |d| d.bg(c(pal::timeout()).opacity(0.45)).border_color(c(pal::timeout())))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                v.answer_pending_spawn(confirm, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                );
            }
        }
        let cmd = format!("bgr action {}:run/{} step_in --open", addr.source, r.id.trim_start_matches("run/"));
        let spawn = self.fleet.last_spawn.get(&id).cloned();
        let mut term_lines: Vec<AnyElement> = vec![
            div()
                .flex()
                .gap(u(7.))
                .child(mono(TextSize::Meta, pal::ok()).child("$"))
                .child(mono(TextSize::Meta, pal::text()).whitespace_normal().flex_1().min_w_0().child(cmd))
                .into_any_element(),
        ];
        match (&held, &spawn) {
            // In full, wrapped: it is what "Run here" runs.
            (Some(argv), _) => term_lines
                .push(mono(TextSize::Meta, pal::timeout()).whitespace_normal().child(crate::remote::clean(&format!("would run on this computer: {argv}"))).into_any_element()),
            (None, Some(s)) => term_lines.push(
                mono(TextSize::Meta, pal::dim())
                    .whitespace_normal()
                    .child(crate::remote::clean(&format!("→ {} -- {}", if s.host.is_empty() { "local" } else { &s.host }, battleground_source::text::command(&s.argv))))
                    .into_any_element(),
            ),
            (None, None) => {
                term_lines.push(mono(TextSize::Meta, pal::dim()).truncate().child(crate::remote::clean(&format!("→ {host} -- agent-{}-interactive", r.agent))).into_any_element());
                term_lines.push(
                    mono(TextSize::Meta, pal::dim())
                        .truncate()
                        .child(crate::remote::clean(&format!("    --resume {session}   (the reply names the exact argv)")))
                        .into_any_element(),
                );
            }
        }
        let is_held = held.is_some();
        let right = div()
            .w(u(440.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(u(8.))
            // A held command needs the room: it must be readable in full.
            .when(!is_held, |d| {
                d.child(elapsed_meter)
                    .child(
                        div()
                            .flex()
                            .gap(u(8.))
                            .child(meter("turns", big(turns.to_string(), c(pal::text())).into_any_element()))
                            .child(meter("tool calls", big(tools, c(pal::text())).into_any_element())),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(u(8.))
                            .child(meter("tokens in / out", tokens.into_any_element()))
                            .child(meter("cost", big(cost.map(|c| format!("${c:.3}")).unwrap_or_else(|| "—".into()), c(pal::text())).into_any_element())),
                    )
            })
            .child(div().mt(u(2.)).flex().gap(u(8.)).children(acts))
            .when(!held_acts.is_empty(), |d| {
                d.child(div().flex().items_center().gap(u(8.)).child(mono(TextSize::Small, pal::timeout()).child("not on an hc machine:")).children(held_acts))
            })
            .child(
                div()
                    .flex_none()
                    .bg(c(pal::term()))
                    .border_1()
                    .border_color(c(pal::line()))
                    .rounded(u(8.))
                    .px(u(11.))
                    .py(u(8.))
                    .flex()
                    .flex_col()
                    .gap(u(3.))
                    .overflow_hidden()
                    .children(term_lines),
            )
            .child(div().mono().text_scaled(TextSize::Caption, z).text_color(c(pal::faint())).child(if r.answer.is_some() {
                "The digest carries event kinds, tool names, counts and cost, not message text or tool inputs; for those, step in. The answer of an ask is the one exception."
            } else {
                "The digest carries event kinds, tool names, counts and cost. It never carries message text or tool inputs; for those, step in."
            }));
        div().flex_1().w_full().min_h_0().bg(c(pal::panel())).p(u(14.)).flex().gap(u(16.)).overflow_hidden().child(left).child(right).into_any_element()
    }

    /// The HUD docked at the top of the window, on the canvases it is on
    /// for: one segment per agent (dot, short name, 12 h strip), then live ·
    /// need you · spend, and a chevron that collapses it to a small bar.
    pub(super) fn render_hud(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.fleet.hud_rect = None;
        if self.fleet.viz.is_empty() || self.maximized.is_some() || !self.hud_here() {
            return None;
        }
        let left = self.sidebar_width() + 12.;
        if self.fleet.hud_collapsed {
            return Some(self.render_hud_bar(left, cx));
        }
        let (vw, _) = self.last_viewport;
        let width = (vw - left - 12.).max(200.);
        let height = 46.;
        self.fleet.hud_rect = Some((point(left, 10.), size(width, height)));
        let mut segs: Vec<AnyElement> = Vec::new();
        let (mut live, mut needs, mut spend) = (0, 0, 0.0);
        let agents: usize = self.fleet.viz.values().map(|v| v.agents.len()).sum();
        let seg_w = ((width - 300.) / agents.max(1) as f32).clamp(58., 96.);
        for src in &self.fleet.sources {
            let Some(v) = self.fleet.viz.get(src.name()).cloned() else { continue };
            live += v.kpis.live;
            needs += v.kpis.needs;
            spend += v.kpis.spend24;
            let clustered: std::collections::HashSet<usize> = v.clusters.iter().filter(|c| c.label.ends_with("-*")).flat_map(|c| c.agents.iter().copied()).collect();
            for cl in &v.clusters {
                for &ai in &cl.agents {
                    let a = &v.agents[ai];
                    let attn = a.needs.is_some();
                    let target = NodeAddr::new(src.name(), &a.path);
                    segs.push(
                        div()
                            .flex_none()
                            .w(px(seg_w))
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .px(px(6.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .when(attn, |d| d.bg(c(pal::fail()).opacity(0.12)))
                            .cursor_pointer()
                            .hover(|d| d.bg(c(pal::panel2())))
                            .child(div().flex().items_center().gap(px(5.)).child(dot(if attn { State::NeedsYou } else { a.state }, 7.)).child(
                                div().min_w_0().truncate().mono().text_style(TextSize::Caption).text_color(c(pal::dim())).child(short_name(&a.name, clustered.contains(&ai))),
                            ))
                            .child(strip_canvas(a.strip12.clone(), seg_w - 12., 12., 2.))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.fly_to_agent(&target, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let sum = div()
            .flex_none()
            .ml_auto()
            .pl(px(10.))
            .border_l_1()
            .border_color(c(pal::line()))
            .flex()
            .items_center()
            .gap(px(12.))
            .mono()
            .text_style(TextSize::Meta)
            .whitespace_nowrap()
            .child(div().text_color(c(pal::run())).child(format!("● {live} live")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_color(c(if needs > 0 { pal::fail() } else { pal::dim() }))
                    .cursor_pointer()
                    .child(format!("✗ {needs} need you"))
                    .child(div().px(px(4.)).border_1().border_color(c(pal::line())).rounded(px(4.)).text_style(TextSize::Caption).text_color(c(pal::dim())).child("⌘J"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _: &MouseDownEvent, _, cx| {
                            v.jump_to_next_attention(cx);
                            cx.stop_propagation();
                        }),
                    ),
            )
            .child(div().text_color(c(pal::dim())).child(format!("${spend:.2} 24h")))
            .child(chevron("⌃").on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, _, cx| {
                    v.set_hud_collapsed(true, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            ));
        Some(
            div()
                .absolute()
                .left(px(left))
                .top(px(10.))
                .w(px(width))
                .h(px(height))
                .bg(c(pal::panel()))
                .border_1()
                .border_color(c(pal::line()))
                .rounded(px(10.))
                .flex()
                .items_center()
                .gap(px(2.))
                .px(px(6.))
                .overflow_hidden()
                .cursor(CursorStyle::Arrow)
                .on_mouse_down(MouseButton::Left, cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()))
                .child(div().flex_1().min_w_0().flex().items_center().gap(px(2.)).overflow_hidden().children(segs))
                .child(sum)
                .into_any_element(),
        )
    }

    /// The HUD collapsed: one small bar (live · need you · spend), a
    /// chevron to open it again.
    fn render_hud_bar(&mut self, left: f32, cx: &mut Context<Self>) -> AnyElement {
        let (live, needs, spend) = self.fleet.viz.values().fold((0, 0, 0.0), |(l, n, s), v| (l + v.kpis.live, n + v.kpis.needs, s + v.kpis.spend24));
        let (w, h) = (300., 26.);
        self.fleet.hud_rect = Some((point(left, 10.), size(w, h)));
        div()
            .absolute()
            .left(px(left))
            .top(px(10.))
            .h(px(h))
            .px(px(8.))
            .bg(c(pal::panel()))
            .border_1()
            .border_color(c(pal::line()))
            .rounded(px(6.))
            .flex()
            .items_center()
            .gap(px(10.))
            .mono()
            .text_style(TextSize::Small)
            .whitespace_nowrap()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, _: &MouseDownEvent, _, cx| {
                    v.set_hud_collapsed(false, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(div().text_color(c(pal::dim())).child("fleet"))
            .child(div().text_color(c(pal::run())).child(format!("● {live} live")))
            .child(div().text_color(c(if needs > 0 { pal::fail() } else { pal::dim() })).child(format!("✗ {needs}")))
            .child(div().text_color(c(pal::dim())).child(format!("${spend:.2}")))
            .child(chevron("⌄"))
            .into_any_element()
    }

    /// Failure toasts, bottom right (above the minimap), where the HUD is:
    /// Step in · Open run · Dismiss.
    pub(super) fn render_toasts(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.fleet.toast_rect = None;
        // Run toasts go with the fleet HUD; a deploy flag's show on any canvas.
        let deploy_toast = self.fleet.toasts.iter().any(|t| t.run.kind() != "run");
        if self.fleet.toasts.is_empty() || self.maximized.is_some() || !(self.hud_here() || deploy_toast) {
            return None;
        }
        let (vw, vh) = self.last_viewport;
        let w = 320.;
        let bottom = STATUS_H + if self.minimap_xf.is_some() { super::panels::MINIMAP.1 + 2. * super::panels::MINIMAP_MARGIN } else { 14. };
        let n = self.fleet.toasts.len() as f32;
        let h = n * 104. + (n - 1.) * 10.;
        self.fleet.toast_rect = Some((point(vw - w - 16., vh - bottom - h), size(w, h)));
        let btn = |label: &str, primary: bool| {
            div()
                .flex_none()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(c(if primary { pal::run() } else { pal::line() }))
                .bg(c(if primary { pal::run() } else { pal::panel2() }))
                .text_style(TextSize::Body)
                .text_color(c(if primary { crate::theme::t().on_color } else { pal::text() }))
                .when(primary, |d| d.font_weight(FontWeight::SEMIBOLD))
                .cursor_pointer()
                .child(label.to_string())
        };
        let toasts: Vec<AnyElement> = self
            .fleet
            .toasts
            .iter()
            .map(|t| {
                let (a, b, d) = (t.run.clone(), t.run.clone(), t.run.clone());
                let ago = t.at.elapsed().as_secs();
                div()
                    .w(px(w))
                    .h(px(104.))
                    .bg(c(pal::panel()))
                    .border_1()
                    .border_color(c(pal::fail()).opacity(0.7))
                    .rounded(px(10.))
                    .px(px(12.))
                    .py(px(10.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .mono()
                            .text_style(TextSize::Body)
                            .child(dot(State::NeedsYou, 9.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c(pal::text()))
                                    .truncate()
                                    .child(t.head.clone().unwrap_or_else(|| format!("{} {}", t.agent, t.class.word()))),
                            )
                            .child(div().flex_none().text_color(c(pal::faint())).child(if ago < 5 { "just now".to_string() } else { format!("{ago}s ago") })),
                    )
                    .child(div().mt(px(3.)).mb(px(8.)).mono().text_style(TextSize::Small).text_color(c(pal::dim())).truncate().child(crate::remote::clean(&t.line)))
                    .when(t.run.kind() != "run", |el| {
                        let (o, d) = (t.run.clone(), t.run.clone());
                        el.child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(btn("Open", true).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.open_deploy(&o, cx);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ))
                                .child(btn("Dismiss", false).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.dismiss_toast(&d);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                )),
                        )
                    })
                    .when(t.run.kind() == "run", |el| {
                        el.child(
                            div()
                                .flex()
                                .gap(px(8.))
                                .child(btn("Step in", true).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.step_in_run(&a, cx);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ))
                                .child(btn("Open run", false).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.open_run_and_fly(&b, cx);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ))
                                .child(btn("Dismiss", false).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.dismiss_toast(&d);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                )),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        Some(
            div()
                .absolute()
                .right(px(16.))
                .bottom(px(bottom))
                .w(px(w))
                .flex()
                .flex_col()
                .gap(px(10.))
                .on_mouse_down(MouseButton::Left, cx.listener(|_, _: &MouseDownEvent, _, cx| cx.stop_propagation()))
                .children(toasts)
                .into_any_element(),
        )
    }
}

/// The region's KPI row: live now · runs 24h · success 24h · needs you · spend 24h.
fn kpi_row(k: &viz::Kpis, z: f32) -> gpui::Div {
    let rate = k.success24.map(|r| format!("{:.0}%", r * 100.)).unwrap_or_else(|| "—".into());
    let rate_col = match k.success24 {
        Some(r) if r < 0.9 => pal::timeout(),
        Some(_) => pal::ok(),
        None => pal::dim(),
    };
    let items = [
        ("live now", k.live.to_string(), pal::run()),
        ("runs · 24h", k.runs24.to_string(), pal::text()),
        ("success · 24h", rate, rate_col),
        ("needs you", k.needs.to_string(), if k.needs > 0 { pal::fail() } else { pal::dim() }),
        ("spend · 24h", format!("${:.2}", k.spend24), pal::text()),
    ];
    div().flex_none().h(px(fleet::KPI_H * z)).px(px(14. * z)).pb(px(8. * z)).flex().gap(px(10. * z)).children(items.into_iter().map(|(label, value, col)| {
        div()
            .w(px(150. * z))
            .flex_none()
            .bg(c(pal::panel()))
            .border_1()
            .border_color(c(pal::line()))
            .rounded(px(10. * z))
            .px(px(12. * z))
            .py(px(6. * z))
            .overflow_hidden()
            .child(div().mono().text_scaled(TextSize::Small, z).text_color(c(pal::dim())).whitespace_nowrap().child(label))
            .child(div().mono().font_weight(FontWeight::SEMIBOLD).text_size(px(22. * z)).line_height(px(26. * z)).text_color(c(col)).whitespace_nowrap().child(value))
    }))
}

impl CanvasView {
    /// The first row of the answer in view: the scroll kept for the run,
    /// held between the first row and the last page.
    fn answer_top(&self, run: &NodeAddr, rows: usize) -> usize {
        let max = rows.saturating_sub(ANSWER_ROWS);
        (self.fleet.answer_top.get(run).copied().unwrap_or(0.).max(0.) as usize).min(max)
    }

    /// The wheel over a selected run node with an answer longer than its
    /// box scrolls the answer, as it scrolls a selected terminal. True when
    /// it did; otherwise the canvas gets the wheel (pan, zoom).
    pub(super) fn scroll_answer(&mut self, ev: &ScrollEvent) -> bool {
        if ev.modifiers.platform || ev.modifiers.control {
            return false;
        }
        let world = self.camera.screen_to_world(self.local(ev.position));
        let Some(id) = self.focused_node else { return false };
        let Some(i) = self.node_index(id) else { return false };
        // The node on top under the pointer, not one hidden behind another.
        if self.node_at(world) != Some(i) {
            return false;
        }
        let Some(run) = self.source_node_of(&self.nodes[i]).filter(|a| a.kind() == "run").cloned() else { return false };
        let Some(rows) = self.fleet.answers.get(&run) else { return false };
        let max = rows.len().saturating_sub(ANSWER_ROWS) as f32;
        if max <= 0. {
            return false;
        }
        let line_h = ANSWER_ROW * self.camera.zoom;
        let moved = match ev.delta {
            ScrollDelta::Pixels(d) => f32::from(d.y) / line_h,
            ScrollDelta::Lines(d) => d.y * 3.,
        };
        let top = self.fleet.answer_top.entry(run).or_insert(0.);
        *top = (*top - moved).clamp(0., max);
        true
    }
}

/// The answer box under a run's trace, in world units: its height, the
/// header line, one row, and how many rows fit (and wrap at this many
/// columns: 12 px mono in the left column, about 456 units wide).
const ANSWER_H: f32 = 190.;
const ANSWER_HEAD: f32 = 16.;
const ANSWER_ROW: f32 = 16.;
const ANSWER_ROWS: usize = ((ANSWER_H - 14. - ANSWER_HEAD) / ANSWER_ROW) as usize;
const ANSWER_COLS: usize = 58;

#[allow(dead_code, reason = "keeps FAR and NEAR referenced")]
const _ZOOMS: (f32, f32) = (FAR, NEAR);

/// The HUD's collapse / expand button.
fn chevron(glyph: &'static str) -> gpui::Div {
    div()
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .mono()
        .text_style(TextSize::Body)
        .text_color(c(pal::dim()))
        .cursor_pointer()
        .hover(|d| d.text_color(c(pal::text())).bg(c(pal::panel2())))
        .child(glyph)
}

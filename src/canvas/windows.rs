//! Node window controls: minimize (header only), maximize (fill the window),
//! an orchestrator's "minimize its workers" setting, and the keybinding help.

use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, Size, div, prelude::*, px, rgb, size};

use super::{CanvasView, HEADER_H, NODE_HEADER, STATUS_H};
use crate::camera::Camera;
use crate::{terminal, theme};

/// What to put back when a maximized node is restored.
pub struct Maximized {
    pub node: usize,
    camera: Camera,
    size: Size<f32>,
    grid: Option<(u16, u16)>,
    /// Window size the node was last fitted to.
    viewport: (f32, f32),
}

impl Maximized {
    /// The node's size on the canvas, before it was maximized.
    pub fn restore_size(&self) -> Size<f32> {
        self.size
    }
}

/// One row of the help: the key chips and what they do.
type KeyRow = (&'static [&'static str], &'static str);

/// Shown by `?` / ⌘/, one inner list per column: (section, rows of (key
/// chips, what it does)). Keep in step with the key handlers; commands
/// without a key are found in the ⌘K palette.
pub const KEYS: &[&[(&str, &[KeyRow])]] = &[
    &[
        (
            "Canvas",
            &[
                (&["scroll"], "Pan"),
                (&["⌘ scroll"], "Zoom · or pinch"),
                (&["F1–F4"], "Go to saved view"),
                (&["⌃F1–F4"], "Save view"),
                (&["⌘1–⌘9"], "Switch project (⌘1 Inbox)"),
                (&["⌥h j k l"], "Focus left · down · up · right"),
                (&["Esc"], "Clear selection"),
            ],
        ),
        (
            "Mouse",
            &[
                (&["drag"], "Move by header"),
                (&["drag canvas"], "Select (wand)"),
                (&["⇧"], "Add to selection"),
                (&["right drag"], "Pan"),
                (&["⌥ drag"], "Lasso select"),
                (&["2× click"], "Maximize · open run"),
                (&["⋯"], "Rename · move · close"),
                (&["right click"], "Same, on a header or row"),
            ],
        ),
    ],
    &[(
        "Nodes",
        &[
            (&["⌘T"], "New terminal"),
            (&["⌘=", "⌘−"], "Text size (⌘0 resets)"),
            (&["⌘W"], "Close · archive card"),
            (&["⌘W", "⌘W"], "Close a running program"),
            (&["⌘M"], "Minimize"),
            (&["⌘↩"], "Maximize"),
            (&["⌘⇧M"], "Minimize workers"),
            (&["⌘B"], "Blocked card"),
            (&["⌘L", "V H G"], "Column · row · grid"),
            (&["⌘L", "1–9"], "N columns"),
            (&["⌘L", "S"], "Same size"),
            (&["⌘L", "= −"], "Larger · smaller"),
            (&["⌘L", "F O"], "Fit to view · reflow"),
        ],
    )],
    &[
        ("Agents", &[(&["⌘J"], "Next that needs you"), (&["⌘⇧F"], "Fleet strip"), (&["⌘\\"], "Agents panel")]),
        (
            "Splits",
            &[(&["⌘D"], "Split side by side"), (&["⌘⇧D"], "Split stacked"), (&["⌘[", "⌘]"], "First · second split"), (&["⌘⇧W"], "Close this split")],
        ),
        ("Terminal", &[(&["⌘C"], "Copy"), (&["⌘V"], "Paste"), (&["⌘A"], "Select all"), (&["⌘-click"], "Open a link"), (&["⌘⇧-click"], "Open a link in the other browser")]),
        ("App", &[(&["⌘K"], "Commands"), (&["⌘/", "?"], "This help"), (&["⌘Q"], "Quit")]),
    ],
];

/// A node header button: faint until the header is hovered, brighter (in
/// `hover`, on a faint wash) under the pointer; `active` ones in the accent.
pub(super) fn header_button(text: impl Into<gpui::SharedString>, z: f32, active: bool, hover: u32) -> gpui::Div {
    div()
        .flex_none()
        .px(px(5. * z))
        .rounded(px(4. * z))
        .text_size(px(12. * z))
        .text_color(if active { theme::c(theme::t().accent) } else { theme::c(theme::t().text_faint) })
        .when(!active, |d| d.group_hover(NODE_HEADER, |s| s.text_color(rgb(theme::t().text_dim))))
        .cursor_pointer()
        .hover(move |d| d.text_color(rgb(hover)).bg(rgb(theme::t().surface_hi)))
        .child(text.into())
}

/// A key drawn as a small flat chip.
pub(super) fn key_chip(text: &str) -> gpui::Div {
    div()
        .flex_none()
        .min_w(px(20.))
        .px(px(5.))
        .rounded(px(4.))
        .bg(rgb(theme::t().surface_hi))
        .text_size(px(11.5))
        .text_color(rgb(theme::t().text))
        .flex()
        .justify_center()
        .child(text.to_string())
}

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
        self.target_machine = None;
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
            let (cols, rows) = self.grid_fitting(ni, vw, h - HEADER_H);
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
            self.nodes[ni].size = self.grid_node_size(ni, cols, rows);
        }
    }

    /// Node indices of the terminals this node's terminal started.
    pub(super) fn workers_of(&self, ni: usize) -> Vec<usize> {
        let Some(a) = self.nodes[ni].addr.clone() else { return Vec::new() };
        (0..self.nodes.len()).filter(|&k| self.parent_of(&self.nodes[k]).as_ref() == Some(&a)).collect()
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

    /// Header buttons: the workers toggle (on nodes that have or may spawn
    /// workers), minimize, and maximize.
    pub(super) fn header_controls(&self, i: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let n = &self.nodes[i];
        let id = n.id;
        let maximized = self.maximized.as_ref().is_some_and(|m| m.node == id);
        // A close or delete (×) turns red under the pointer.
        let button = |text: String, active: bool| {
            let hover = if text == "×" { theme::t().err } else { theme::t().text };
            header_button(text, z, active, hover)
        };
        let mut out = Vec::new();
        let mut add = |label: String, active: bool, action: fn(&mut CanvasView, usize, &mut Context<CanvasView>)| {
            out.push(
                button(label, active)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        action(v, id, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        };
        let workers = self.workers_of(i).len();
        let is_orchestrator = self.role_of(n).as_deref() == Some("orchestrator");
        if workers > 0 || is_orchestrator || n.minimize_workers || n.lock_workers {
            let on = n.minimize_workers;
            let label = format!("{} {workers} worker{}", if on { "▶" } else { "▼" }, if workers == 1 { "" } else { "s" });
            add(label, on, |v, id, _| v.toggle_minimize_workers(id));
            let lock = if n.lock_workers { "locked" } else { "lock" };
            add(lock.into(), n.lock_workers, |v, id, _| v.toggle_lock_workers(id));
        }
        add(if n.minimized { "+".into() } else { "–".into() }, false, |v, id, _| v.toggle_minimize(id));
        add(if maximized { "❐".into() } else { "□".into() }, maximized, |v, id, _| v.toggle_maximize(id));
        if self.source_node_of(n).is_some_and(|a| a.kind() == "run") {
            add("×".into(), false, |v, id, _| v.close_run_node(id));
        }
        if self.is_opened_deploy(n) {
            add("×".into(), false, |v, id, _| v.close_deploy_node(id));
        }
        out.extend(self.menu_buttons(i, cx));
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
        let dim = theme::c(theme::t().text_faint);
        let (_, win_h) = self.last_viewport;
        let section = |name: &str, rows: &'static [(&'static [&'static str], &'static str)]| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_size(px(11.)).text_color(dim).child(name.to_string()))
                .children(rows.iter().map(|(keys, what)| {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().w(px(78.)).flex_none().flex().gap_1().children(keys.iter().map(|k| key_chip(k))))
                        .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(*what))
                }))
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::c(theme::t().bg).opacity(0.6))
            .child(
                div()
                    .id("keys-help")
                    .w(px(740.))
                    .max_w(px((self.last_viewport.0 - 32.).max(240.)))
                    .max_h(px((win_h - STATUS_H - 48.).max(160.)))
                    .overflow_y_scroll()
                    .px_5()
                    .py_4()
                    .rounded(px(8.))
                    .bg(rgb(theme::t().panel))
                    .border_1()
                    .border_color(rgb(theme::t().border))
                    .text_size(px(12.5))
                    .text_color(rgb(theme::t().text_dim))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .justify_between()
                            .child(div().text_size(px(14.)).text_color(rgb(theme::t().text)).child("Keys"))
                            .child(div().text_size(px(11.5)).text_color(dim).child("⌘K for every command · Esc to close")),
                    )
                    .child(div().flex().flex_wrap().gap_6().children(KEYS.iter().map(|column| {
                        div()
                            .w(px(216.))
                            .flex()
                            .flex_col()
                            .gap_4()
                            .children(column.iter().map(|(name, rows)| section(name, rows)))
                    }))),
            )
            .into_any_element()
    }
}

/// The text sizes ⌘= and ⌘− step through, in points.
const TEXT_SIZES: &[f32] = &[8., 9., 10., 11., 12., 13., 14., 15., 16., 18., 20., 22., 24., 28., 32., 36., 42., 48.];

/// The next size up (`up`) or down from `now`; `now` at the ends.
fn text_step(now: f32, up: bool) -> f32 {
    if up {
        TEXT_SIZES.iter().copied().find(|&f| f > now + 0.01).unwrap_or(now)
    } else {
        TEXT_SIZES.iter().rev().copied().find(|&f| f < now - 0.01).unwrap_or(now)
    }
}

/// How a terminal's or card's text size changes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TextStep {
    Bigger,
    Smaller,
    /// Back to the configured size.
    Reset,
}

impl CanvasView {
    /// ⌘= / ⌘− / ⌘0: a terminal's or card's text size a step up or down, or
    /// back to the configured size. A terminal's box keeps its size and the
    /// grid refits, so the program reflows, as in any terminal app. A card's
    /// body scales and the card grows to fit it (`fit_cards`), or shrinks
    /// back to the size it was given. Saved with its layout.
    pub(super) fn step_text_size(&mut self, node_id: usize, step: TextStep) {
        let Some(ni) = self.node_index(node_id) else { return };
        let session = self.session_of(ni);
        if session.is_none() && self.nodes[ni].card.is_none() {
            self.status = "Text size is for terminals and cards".into();
            return;
        }
        let base = terminal::base_font_size();
        let now = self.nodes[ni].font.unwrap_or(base);
        let new = match step {
            TextStep::Bigger => text_step(now, true),
            TextStep::Smaller => text_step(now, false),
            TextStep::Reset => base,
        };
        let font = ((new - base).abs() > 0.01).then_some(new);
        if font == self.nodes[ni].font {
            self.status = format!("Text is {now:.0} pt{}", if step == TextStep::Reset { " (the configured size)" } else { " (the end of the range)" });
            return;
        }
        let Some(s) = session else {
            // A card: its height follows on the next frame (`fit_cards`).
            self.nodes[ni].font = font;
            self.save_layout(ni);
            self.status = format!("Text {new:.0} pt{} · ⌘= ⌘− ⌘0", if font.is_none() { " (the configured size)" } else { "" });
            return;
        };
        // The box (below the header) it has now; maximized: the one it goes back to.
        let n = &self.nodes[ni];
        let (w, h) = (n.size.width, n.size.height - HEADER_H);
        let back = self.maximized.as_ref().filter(|m| m.node == node_id).map(|m| m.size);
        self.nodes[ni].font = font;
        // To the nearest whole cell (not always down), so steps up and down don't creep the box smaller.
        let (cw, ch) = self.cell_of(ni);
        let (cols, rows) = self.grid_fitting(ni, w + cw / 2., h + ch / 2.);
        self.terminals[s].resize_cells(cols, rows, cw, ch);
        match back {
            Some(b) => {
                let g = self.grid_fitting(ni, b.width, b.height - HEADER_H);
                if let Some(m) = &mut self.maximized {
                    m.grid = Some(g);
                }
            }
            None => {
                let (c, r) = self.terminals[s].grid_size();
                self.nodes[ni].size = self.grid_node_size(ni, c, r);
            }
        }
        self.save_layout(ni);
        self.status = format!("Text {new:.0} pt{} · ⌘= ⌘− ⌘0", if font.is_none() { " (the configured size)" } else { "" });
    }
}

#[cfg(test)]
mod text_size_tests {
    use super::*;

    #[test]
    fn steps_walk_the_sizes_and_stop_at_the_ends() {
        assert_eq!(text_step(13., true), 14.);
        assert_eq!(text_step(13., false), 12.);
        // Between steps (a configured 13.5): to the neighbouring step.
        assert_eq!(text_step(13.5, true), 14.);
        assert_eq!(text_step(13.5, false), 13.);
        assert_eq!(text_step(48., true), 48.);
        assert_eq!(text_step(8., false), 8.);
    }
}

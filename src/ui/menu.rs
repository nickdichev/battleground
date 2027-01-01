//! The one menu: a frame with a heading, optional extra content and rows,
//! placed so it stays inside the window. The node menu and the sidebar's
//! row menu each decide their own rows and what a click does; everything
//! they *look like* is here.
//!
//! These are plain functions that return a `Div`, not components: the
//! caller adds its own mouse handlers to a row (they need the view's
//! `cx.listener`), so there is nothing here worth keeping as state. The
//! armed row is just `danger: true` on the row the caller's
//! [`Confirm`](super::confirm::Confirm) says is armed.

use gpui::{AnyElement, Div, SharedString, div, prelude::*, px, rgb};

use crate::theme;

/// Width of every menu.
pub const WIDTH: f32 = 232.;
/// Height of the heading, in points (for placing the menu).
const HEAD_H: f32 = 30.;
/// Height of one row, in points (for placing the menu).
const ROW_H: f32 = 24.;
/// Space kept between a menu and the window's edge.
const MARGIN: f32 = 8.;
/// A menu never starts lower than this far above the window's bottom.
const MIN_VISIBLE: f32 = 60.;

/// Where a menu whose top-left is `(x, y)` and that has `rows` rows (plus
/// `extra` points of other content) goes, so it stays inside the window:
/// `x` is pulled in from the sides, and a menu that would run past the
/// bottom (`bottom` = the window's height less its status bar) opens upward
/// from `y` instead.
pub fn place(x: f32, y: f32, rows: usize, extra: f32, window: (f32, f32), bottom: f32) -> (f32, f32) {
    let x = x.clamp(MARGIN, (window.0 - WIDTH - MARGIN).max(MARGIN));
    let room = HEAD_H + ROW_H * rows as f32 + extra;
    let y = if y + room > window.1 - bottom { (y - room).max(MARGIN) } else { y };
    (x, y.clamp(MARGIN, (window.1 - bottom - MIN_VISIBLE).max(MARGIN)))
}

/// The menu's frame at `(x, y)`: swallows clicks on itself, holds `children`.
pub fn frame(x: f32, y: f32, children: Vec<AnyElement>) -> AnyElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(WIDTH))
        .p(px(4.))
        .rounded(px(6.))
        .bg(rgb(theme::t().panel))
        .border_1()
        .border_color(rgb(theme::t().border))
        .text_size(px(13.))
        .text_color(rgb(theme::t().text))
        .flex()
        .flex_col()
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(children)
        .into_any_element()
}

/// The heading line: what the menu is for on the left, how to leave it
/// (`hint`) on the right.
pub fn heading(label: impl Into<SharedString>, hint: &'static str) -> AnyElement {
    div()
        .px(px(8.))
        .pt(px(4.))
        .pb(px(2.))
        .flex()
        .justify_between()
        .text_size(px(11.))
        .text_color(rgb(theme::t().text_faint))
        .child(div().overflow_hidden().whitespace_nowrap().child(label.into()))
        .child(hint)
        .into_any_element()
}

/// One row: `label` left, `right` (a key, a ✓, a ▸) right. `selected` is
/// the cursor's row; `danger` the armed one (red, and its right text
/// follows). The caller adds the mouse handlers.
pub fn row(label: impl Into<SharedString>, right: impl Into<SharedString>, selected: bool, danger: bool) -> Div {
    let t = theme::t();
    let color = if danger { theme::c(t.err) } else { theme::c(t.text) };
    div()
        .flex()
        .items_center()
        .gap_2()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(4.))
        .text_color(color)
        .when(selected, |d| d.bg(rgb(t.surface_hi)))
        .cursor_pointer()
        .child(div().flex_1().overflow_hidden().whitespace_nowrap().child(label.into()))
        .child(div().flex_none().text_color(if danger { color.opacity(0.7) } else { theme::c(t.text_faint) }).child(right.into()))
}

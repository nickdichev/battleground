//! The one small button: ⋯, ×, –, □, a short label. Built in one place so a
//! node header, a sidebar row, a card and the fleet view look alike.
//!
//! A builder that ends in a `Div`, not a component: the caller adds the
//! mouse handler (it needs the view's `cx.listener`) and, where the button
//! should only show under a row's pointer, its own `opacity` and
//! `group_hover`.

use gpui::{Div, SharedString, div, prelude::*, px, rgb};

use crate::theme;

/// What the button turns under the pointer.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    /// Brightens to the normal text color.
    Plain,
    /// Turns red: closes and deletes.
    Danger,
}

pub struct IconButton {
    label: SharedString,
    scale: f32,
    tone: Tone,
    active: bool,
    lit_by: Option<&'static str>,
}

impl IconButton {
    pub fn new(label: impl Into<SharedString>) -> IconButton {
        IconButton { label: label.into(), scale: 1., tone: Tone::Plain, active: false, lit_by: None }
    }

    /// Size factor: the canvas zoom on a node header, a card's scale, 1 in
    /// the sidebar.
    pub fn scale(mut self, scale: f32) -> IconButton {
        self.scale = scale;
        self
    }

    pub fn tone(mut self, tone: Tone) -> IconButton {
        self.tone = tone;
        self
    }

    /// On (a toggle that is set, a menu that is open, a delete that is armed): in
    /// the accent (red for a danger button), on a faint wash.
    pub fn active(mut self, active: bool) -> IconButton {
        self.active = active;
        self
    }

    /// Dimmer until the named group (a node's header) is hovered.
    pub fn lit_by(mut self, group: &'static str) -> IconButton {
        self.lit_by = Some(group);
        self
    }

    pub fn build(self) -> Div {
        let t = theme::t();
        let z = self.scale;
        let hover = if self.tone == Tone::Danger { t.err } else { t.text };
        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(18. * z))
            .h(px(16. * z))
            .px(px(4. * z))
            .rounded(px(4. * z))
            .text_size(px(12. * z))
            .text_color(if self.active { theme::c(if self.tone == Tone::Danger { t.err } else { t.accent }) } else { theme::c(t.text_faint) })
            .when(self.active, |d| d.bg(rgb(t.border)))
            .when_some(self.lit_by.filter(|_| !self.active), |d, group| d.group_hover(group, |s| s.text_color(rgb(t.text_dim))))
            .cursor_pointer()
            .hover(move |d| d.text_color(rgb(hover)).bg(rgb(t.border)))
            .child(self.label)
    }
}

//! The one chip: a short label in a small box. A state ("urgent", "fresh"),
//! a tag (`#infra`), a text button ("+ terminal"). Built in one place, so
//! the node header, the fleet view, the desk, the deploys node and the
//! sidebar look alike where they mean the same thing.
//!
//! Like [`IconButton`](super::icon_button::IconButton) it is a builder that
//! ends in a `Div`: the caller adds the mouse handler (it needs the view's
//! `cx.listener`). A chip that acts (`Look::Button`, `Look::Framed`) brings
//! its own pointer cursor and hover; for a state chip that is also a
//! button (the resume chip) the caller adds `.cursor_pointer()`.

use gpui::{Div, Hsla, SharedString, div, prelude::*, px, rgb};

use super::text::{TextSize, TextStyle as _};
use crate::terminal::Mono as _;
use crate::theme;

/// How it is drawn. Each look is one thing the app already had; what they
/// mean is in the comments.
#[derive(Clone, Copy, PartialEq)]
pub enum Look {
    /// A state on a node header ("✉ 2", "waiting"): the color's text on a
    /// faint wash of the same color. Proportional font.
    Wash,
    /// A label on a node header (role, `#tag`, "dismiss", ×): the color's
    /// text, no box.
    Plain,
    /// A label on a source node (desk, deploys): the color's text in a
    /// thin outline of it. Terminal font.
    Outline,
    /// The loud version of `Outline`: light text on the color. Terminal font.
    Solid,
    /// A label in the fleet view: the color's text on a panel, with a line
    /// around it. Terminal font; the padding and corner grow with the size.
    Tag,
    /// A text button in the sidebar: dim text, a wash behind it under the pointer.
    Button,
    /// A text button in a machine's panel: text with a border, a wash
    /// behind it under the pointer. A little larger than `Button`.
    Framed,
}

pub struct Chip {
    text: SharedString,
    color: Hsla,
    look: Look,
    size: TextSize,
    zoom: f32,
}

impl Chip {
    pub fn new(text: impl Into<SharedString>, color: Hsla, look: Look) -> Chip {
        let size = if look == Look::Framed { TextSize::Meta } else { TextSize::Small };
        Chip { text: text.into(), color, look, size, zoom: 1. }
    }

    /// Size factor: the node's zoom. Leave it out in the sidebar.
    pub fn zoom(mut self, zoom: f32) -> Chip {
        self.zoom = zoom;
        self
    }

    pub fn build(self) -> Div {
        let t = theme::t();
        let (z, col) = (self.zoom, self.color);
        // Every chip: one line, never shrunk by its row.
        let base = div().flex_none().text_scaled(self.size, z).text_color(col).child(self.text);
        match self.look {
            Look::Wash => base.px(px(6. * z)).rounded(px(4. * z)).bg(col.opacity(0.14)),
            Look::Plain => base.px(px(2. * z)).rounded(px(4. * z)),
            Look::Outline => base.px(px(6. * z)).rounded(px(4. * z)).mono().border_1().border_color(col.opacity(0.6)),
            Look::Solid => base.px(px(6. * z)).rounded(px(4. * z)).mono().bg(col.opacity(0.85)).text_color(theme::c(t.on_color)),
            Look::Tag => {
                let fs = self.size.points() * z;
                base.px(px(fs * 0.55)).rounded(px(fs * 0.45)).border_1().border_color(theme::c(t.border)).bg(theme::c(t.surface_hi)).mono().whitespace_nowrap()
            }
            Look::Button => base.px_1().rounded(px(4.)).cursor_pointer().hover(move |d| d.text_color(rgb(t.text)).bg(rgb(t.border))),
            Look::Framed => {
                base.px(px(8.)).py(px(3.)).rounded(px(4.)).border_1().border_color(rgb(t.border)).cursor_pointer().hover(move |d| d.text_color(rgb(t.text)).bg(rgb(t.surface_hi)))
            }
        }
    }
}

//! Named text sizes, so a size is a word ("small", "body") and not a number
//! typed in forty places.
//!
//! The sizes are the ones the canvas already used, in points at zoom 1. A
//! node on the canvas multiplies them by its zoom; the sidebar and menus
//! use them as they are.
//!
//! ```ignore
//! div().text_scaled(TextSize::Small, z)   // a node: 11 points times the zoom
//! div().text_style(TextSize::Small)       // the sidebar: 11 points
//! ```
//!
//! Font is not part of a size: a source node adds `.mono()` (the terminal
//! font, `terminal::Mono`) next to it, as before.

use gpui::{Styled, px};

/// A named size. Only sizes that several places used have a name; a one-off
/// (a big number, a size worked out from a cell) stays a literal.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TextSize {
    /// 10: the smallest readable labels.
    Tiny,
    /// 10.5: captions, key hints.
    Caption,
    /// 11: chips, secondary lines.
    Small,
    /// 11.5: metadata and detail rows.
    Meta,
    /// 12: body text in small panels.
    Body,
    /// 12.5: a row's main line.
    Lead,
    /// 13: headers and questions.
    Title,
    /// 14: a card's or run's name.
    Head,
}

impl TextSize {
    /// Points at zoom 1.
    pub const fn points(self) -> f32 {
        match self {
            TextSize::Tiny => 10.,
            TextSize::Caption => 10.5,
            TextSize::Small => 11.,
            TextSize::Meta => 11.5,
            TextSize::Body => 12.,
            TextSize::Lead => 12.5,
            TextSize::Title => 13.,
            TextSize::Head => 14.,
        }
    }
}

/// `.text_scaled(TextSize::Small, z)` and `.text_style(TextSize::Small)` on any
/// element. An extension trait: it adds two methods to everything that can
/// be styled, the same way `.mono()` does.
pub trait TextStyle: Styled + Sized {
    /// The size at a zoom (a node's zoom, or a card's zoom times its scale).
    fn text_scaled(self, size: TextSize, zoom: f32) -> Self {
        self.text_size(px(size.points() * zoom))
    }

    /// The size as it is, for the sidebar and menus.
    fn text_style(self, size: TextSize) -> Self {
        self.text_scaled(size, 1.)
    }
}
impl<T: Styled> TextStyle for T {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_grow() {
        let all = [TextSize::Tiny, TextSize::Caption, TextSize::Small, TextSize::Meta, TextSize::Body, TextSize::Lead, TextSize::Title, TextSize::Head];
        assert!(all.windows(2).all(|w| w[0].points() < w[1].points()));
    }
}

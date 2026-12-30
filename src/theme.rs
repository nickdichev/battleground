//! The app's colors: a small set of semantic tokens, a muted dark palette
//! derived from Catppuccin Mocha with the saturation and the steps between
//! surfaces turned down. Chrome stays neutral and flat; color is kept for
//! state (one accent, and ok / warn / err / info).
//!
//! Tokens are plain `0xRRGGBB` values for `gpui::rgb`; [`c`] makes an
//! `Hsla` when an opacity is wanted.

use gpui::{Hsla, rgb};

/// The canvas behind everything.
pub const BG: u32 = 0x1c1c25;
/// Panels laid over the canvas: sidebar, status bar, menus, palette.
pub const PANEL: u32 = 0x181820;
/// Node bodies and headers, chips, inputs.
pub const SURFACE: u32 = 0x24242e;
/// A row under the pointer or picked; a pressed button.
pub const SURFACE_HI: u32 = 0x2e2e3a;
/// Hairlines: node edges, panel edges, separators.
pub const BORDER: u32 = 0x34343f;
/// A focused node's edge: a step brighter, nothing more.
pub const BORDER_HI: u32 = 0x6b6e84;
/// The dot grid on the canvas.
pub const GRID: u32 = 0x30303b;

/// Body text.
pub const TEXT: u32 = 0xcfd2e0;
/// Secondary text: details, inactive labels.
pub const TEXT_DIM: u32 = 0x9296a8;
/// Section labels, hints, counts, idle buttons.
pub const TEXT_FAINT: u32 = 0x666a7c;
/// Text on a filled colored chip.
pub const ON_COLOR: u32 = 0x16161d;

/// The one accent: selection, the palette's keys, focus where it needs color.
pub const ACCENT: u32 = 0x9aa8e0;

/// Working, connected.
pub const OK: u32 = 0x93c79d;
/// Waiting, mail, warnings.
pub const WARN: u32 = 0xe2bc7e;
/// Needs you, errors, down.
pub const ERR: u32 = 0xe08a98;
/// Done.
pub const INFO: u32 = 0x8fb0e8;

/// A token as `Hsla`, for `.opacity()`.
pub fn c(token: u32) -> Hsla {
    rgb(token).into()
}

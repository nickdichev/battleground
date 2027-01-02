//! A live terminal: bytes from a [`PtyBackend`], parsed by libghostty-vt,
//! and painted by gpui at any zoom level.
//!
//! Threading: libghostty-vt objects are `!Send`, so the `Terminal` lives on
//! gpui's main thread inside the canvas view. Output arrives over a channel
//! and is fed in by a foreground task.
//!
//! Coordinates: mouse positions passed in here are in *grid-local world
//! units* (unzoomed pixels, origin at the top-left of the cell grid). They are
//! converted to a virtual pixel space with integer cell sizes (`VCW`×`VCH`)
//! because libghostty's mouse and selection APIs take integer cell metrics.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use anyhow::Result;
use gpui::{App, Bounds, ContentMask, Font, Hsla, Keystroke, Modifiers, MouseButton, Pixels, TextAlign, TextRun, UnderlineStyle, Window, fill, font, point, px, size};
use libghostty_vt::{
    Terminal,
    color::Rgb as RgbColor,
    effect::{
        ClipboardWrite, ClipboardWriteError, ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType, OnClipboardWrite, OnDeviceAttributes, OnPtyWrite, OnXtversion,
        PrimaryDeviceAttributes, Replied, SecondaryDeviceAttributes,
    },
    fmt::{Format, Formatter},
    focus,
    key::{self, Key, OptionAsAlt},
    mode::Mode,
    mouse, paste,
    point::{Coordinate, Point},
    render::{CellIterator, RenderState, RowIterator},
    screen::CellWide,
    selection::gesture::{DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent},
    terminal::{CursorStyle, ScrollViewport},
};

use crate::pty::{Offline, PtyBackend};

/// Answers the VT queries a program sends. The pty write is only registered when the
/// session answers queries itself (see `TermSession::new`).
struct QueryReplies {
    backend: Rc<dyn PtyBackend>,
    /// Whether the terminal has keyboard focus: only then may its program copy.
    focused: Rc<Cell<bool>>,
    /// The program's latest copy, until the view takes it.
    copy: Rc<RefCell<Option<CopyRequest>>>,
}

/// The most text a program may put on the clipboard in one copy.
const MAX_COPY: usize = 8 << 20;

/// What a program asked to put on the clipboard (OSC 52, iTerm2's OSC 1337
/// Copy, Kitty's OSC 5522), as plain data for the view to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyRequest {
    /// The focused terminal's program copied this text.
    Text(String),
    /// A terminal without keyboard focus tried to copy: nothing is written,
    /// so a background program cannot replace what the user copied.
    Refused,
}

impl OnClipboardWrite for QueryReplies {
    fn on_clipboard_write<'t>(&mut self, _t: &'t Terminal<'_>, write: ClipboardWrite<'t>) -> Replied {
        // No representations asks to clear the clipboard: never for a program.
        if write.contents().len() == 0 {
            return write.reply(Err(ClipboardWriteError::Denied)).finish();
        }
        if !self.focused.get() {
            *self.copy.borrow_mut() = Some(CopyRequest::Refused);
            return write.reply(Err(ClipboardWriteError::Denied)).finish();
        }
        let text = write.contents().find(|c| c.mime.starts_with(b"text/plain") && c.data.len() <= MAX_COPY).map(|c| String::from_utf8_lossy(c.data).into_owned());
        match text {
            Some(text) => {
                *self.copy.borrow_mut() = Some(CopyRequest::Text(text));
                write.reply(Ok(())).finish()
            }
            None => write.reply(Err(ClipboardWriteError::Unsupported)).finish(),
        }
    }
}

impl OnPtyWrite for QueryReplies {
    fn on_pty_write<'t>(&mut self, _t: &'t Terminal<'_>, data: &'t [u8]) {
        self.backend.write(data);
    }
}

impl OnDeviceAttributes for QueryReplies {
    fn on_device_attributes(&mut self, _t: &Terminal<'_>) -> Option<DeviceAttributes> {
        Some(DeviceAttributes {
            primary: PrimaryDeviceAttributes::new(
                ConformanceLevel::VT220,
                &[DeviceAttributeFeature::COLUMNS_132, DeviceAttributeFeature::SELECTIVE_ERASE, DeviceAttributeFeature::ANSI_COLOR],
            ),
            secondary: SecondaryDeviceAttributes { device_type: DeviceType::VT220, firmware_version: 1, rom_cartridge: 0 },
            tertiary: Default::default(),
        })
    }
}

impl OnXtversion for QueryReplies {
    fn on_xtversion<'t>(&mut self, _t: &'t Terminal<'_>) -> Option<&'t [u8]> {
        Some(b"battleground")
    }
}

/// Font size at zoom 1.0. The terminal grid is laid out in these units.
pub fn base_font_size() -> f32 {
    crate::settings::get().font.size
}

pub fn line_height_factor() -> f32 {
    crate::settings::get().font.line_height
}

pub fn padding() -> f32 {
    crate::settings::get().padding
}
/// Below this on-screen font size, draw colored blocks instead of glyphs.
const MIN_GLYPH_FONT_PX: f32 = 6.0;

/// Whether a terminal drawn at `zoom` (camera zoom × its text scale) shows
/// its preview: colored blocks instead of glyphs. Scrolling over it then
/// pans the canvas.
pub fn is_preview(zoom: f32) -> bool {
    base_font_size() * zoom < MIN_GLYPH_FONT_PX
}

/// Programs are told cells are this many times their on-screen size in points,
/// so images they draw (terminal-browser) stay sharp on Retina screens and when
/// zoomed in a little.
const PIXEL_DENSITY: f32 = 2.0;

/// Whole-pixel cell size reported to programs (CSI 14t/16t, images, pixel mouse).
pub fn reported_cell(cell_w: f32, cell_h: f32) -> (u32, u32) {
    (((cell_w * PIXEL_DENSITY) as u32).max(1), ((cell_h * PIXEL_DENSITY) as u32).max(1))
}

/// Virtual integer cell size used when talking to libghostty's selection APIs.
const VCW: f32 = 10.0;
const VCH: f32 = 20.0;

/// The terminal font, with its fallbacks (Nerd Font icons) ahead of the
/// system's. Cell metrics still come from the primary family; fallback glyphs
/// are placed on the cell grid by `shape_line`'s forced width.
pub fn term_font() -> Font {
    static FONT: std::sync::OnceLock<Font> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        let s = &crate::settings::get().font;
        let mut f = font(s.family.clone());
        if !s.fallbacks.is_empty() {
            f.fallbacks = Some(gpui::FontFallbacks::from_fonts(s.fallbacks.clone()));
        }
        f
    })
    .clone()
}

/// Sets an element's font to the terminal font and its fallbacks, for the
/// source nodes (fleet, desk, deploys, machines, prefs, settings). Weight and
/// style are left alone. It reads `term_font()`, so nodes and terminals agree;
/// a changed `font` needs a restart for both.
pub trait Mono: gpui::Styled + Sized {
    fn mono(mut self) -> Self {
        let f = term_font();
        let st = self.text_style();
        st.font_family = Some(f.family);
        st.font_features = Some(f.features);
        st.font_fallbacks = f.fallbacks;
        self
    }
}
impl<T: gpui::Styled> Mono for T {}

/// An OSC 8 hyperlink on screen: cells `start..end` of visible row `row`.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub row: u16,
    pub start: u16,
    pub end: u16,
    pub uri: String,
}

/// Everything needed to paint one terminal frame, as plain data
/// (no libghostty handles), so it can move into a gpui paint closure.
#[derive(Default)]
pub struct TermFrame {
    pub background: Hsla,
    pub lines: Vec<FrameLine>,
    /// (row, first col, number of cols, color) background spans.
    pub bg_spans: Vec<(u16, u16, u16, Hsla)>,
    pub cursor: Option<(u16, u16)>,
    pub cursor_style: CursorShape,
    pub cursor_color: Hsla,
    pub exited: bool,
    /// Kitty graphics placements, and the cell size (in pixels) the program
    /// was told, which their sizes are in.
    pub images: Vec<crate::kitty::Placed>,
    pub cell_px: (f32, f32),
    /// Replaced images to free from the sprite atlas when painting.
    pub stale_images: Rc<std::cell::RefCell<Vec<std::sync::Arc<gpui::RenderImage>>>>,
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub enum CursorShape {
    #[default]
    Block,
    BlockHollow,
    Bar,
    Underline,
}

#[derive(Default)]
pub struct FrameLine {
    /// Runs of text that start at a given column. A new segment starts after
    /// each wide character so wide glyphs can't push later text out of the grid.
    pub segments: Vec<Segment>,
}

#[derive(Default)]
pub struct Segment {
    pub col: u16,
    /// Column just past the segment (wide glyphs cover two columns).
    pub end_col: u16,
    pub text: String,
    /// Runs covering `text`, one per change of color or attributes.
    pub runs: Vec<Run>,
}

/// A stretch of a segment's text drawn the same way.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Run {
    /// Length in bytes of `Segment::text`.
    pub len: usize,
    /// Text color, after inverse and selection.
    pub color: Hsla,
    pub attrs: Attrs,
}

/// The SGR attributes a run is drawn with (beyond its colors).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Attrs {
    pub bold: bool,
    pub italic: bool,
    /// Drawn with a dimmed text color.
    pub faint: bool,
    pub underline: Underline,
    pub strikethrough: bool,
    /// Not drawn (still selectable and copied, since selection reads the
    /// terminal, not the frame).
    pub invisible: bool,
}

/// An underline's style (SGR 4 and 4:N).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

impl Attrs {
    fn of(style: &libghostty_vt::style::Style) -> Self {
        use libghostty_vt::style::Underline as U;
        let underline = match style.underline {
            U::None => Underline::None,
            U::Single => Underline::Single,
            U::Double => Underline::Double,
            U::Curly => Underline::Curly,
            U::Dotted => Underline::Dotted,
            U::Dashed => Underline::Dashed,
            // A style added to Ghostty later: underline it anyway.
            _ => Underline::Single,
        };
        Attrs { bold: style.bold, italic: style.italic, faint: style.faint, underline, strikethrough: style.strikethrough, invisible: style.invisible }
    }
}

impl FrameLine {
    /// Plain text of the line with columns preserved (wide spacers dropped).
    #[cfg_attr(not(test), allow(dead_code, reason = "only tests call it"))]
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut col = 0u16;
        for seg in &self.segments {
            while col < seg.col {
                out.push(' ');
                col += 1;
            }
            out.push_str(&seg.text);
            col = seg.end_col;
        }
        out
    }
}

pub struct TerminalSession {
    term: Terminal<'static>,
    render_state: RenderState<'static>,
    row_it: RowIterator<'static>,
    cell_it: CellIterator<'static>,
    key_encoder: key::Encoder<'static>,
    key_event: key::Event<'static>,
    mouse_encoder: mouse::Encoder<'static>,
    mouse_event: mouse::Event<'static>,
    gesture: Gesture<'static>,
    press_event: PressEvent<'static>,
    release_event: ReleaseEvent<'static>,
    drag_event: DragEvent<'static>,
    epoch: Instant,
    backend: Rc<dyn PtyBackend>,
    /// The backend again, when it is [`Offline`] (see `TerminalSession::offline`).
    offline: Option<Rc<Offline>>,
    cols: u16,
    rows: u16,
    /// Cell size in world units (zoom 1.0).
    cell_w: f32,
    cell_h: f32,
    frame: Rc<TermFrame>,
    dirty: bool,
    exited: bool,
    /// A left-button selection gesture is in progress.
    selecting: bool,
    /// Mouse buttons currently pressed and reported to the app.
    app_buttons: u8,
    focused: bool,
    /// `focused`, shared with the clipboard handler inside libghostty.
    copy_allowed: Rc<Cell<bool>>,
    /// The program's latest copy, written by the clipboard handler.
    copy: Rc<RefCell<Option<CopyRequest>>>,
    kitty: crate::kitty::Cache,
    /// The `theme::generation` its colors are from.
    theme_gen: u64,
}

fn hsla(c: RgbColor) -> Hsla {
    gpui::Rgba { r: c.r as f32 / 255., g: c.g as f32 / 255., b: c.b as f32 / 255., a: 1.0 }.into()
}

fn rgb_of(v: u32) -> RgbColor {
    RgbColor { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
}

/// The scheme's terminal colors as libghostty's defaults: foreground,
/// background, cursor and the 16 colors (the rest of the 256 stay
/// Ghostty's). A program's own OSC 4/10/11/12 changes still win.
fn apply_theme(term: &mut Terminal<'_>) -> Result<()> {
    let t = crate::theme::t();
    let mut palette = libghostty_vt::color::Palette::default();
    for (i, &v) in t.ansi.iter().enumerate() {
        palette.0[i] = rgb_of(v);
    }
    term.set_default_fg_color(rgb_of(t.foreground))?;
    term.set_default_bg_color(rgb_of(t.background))?;
    term.set_default_cursor_color(rgb_of(t.cursor))?;
    term.set_default_color_palette(palette)?;
    Ok(())
}

fn key_mods(m: &Modifiers) -> key::Mods {
    let mut mods = key::Mods::empty();
    if m.shift {
        mods |= key::Mods::SHIFT;
    }
    if m.alt {
        mods |= key::Mods::ALT;
    }
    if m.control {
        mods |= key::Mods::CTRL;
    }
    if m.platform {
        mods |= key::Mods::SUPER;
    }
    mods
}

fn mouse_button(b: MouseButton) -> Option<(mouse::Button, u8)> {
    match b {
        MouseButton::Left => Some((mouse::Button::Left, 1)),
        MouseButton::Right => Some((mouse::Button::Right, 2)),
        MouseButton::Middle => Some((mouse::Button::Middle, 4)),
        _ => None,
    }
}

impl TerminalSession {
    /// A terminal with nothing behind it: it owns the libghostty state and
    /// draws what is passed to [`feed`](Self::feed), with no child process
    /// and no core. It answers VT queries itself; what it would send to a
    /// program is kept for [`take_sent`](Self::take_sent). For tests and
    /// `BG_STRESS`.
    pub fn offline(cols: u16, rows: u16, cell_w: f32, cell_h: f32) -> Result<Self> {
        let backend = Rc::new(Offline::default());
        let mut session = Self::new(backend.clone(), cols, rows, cell_w, cell_h, true)?;
        session.offline = Some(backend);
        Ok(session)
    }

    /// What an offline terminal would have sent to its program since the
    /// last call (keys, pastes, mouse and focus reports, query replies).
    /// Always empty for a terminal with another backend.
    #[cfg_attr(not(test), allow(dead_code, reason = "only tests call it"))]
    pub fn take_sent(&self) -> Vec<u8> {
        self.offline.as_ref().map(|o| o.take_sent()).unwrap_or_default()
    }

    /// The grid sizes an offline terminal would have sent its program since
    /// the last call. Always empty for a terminal with another backend.
    #[cfg_attr(not(test), allow(dead_code, reason = "only tests call it"))]
    pub fn take_resizes(&self) -> Vec<(u16, u16)> {
        self.offline.as_ref().map(|o| o.take_resizes()).unwrap_or_default()
    }

    /// `answer_queries`: reply to VT queries (cursor position, device
    /// attributes, ...). False for daemon sessions: the daemon's own terminal
    /// answers, so replies work even when no app is attached and aren't doubled.
    pub fn new(backend: Rc<dyn PtyBackend>, cols: u16, rows: u16, cell_w: f32, cell_h: f32, answer_queries: bool) -> Result<Self> {
        crate::kitty::install_png_decoder();
        let mut term = Terminal::new(cols, rows)?;
        apply_theme(&mut term)?;
        term.set_scrollback_max_lines(crate::settings::get().scrollback)?;
        let (pw, ph) = reported_cell(cell_w, cell_h);
        term.resize(cols, rows, pw, ph)?;
        crate::kitty::enable(&mut term);
        backend.resize(cols, rows, (cols as u32 * pw) as u16, (rows as u32 * ph) as u16);
        let copy_allowed = Rc::new(Cell::new(false));
        let copy = Rc::new(RefCell::new(None));
        {
            let effects = term.register_effects(QueryReplies { backend: backend.clone(), focused: copy_allowed.clone(), copy: copy.clone() })?;
            if answer_queries {
                effects.with_on_pty_write()?.with_on_device_attributes()?.with_on_xtversion()?.with_on_clipboard_write()?;
            } else {
                effects.with_on_device_attributes()?.with_on_xtversion()?.with_on_clipboard_write()?;
            }
        }

        let mut key_encoder = key::Encoder::new()?;
        // Terminal users expect Option to act as Alt (Meta) for readline/emacs bindings.
        key_encoder.set_macos_option_as_alt(OptionAsAlt::True);
        let mut press_event = PressEvent::new()?;
        press_event.set_repeat_interval(std::time::Duration::from_millis(500))?;

        Ok(Self {
            term,
            render_state: RenderState::new()?,
            row_it: RowIterator::new()?,
            cell_it: CellIterator::new()?,
            key_encoder,
            key_event: key::Event::new()?,
            mouse_encoder: mouse::Encoder::new()?,
            mouse_event: mouse::Event::new()?,
            gesture: Gesture::new()?,
            press_event,
            release_event: ReleaseEvent::new()?,
            drag_event: DragEvent::new()?,
            epoch: Instant::now(),
            backend,
            offline: None,
            cols,
            rows,
            cell_w,
            cell_h,
            frame: Rc::new(TermFrame::default()),
            dirty: true,
            exited: false,
            selecting: false,
            app_buttons: 0,
            focused: false,
            copy_allowed,
            copy,
            kitty: Default::default(),
            theme_gen: crate::theme::generation(),
        })
    }

    /// Feed PTY output into the terminal. An empty chunk marks child exit.
    pub fn feed(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            self.exited = true;
        } else {
            self.term.vt_write(bytes);
        }
        self.dirty = true;
    }

    fn write_pty(&self, bytes: &[u8]) {
        if !self.exited && !bytes.is_empty() {
            self.backend.write(bytes);
        }
    }

    pub fn grid_size(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Title set by the running program (OSC 0/2), if any.
    pub fn title(&self) -> Option<String> {
        self.term.title().ok().and_then(|t| std::str::from_utf8(t).ok()).filter(|t| !t.is_empty()).map(str::to_string)
    }

    /// Resize the grid. libghostty reflows; the PTY gets SIGWINCH.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (cols, rows) = (cols.max(10), rows.max(3));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        let (pw, ph) = reported_cell(self.cell_w, self.cell_h);
        let _ = self.term.resize(cols, rows, pw, ph);
        self.backend.resize(cols, rows, (cols as u32 * pw) as u16, (rows as u32 * ph) as u16);
        self.dirty = true;
    }

    /// Tell the program its size again, so it redraws everything: one row
    /// shorter, then back (a resize to the size it has already sends no
    /// SIGWINCH). The view goes back to the bottom.
    pub fn refit(&mut self) {
        let (cols, rows) = (self.cols, self.rows);
        let other = if rows > 3 { rows - 1 } else { rows + 1 };
        self.resize(cols, other);
        self.resize(cols, rows);
        self.snap_to_bottom();
    }

    /// A new cell size (the terminal's own text size) and the grid that
    /// fits: the program hears the new pixel size along with the new grid.
    pub fn resize_cells(&mut self, cols: u16, rows: u16, cell_w: f32, cell_h: f32) {
        let (cols, rows) = (cols.max(10), rows.max(3));
        if (cols, rows) == (self.cols, self.rows) && (cell_w, cell_h) == (self.cell_w, self.cell_h) {
            return;
        }
        self.cell_w = cell_w;
        self.cell_h = cell_h;
        self.cols = cols;
        self.rows = rows;
        let (pw, ph) = reported_cell(cell_w, cell_h);
        let _ = self.term.resize(cols, rows, pw, ph);
        self.backend.resize(cols, rows, (cols as u32 * pw) as u16, (rows as u32 * ph) as u16);
        self.dirty = true;
    }

    /// Report focus changes to the app if it asked for them (mode 1004).
    pub fn set_focus(&mut self, focused: bool) {
        if self.focused == focused {
            return;
        }
        self.focused = focused;
        self.copy_allowed.set(focused);
        if self.term.mode(Mode::FOCUS_EVENT).unwrap_or(false) {
            let mut buf = [0u8; 8];
            let ev = if focused { focus::Event::Gained } else { focus::Event::Lost };
            if let Ok(n) = ev.encode(&mut buf) {
                self.write_pty(&buf[..n]);
            }
        }
    }

    pub fn scroll(&mut self, lines: isize) {
        let _ = self.term.scroll_viewport(ScrollViewport::Delta(lines));
        self.dirty = true;
    }

    fn snap_to_bottom(&mut self) {
        let _ = self.term.scroll_viewport(ScrollViewport::Bottom);
        self.dirty = true;
    }

    // ----- keyboard -----

    /// Handle a key press that isn't plain text: Enter, arrows, Ctrl/Alt combos, etc.
    ///
    /// Returns false for keys left to someone else: Cmd shortcuts, and plain
    /// printable characters, which arrive through gpui's text input handler
    /// (see [`Self::commit_text`]) so dead keys and IME composition work.
    pub fn key_down(&mut self, ks: &Keystroke) -> bool {
        if ks.modifiers.platform {
            return false;
        }
        let Some((key, unshifted)) = map_key(&ks.key) else {
            return false;
        };
        let printable = ks.key_char.as_deref().is_some_and(|t| !t.is_empty() && !t.chars().any(|c| c.is_control()));
        if printable && !ks.modifiers.control && !ks.modifiers.alt {
            return false;
        }
        // Ctrl/Alt combos: let the encoder build the sequence from key + mods, no text.
        self.encode_key(key, unshifted, &ks.modifiers, None);
        true
    }

    /// Text delivered by the platform text input (typed characters, IME commits, dead keys).
    /// If it is exactly what `keystroke` would type, encode it as that key, so
    /// keyboard protocols like Kitty's see a real key event.
    pub fn commit_text(&mut self, text: &str, keystroke: Option<&Keystroke>) {
        if text.is_empty() {
            return;
        }
        if let Some(ks) = keystroke
            && ks.key_char.as_deref() == Some(text)
            && let Some((key, unshifted)) = map_key(&ks.key)
        {
            self.encode_key(key, unshifted, &ks.modifiers, Some(text));
            return;
        }
        self.write_pty(text.as_bytes());
        self.snap_to_bottom();
    }

    fn encode_key(&mut self, key: Key, unshifted: char, m: &Modifiers, text: Option<&str>) {
        let mods = key_mods(m);
        let mut consumed = key::Mods::empty();
        if text.is_some() && m.shift {
            consumed |= key::Mods::SHIFT;
        }
        self.key_event.set_action(key::Action::Press).set_key(key).set_mods(mods).set_consumed_mods(consumed).set_unshifted_codepoint(unshifted).set_utf8(text);
        let mut out = Vec::with_capacity(16);
        let ok = self.key_encoder.set_options_from_terminal(&self.term).encode_to_vec(&self.key_event, &mut out).is_ok();
        if ok
            && out.is_empty()
            && let Some(t) = text
        {
            out.extend_from_slice(t.as_bytes());
        }
        self.write_pty(&out);
        self.snap_to_bottom();
    }

    // ----- clipboard -----

    /// What the program asked to copy since the last call, if anything
    /// (the latest request wins). The view writes the clipboard.
    pub fn take_copy(&mut self) -> Option<CopyRequest> {
        self.copy.borrow_mut().take()
    }

    /// Paste text, using bracketed paste if the app enabled it (mode 2004).
    /// libghostty strips control sequences that could escape the bracket.
    pub fn paste(&mut self, text: &str) {
        let bracketed = self.term.mode(Mode::BRACKETED_PASTE).unwrap_or(false);
        let mut data = text.as_bytes().to_vec();
        let mut buf = vec![0u8; data.len() * 2 + 32];
        if let Ok(n) = paste::encode(&mut data, bracketed, &mut buf) {
            self.write_pty(&buf[..n]);
        }
        self.snap_to_bottom();
    }

    /// The current selection as plain text, if any.
    pub fn selection_text(&self) -> Option<String> {
        let selection = self.term.selection().ok()??;
        let mut f = Formatter::new(&self.term).ok()?;
        f.set_format(Format::Plain).ok()?.set_trim(true).ok()?.set_unwrap(true).ok()?.set_selection(Some(selection)).ok()?;
        let bytes = f.format_alloc(None).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn select_all(&mut self) {
        if let Ok(sel) = self.term.select_all() {
            let _ = self.term.set_selection(sel);
        }
        self.dirty = true;
    }

    pub fn clear_selection(&mut self) {
        let _ = self.term.set_selection(None);
        self.dirty = true;
    }

    // ----- mouse -----

    /// Whether the app wants mouse events. Shift overrides it, so you can still select.
    pub fn wants_mouse(&self, m: &Modifiers) -> bool {
        self.term.is_mouse_tracking().unwrap_or(false) && !m.shift
    }

    fn virtual_pos(&self, local: (f32, f32)) -> (f32, f32) {
        (local.0 / self.cell_w * VCW, local.1 / self.cell_h * VCH)
    }

    fn viewport_point(&self, local: (f32, f32)) -> Point {
        let x = (local.0 / self.cell_w).clamp(0., (self.cols - 1) as f32) as u16;
        let y = (local.1 / self.cell_h).clamp(0., (self.rows - 1) as f32) as u32;
        Point::Viewport(Coordinate { x, y })
    }

    // ----- links -----

    /// The OSC 8 hyperlink under a grid-local point, if any: the run of cells
    /// on that row that carry the same URI. The URI is the program's (outside
    /// data): check it before opening it, and clean it before showing it.
    pub fn link_at(&self, local: (f32, f32)) -> Option<Link> {
        if local.0 < 0. || local.1 < 0. || self.cell_w <= 0. || self.cell_h <= 0. {
            return None;
        }
        let (x, y) = ((local.0 / self.cell_w) as u32, (local.1 / self.cell_h) as u32);
        if x >= self.cols as u32 || y >= self.rows as u32 {
            return None;
        }
        let (x, row) = (x as u16, y as u16);
        let uri = self.uri_at(x, row)?;
        let mut start = x;
        while start > 0 && self.uri_at(start - 1, row).as_deref() == Some(uri.as_str()) {
            start -= 1;
        }
        let mut end = x + 1;
        while end < self.cols && self.uri_at(end, row).as_deref() == Some(uri.as_str()) {
            end += 1;
        }
        Some(Link { row, start, end, uri })
    }

    /// The hyperlink URI of one visible cell; `None` when it has none.
    fn uri_at(&self, x: u16, y: u16) -> Option<String> {
        let cell = self.term.grid_ref(Point::Viewport(Coordinate { x, y: y as u32 })).ok()?;
        let mut buf = vec![0u8; 512];
        let n = match cell.hyperlink_uri(&mut buf) {
            Ok(n) => n,
            // Long URIs: once more at the size it asks for, within reason.
            Err(libghostty_vt::Error::OutOfSpace { required }) if required <= 64 * 1024 => {
                buf.resize(required, 0);
                cell.hyperlink_uri(&mut buf).ok()?
            }
            Err(_) => return None,
        };
        let uri = String::from_utf8_lossy(buf.get(..n)?).into_owned();
        (!uri.is_empty()).then_some(uri)
    }

    fn send_mouse(&mut self, action: mouse::Action, button: Option<mouse::Button>, local: (f32, f32), m: &Modifiers) {
        // In the pixel space the program was told about, so SGR-pixel mouse
        // reports (mode 1016, used by terminal-browser) land where you clicked.
        let (pw, ph) = reported_cell(self.cell_w, self.cell_h);
        let (vx, vy) = (local.0 / self.cell_w * pw as f32, local.1 / self.cell_h * ph as f32);
        self.mouse_event.set_action(action).set_button(button).set_mods(key_mods(m)).set_position(mouse::Position { x: vx, y: vy });
        let mut out = Vec::new();
        self.mouse_encoder.set_options_from_terminal(&self.term).set_any_button_pressed(self.app_buttons != 0).set_track_last_cell(true);
        let _ = self
            .mouse_encoder
            .set_size(mouse::EncoderSize {
                screen_width: self.cols as u32 * pw,
                screen_height: self.rows as u32 * ph,
                cell_width: pw,
                cell_height: ph,
                padding_top: 0,
                padding_bottom: 0,
                padding_left: 0,
                padding_right: 0,
            })
            .and_then(|e| e.encode_to_vec(&self.mouse_event, &mut out));
        self.write_pty(&out);
    }

    pub fn mouse_down(&mut self, local: (f32, f32), button: MouseButton, m: &Modifiers) {
        let Some((btn, bit)) = mouse_button(button) else { return };
        if self.wants_mouse(m) {
            self.app_buttons |= bit;
            self.send_mouse(mouse::Action::Press, Some(btn), local, m);
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        let (vx, vy) = self.virtual_pos(local);
        let point = self.viewport_point(local);
        let Ok(grid_ref) = self.term.grid_ref(point) else { return };
        let sel = self
            .press_event
            .set_repeat_distance(VCW as f64)
            .and_then(|e| e.set_time(self.epoch.elapsed()))
            .and_then(|e| e.set_position(vx as f64, vy as f64))
            .and_then(|e| e.apply(&mut self.gesture, &self.term, grid_ref));
        if let Ok(sel) = sel {
            let _ = self.term.set_selection(sel);
        }
        self.selecting = true;
        self.dirty = true;
    }

    /// Mouse moved with or without buttons held.
    pub fn mouse_move(&mut self, local: (f32, f32), m: &Modifiers) {
        if self.selecting {
            let (vx, vy) = self.virtual_pos(local);
            let point = self.viewport_point(local);
            let Ok(grid_ref) = self.term.grid_ref(point) else { return };
            let geometry = Geometry { columns: self.cols as u32, cell_width: VCW as u32, padding_left: 0, screen_height: (self.rows as f32 * VCH) as u32 };
            let sel =
                self.drag_event.set_rectangle(m.alt).and_then(|e| e.set_position(vx as f64, vy as f64)).and_then(|e| e.apply(&mut self.gesture, &self.term, grid_ref, geometry));
            if let Ok(sel) = sel {
                let _ = self.term.set_selection(sel);
            }
            self.dirty = true;
        } else if self.term.is_mouse_tracking().unwrap_or(false) {
            let held = [(1u8, mouse::Button::Left), (2, mouse::Button::Right), (4, mouse::Button::Middle)].into_iter().find(|(bit, _)| self.app_buttons & bit != 0).map(|(_, b)| b);
            self.send_mouse(mouse::Action::Motion, held, local, m);
        }
    }

    pub fn mouse_up(&mut self, local: (f32, f32), button: MouseButton, m: &Modifiers) {
        let Some((btn, bit)) = mouse_button(button) else { return };
        if self.selecting && button == MouseButton::Left {
            let point = self.viewport_point(local);
            let grid_ref = self.term.grid_ref(point).ok();
            let _ = self.release_event.apply(&mut self.gesture, &self.term, grid_ref);
            self.selecting = false;
            self.dirty = true;
        } else if self.app_buttons & bit != 0 {
            self.app_buttons &= !bit;
            self.send_mouse(mouse::Action::Release, Some(btn), local, m);
        }
    }

    /// Scroll wheel over the terminal: wheel buttons to the app if it tracks the
    /// mouse, otherwise scroll the scrollback. `lines` > 0 means scroll up into history.
    pub fn wheel(&mut self, lines: isize, local: (f32, f32), m: &Modifiers) {
        if lines == 0 {
            return;
        }
        if self.term.is_mouse_tracking().unwrap_or(false) {
            let btn = if lines > 0 { mouse::Button::Four } else { mouse::Button::Five };
            for _ in 0..lines.unsigned_abs().min(10) {
                self.send_mouse(mouse::Action::Press, Some(btn), local, m);
                self.send_mouse(mouse::Action::Release, Some(btn), local, m);
            }
        } else {
            self.scroll(-lines);
        }
    }

    // ----- rendering -----

    /// Current frame, rebuilt from libghostty's render state only when something changed.
    pub fn frame(&mut self) -> Rc<TermFrame> {
        let generation = crate::theme::generation();
        if generation != self.theme_gen {
            self.theme_gen = generation;
            if let Err(e) = apply_theme(&mut self.term) {
                eprintln!("terminal colors: {e}");
            }
            self.dirty = true;
        }
        if self.dirty {
            match self.build_frame() {
                Ok(f) => self.frame = Rc::new(f),
                Err(e) => eprintln!("terminal frame error: {e}"),
            }
            self.dirty = false;
        }
        self.frame.clone()
    }

    fn build_frame(&mut self) -> Result<TermFrame> {
        let snapshot = self.render_state.update(&self.term)?;
        let colors = snapshot.colors()?;
        let default_fg = colors.foreground;
        let default_bg = colors.background;
        let mut frame = TermFrame {
            background: hsla(default_bg),
            cursor_color: snapshot.cursor_color()?.map(hsla).unwrap_or(hsla(default_fg)),
            cursor_style: match snapshot.cursor_visual_style()? {
                CursorStyle::Block => CursorShape::Block,
                CursorStyle::BlockHollow => CursorShape::BlockHollow,
                CursorStyle::Bar => CursorShape::Bar,
                CursorStyle::Underline => CursorShape::Underline,
                _ => CursorShape::Block,
            },
            exited: self.exited,
            images: self.kitty.placements(&self.term),
            cell_px: {
                let (pw, ph) = reported_cell(self.cell_w, self.cell_h);
                (pw as f32, ph as f32)
            },
            stale_images: self.kitty.stale.clone(),
            ..Default::default()
        };
        if snapshot.cursor_visible()?
            && let Some(c) = snapshot.cursor_viewport()?
        {
            frame.cursor = Some((c.x, c.y));
        }

        let mut rows = self.row_it.update(&snapshot)?;
        let mut grapheme = String::new();
        let mut row_idx: u16 = 0;
        while let Some(row) = rows.next() {
            let mut line = FrameLine::default();
            let mut cells = self.cell_it.update(row)?;
            let mut col: u16 = 0;
            let mut span: Option<(u16, u16, Hsla)> = None; // (start, len, color)
            let mut new_segment = true;
            while let Some(cell) = cells.next() {
                let wide = cell.raw_cell().and_then(|c| c.wide()).unwrap_or(CellWide::Narrow);
                let mut fg = cell.fg_color()?.unwrap_or(default_fg);
                let mut bg = cell.bg_color()?;
                let mut attrs = Attrs::default();
                if cell.has_styling()? {
                    let style = cell.style()?;
                    if style.inverse {
                        let old_fg = fg;
                        fg = bg.unwrap_or(default_bg);
                        bg = Some(old_fg);
                    }
                    attrs = Attrs::of(&style);
                }
                let mut bg = bg.map(hsla);
                let selected = cell.is_selected()?;
                if selected {
                    bg = Some(crate::theme::c(crate::theme::t().selection_bg));
                }

                // Background spans, merged across adjacent cells of the same color.
                match (&mut span, bg) {
                    (Some((_, len, c)), Some(b)) if *c == b => *len += 1,
                    (_, b) => {
                        if let Some((s, l, c)) = span.take() {
                            frame.bg_spans.push((row_idx, s, l, c));
                        }
                        span = b.map(|b| (col, 1, b));
                    }
                }

                if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
                    // The wide glyph before this already covers the cell.
                    new_segment = true;
                    col += 1;
                    continue;
                }

                grapheme.clear();
                if cell.graphemes_len()? > 0 {
                    cell.graphemes_utf8(&mut grapheme)?;
                }
                if grapheme.is_empty() {
                    grapheme.push(' ');
                }
                if new_segment {
                    line.segments.push(Segment { col, ..Default::default() });
                    new_segment = false;
                }
                let seg = line.segments.last_mut().unwrap();
                let color = if selected { crate::theme::c(crate::theme::t().selection_fg) } else { hsla(fg) };
                match seg.runs.last_mut() {
                    Some(run) if run.color == color && run.attrs == attrs => run.len += grapheme.len(),
                    _ => seg.runs.push(Run { len: grapheme.len(), color, attrs }),
                }
                seg.text.push_str(&grapheme);
                seg.end_col = col + if wide == CellWide::Wide { 2 } else { 1 };
                if wide == CellWide::Wide {
                    new_segment = true;
                }
                col += 1;
            }
            if let Some((s, l, c)) = span.take() {
                frame.bg_spans.push((row_idx, s, l, c));
            }
            frame.lines.push(line);
            row_idx += 1;
        }
        Ok(frame)
    }
}

/// Cell geometry for painting at a given zoom.
pub struct CellMetrics {
    pub font_size: Pixels,
    pub cell_w: Pixels,
    pub line_h: Pixels,
}

pub fn cell_metrics(zoom: f32, window: &Window) -> CellMetrics {
    let font_size = px(base_font_size() * zoom);
    let font_id = window.text_system().resolve_font(&term_font());
    let cell_w = window.text_system().advance(font_id, font_size, 'M').map(|s| s.width).unwrap_or(font_size * 0.6);
    CellMetrics { font_size, cell_w, line_h: font_size * line_height_factor() }
}

/// Underline a link (the one ⌘ is held over), in the cursor's color, which
/// is the terminal's text color unless the program changed it.
pub fn paint_link_underline(frame: &TermFrame, link: &Link, bounds: Bounds<Pixels>, zoom: f32, window: &mut Window) {
    let CellMetrics { cell_w, line_h, .. } = cell_metrics(zoom, window);
    let thick = (line_h / 14.).max(px(1.));
    let origin = bounds.origin + point(px(padding() * zoom), px(padding() * zoom));
    let at = origin + point(cell_w * link.start as f32, line_h * (link.row as f32 + 1.) - thick);
    let width = cell_w * link.end.saturating_sub(link.start) as f32;
    window.paint_quad(fill(Bounds::new(at, size(width, thick)), frame.cursor_color));
}

/// Paint a terminal frame into `bounds` at the given zoom.
/// `preedit` is uncommitted IME text, drawn at the cursor.
pub fn paint_frame(frame: &TermFrame, bounds: Bounds<Pixels>, zoom: f32, focused: bool, preedit: Option<&str>, window: &mut Window, cx: &mut App) {
    window.paint_quad(fill(bounds, frame.background));

    let CellMetrics { font_size, cell_w, line_h } = cell_metrics(zoom, window);
    let base = term_font();
    let origin = bounds.origin + point(px(padding() * zoom), px(padding() * zoom));
    let cell_origin = |col: u16, row: usize| origin + point(cell_w * col as f32, line_h * row as f32);

    for &(row, col, len, color) in &frame.bg_spans {
        window.paint_quad(fill(Bounds::new(cell_origin(col, row as usize), size(cell_w * len as f32, line_h)), color));
    }

    crate::kitty::drop_stale(&frame.stale_images, window);
    let image_scale = (f32::from(cell_w) / frame.cell_px.0, f32::from(line_h) / frame.cell_px.1);
    crate::kitty::paint(&frame.images, true, origin, image_scale, frame.cell_px, window);

    if is_preview(zoom) {
        // Zoomed far out: one colored block per word. Much cheaper than shaping,
        // and reads like a minimap of the output.
        for (i, line) in frame.lines.iter().enumerate() {
            for seg in &line.segments {
                paint_blocks(seg, cell_origin(seg.col, i), cell_w, line_h, window);
            }
        }
    } else {
        let thick = text_line_thickness(line_h);
        let scale = window.scale_factor();
        for (i, line) in frame.lines.iter().enumerate() {
            for seg in &line.segments {
                if draws_nothing(seg) {
                    continue;
                }
                let runs: Vec<TextRun> = seg.runs.iter().map(|r| run_style(r, &base)).collect();
                let at = cell_origin(seg.col, i);
                let shaped = window.text_system().shape_line(seg.text.clone().into(), font_size, &runs, Some(cell_w));
                if seg.runs.iter().all(|r| !r.attrs.invisible) {
                    let _ = shaped.paint(at, line_h, TextAlign::Left, None, window, cx);
                } else {
                    // An invisible run's glyphs are transparent, but gpui
                    // paints color glyphs (emoji) in their own colors: paint
                    // the line once per stretch of visible runs, clipped to it.
                    let x = |byte: usize, edge: Pixels| if byte == 0 || byte >= seg.text.len() { edge } else { at.x + shaped.x_for_index(byte) };
                    for stretch in visible_stretches(&seg.runs) {
                        let clip = Bounds::from_corners(point(x(stretch.start, bounds.left()), bounds.top()), point(x(stretch.end, bounds.right()), bounds.bottom()));
                        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                            let _ = shaped.paint(at, line_h, TextAlign::Left, None, window, cx);
                        });
                    }
                }
                // The underlines and strikethroughs, under the cells of their
                // run and inside its row.
                let row = RowMetrics { top: at.y, bottom: cell_origin(seg.col, i + 1).y, ascent: shaped.ascent, descent: shaped.descent, scale };
                let mut start = 0;
                for (run, style) in seg.runs.iter().zip(&runs) {
                    let end = start + run.len;
                    let (under, strike) = drawn_lines(run.attrs);
                    if under != Underline::None || strike {
                        let x0 = at.x + shaped.x_for_index(start);
                        let x1 = at.x + if end >= seg.text.len() { cell_w * seg.end_col.saturating_sub(seg.col) as f32 } else { shaped.x_for_index(end) };
                        let lines = run_lines(under, strike, x0, x1, row, thick);
                        for bar in lines.bars {
                            window.paint_quad(fill(bar, style.color));
                        }
                        if let Some(wave) = lines.wave {
                            window.paint_underline(wave.origin, wave.size.width, &UnderlineStyle { thickness: wave.size.height / 3., color: Some(style.color), wavy: true });
                        }
                    }
                    start = end;
                }
            }
        }
    }

    // Images placed above the text (the default; terminal-browser draws here).
    crate::kitty::paint(&frame.images, false, origin, image_scale, frame.cell_px, window);

    if let Some((cx_, cy)) = frame.cursor {
        let at = cell_origin(cx_, cy as usize);
        let full = Bounds::new(at, size(cell_w, line_h));
        let thick = px((1.5 * zoom).max(1.0));
        let shape = if focused { frame.cursor_style } else { CursorShape::BlockHollow };
        let c = frame.cursor_color;
        match shape {
            CursorShape::Block => window.paint_quad(fill(full, c.opacity(0.6))),
            CursorShape::BlockHollow => window.paint_quad(gpui::outline(full, c, gpui::BorderStyle::Solid)),
            CursorShape::Bar => window.paint_quad(fill(Bounds::new(at, size(thick * 1.5, line_h)), c)),
            CursorShape::Underline => window.paint_quad(fill(Bounds::new(at + point(px(0.), line_h - thick * 1.5), size(cell_w, thick * 1.5)), c)),
        }

        if let Some(text) = preedit.filter(|t| !t.is_empty()) {
            let run = TextRun {
                len: text.len(),
                font: base.clone(),
                color: crate::theme::c(crate::theme::t().selection_fg),
                background_color: Some(crate::theme::c(crate::theme::t().selection_bg)),
                underline: Some(UnderlineStyle { thickness: thick, color: Some(c), wavy: false }),
                strikethrough: None,
            };
            let shaped = window.text_system().shape_line(text.to_string().into(), font_size, &[run], None);
            let _ = shaped.paint(at, line_h, TextAlign::Left, None, window, cx);
        }
    }

    if frame.exited {
        let text = "[process exited]";
        let run = TextRun { len: text.len(), font: base, color: crate::theme::c(crate::theme::t().err), background_color: None, underline: None, strikethrough: None };
        let shaped = window.text_system().shape_line(text.into(), font_size, &[run], None);
        let row = frame.lines.len().saturating_sub(1);
        let _ = shaped.paint(cell_origin(0, row), line_h, TextAlign::Left, None, window, cx);
    }
}

/// Thickness of an underline or strikethrough in a terminal's text.
fn text_line_thickness(line_h: Pixels) -> Pixels {
    (line_h / 14.).max(px(1.))
}

/// True when a segment paints no glyph and no line: only blanks, and no
/// visible underline or strikethrough under them.
fn draws_nothing(seg: &Segment) -> bool {
    seg.text.trim_end().is_empty() && seg.runs.iter().all(|r| r.attrs.invisible || (r.attrs.underline == Underline::None && !r.attrs.strikethrough))
}

/// A run's text color: dimmed when faint, transparent when invisible. Faint
/// color glyphs (emoji) are not dimmed: gpui paints them in their own
/// colors, and leaving them bright is accepted.
fn ink(run: &Run) -> Hsla {
    if run.attrs.invisible {
        gpui::transparent_black()
    } else if run.attrs.faint {
        run.color.opacity(0.5)
    } else {
        run.color
    }
}

/// The text run gpui shapes for a run: its face and color. Its lines are
/// drawn by `paint_frame` from [`drawn_lines`] and [`run_lines`].
fn run_style(run: &Run, base: &Font) -> TextRun {
    let Attrs { bold, italic, faint: _, underline: _, strikethrough: _, invisible: _ } = run.attrs;
    let mut font = base.clone();
    if bold {
        font = font.bold();
    }
    if italic {
        font = font.italic();
    }
    TextRun { len: run.len, font, color: ink(run), background_color: None, underline: None, strikethrough: None }
}

/// The byte ranges of a segment's text that are not invisible, each as
/// long as it can be.
fn visible_stretches(runs: &[Run]) -> Vec<std::ops::Range<usize>> {
    let mut stretches: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0usize;
    for run in runs {
        let end = start.saturating_add(run.len);
        if !run.attrs.invisible {
            match stretches.last_mut() {
                Some(last) if last.end == start => last.end = end,
                _ => stretches.push(start..end),
            }
        }
        start = end;
    }
    stretches
}

/// The underline and strikethrough a run shows: invisible text has none.
fn drawn_lines(attrs: Attrs) -> (Underline, bool) {
    if attrs.invisible { (Underline::None, false) } else { (attrs.underline, attrs.strikethrough) }
}

/// Where a row of text sits, in logical pixels, and how many device pixels
/// a logical one is. `ascent` and `descent` are the shaped font's.
#[derive(Clone, Copy, Debug)]
struct RowMetrics {
    top: Pixels,
    /// The next row's top.
    bottom: Pixels,
    ascent: Pixels,
    descent: Pixels,
    scale: f32,
}

/// What a run's lines are painted as: solid bars, and the box gpui draws a
/// curly underline's wave in (three line thicknesses tall).
#[derive(Debug, Default, PartialEq)]
struct RunLines {
    bars: Vec<Bounds<Pixels>>,
    wave: Option<Bounds<Pixels>>,
}

/// The lines of a run from `x0` to `x1` in `row`: its underline of kind
/// `under` and, if `strike`, a strikethrough, each `thick` thick.
///
/// Worked out in device pixels, where gpui rounds every edge to, so that
/// what lands on screen stays inside the row (the next row's background is
/// painted before any text, and a line that left its row would cover it)
/// and inside the run's cells, at any cell size: a line is lifted when it
/// would end below the row, and thinned when the row is under three lines
/// tall (no line at all below three device pixels). Dots and dashes are
/// whole device pixels, so they come out even. Each dot is one quad (about
/// three a cell at the default font); fewer would need a dotted primitive,
/// which gpui does not have.
///
/// The underline's top is gpui's (`underline_y_offset`), the
/// strikethrough's is where gpui would draw it.
fn run_lines(under: Underline, strike: bool, x0: Pixels, x1: Pixels, row: RowMetrics, thick: Pixels) -> RunLines {
    let s = row.scale;
    let dp = |v: Pixels| round_half_toward_zero(f32::from(v) * s);
    let (top, bottom) = (dp(row.top), dp(row.bottom));
    let (left, right) = (dp(x0), dp(x1));
    let t = dp(thick).max(1.).min(((bottom - top) / 3.).floor());
    let mut lines = RunLines::default();
    // Written so that a NaN draws nothing.
    let drawable = t >= 1. && right > left;
    if !drawable {
        return lines;
    }
    let logical = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x / s), px(y / s)), size(px(w / s), px(h / s)));
    // The top of a line `extent` tall that gpui puts `offset` below the
    // row's top, lifted to end inside the row.
    let place = |offset: Pixels, extent: f32| dp(row.top + offset).min(bottom - extent).max(top);
    let line_h = row.bottom - row.top;
    let width = right - left;

    let extent = if matches!(under, Underline::Double | Underline::Curly) { t * 3. } else { t };
    let y = place(gpui::underline_y_offset(line_h, row.ascent, row.descent), extent);
    let dashes = |on: f32, period: f32, bars: &mut Vec<Bounds<Pixels>>| {
        let mut x = left;
        while x < right {
            bars.push(logical(x, y, on.min(right - x), t));
            x += period;
        }
    };
    match under {
        Underline::None => {}
        Underline::Single => lines.bars.push(logical(left, y, width, t)),
        Underline::Double => lines.bars.extend([logical(left, y, width, t), logical(left, y + t * 2., width, t)]),
        Underline::Curly => lines.wave = Some(logical(left, y, width, t * 3.)),
        Underline::Dotted => dashes(t, t * 2., &mut lines.bars),
        Underline::Dashed => dashes(t * 3., t * 5., &mut lines.bars),
    }

    if strike {
        // gpui's strikethrough: halfway between the baseline and the middle
        // of the ascent.
        let padding = (line_h - row.ascent - row.descent) / 2.;
        let y = place((row.ascent * 0.5 + padding + row.ascent) * 0.5, t);
        lines.bars.push(logical(left, y, width, t));
    }
    lines
}

/// Rounds to the nearest whole number, halves toward zero, as gpui rounds
/// to device pixels.
fn round_half_toward_zero(v: f32) -> f32 {
    (v.abs() - 0.5).ceil().copysign(v)
}

/// One block per color run, trimmed to its non-blank extent.
fn paint_blocks(seg: &Segment, origin: gpui::Point<Pixels>, cell_w: Pixels, line_h: Pixels, window: &mut Window) {
    let h = line_h * 0.55;
    let y = origin.y + (line_h - h) / 2.;
    let mut byte = 0usize;
    let mut col = 0usize;
    for run in &seg.runs {
        let text = &seg.text[byte..byte + run.len];
        byte += run.len;
        let n = text.chars().count();
        let first = text.chars().position(|c| !c.is_whitespace());
        let last = text.chars().rev().position(|c| !c.is_whitespace()).map(|p| n - p);
        if let (Some(a), Some(b)) = (first, last) {
            window.paint_quad(fill(Bounds::new(point(origin.x + cell_w * (col + a) as f32, y), size(cell_w * (b - a) as f32, h)), ink(run).opacity(0.7)));
        }
        col += n;
    }
}

/// Map a gpui key name to a Ghostty key and its unshifted codepoint.
fn map_key(name: &str) -> Option<(Key, char)> {
    let k = match name {
        "enter" => (Key::Enter, '\0'),
        "tab" => (Key::Tab, '\0'),
        "backspace" => (Key::Backspace, '\0'),
        "escape" => (Key::Escape, '\0'),
        "space" => (Key::Space, ' '),
        "up" => (Key::ArrowUp, '\0'),
        "down" => (Key::ArrowDown, '\0'),
        "left" => (Key::ArrowLeft, '\0'),
        "right" => (Key::ArrowRight, '\0'),
        "home" => (Key::Home, '\0'),
        "end" => (Key::End, '\0'),
        "pageup" => (Key::PageUp, '\0'),
        "pagedown" => (Key::PageDown, '\0'),
        "delete" => (Key::Delete, '\0'),
        "insert" => (Key::Insert, '\0'),
        "f5" => (Key::F5, '\0'),
        "f6" => (Key::F6, '\0'),
        "f7" => (Key::F7, '\0'),
        "f8" => (Key::F8, '\0'),
        "f9" => (Key::F9, '\0'),
        "f10" => (Key::F10, '\0'),
        "f11" => (Key::F11, '\0'),
        "f12" => (Key::F12, '\0'),
        "-" => (Key::Minus, '-'),
        "=" => (Key::Equal, '='),
        "[" => (Key::BracketLeft, '['),
        "]" => (Key::BracketRight, ']'),
        "\\" => (Key::Backslash, '\\'),
        ";" => (Key::Semicolon, ';'),
        "'" => (Key::Quote, '\''),
        "," => (Key::Comma, ','),
        "." => (Key::Period, '.'),
        "/" => (Key::Slash, '/'),
        "`" => (Key::Backquote, '`'),
        s if s.chars().count() == 1 => {
            let c = s.chars().next()?;
            let key = match c {
                'a'..='z' => {
                    const LETTERS: [Key; 26] = [
                        Key::A,
                        Key::B,
                        Key::C,
                        Key::D,
                        Key::E,
                        Key::F,
                        Key::G,
                        Key::H,
                        Key::I,
                        Key::J,
                        Key::K,
                        Key::L,
                        Key::M,
                        Key::N,
                        Key::O,
                        Key::P,
                        Key::Q,
                        Key::R,
                        Key::S,
                        Key::T,
                        Key::U,
                        Key::V,
                        Key::W,
                        Key::X,
                        Key::Y,
                        Key::Z,
                    ];
                    LETTERS[(c as u8 - b'a') as usize]
                }
                '0'..='9' => {
                    const DIGITS: [Key; 10] = [Key::Digit0, Key::Digit1, Key::Digit2, Key::Digit3, Key::Digit4, Key::Digit5, Key::Digit6, Key::Digit7, Key::Digit8, Key::Digit9];
                    DIGITS[(c as u8 - b'0') as usize]
                }
                // Other single characters (non-US layouts): send as text with no physical key.
                _ => Key::Unidentified,
            };
            (key, c)
        }
        _ => return None,
    };
    Some(k)
}

#[cfg(test)]
mod golden;

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn screen_text(s: &mut TerminalSession) -> String {
        s.dirty = true;
        s.frame().lines.iter().map(|l| l.text().trim_end().to_string()).collect::<Vec<_>>().join("\n")
    }

    fn keystroke(key: &str, ch: Option<&str>) -> Keystroke {
        Keystroke { key: key.into(), key_char: ch.map(Into::into), ..Default::default() }
    }

    /// Simulate the platform: key_down first, then the text input handler if declined.
    fn type_key(s: &mut TerminalSession, k: Keystroke) {
        if !s.key_down(&k)
            && let Some(t) = k.key_char.clone()
        {
            s.commit_text(&t, Some(&k));
        }
    }

    fn shifted(key: &str, ch: &str) -> Keystroke {
        Keystroke { modifiers: Modifiers::shift(), ..keystroke(key, Some(ch)) }
    }

    /// A terminal with nothing behind it, at the cell size the tests click in.
    fn offline() -> TerminalSession {
        TerminalSession::offline(80, 24, 8., 17.).unwrap()
    }

    fn sent(s: &TerminalSession) -> String {
        String::from_utf8_lossy(&s.take_sent()).into_owned()
    }

    /// Finding 3 of the 2026-12-31 scan: a terminal closed on the canvas
    /// kept its Kitty images. Once the session is dropped nothing of ours
    /// holds them, and gpui 0.3.0 frees the atlas tiles of an image whose
    /// last `Arc` is gone by itself (`reap_dropped_images`).
    #[test]
    fn a_dropped_terminal_releases_its_kitty_images() {
        let mut s = offline();
        // A 2x1 RGBA image (red, green), transmitted and placed.
        s.feed(b"\x1b_Ga=T,f=32,s=2,v=1,i=7,q=2;/wAA/wD/AP8=\x1b\\");
        let shown = s.frame().images.iter().map(|p| std::sync::Arc::downgrade(&p.image)).collect::<Vec<_>>();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].upgrade().is_some(), "held while the session lives");
        drop(s);
        assert!(shown[0].upgrade().is_none(), "nothing holds the image once the session is dropped");
    }

    #[test]
    fn keys_and_colors_through_libghostty() {
        let _scheme = crate::theme::switching_lock();
        let mut s = offline();
        for c in "echo $((6*7))".chars() {
            let k = match c {
                ' ' => keystroke("space", Some(" ")),
                '$' => shifted("4", "$"),
                '(' => shifted("9", "("),
                ')' => shifted("0", ")"),
                '*' => shifted("8", "*"),
                c => keystroke(&c.to_string(), Some(&c.to_string())),
            };
            type_key(&mut s, k);
        }
        type_key(&mut s, keystroke("enter", Some("\n")));
        assert_eq!(sent(&s), "echo $((6*7))\r");

        // Colors come through the render state: red text makes a red run.
        s.feed(b"\x1b[31mRED\x1b[0m\r\n");
        let frame = s.frame();
        let red_line = frame.lines.iter().find(|l| l.text().trim() == "RED").expect("RED line");
        let color = red_line.segments[0].runs[0].color;
        // The scheme's red, on the scheme's background.
        let t = crate::theme::t();
        assert_eq!(color, crate::theme::c(t.ansi[1]));
        assert_eq!(frame.background, crate::theme::c(t.background));

        // A new scheme recolors it (the scheme is global: this test and
        // `the_themes_scene` hold `theme::switching_lock` for their whole body).
        let mut s = TerminalSession::offline(40, 5, 8., 17.).unwrap();
        s.feed(b"\x1b[34mBLUE\x1b[0m plain");
        let before = s.frame();
        assert_eq!(before.background, crate::theme::c(crate::theme::t().background));
        // Put the scheme back before the lock goes, also on a panic: declared
        // after `_scheme`, this drops first.
        struct Restore(String);
        impl Drop for Restore {
            fn drop(&mut self) {
                crate::theme::set(&self.0);
            }
        }
        let _restore = Restore(crate::theme::current());
        let name = crate::theme::names().into_iter().find(|n| *n != crate::theme::current()).unwrap();
        assert!(crate::theme::set(&name));
        assert!(!crate::theme::set("no-such-scheme"));
        let t = crate::theme::t();
        let frame = s.frame();
        assert_eq!(frame.background, crate::theme::c(t.background));
        let runs = &frame.lines[0].segments[0].runs;
        assert_eq!(runs[0].color, crate::theme::c(t.ansi[4]));
        assert_eq!(runs.last().unwrap().color, crate::theme::c(t.foreground));
    }

    #[test]
    fn ctrl_c_and_ime_commit() {
        let mut s = offline();
        // An IME commit (no matching keystroke) is written as raw UTF-8.
        s.commit_text("echo 日本", None);
        type_key(&mut s, keystroke("enter", Some("\n")));
        assert_eq!(sent(&s), "echo 日本\r");

        // Ctrl-C goes through the encoder as ETX.
        let ctrl_c = Keystroke { modifiers: Modifiers::control(), ..keystroke("c", None) };
        assert!(s.key_down(&ctrl_c));
        assert_eq!(s.take_sent(), b"\x03");

        // After the program exits, nothing more is sent.
        s.feed(&[]);
        s.commit_text("after", None);
        assert!(s.take_sent().is_empty());
    }

    #[test]
    fn wide_chars_keep_columns() {
        let mut s = offline();
        s.feed("日本X\r\n".as_bytes());
        let frame = s.frame();
        let line = frame.lines.iter().find(|l| l.text().starts_with("日本X")).expect("line");
        // Each wide char is its own segment; X lands in column 4.
        let x = line.segments.iter().find(|seg| seg.text.starts_with('X')).expect("X segment");
        assert_eq!(x.col, 4);
    }

    #[test]
    fn osc8_links_are_found_under_the_pointer() {
        let mut s = offline();
        // Straight into the emulator: "ab LINK cd" with LINK an OSC 8 link.
        s.feed(b"\r\n\x1b[2Kab \x1b]8;id=1;https://example.com/x\x1b\\LINK\x1b]8;;\x1b\\ cd\r\n");
        let text = screen_text(&mut s);
        let row = text.lines().position(|l| l.starts_with("ab LINK cd")).expect("the line") as u16;
        let at = |col: u16| ((col as f32 + 0.5) * s.cell_w, (row as f32 + 0.5) * s.cell_h);
        let want = Some(Link { row, start: 3, end: 7, uri: "https://example.com/x".into() });
        assert_eq!(s.link_at(at(3)), want);
        assert_eq!(s.link_at(at(6)), want);
        assert_eq!(s.link_at(at(1)), None);
        assert_eq!(s.link_at(at(8)), None);
        assert_eq!(s.link_at((-1., 0.)), None);
        assert_eq!(s.link_at((1e6, 1e6)), None);
    }

    #[test]
    fn a_program_copies_only_while_focused() {
        let mut s = offline();
        // OSC 52 from a terminal without focus: refused, nothing to write.
        s.feed(b"\x1b]52;c;aGVsbG8gYmc=\x07");
        assert_eq!(s.take_copy(), Some(CopyRequest::Refused));
        assert_eq!(s.take_copy(), None, "taken once");
        s.set_focus(true);
        s.feed(b"\x1b]52;c;aGVsbG8gYmc=\x1b\\");
        assert_eq!(s.take_copy(), Some(CopyRequest::Text("hello bg".into())));
        // The latest copy wins.
        s.feed(b"\x1b]52;c;b25l\x07\x1b]52;c;dHdv\x07");
        assert_eq!(s.take_copy(), Some(CopyRequest::Text("two".into())));
        // An empty payload asks to clear the clipboard, and a "?" to read it: neither happens.
        s.feed(b"\x1b]52;c;\x07\x1b]52;c;?\x07");
        assert_eq!(s.take_copy(), None);
        assert!(!String::from_utf8_lossy(&s.take_sent()).contains("]52;"), "no clipboard reply");
        s.set_focus(false);
        s.feed(b"\x1b]52;c;b25l\x07");
        assert_eq!(s.take_copy(), Some(CopyRequest::Refused));
    }

    #[test]
    fn app_mouse_focus_and_bracketed_paste() {
        let mut s = offline();
        // The program turns on SGR mouse tracking, focus reporting and bracketed paste.
        s.feed(b"\x1b[?1000h\x1b[?1006h\x1b[?1004h\x1b[?2004h");
        let none = Modifiers::default();
        assert!(s.wants_mouse(&none));
        assert!(!s.wants_mouse(&Modifiers::shift()), "shift should override app mouse");

        // Click at column 4, row 2 (0-based) -> SGR press `ESC[<0;5;3M`.
        s.mouse_down((4.5 * 8., 2.5 * 17.), MouseButton::Left, &none);
        s.mouse_up((4.5 * 8., 2.5 * 17.), MouseButton::Left, &none);
        assert_eq!(sent(&s), "\x1b[<0;5;3M\x1b[<0;5;3m", "mouse");
        s.set_focus(true);
        s.set_focus(false);
        assert_eq!(sent(&s), "\x1b[I\x1b[O", "focus");
        s.paste("hi");
        assert_eq!(sent(&s), "\x1b[200~hi\x1b[201~", "paste");
    }

    #[test]
    fn selection_paste_and_resize() {
        let mut s = offline();
        s.feed(b"echo hello-world foo\r\nhello-world foo\r\n");
        let text = screen_text(&mut s);
        let row = text.lines().position(|l| l.trim() == "hello-world foo").unwrap() as f32;

        // Double-click on "world" selects the word under the cursor.
        let at = (7.5 * 8., (row + 0.5) * 17.);
        let none = Modifiers::default();
        s.mouse_down(at, MouseButton::Left, &none);
        s.mouse_up(at, MouseButton::Left, &none);
        s.mouse_down(at, MouseButton::Left, &none);
        s.mouse_up(at, MouseButton::Left, &none);
        let word = s.selection_text().unwrap_or_default();
        assert!(word == "hello-world" || word == "world", "double-click selected {word:?}");

        // Drag selects a range.
        s.clear_selection();
        std::thread::sleep(std::time::Duration::from_millis(600)); // past the double-click interval
        s.mouse_down((0.5 * 8., (row + 0.5) * 17.), MouseButton::Left, &none);
        s.mouse_move((4.9 * 8., (row + 0.5) * 17.), &none);
        s.mouse_up((4.9 * 8., (row + 0.5) * 17.), MouseButton::Left, &none);
        assert_eq!(s.selection_text().as_deref(), Some("hello"));
        // Selecting with the mouse sends nothing to a program that didn't ask.
        assert!(s.take_sent().is_empty());

        // Without bracketed paste mode, a paste is the text itself.
        s.paste("echo pasted");
        assert_eq!(sent(&s), "echo pasted");

        // Resize reflows the grid.
        s.resize(100, 30);
        assert_eq!(s.grid_size(), (100, 30));
        assert_eq!(s.frame().lines.len(), 30);
    }
    fn run(attrs: Attrs) -> Run {
        Run { len: 3, color: gpui::red(), attrs }
    }

    /// Item 3.4: each attribute becomes the face, color or line
    /// `paint_frame` paints; a plain run paints as before.
    #[test]
    fn a_run_paints_with_its_attributes() {
        let base = font("Mono");
        let style = |attrs| run_style(&run(attrs), &base);

        assert_eq!(style(Attrs::default()), TextRun { len: 3, font: base.clone(), color: gpui::red(), background_color: None, underline: None, strikethrough: None });
        assert_eq!(drawn_lines(Attrs::default()), (Underline::None, false));
        assert_eq!(style(Attrs { bold: true, italic: true, ..Default::default() }).font, base.clone().bold().italic());
        assert_eq!(style(Attrs { faint: true, ..Default::default() }).color, gpui::red().opacity(0.5));

        // Every line is drawn by `paint_frame` (`run_lines`), none by gpui.
        let lined = style(Attrs { underline: Underline::Curly, strikethrough: true, ..Default::default() });
        assert_eq!((lined.underline, lined.strikethrough), (None, None));
        for kind in UNDERLINES {
            assert_eq!(drawn_lines(Attrs { underline: kind, ..Default::default() }), (kind, false));
        }
        assert_eq!(drawn_lines(Attrs { strikethrough: true, ..Default::default() }), (Underline::None, true));

        // Invisible: no glyphs (transparent) and no lines, whatever else is set.
        let hidden = Attrs { invisible: true, strikethrough: true, underline: Underline::Double, ..Default::default() };
        assert_eq!(style(hidden).color.a, 0.);
        assert_eq!(drawn_lines(hidden), (Underline::None, false));
    }

    const UNDERLINES: [Underline; 5] = [Underline::Single, Underline::Double, Underline::Curly, Underline::Dotted, Underline::Dashed];

    /// A row of Menlo (upm 2048, ascent 1901, descent 483) at `font_size`
    /// and `line_height`, its top at `top`.
    fn menlo_row(top: f32, font_size: f32, line_height: f32, scale: f32) -> RowMetrics {
        let line_h = font_size * line_height;
        RowMetrics { top: px(top), bottom: px(top + line_h), ascent: px(font_size * 1901. / 2048.), descent: px(font_size * 483. / 2048.), scale }
    }

    /// Device pixels, as gpui rounds an edge.
    fn dp(v: Pixels, scale: f32) -> f32 {
        round_half_toward_zero(f32::from(v) * scale)
    }

    /// The default font (Menlo 13, line height 1.3: a 16.9 px row, 1 px
    /// lines) on a 1x screen.
    #[test]
    fn each_line_style_has_its_shape() {
        let row = menlo_row(0., 13., 1.3, 1.);
        let thick = text_line_thickness(px(16.9));
        let (x0, x1) = (px(10.), px(50.));
        let lines = |under, strike| run_lines(under, strike, x0, x1, row, thick);
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));

        assert_eq!(lines(Underline::None, false), RunLines::default());
        // gpui's underline top, 14.85 px, rounds to 15.
        assert_eq!(lines(Underline::Single, false).bars, vec![b(10., 15., 40., 1.)]);
        // Three lines tall from 15 would end at 18, past the row's 17: lifted.
        assert_eq!(lines(Underline::Double, false).bars, vec![b(10., 14., 40., 1.), b(10., 16., 40., 1.)]);
        assert_eq!(lines(Underline::Curly, false), RunLines { bars: vec![], wave: Some(b(10., 14., 40., 3.)) });
        let dotted = lines(Underline::Dotted, false).bars;
        assert_eq!(dotted.len(), 20);
        assert!(dotted.iter().enumerate().all(|(i, d)| *d == b(10. + 2. * i as f32, 15., 1., 1.)), "{dotted:?}");
        let dashed = lines(Underline::Dashed, false).bars;
        assert_eq!(dashed.len(), 8);
        assert!(dashed.iter().enumerate().all(|(i, d)| *d == b(10. + 5. * i as f32, 15., 3., 1.)), "{dashed:?}");
        // gpui's strikethrough top, 9.49 px.
        assert_eq!(lines(Underline::None, true).bars, vec![b(10., 9., 40., 1.)]);
        assert_eq!(lines(Underline::Single, true).bars, vec![b(10., 15., 40., 1.), b(10., 9., 40., 1.)]);
        // A run shorter than one dash gets a cut dash.
        assert_eq!(run_lines(Underline::Dashed, false, x0, px(12.), row, thick).bars, vec![b(10., 15., 2., 1.)]);
        // A run with no width gets nothing.
        assert_eq!(run_lines(Underline::Double, true, x0, x0, row, thick), RunLines::default());
    }

    /// The review of item 3.4: a double or curly underline ended 1.6 px into
    /// the next row at the default font, over its background. Every line of
    /// every style stays inside its row and its run, at any cell size, on
    /// any screen, wherever the row sits; and dots and dashes are whole
    /// device pixels, so they come out even.
    #[test]
    fn lines_stay_inside_their_row_and_run_at_any_cell_size() {
        let mut checked = 0;
        for scale in [1., 1.5, 2., 3.] {
            for tenth in 5..=2000 {
                let font_size = tenth as f32 / 10.;
                for line_height in [0.8, 1., 1.2, 1.3, 1.5, 2.] {
                    for top in [0., 0.3, 123.45] {
                        let row = menlo_row(top, font_size, line_height, scale);
                        let thick = text_line_thickness(row.bottom - row.top);
                        let (x0, x1) = (px(7.25), px(7.25 + font_size * 0.6 * 5.));
                        let tall_enough = dp(row.bottom, scale) - dp(row.top, scale) >= 3.;
                        for (under, strike) in UNDERLINES.iter().map(|&u| (u, false)).chain([(Underline::None, true)]) {
                            let lines = run_lines(under, strike, x0, x1, row, thick);
                            let all: Vec<_> = lines.bars.iter().chain(&lines.wave).collect();
                            let at = format!("{under:?} strike {strike}, font {font_size} x {line_height}, top {top}, scale {scale}: {lines:?}");
                            assert_eq!(!all.is_empty(), tall_enough && dp(x1, scale) > dp(x0, scale), "{at}");
                            for b in all {
                                assert!(dp(b.top(), scale) >= dp(row.top, scale) && dp(b.bottom(), scale) <= dp(row.bottom, scale), "leaves its row: {at}");
                                assert!(dp(b.left(), scale) >= dp(x0, scale) && dp(b.right(), scale) <= dp(x1, scale), "leaves its run: {at}");
                                assert!(b.size.width > px(0.) && b.size.height > px(0.), "{at}");
                                for v in [b.left(), b.top(), b.size.width, b.size.height] {
                                    let d = f32::from(v) * scale;
                                    assert!((d - d.round()).abs() < 1e-3, "not on device pixels: {at}");
                                }
                                checked += 1;
                            }
                        }
                    }
                }
            }
        }
        assert!(checked > 100_000, "{checked}");
    }

    /// The review of item 3.4: gpui paints emoji in their own colors, so an
    /// invisible emoji was still drawn. Only the stretches of visible runs
    /// are painted (clipped); invisible ones are not, emoji included.
    #[test]
    fn only_visible_stretches_are_painted() {
        let r = |len, invisible| Run { len, color: gpui::red(), attrs: Attrs { invisible, ..Default::default() } };
        assert_eq!(visible_stretches(&[r(3, false)]), vec![0..3]);
        assert!(visible_stretches(&[r(4, true)]).is_empty());
        // "ab", an invisible 4-byte emoji, "cd": two stretches around it.
        assert_eq!(visible_stretches(&[r(2, false), r(4, true), r(2, false)]), vec![0..2, 6..8]);
        // Visible runs side by side (faint, then plain) are one stretch.
        let faint = Run { len: 2, color: gpui::red(), attrs: Attrs { faint: true, ..Default::default() } };
        assert_eq!(visible_stretches(&[r(1, true), faint, r(3, false), r(1, true)]), vec![1..6]);
    }

    #[test]
    fn blanks_are_skipped_unless_a_line_shows_under_them() {
        let seg = |attrs| Segment { col: 0, end_col: 3, text: "   ".into(), runs: vec![run(attrs)] };
        assert!(draws_nothing(&seg(Attrs::default())));
        assert!(draws_nothing(&seg(Attrs { bold: true, italic: true, faint: true, ..Default::default() })));
        assert!(!draws_nothing(&seg(Attrs { underline: Underline::Dotted, ..Default::default() })));
        assert!(!draws_nothing(&seg(Attrs { strikethrough: true, ..Default::default() })));
        assert!(draws_nothing(&seg(Attrs { invisible: true, strikethrough: true, ..Default::default() })));
        let text = Segment { col: 0, end_col: 3, text: "ab ".into(), runs: vec![run(Attrs { invisible: true, ..Default::default() })] };
        assert!(!draws_nothing(&text), "shaped (transparent), like any text");
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    /// cargo test --release bench_frame -- --ignored --nocapture
    #[test]
    #[ignore = "a benchmark; run by hand"]
    fn bench_frame() {
        let (cols, rows) = (200u16, 60u16);
        let mut s = TerminalSession::offline(cols, rows, 8., 17.).unwrap();
        // A screenful of colored text: worst case for run building.
        let mut screen = Vec::new();
        for r in 0..rows as usize {
            for c in 0..cols as usize {
                screen.extend_from_slice(format!("\x1b[38;5;{}m{}", (r * 7 + c) % 256, (b'a' + (c % 26) as u8) as char).as_bytes());
            }
            screen.extend_from_slice(b"\r\n");
        }
        let bytes = screen.len() * 50;
        let t = Instant::now();
        for _ in 0..50 {
            s.feed(&screen);
        }
        let parse = t.elapsed();
        eprintln!("vt_write: {} MB in {:?} = {:.0} MB/s", bytes / 1_000_000, parse, bytes as f64 / 1e6 / parse.as_secs_f64());

        let n = 200;
        let t = Instant::now();
        for _ in 0..n {
            s.dirty = true;
            let _ = s.frame();
        }
        eprintln!("build_frame {cols}x{rows}: {:?} per frame", t.elapsed() / n);
    }
}

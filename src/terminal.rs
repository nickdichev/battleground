//! A live terminal: bytes from a [`PtyBackend`], parsed by libghostty-vt,
//! and painted by gpui at any zoom level.
//!
//! Threading: libghostty-vt objects are `!Send`, so the `Terminal` lives on
//! gpui's main thread inside the canvas view. PTY output arrives over a
//! channel and is fed in by a foreground task.
//!
//! Coordinates: mouse positions passed in here are in *grid-local world
//! units* (unzoomed pixels, origin at the top-left of the cell grid). They are
//! converted to a virtual pixel space with integer cell sizes (`VCW`×`VCH`)
//! because libghostty's mouse and selection APIs take integer cell metrics.

use std::rc::Rc;
use std::time::Instant;

use anyhow::Result;
use gpui::{
    App, Bounds, Font, Hsla, Keystroke, Modifiers, MouseButton, Pixels, TextAlign, TextRun,
    UnderlineStyle, Window, fill, font, point, px, size,
};
use libghostty_vt::{
    Terminal, focus,
    effect::{
        ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType, OnDeviceAttributes, OnPtyWrite,
        OnXtversion, PrimaryDeviceAttributes, SecondaryDeviceAttributes,
    },
    fmt::{Format, Formatter},
    key::{self, Key, OptionAsAlt},
    mode::Mode,
    mouse, paste,
    point::{Coordinate, Point},
    render::{CellIterator, RenderState, RowIterator},
    screen::CellWide,
    selection::gesture::{DragEvent, Geometry, Gesture, PressEvent, ReleaseEvent},
    color::Rgb as RgbColor,
    terminal::{CursorStyle, ScrollViewport},
};

use crate::pty::{LocalPty, PtyBackend};

/// Answers the VT queries a program sends. The pty write is only registered when the
/// session answers queries itself (see `TermSession::new`).
struct QueryReplies {
    backend: Rc<dyn PtyBackend>,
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
    /// (byte length, color, bold) runs covering `text`.
    pub runs: Vec<(usize, Hsla, bool)>,
}

impl FrameLine {
    /// Plain text of the line with columns preserved (wide spacers dropped).
    #[cfg_attr(not(test), allow(dead_code))]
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
    /// Spawn a local process in a PTY and wrap it in a session.
    pub fn spawn_local(
        program: &str,
        args: &[&str],
        cols: u16,
        rows: u16,
        cell_w: f32,
        cell_h: f32,
    ) -> Result<(Self, async_channel::Receiver<Vec<u8>>)> {
        let (pty, rx) = LocalPty::spawn(program, args, cols, rows)?;
        let session = Self::new(Rc::new(pty), cols, rows, cell_w, cell_h, true)?;
        Ok((session, rx))
    }

    /// `answer_queries`: reply to VT queries (cursor position, device
    /// attributes, ...). False for daemon sessions: the daemon's own terminal
    /// answers, so replies work even when no app is attached and aren't doubled.
    pub fn new(
        backend: Rc<dyn PtyBackend>,
        cols: u16,
        rows: u16,
        cell_w: f32,
        cell_h: f32,
        answer_queries: bool,
    ) -> Result<Self> {
        crate::kitty::install_png_decoder();
        let mut term = Terminal::new(cols, rows)?;
        apply_theme(&mut term)?;
        term.set_scrollback_max_lines(crate::settings::get().scrollback)?;
        let (pw, ph) = reported_cell(cell_w, cell_h);
        term.resize(cols, rows, pw, ph)?;
        crate::kitty::enable(&mut term);
        backend.resize(cols, rows, (cols as u32 * pw) as u16, (rows as u32 * ph) as u16);
        {
            let effects = term.register_effects(QueryReplies { backend: backend.clone() })?;
            if answer_queries {
                effects.with_on_pty_write()?.with_on_device_attributes()?.with_on_xtversion()?;
            } else {
                effects.with_on_device_attributes()?.with_on_xtversion()?;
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
        let printable = ks
            .key_char
            .as_deref()
            .is_some_and(|t| !t.is_empty() && !t.chars().any(|c| c.is_control()));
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
        self.key_event
            .set_action(key::Action::Press)
            .set_key(key)
            .set_mods(mods)
            .set_consumed_mods(consumed)
            .set_unshifted_codepoint(unshifted)
            .set_utf8(text);
        let mut out = Vec::with_capacity(16);
        let ok = self
            .key_encoder
            .set_options_from_terminal(&self.term)
            .encode_to_vec(&self.key_event, &mut out)
            .is_ok();
        if ok && out.is_empty()
            && let Some(t) = text
        {
            out.extend_from_slice(t.as_bytes());
        }
        self.write_pty(&out);
        self.snap_to_bottom();
    }

    // ----- clipboard -----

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
        self.mouse_event
            .set_action(action)
            .set_button(button)
            .set_mods(key_mods(m))
            .set_position(mouse::Position { x: vx, y: vy });
        let mut out = Vec::new();
        self.mouse_encoder
            .set_options_from_terminal(&self.term)
            .set_any_button_pressed(self.app_buttons != 0)
            .set_track_last_cell(true);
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
            let geometry = Geometry {
                columns: self.cols as u32,
                cell_width: VCW as u32,
                padding_left: 0,
                screen_height: (self.rows as f32 * VCH) as u32,
            };
            let sel = self
                .drag_event
                .set_rectangle(m.alt)
                .and_then(|e| e.set_position(vx as f64, vy as f64))
                .and_then(|e| e.apply(&mut self.gesture, &self.term, grid_ref, geometry));
            if let Ok(sel) = sel {
                let _ = self.term.set_selection(sel);
            }
            self.dirty = true;
        } else if self.term.is_mouse_tracking().unwrap_or(false) {
            let held = [(1u8, mouse::Button::Left), (2, mouse::Button::Right), (4, mouse::Button::Middle)]
                .into_iter()
                .find(|(bit, _)| self.app_buttons & bit != 0)
                .map(|(_, b)| b);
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
                let mut bold = false;
                if cell.has_styling()? {
                    let style = cell.style()?;
                    if style.inverse {
                        let old_fg = fg;
                        fg = bg.unwrap_or(default_bg);
                        bg = Some(old_fg);
                    }
                    bold = style.bold;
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
                    Some((len, c, b)) if *c == color && *b == bold => *len += grapheme.len(),
                    _ => seg.runs.push((grapheme.len(), color, bold)),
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
    let cell_w = window
        .text_system()
        .advance(font_id, font_size, 'M')
        .map(|s| s.width)
        .unwrap_or(font_size * 0.6);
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
pub fn paint_frame(
    frame: &TermFrame,
    bounds: Bounds<Pixels>,
    zoom: f32,
    focused: bool,
    preedit: Option<&str>,
    window: &mut Window,
    cx: &mut App,
) {
    window.paint_quad(fill(bounds, frame.background));

    let CellMetrics { font_size, cell_w, line_h } = cell_metrics(zoom, window);
    let base = term_font();
    let origin = bounds.origin + point(px(padding() * zoom), px(padding() * zoom));
    let cell_origin = |col: u16, row: usize| origin + point(cell_w * col as f32, line_h * row as f32);

    for &(row, col, len, color) in &frame.bg_spans {
        window.paint_quad(fill(
            Bounds::new(cell_origin(col, row as usize), size(cell_w * len as f32, line_h)),
            color,
        ));
    }

    crate::kitty::drop_stale(&frame.stale_images, window);
    let image_scale = (f32::from(cell_w) / frame.cell_px.0, f32::from(line_h) / frame.cell_px.1);
    crate::kitty::paint(&frame.images, true, origin, image_scale, frame.cell_px, window);

    if font_size < px(MIN_GLYPH_FONT_PX) {
        // Zoomed far out: one colored block per word. Much cheaper than shaping,
        // and reads like a minimap of the output.
        for (i, line) in frame.lines.iter().enumerate() {
            for seg in &line.segments {
                paint_blocks(seg, cell_origin(seg.col, i), cell_w, line_h, window);
            }
        }
    } else {
        let bold = base.clone().bold();
        for (i, line) in frame.lines.iter().enumerate() {
            for seg in &line.segments {
                if seg.text.trim_end().is_empty() {
                    continue;
                }
                let runs: Vec<TextRun> = seg
                    .runs
                    .iter()
                    .map(|&(len, color, is_bold)| TextRun {
                        len,
                        font: if is_bold { bold.clone() } else { base.clone() },
                        color,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    })
                    .collect();
                let shaped = window.text_system().shape_line(
                    seg.text.clone().into(),
                    font_size,
                    &runs,
                    Some(cell_w),
                );
                let _ = shaped.paint(cell_origin(seg.col, i), line_h, TextAlign::Left, None, window, cx);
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
            CursorShape::BlockHollow => {
                window.paint_quad(gpui::outline(full, c, gpui::BorderStyle::Solid))
            }
            CursorShape::Bar => window.paint_quad(fill(Bounds::new(at, size(thick * 1.5, line_h)), c)),
            CursorShape::Underline => window.paint_quad(fill(
                Bounds::new(at + point(px(0.), line_h - thick * 1.5), size(cell_w, thick * 1.5)),
                c,
            )),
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
        let run = TextRun {
            len: text.len(),
            font: base,
            color: crate::theme::c(crate::theme::t().err),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(text.into(), font_size, &[run], None);
        let row = frame.lines.len().saturating_sub(1);
        let _ = shaped.paint(cell_origin(0, row), line_h, TextAlign::Left, None, window, cx);
    }
}

/// One block per color run, trimmed to its non-blank extent.
fn paint_blocks(seg: &Segment, origin: gpui::Point<Pixels>, cell_w: Pixels, line_h: Pixels, window: &mut Window) {
    let h = line_h * 0.55;
    let y = origin.y + (line_h - h) / 2.;
    let mut byte = 0usize;
    let mut col = 0usize;
    for &(len, color, _) in &seg.runs {
        let text = &seg.text[byte..byte + len];
        byte += len;
        let n = text.chars().count();
        let first = text.chars().position(|c| !c.is_whitespace());
        let last = text.chars().rev().position(|c| !c.is_whitespace()).map(|p| n - p);
        if let (Some(a), Some(b)) = (first, last) {
            window.paint_quad(fill(
                Bounds::new(point(origin.x + cell_w * (col + a) as f32, y), size(cell_w * (b - a) as f32, h)),
                color.opacity(0.7),
            ));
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
                        Key::A, Key::B, Key::C, Key::D, Key::E, Key::F, Key::G, Key::H, Key::I,
                        Key::J, Key::K, Key::L, Key::M, Key::N, Key::O, Key::P, Key::Q, Key::R,
                        Key::S, Key::T, Key::U, Key::V, Key::W, Key::X, Key::Y, Key::Z,
                    ];
                    LETTERS[(c as u8 - b'a') as usize]
                }
                '0'..='9' => {
                    const DIGITS: [Key; 10] = [
                        Key::Digit0, Key::Digit1, Key::Digit2, Key::Digit3, Key::Digit4,
                        Key::Digit5, Key::Digit6, Key::Digit7, Key::Digit8, Key::Digit9,
                    ];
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
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    pub(crate) fn screen_text(s: &mut TerminalSession) -> String {
        s.dirty = true;
        s.frame().lines.iter().map(|l| l.text().trim_end().to_string()).collect::<Vec<_>>().join("\n")
    }

    /// Pump PTY output into the terminal until `pred` holds on the screen text.
    pub(crate) fn pump_until(
        s: &mut TerminalSession,
        rx: &async_channel::Receiver<Vec<u8>>,
        pred: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            while let Ok(chunk) = rx.try_recv() {
                s.feed(&chunk);
            }
            let text = screen_text(s);
            if pred(&text) || Instant::now() > deadline {
                return text;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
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

    /// A clean zsh with a known prompt.
    fn zsh() -> (TerminalSession, async_channel::Receiver<Vec<u8>>) {
        let (mut s, rx) = TerminalSession::spawn_local("/bin/zsh", &["-f"], 80, 24, 8., 17.).unwrap();
        s.write_pty(b"PS1='READY> '\r");
        pump_until(&mut s, &rx, |t| t.contains("READY> "));
        (s, rx)
    }

    #[test]
    fn zsh_round_trip_through_libghostty() {
        let (mut s, rx) = zsh();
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

        let text = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "42"));
        assert!(text.lines().any(|l| l.trim() == "42"), "screen was:\n{text}");

        // Colors come through the render state: print red text and check a red run exists.
        s.write_pty(b"printf '\\033[31mRED\\033[0m\\n'\r");
        pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "RED"));
        let frame = s.frame();
        let red_line = frame.lines.iter().find(|l| l.text().trim() == "RED").expect("RED line");
        let (_, color, _) = red_line.segments[0].runs[0];
        // The scheme's red, on the scheme's background.
        let t = crate::theme::t();
        assert_eq!(color, crate::theme::c(t.ansi[1]));
        assert_eq!(frame.background, crate::theme::c(t.background));

        // A new scheme recolors it (the one test that changes the scheme:
        // it is global, and tests run at once).
        let (mut s, _rx) = TerminalSession::spawn_local("/bin/sh", &["-c", "exec cat"], 40, 5, 8., 17.).unwrap();
        s.feed(b"\x1b[34mBLUE\x1b[0m plain");
        let before = s.frame();
        assert_eq!(before.background, crate::theme::c(crate::theme::t().background));
        let name = crate::theme::names().into_iter().find(|n| *n != crate::theme::current()).unwrap();
        assert!(crate::theme::set(&name));
        assert!(!crate::theme::set("no-such-scheme"));
        let t = crate::theme::t();
        let frame = s.frame();
        assert_eq!(frame.background, crate::theme::c(t.background));
        let runs = &frame.lines[0].segments[0].runs;
        assert_eq!(runs[0].1, crate::theme::c(t.ansi[4]));
        assert_eq!(runs.last().unwrap().1, crate::theme::c(t.foreground));
    }

    #[test]
    fn ctrl_c_and_ime_commit() {
        let (mut s, rx) = zsh();
        // An IME commit (no matching keystroke) is written as raw UTF-8.
        s.commit_text("echo 日本", None);
        type_key(&mut s, keystroke("enter", Some("\n")));
        let text = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "日本"));
        assert!(text.lines().any(|l| l.trim() == "日本"), "screen was:\n{text}");

        // Ctrl-C goes through the encoder and interrupts a running command.
        s.commit_text("sleep 30", None);
        type_key(&mut s, keystroke("enter", Some("\n")));
        std::thread::sleep(Duration::from_millis(200));
        let ctrl_c = Keystroke { modifiers: Modifiers::control(), ..keystroke("c", None) };
        assert!(s.key_down(&ctrl_c));
        s.commit_text("echo after", None);
        type_key(&mut s, keystroke("enter", Some("\n")));
        let text = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "after"));
        assert!(text.lines().any(|l| l.trim() == "after"), "screen was:\n{text}");
    }

    #[test]
    fn wide_chars_keep_columns() {
        let (mut s, rx) = zsh();
        s.write_pty("printf '日本X\\n'\r".as_bytes());
        pump_until(&mut s, &rx, |t| t.lines().any(|l| l.contains("日本X") && !l.contains("printf")));
        let frame = s.frame();
        let line = frame.lines.iter().find(|l| l.text().starts_with("日本X")).expect("line");
        // Each wide char is its own segment; X lands in column 4.
        let x = line.segments.iter().find(|seg| seg.text.starts_with('X')).expect("X segment");
        assert_eq!(x.col, 4);
    }

    #[test]
    fn osc8_links_are_found_under_the_pointer() {
        let (mut s, rx) = zsh();
        pump_until(&mut s, &rx, |t| !t.trim().is_empty());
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
    fn app_mouse_focus_and_bracketed_paste() {
        let (mut s, rx) = zsh();
        // Turn on SGR mouse tracking, focus reporting and bracketed paste, then echo raw input.
        s.write_pty(b"printf '\\033[?1000h\\033[?1006h\\033[?1004h\\033[?2004h'; stty -echo; cat -v\r");
        std::thread::sleep(Duration::from_millis(300));
        pump_until(&mut s, &rx, |_| true);
        let none = Modifiers::default();
        assert!(s.wants_mouse(&none));
        assert!(!s.wants_mouse(&Modifiers::shift()), "shift should override app mouse");

        // Click at column 4, row 2 (0-based) -> SGR press `ESC[<0;5;3M`.
        s.mouse_down((4.5 * 8., 2.5 * 17.), MouseButton::Left, &none);
        s.mouse_up((4.5 * 8., 2.5 * 17.), MouseButton::Left, &none);
        s.set_focus(true);
        s.set_focus(false);
        s.paste("hi");
        s.write_pty(b"\r");
        let t = pump_until(&mut s, &rx, |t| t.contains("^[[201~"));
        assert!(t.contains("^[[<0;5;3M") && t.contains("^[[<0;5;3m"), "mouse:\n{t}");
        assert!(t.contains("^[[I^[[O"), "focus:\n{t}");
        assert!(t.contains("^[[200~hi^[[201~"), "paste:\n{t}");
    }

    #[test]
    fn selection_paste_and_resize() {
        let (mut s, rx) = zsh();
        s.write_pty(b"echo hello-world foo\r");
        let text = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "hello-world foo"));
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
        std::thread::sleep(Duration::from_millis(600)); // past the double-click interval
        s.mouse_down((0.5 * 8., (row + 0.5) * 17.), MouseButton::Left, &none);
        s.mouse_move((4.9 * 8., (row + 0.5) * 17.), &none);
        s.mouse_up((4.9 * 8., (row + 0.5) * 17.), MouseButton::Left, &none);
        assert_eq!(s.selection_text().as_deref(), Some("hello"));

        // Paste goes through bracketed-paste encoding.
        s.paste("echo pasted");
        type_key(&mut s, keystroke("enter", Some("\n")));
        let t = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "pasted"));
        assert!(t.lines().any(|l| l.trim() == "pasted"), "screen was:\n{t}");

        // Resize reaches the shell.
        s.resize(100, 30);
        s.write_pty(b"stty size\r");
        let t = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "30 100"));
        assert!(t.lines().any(|l| l.trim() == "30 100"), "screen was:\n{t}");
    }
}

#[cfg(test)]
mod bench {
    use super::*;
    use std::time::Instant;

    /// cargo test --release bench_frame -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_frame() {
        let (cols, rows) = (200u16, 60u16);
        let (mut s, _rx) = TerminalSession::spawn_local("/bin/sh", &[], cols, rows, 8., 17.).unwrap();
        // A screenful of colored text: worst case for run building.
        let mut screen = Vec::new();
        for r in 0..rows as usize {
            for c in 0..cols as usize {
                screen.extend_from_slice(
                    format!("\x1b[38;5;{}m{}", (r * 7 + c) % 256, (b'a' + (c % 26) as u8) as char).as_bytes(),
                );
            }
            screen.extend_from_slice(b"\r\n");
        }
        let bytes = screen.len() * 50;
        let t = Instant::now();
        for _ in 0..50 {
            s.feed(&screen);
        }
        let parse = t.elapsed();
        eprintln!(
            "vt_write: {} MB in {:?} = {:.0} MB/s",
            bytes / 1_000_000,
            parse,
            bytes as f64 / 1e6 / parse.as_secs_f64()
        );

        let n = 200;
        let t = Instant::now();
        for _ in 0..n {
            s.dirty = true;
            let _ = s.frame();
        }
        eprintln!("build_frame {cols}x{rows}: {:?} per frame", t.elapsed() / n);
    }
}


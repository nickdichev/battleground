//! A live terminal: a PTY running a shell, parsed by libghostty-vt,
//! and painted by gpui at any zoom level.
//!
//! Threading: libghostty-vt objects are `!Send`, so the `Terminal` lives on
//! gpui's main thread inside the canvas view. A background thread reads the
//! PTY and sends byte chunks over a channel; a foreground task feeds them
//! into the terminal and asks gpui to redraw.

use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Font, Hsla, Keystroke, Pixels, TextAlign, TextRun, Window, fill, font, point, px,
    rgb, size,
};
use libghostty_vt::{
    Terminal, TerminalOptions,
    key::{self, Key},
    render::{CellIterator, RenderState, RowIterator},
    style::RgbColor,
    terminal::{
        ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, DeviceType,
        PrimaryDeviceAttributes, ScrollViewport, SecondaryDeviceAttributes,
    },
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

/// Font size at zoom 1.0. The terminal grid is laid out in these units.
pub const BASE_FONT_SIZE: f32 = 13.0;
pub const LINE_HEIGHT_FACTOR: f32 = 1.3;
pub const PADDING: f32 = 6.0;

pub fn term_font() -> Font {
    font("Menlo")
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
    pub cursor_color: Hsla,
    pub exited: bool,
}

#[derive(Default)]
pub struct FrameLine {
    pub text: String,
    /// (byte length, color, bold) runs covering `text`.
    pub runs: Vec<(usize, Hsla, bool)>,
}

pub struct TerminalSession {
    term: Terminal<'static, 'static>,
    render_state: RenderState<'static>,
    row_it: RowIterator<'static>,
    cell_it: CellIterator<'static>,
    key_encoder: key::Encoder<'static>,
    key_event: key::Event<'static>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    _master: Box<dyn MasterPty + Send>,
    _child: Box<dyn Child + Send + Sync>,
    frame: Rc<TermFrame>,
    dirty: bool,
    exited: bool,
}

fn hsla(c: RgbColor) -> Hsla {
    gpui::Rgba { r: c.r as f32 / 255., g: c.g as f32 / 255., b: c.b as f32 / 255., a: 1.0 }.into()
}

impl TerminalSession {
    /// Spawn `program args...` in a new PTY. Returns the session and a channel of PTY output
    /// (an empty chunk means the child exited).
    pub fn spawn(
        program: &str,
        args: &[&str],
        cols: u16,
        rows: u16,
        cell_w: f32,
        cell_h: f32,
    ) -> Result<(Self, async_channel::Receiver<Vec<u8>>)> {
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: (cols as f32 * cell_w) as u16,
                pixel_height: (rows as f32 * cell_h) as u16,
            })
            .context("openpty")?;

        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "battleground");
        let child = pair.slave.spawn_command(cmd).context("spawn shell")?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().context("pty reader")?;
        let writer: Arc<Mutex<Box<dyn Write + Send>>> =
            Arc::new(Mutex::new(pair.master.take_writer().context("pty writer")?));

        let (tx, rx) = async_channel::unbounded::<Vec<u8>>();
        std::thread::Builder::new()
            .name("pty-reader".into())
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            let _ = tx.send_blocking(Vec::new());
                            break;
                        }
                        Ok(n) => {
                            if tx.send_blocking(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })?;

        let mut term = Terminal::new(TerminalOptions { cols, rows, max_scrollback: 10_000 })?;
        term.resize(cols, rows, cell_w as u32, cell_h as u32)?;
        {
            // Replies to VT queries (cursor position, device attributes, ...) go back to the PTY.
            let w = writer.clone();
            term.on_pty_write(move |_t, data| {
                let _ = w.lock().unwrap().write_all(data);
            })?
            .on_device_attributes(|_t| {
                Some(DeviceAttributes {
                    primary: PrimaryDeviceAttributes::new(
                        ConformanceLevel::VT220,
                        &[
                            DeviceAttributeFeature::COLUMNS_132,
                            DeviceAttributeFeature::SELECTIVE_ERASE,
                            DeviceAttributeFeature::ANSI_COLOR,
                        ],
                    ),
                    secondary: SecondaryDeviceAttributes {
                        device_type: DeviceType::VT220,
                        firmware_version: 1,
                        rom_cartridge: 0,
                    },
                    tertiary: Default::default(),
                })
            })?
            .on_xtversion(|_t| Some("battleground"))?;
        }

        let session = Self {
            term,
            render_state: RenderState::new()?,
            row_it: RowIterator::new()?,
            cell_it: CellIterator::new()?,
            key_encoder: key::Encoder::new()?,
            key_event: key::Event::new()?,
            writer,
            _master: pair.master,
            _child: child,
            frame: Rc::new(TermFrame::default()),
            dirty: true,
            exited: false,
        };
        Ok((session, rx))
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
        if !self.exited {
            let _ = self.writer.lock().unwrap().write_all(bytes);
        }
    }

    pub fn scroll(&mut self, lines: isize) {
        self.term.scroll_viewport(ScrollViewport::Delta(lines));
        self.dirty = true;
    }

    /// Encode a gpui keystroke with Ghostty's key encoder and send it to the PTY.
    /// Returns false for keys we leave to the app (e.g. Cmd shortcuts).
    pub fn key_down(&mut self, ks: &Keystroke) -> bool {
        if ks.modifiers.platform {
            return false;
        }
        let Some((key, unshifted)) = map_key(&ks.key) else {
            return false;
        };
        let mut mods = key::Mods::empty();
        if ks.modifiers.shift {
            mods |= key::Mods::SHIFT;
        }
        if ks.modifiers.alt {
            mods |= key::Mods::ALT;
        }
        if ks.modifiers.control {
            mods |= key::Mods::CTRL;
        }
        // gpui reports "\n"/"\t" as key_char for Enter/Tab; let the encoder handle those keys.
        let text = ks
            .key_char
            .as_deref()
            .filter(|t| !t.is_empty() && !t.chars().any(|c| c.is_control()));
        let mut consumed = key::Mods::empty();
        if text.is_some() && ks.modifiers.shift {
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
        if self
            .key_encoder
            .set_options_from_terminal(&self.term)
            .encode_to_vec(&self.key_event, &mut out)
            .is_err()
        {
            return false;
        }
        if out.is_empty()
            && let Some(t) = text
        {
            out.extend_from_slice(t.as_bytes());
        }
        // Typing jumps back to the live screen.
        self.term.scroll_viewport(ScrollViewport::Bottom);
        self.write_pty(&out);
        true
    }

    /// Current frame, rebuilt from libghostty's render state only when output arrived.
    pub fn frame(&mut self) -> Rc<TermFrame> {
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
            exited: self.exited,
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
            while let Some(cell) = cells.next() {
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

                // Background spans, merged across adjacent cells of the same color.
                let bg = bg.map(hsla);
                match (&mut span, bg) {
                    (Some((_, len, c)), Some(b)) if *c == b => *len += 1,
                    (_, b) => {
                        if let Some((s, l, c)) = span.take() {
                            frame.bg_spans.push((row_idx, s, l, c));
                        }
                        span = b.map(|b| (col, 1, b));
                    }
                }

                grapheme.clear();
                if cell.graphemes_len()? > 0 {
                    cell.graphemes_utf8(&mut grapheme)?;
                }
                if grapheme.is_empty() {
                    grapheme.push(' ');
                }
                let color = hsla(fg);
                match line.runs.last_mut() {
                    Some((len, c, b)) if *c == color && *b == bold => *len += grapheme.len(),
                    _ => line.runs.push((grapheme.len(), color, bold)),
                }
                line.text.push_str(&grapheme);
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

/// Paint a terminal frame into `bounds` at the given zoom.
pub fn paint_frame(
    frame: &TermFrame,
    bounds: Bounds<Pixels>,
    zoom: f32,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    window.paint_quad(fill(bounds, frame.background));

    let font_size = px(BASE_FONT_SIZE * zoom);
    let base = term_font();
    let font_id = window.text_system().resolve_font(&base);
    let cell_w = window
        .text_system()
        .advance(font_id, font_size, 'M')
        .map(|s| s.width)
        .unwrap_or(font_size * 0.6);
    let line_h = font_size * LINE_HEIGHT_FACTOR;
    let origin = bounds.origin + point(px(PADDING * zoom), px(PADDING * zoom));

    for &(row, col, len, color) in &frame.bg_spans {
        window.paint_quad(fill(
            Bounds::new(
                origin + point(cell_w * col as f32, line_h * row as f32),
                size(cell_w * len as f32, line_h),
            ),
            color,
        ));
    }

    // Below ~4px text is unreadable; skip shaping and just show the background.
    let draw_text = font_size > px(4.0);
    if draw_text {
        let bold = base.clone().bold();
        for (i, line) in frame.lines.iter().enumerate() {
            if line.text.trim_end().is_empty() {
                continue;
            }
            let runs: Vec<TextRun> = line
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
            let shaped =
                window.text_system().shape_line(line.text.clone().into(), font_size, &runs, Some(cell_w));
            let _ = shaped.paint(
                origin + point(px(0.), line_h * i as f32),
                line_h,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }
    }

    if let Some((cx_, cy)) = frame.cursor {
        let r = Bounds::new(
            origin + point(cell_w * cx_ as f32, line_h * cy as f32),
            size(cell_w, line_h),
        );
        if focused {
            window.paint_quad(fill(r, frame.cursor_color.opacity(0.6)));
        } else {
            window.paint_quad(gpui::outline(r, frame.cursor_color, gpui::BorderStyle::Solid));
        }
    }

    if frame.exited {
        let text = "[process exited]";
        let run = TextRun {
            len: text.len(),
            font: base,
            color: rgb(0xf38ba8).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window.text_system().shape_line(text.into(), font_size, &[run], None);
        let y = line_h * frame.lines.len().saturating_sub(1) as f32;
        let _ = shaped.paint(origin + point(px(0.), y), line_h, TextAlign::Left, None, window, cx);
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
        s if s.len() == 1 => {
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

    fn screen_text(s: &mut TerminalSession) -> String {
        s.dirty = true;
        s.frame().lines.iter().map(|l| l.text.trim_end().to_string()).collect::<Vec<_>>().join("\n")
    }

    /// Pump PTY output into the terminal until `pred` holds on the screen text.
    fn pump_until(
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

    #[test]
    fn zsh_round_trip_through_libghostty() {
        // Override the prompt so the test does not depend on the user's zsh config.
        let (mut s, rx) = TerminalSession::spawn("/bin/zsh", &["-l"], 80, 24, 8., 17.).unwrap();
        s.write_pty(b"PS1='READY> '; unsetopt zle\r");
        pump_until(&mut s, &rx, |t| t.contains("READY> "));

        // Type through the gpui -> Ghostty key encoder path.
        for c in "echo $((6*7))".chars() {
            let k = match c {
                ' ' => keystroke("space", Some(" ")),
                '$' => Keystroke { modifiers: gpui::Modifiers::shift(), ..keystroke("4", Some("$")) },
                '(' => Keystroke { modifiers: gpui::Modifiers::shift(), ..keystroke("9", Some("(")) },
                ')' => Keystroke { modifiers: gpui::Modifiers::shift(), ..keystroke("0", Some(")")) },
                '*' => Keystroke { modifiers: gpui::Modifiers::shift(), ..keystroke("8", Some("*")) },
                c => keystroke(&c.to_string(), Some(&c.to_string())),
            };
            assert!(s.key_down(&k), "key {c:?} not handled");
        }
        assert!(s.key_down(&keystroke("enter", Some("\n"))));

        let text = pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "42"));
        assert!(text.lines().any(|l| l.trim() == "42"), "screen was:\n{text}");

        // Colors come through the render state: print red text and check a red run exists.
        s.write_pty(b"printf '\\033[31mRED\\033[0m\\n'\r");
        pump_until(&mut s, &rx, |t| t.lines().any(|l| l.trim() == "RED"));
        let frame = s.frame();
        let red_line = frame.lines.iter().find(|l| l.text.trim() == "RED").expect("RED line");
        let (_, color, _) = red_line.runs[0];
        let rgba = gpui::Rgba::from(color);
        assert!(rgba.r > 0.5 && rgba.g < 0.5, "expected red, got {rgba:?}");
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
        let (mut s, _rx) = TerminalSession::spawn("/bin/sh", &[], cols, rows, 8., 17.).unwrap();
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

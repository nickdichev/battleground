//! One terminal: a PTY (or canned bytes), libghostty-vt, and the screen as Rune `GridRow`s.
//!
//! Rows are kept by content hash, so a row that only moved (output scrolling) hands Rune the same
//! `Rc<GridRow>` it shaped last frame; Rune then reuses that row's layout.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};

use libghostty_vt::{
    Terminal, TerminalOptions,
    kitty::graphics::{self, ImageFormat, PlacementIterator},
    render::{CellIterator, RenderState, RowIterator},
    screen::CellWide,
    style::RgbColor,
};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rune::{Color, GridRow, Pixels, Span};

use crate::{CELL_H, CELL_W, COLS, ROWS};

/// Set by a reader thread when it wakes the UI, cleared by `poll`: one wake per frame at most.
pub static WAKE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Programs are told cells are twice their size in points, as in the gpui app.
const PIXEL_DENSITY: f32 = 2.0;

pub struct Image {
    pub pixels: Pixels,
    pub col: i32,
    pub row: i32,
    pub offset: (u32, u32),
    pub size: (u32, u32),
    pub cell_px: (f32, f32),
}

struct Pty {
    _writer: Rc<RefCell<Box<dyn Write + Send>>>,
    _master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    reader: Option<Box<dyn Read + Send>>,
}

/// One row's content, before it becomes a `GridRow`.
#[derive(Hash, PartialEq, Eq)]
struct RowData {
    text: String,
    /// (start byte, end byte, rgb, attrs: 1 bold, 2 italic, 4 underline)
    spans: Vec<(u32, u32, u32, u8)>,
    /// (start col, end col, rgb)
    fills: Vec<(u16, u16, u32)>,
    /// (col, text, rgb) wide cells pinned to their column
    wide: Vec<(u16, String, u32)>,
}

pub struct Term {
    term: Terminal<'static, 'static>,
    render_state: RenderState<'static>,
    row_it: RowIterator<'static>,
    cell_it: CellIterator<'static>,
    pty: Option<Pty>,
    rx: Option<Receiver<Vec<u8>>>,
    tx: Option<Sender<Vec<u8>>>,
    dirty: bool,
    /// Rows by content hash, from the last refresh.
    cache: HashMap<u64, Rc<GridRow>>,
    data: Vec<RowData>,
    pub rows: Vec<Rc<GridRow>>,
    pub cursor: Option<(u16, u16)>,
    pub fg: Color,
    pub bg: Color,
    pub images: Vec<Image>,
    image_gen: HashMap<u32, (u64, Pixels)>,
}

fn rgb(c: RgbColor) -> u32 {
    (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32
}

fn color(c: u32) -> Color {
    Color::srgb(c)
}

impl Term {
    fn new_term() -> Terminal<'static, 'static> {
        let mut term = Terminal::new(TerminalOptions { cols: COLS, rows: ROWS, max_scrollback: 10_000 }).expect("terminal");
        let (pw, ph) = ((CELL_W * PIXEL_DENSITY) as u32, (CELL_H * PIXEL_DENSITY) as u32);
        term.resize(COLS, ROWS, pw, ph).expect("resize");
        let _ = term.set_kitty_image_storage_limit(64 * 1024 * 1024);
        term
    }

    fn with(term: Terminal<'static, 'static>, pty: Option<Pty>) -> Term {
        Term {
            term,
            render_state: RenderState::new().expect("render state"),
            row_it: RowIterator::new().expect("rows"),
            cell_it: CellIterator::new().expect("cells"),
            pty,
            rx: None,
            tx: None,
            dirty: true,
            cache: HashMap::new(),
            data: Vec::new(),
            rows: Vec::new(),
            cursor: None,
            fg: Color::WHITE,
            bg: Color::BLACK,
            images: Vec::new(),
            image_gen: HashMap::new(),
        }
    }

    pub fn spawn(program: &str, args: &[&str]) -> Term {
        let pair = native_pty_system()
            .openpty(PtySize { rows: ROWS, cols: COLS, pixel_width: 0, pixel_height: 0 })
            .expect("openpty");
        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for k in ["TMUX", "TERM_PROGRAM", "HERDR_ENV", "KITTY_WINDOW_ID", "GHOSTTY_RESOURCES_DIR"] {
            cmd.env_remove(k);
        }
        let child = pair.slave.spawn_command(cmd).expect("spawn");
        drop(pair.slave);
        let reader = pair.master.try_clone_reader().expect("reader");
        let writer = Rc::new(RefCell::new(pair.master.take_writer().expect("writer")));
        let mut term = Self::new_term();
        let w = writer.clone();
        // Answer VT queries (DA, cursor reports) like the gpui app does.
        term.on_pty_write(move |_t, data| {
            let _ = w.borrow_mut().write_all(data);
        })
        .expect("pty write hook");
        let (tx, rx) = channel();
        let mut t = Self::with(term, Some(Pty { _writer: writer, _master: pair.master, child, reader: Some(reader) }));
        t.rx = Some(rx);
        t.tx = Some(tx);
        t
    }

    /// Deterministic content for headless snapshots: colored lines like the stress script, a
    /// wide-character line, box drawing, and (for terminal 0) a Kitty image.
    pub fn canned(k: usize) -> Term {
        let mut t = Self::with(Self::new_term(), None);
        let mut out = String::new();
        out.push_str("\x1b[1;32mnick@m4\x1b[0m:\x1b[1;34m~/battleground\x1b[0m$ ls --color\r\n");
        out.push_str("\x1b[34mcrates\x1b[0m  \x1b[34mdocs\x1b[0m  \x1b[34mspikes\x1b[0m  Cargo.toml  devenv.nix  \x1b[7m inverse \x1b[0m \x1b[4munderline\x1b[0m \x1b[3mitalic\x1b[0m\r\n");
        out.push_str("wide: 日本語のテキスト | emoji: 🚀✨ | box: ┌─┬─┐ │ │ └─┴─┘\r\n");
        for i in 0..20 {
            let n = i + k * 1000;
            out.push_str(&format!(
                "\x1b[3{}m{:06} \x1b[1mbusy agent output\x1b[0m \x1b[4{}m  \x1b[0m 12:00:{:02}\r\n",
                n % 7 + 1,
                n,
                n % 7 + 1,
                i
            ));
        }
        out.push_str("\x1b[1;32mnick@m4\x1b[0m:\x1b[1;34m~\x1b[0m$ ");
        t.term.vt_write(out.as_bytes());
        if k == 0 {
            t.demo_image();
        }
        t
    }

    /// Transmit and place one 192×96 RGBA gradient at row 4, column 50 (Kitty `a=T,f=32`).
    pub fn demo_image(&mut self) {
        let (w, h) = (192u32, 96u32);
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = (x * 255 / w) as u8;
                let g = (y * 255 / h) as u8;
                let b = if ((x / 16) + (y / 16)) % 2 == 0 { 220 } else { 90 };
                px.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let b64 = base64(&px);
        let mut seq = String::from("\x1b7\x1b[5;51H");
        let chunks: Vec<&str> = b64.as_bytes().chunks(4096).map(|c| std::str::from_utf8(c).unwrap()).collect();
        for (i, c) in chunks.iter().enumerate() {
            let more = if i + 1 < chunks.len() { 1 } else { 0 };
            if i == 0 {
                seq.push_str(&format!("\x1b_Ga=T,f=32,s={w},v={h},i=7,C=1,q=2,m={more};{c}\x1b\\"));
            } else {
                seq.push_str(&format!("\x1b_Gm={more};{c}\x1b\\"));
            }
        }
        seq.push_str("\x1b8");
        self.term.vt_write(seq.as_bytes());
        self.dirty = true;
    }

    /// Starts the PTY reader thread; it wakes the UI with `waker` after each chunk.
    pub fn start_reader(&mut self, waker: rune::Waker) {
        let (Some(pty), Some(tx)) = (self.pty.as_mut(), self.tx.take()) else { return };
        let Some(mut reader) = pty.reader.take() else { return };
        std::thread::Builder::new()
            .name("pty-reader".into())
            .spawn(move || {
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                            if !WAKE_PENDING.swap(true, std::sync::atomic::Ordering::AcqRel) {
                                waker();
                            }
                        }
                    }
                }
            })
            .expect("reader thread");
    }

    /// Feeds whatever output arrived. True when there was any.
    pub fn drain(&mut self) -> bool {
        let Some(rx) = &self.rx else { return false };
        // Take what is queued now, then parse (as the gpui app batches). Parsing inside the
        // receive loop never ends while 24 producers keep the channel full.
        let mut chunk = Vec::new();
        while let Ok(bytes) = rx.try_recv() {
            chunk.extend_from_slice(&bytes);
        }
        let any = !chunk.is_empty();
        if any {
            self.term.vt_write(&chunk);
        }
        self.dirty |= any;
        any
    }

    pub fn kill(&mut self) {
        if let Some(p) = self.pty.as_mut() {
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
    }

    /// Rebuilds `rows` (reusing unchanged ones) when output arrived.
    pub fn refresh(&mut self) {
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if let Err(e) = self.snapshot() {
            eprintln!("snapshot: {e}");
            return;
        }
        let style = crate::style();
        let mut next = HashMap::with_capacity(self.data.len());
        self.rows.clear();
        for d in &self.data {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            d.hash(&mut h);
            let key = h.finish();
            let row = match self.cache.remove(&key).or_else(|| next.get(&key).cloned()) {
                Some(r) => r,
                None => Rc::new(build_row(d, style, 1.0)),
            };
            next.insert(key, row.clone());
            self.rows.push(row);
        }
        self.cache = next;
        self.refresh_images();
    }

    /// Rows shaped at `zoom` (the "re-shape every zoom level" mode). Not cached: as in the gpui
    /// app, a changing font size defeats any line cache.
    pub fn rows_at(&self, zoom: f32) -> Vec<Rc<GridRow>> {
        let s = crate::style();
        let style = rune::TextStyle { size: s.size * zoom, line_height: s.line_height * zoom, ..s };
        self.data.iter().map(|d| Rc::new(build_row(d, style, zoom))).collect()
    }

    fn snapshot(&mut self) -> Result<(), libghostty_vt::Error> {
        let snapshot = self.render_state.update(&self.term)?;
        let colors = snapshot.colors()?;
        let default_fg = rgb(colors.foreground);
        let default_bg = rgb(colors.background);
        self.fg = color(default_fg);
        self.bg = color(default_bg);
        self.cursor = None;
        if snapshot.cursor_visible()?
            && let Some(c) = snapshot.cursor_viewport()?
        {
            self.cursor = Some((c.x, c.y));
        }
        self.data.clear();
        let mut rows = self.row_it.update(&snapshot)?;
        let mut g = String::new();
        while let Some(row) = rows.next() {
            let mut d = RowData { text: String::with_capacity(COLS as usize), spans: Vec::new(), fills: Vec::new(), wide: Vec::new() };
            let mut cells = self.cell_it.update(row)?;
            let mut col: u16 = 0;
            while let Some(cell) = cells.next() {
                let wide = cell.raw_cell().and_then(|c| c.wide()).unwrap_or(CellWide::Narrow);
                let mut fg = cell.fg_color()?.map(rgb).unwrap_or(default_fg);
                let mut bg = cell.bg_color()?.map(rgb);
                let mut bold = 0u8;
                if cell.has_styling()? {
                    let st = cell.style()?;
                    if st.inverse {
                        let old = fg;
                        fg = bg.unwrap_or(default_bg);
                        bg = Some(old);
                    }
                    bold = st.bold as u8
                        | (st.italic as u8) << 1
                        | ((st.underline != libghostty_vt::style::Underline::None) as u8) << 2;
                }
                if cell.is_selected()? {
                    bg = Some(0x3d5a99);
                }
                if let Some(b) = bg {
                    match d.fills.last_mut() {
                        Some((_, end, c)) if *end == col && *c == b => *end += 1,
                        _ => d.fills.push((col, col + 1, b)),
                    }
                }
                if matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead) {
                    // Covered by the wide glyph before it; the line keeps a space here.
                    d.text.push(' ');
                    col += 1;
                    continue;
                }
                g.clear();
                if cell.graphemes_len()? > 0 {
                    cell.graphemes_utf8(&mut g)?;
                }
                if wide == CellWide::Wide || g.chars().count() > 1 {
                    // Pinned to its column so it can't push the columns after it.
                    d.wide.push((col, g.clone(), fg));
                    d.text.push(' ');
                } else {
                    let start = d.text.len() as u32;
                    if g.is_empty() {
                        d.text.push(' ');
                    } else {
                        d.text.push_str(&g);
                    }
                    let end = d.text.len() as u32;
                    if fg != default_fg || bold != 0 {
                        match d.spans.last_mut() {
                            Some((_, e, c, b)) if *e == start && *c == fg && *b == bold => *e = end,
                            _ => d.spans.push((start, end, fg, bold)),
                        }
                    }
                }
                col += 1;
            }
            self.data.push(d);
        }
        Ok(())
    }

    fn refresh_images(&mut self) {
        self.images.clear();
        let Ok(storage) = self.term.kitty_graphics() else { return };
        let Ok(mut it) = PlacementIterator::new() else { return };
        let Ok(mut iter) = it.update(&storage) else { return };
        let cell_px = ((CELL_W * PIXEL_DENSITY).floor(), (CELL_H * PIXEL_DENSITY).floor());
        while let Some(p) = iter.next() {
            if p.is_virtual().unwrap_or(true) {
                continue;
            }
            let Ok(id) = p.image_id() else { continue };
            let Some(image) = storage.image(id) else { continue };
            let Ok(info) = p.placement_render_info(&image, &self.term) else { continue };
            if !info.viewport_visible {
                continue;
            }
            let generation = image.generation().unwrap_or(0);
            let pixels = match self.image_gen.get(&id) {
                Some((g, px)) if *g == generation => px.clone(),
                _ => {
                    let Some(px) = to_pixels(&image) else { continue };
                    self.image_gen.insert(id, (generation, px.clone()));
                    px
                }
            };
            self.images.push(Image {
                pixels,
                col: info.viewport_col,
                row: info.viewport_row,
                offset: (p.x_offset().unwrap_or(0), p.y_offset().unwrap_or(0)),
                size: (info.pixel_width, info.pixel_height),
                cell_px,
            });
        }
    }
}

fn build_row(d: &RowData, style: rune::TextStyle, zoom: f32) -> GridRow {
    let _ = zoom;
    let spans = d
        .spans
        .iter()
        .map(|&(s, e, c, b)| {
            let mut sp = Span::new(s as usize, e as usize).color(color(c));
            if b & 1 != 0 {
                sp = sp.bold();
            }
            if b & 2 != 0 {
                sp = sp.italic();
            }
            if b & 4 != 0 {
                sp = sp.underline(color(c));
            }
            sp
        })
        .collect();
    let mut row = GridRow::new(d.text.as_str(), spans, style);
    for &(s, e, c) in &d.fills {
        row = row.fill(s, e, color(c));
    }
    for (c, t, fg) in &d.wide {
        row = row.cell(*c, 2, t.as_str(), style, color(*fg));
    }
    row
}

fn to_pixels(image: &graphics::Image<'_>) -> Option<Pixels> {
    let (w, h) = (image.width().ok()?, image.height().ok()?);
    let data = image.data().ok()?;
    let bpp = match image.format().ok()? {
        ImageFormat::Rgba => 4,
        ImageFormat::Rgb => 3,
        _ => return None,
    };
    if data.len() < (w * h) as usize * bpp {
        return None;
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in data[..(w * h) as usize * bpp].chunks_exact(bpp) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], if bpp == 4 { px[3] } else { 255 }]);
    }
    Some(Pixels::from_rgba(w, h, rgba))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

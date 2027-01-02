//! Frame goldens (plan item 5.4, `docs/testing.md`): bytes go into an offline
//! terminal, [`dump`] prints the frame `build_frame` made as plain text, and
//! `insta` compares it with the `.snap` file of the same name in
//! `snapshots/`. This tests this app's layer (from `feed` to `frame()`), not
//! Ghostty's parser.
//!
//! A changed frame fails the test and `insta` writes a `.snap.new` beside
//! the old one; read it, and if the change is meant, accept it (`cargo insta
//! review`, or `INSTA_UPDATE=always cargo test -p battleground golden`) and
//! say in the pull request why it changed. Never update a golden to get past
//! a failure.
//!
//! Colors are named after the scheme's tokens (`fg`, `bg`, `red`, `br.red`,
//! `sel.bg`, `cursor`, ...), and the scheme is pinned to the built-in
//! default for the test's thread, so the owner's config and the test that
//! switches schemes don't change the output. Other colors print as `#rrggbb`.
//! The scrollback limit a terminal reads from the owner's config does not
//! affect them either while it is at least seven lines: `recording_shell`
//! keeps seven in scrollback (`scrollback` keeps five), no golden more.
//!
//! The recordings in `recordings/` are raw output from a clean `bash`
//! (`--norc --noprofile`, prompt `$ `, `env -i`, `HOME=/nonexistent`) in a
//! throwaway directory, recorded with macOS `script -q out.bytes /bin/sh -c
//! 'stty cols C rows R; exec env -i ... /bin/bash --norc --noprofile -i'`
//! with the keys piped in.

use std::fmt::Write as _;

use gpui::{Hsla, Rgba};

use super::{Attrs, FrameLine, Run, Segment, TermFrame, TerminalSession, Underline};
use crate::kitty::Placed;

/// Cell size the goldens use (world units); programs are told 16x34 pixels.
const CELL: (f32, f32) = (8., 17.);

/// An offline terminal that sees the default scheme.
fn session(cols: u16, rows: u16) -> TerminalSession {
    crate::theme::pin_default_for_test();
    TerminalSession::offline(cols, rows, CELL.0, CELL.1).unwrap()
}

/// `snapshots/<name>.snap`, without the module path in its name.
macro_rules! golden {
    ($name:expr, $value:expr) => {
        insta::with_settings!({ prepend_module_to_snapshot => false, omit_expression => true }, {
            insta::assert_snapshot!($name, $value);
        })
    };
}

/// The frame as text: a header (background, cell size, exited), the cursor,
/// then each row as `row N |text|` with its segments and background spans
/// under it, then the images.
///
/// A segment prints as `seg FIRST..END:` and its runs, each the run's text,
/// its color and its attributes. A run of only blanks prints as `[N blank]`.
/// A row with nothing under it is one segment of blanks across the row in
/// `fg` with no attributes and no background: an empty row.
///
/// Every struct is destructured without `..`: a field added to the frame
/// does not compile here until `dump` prints it.
pub(super) fn dump(frame: &TermFrame) -> String {
    let TermFrame { background, lines, bg_spans, cursor, cursor_style, cursor_color, exited, images, cell_px, stale_images } = frame;
    let width = lines.iter().flat_map(|l| l.segments.iter().map(|s| s.end_col)).max().unwrap_or(0);
    let digits = lines.len().saturating_sub(1).to_string().len();
    let mut out = String::new();
    let _ = writeln!(out, "grid {width}x{}, background {}, cell {}x{} px, exited {}", lines.len(), color(*background), cell_px.0, cell_px.1, yes(*exited));
    let style = format!("{cursor_style:?}").to_lowercase();
    match cursor {
        Some((col, row)) => _ = writeln!(out, "cursor at {col},{row}: {style}, {}", color(*cursor_color)),
        None => _ = writeln!(out, "cursor hidden ({style}, {})", color(*cursor_color)),
    }
    for (i, line) in lines.iter().enumerate() {
        let FrameLine { segments } = line;
        let spans: Vec<_> = bg_spans.iter().filter(|s| s.0 as usize == i).collect();
        let _ = writeln!(out, "row {i:>digits$} |{}|", row_text(line, width));
        let empty = spans.is_empty() && is_empty_row(segments, width);
        if !empty {
            for seg in segments {
                let _ = writeln!(out, "  {}", segment(seg));
            }
        }
        for &&(_, col, len, c) in &spans {
            let _ = writeln!(out, "  bg {col}..{}: {}", col + len, color(c));
        }
    }
    for &(row, col, len, c) in bg_spans.iter().filter(|s| s.0 as usize >= lines.len()) {
        let _ = writeln!(out, "bg on a row past the grid: row {row} {col}..{}: {}", col + len, color(c));
    }
    if images.is_empty() {
        out.push_str("images: none\n");
    }
    for p in images {
        let _ = writeln!(out, "{}", image(p));
    }
    let _ = writeln!(out, "images to free: {}", stale_images.borrow().len());
    out
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// The row's text with its columns kept: gaps between segments are blanks,
/// and the row is padded to the grid's width.
fn row_text(line: &FrameLine, width: u16) -> String {
    let mut s = String::new();
    let mut col = 0;
    for seg in &line.segments {
        while col < seg.col {
            s.push(' ');
            col += 1;
        }
        s.push_str(&seg.text);
        col = col.max(seg.end_col);
    }
    while col < width {
        s.push(' ');
        col += 1;
    }
    s
}

fn is_empty_row(segments: &[Segment], width: u16) -> bool {
    let [seg] = segments else { return false };
    let Segment { col, end_col, text, runs } = seg;
    let [Run { len: _, color: c, attrs }] = runs.as_slice() else { return false };
    let Attrs { bold, italic, faint, underline, strikethrough, invisible } = *attrs;
    let plain = !bold && !italic && !faint && underline == Underline::None && !strikethrough && !invisible;
    *col == 0 && *end_col == width && plain && color(*c) == "fg" && text.chars().all(|ch| ch == ' ')
}

fn segment(seg: &Segment) -> String {
    let Segment { col, end_col, text, runs } = seg;
    let mut out = format!("seg {col}..{end_col}:");
    let mut at = 0;
    for (i, run) in runs.iter().enumerate() {
        let &Run { len, color: c, attrs } = run;
        let part = text.get(at..at + len).unwrap_or("<run past the text>");
        at += len;
        let shown = if !part.is_empty() && part.chars().all(|ch| ch == ' ') { format!("[{} blank]", part.len()) } else { format!("{part:?}") };
        let _ = write!(out, "{} {shown} {}{}", if i == 0 { "" } else { "," }, color(c), attributes(attrs));
    }
    if at != text.len() {
        let _ = write!(out, " <{} bytes of text in no run>", text.len() - at);
    }
    out
}

/// A run's attributes, each a word after its color: ` bold italic faint
/// underline strike invisible`, the underline named by its style when it
/// is not single (`double-underline`, `curly-underline`, ...).
fn attributes(attrs: Attrs) -> String {
    let Attrs { bold, italic, faint, underline, strikethrough, invisible } = attrs;
    let underline = match underline {
        Underline::None => None,
        Underline::Single => Some("underline"),
        Underline::Double => Some("double-underline"),
        Underline::Curly => Some("curly-underline"),
        Underline::Dotted => Some("dotted-underline"),
        Underline::Dashed => Some("dashed-underline"),
    };
    let words = [bold.then_some("bold"), italic.then_some("italic"), faint.then_some("faint"), underline, strikethrough.then_some("strike"), invisible.then_some("invisible")];
    words.into_iter().flatten().map(|w| format!(" {w}")).collect()
}

fn image(p: &Placed) -> String {
    let Placed { image, col, row, offset, pixels, below_text } = p;
    let size = image.size(0);
    let rgba: Vec<String> = image.as_bytes(0).unwrap_or_default().as_chunks::<4>().0.iter().take(4).map(|[b, g, r, a]| format!("#{r:02x}{g:02x}{b:02x}{a:02x}")).collect();
    let more = if (size.width.0 * size.height.0) as usize > rgba.len() { " ..." } else { "" };
    format!(
        "image {}x{} px at col {col} row {row} + {},{} px, drawn {}x{} px, {} text: {}{more}",
        size.width.0,
        size.height.0,
        offset.0,
        offset.1,
        pixels.0,
        pixels.1,
        if *below_text { "below" } else { "above" },
        rgba.join(" ")
    )
}

/// A color by the scheme token it is, else `#rrggbb` (and alpha if not opaque).
fn color(c: Hsla) -> String {
    const ANSI: [&str; 16] =
        ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "br.black", "br.red", "br.green", "br.yellow", "br.blue", "br.magenta", "br.cyan", "br.white"];
    let t = crate::theme::t();
    let named = [("fg", t.foreground), ("bg", t.background), ("cursor", t.cursor), ("sel.bg", t.selection_bg), ("sel.fg", t.selection_fg)];
    let token = |v: u32| crate::theme::c(v) == c;
    if let Some((name, _)) = named.iter().find(|(_, v)| token(*v)) {
        return name.to_string();
    }
    if let Some(i) = t.ansi.iter().position(|&v| token(v)) {
        return ANSI[i].to_string();
    }
    let Rgba { r, g, b, a } = Rgba::from(c);
    let byte = |x: f32| (x * 255.).round() as u8;
    let mut s = format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b));
    if a < 1. {
        let _ = write!(s, "{:02x}", byte(a));
    }
    s
}

/// A grid-local point in the middle of a cell.
fn at(col: u16, row: u16) -> (f32, f32) {
    ((col as f32 + 0.5) * CELL.0, (row as f32 + 0.5) * CELL.1)
}

/// The dump's cursor line.
fn cursor_line(s: &mut TerminalSession) -> String {
    dump(&s.frame()).lines().find(|l| l.starts_with("cursor")).unwrap_or("no cursor line").to_string()
}

/// One attribute per row. Bold, faint, italic, each underline style,
/// inverse, invisible and strikethrough reach the frame (item 3.4). Blink,
/// overline and the underline color (`red under`) do not: those rows print
/// as plain text.
#[test]
fn sgr_attributes() {
    let mut s = session(10, 15);
    s.feed(b"\x1b[1mbold\x1b[0m\r\n\x1b[2mfaint\x1b[0m\r\n\x1b[3mitalic\x1b[0m\r\n");
    s.feed(b"\x1b[4munderline\x1b[0m\r\n\x1b[4:2mdouble\x1b[0m\r\n\x1b[4:3mcurly\x1b[0m\r\n\x1b[4:4mdotted\x1b[0m\r\n\x1b[4:5mdashed\x1b[0m\r\n");
    s.feed(b"\x1b[4;58;5;1mred under\x1b[0m\r\n\x1b[5mblink\x1b[0m\r\n\x1b[7minverse\x1b[0m\r\n\x1b[8minvisible\x1b[0m\r\n");
    s.feed(b"\x1b[9mstrike\x1b[0m\r\n\x1b[53moverline\x1b[0m\r\n\x1b[1;2;3;4;9mall\x1b[0m");
    golden!("sgr_attributes", dump(&s.frame()));
}

/// Blanks with an attribute are drawn (an underline or strikethrough shows
/// under them), so a row of them is not an empty row: underlined, struck,
/// dotted-underlined and invisible blanks across whole rows, then an
/// underlined gap between two words.
#[test]
fn attributed_blanks() {
    let mut s = session(6, 6);
    s.feed(b"\x1b[4m      \x1b[0m\x1b[9m      \x1b[0m\x1b[4:4m      \x1b[0m\x1b[8m      \x1b[0m");
    s.feed(b"ab\x1b[4m  \x1b[0mcd\r\n");
    golden!("attributed_blanks", dump(&s.frame()));
}

/// The 16 colors (fg and bg, normal and bright), the 256-color palette
/// (index 1 is the scheme's red; 208 and 22 are Ghostty's), true color,
/// bold red (not brightened), and inverse with and without colors.
#[test]
fn colors() {
    let mut s = session(20, 6);
    s.feed(b"\x1b[31mred\x1b[91m bright\x1b[38;5;1m idx1\x1b[0m\r\n");
    s.feed(b"\x1b[42mgreen bg\x1b[0m \x1b[105mbr.magenta\x1b[0m\r\n");
    s.feed(b"\x1b[38;5;208m208\x1b[48;5;22m on 22\x1b[0m\r\n");
    s.feed(b"\x1b[38;2;1;2;3mrgb\x1b[48;2;250;128;0m on rgb\x1b[0m\r\n");
    s.feed(b"\x1b[1;31mbold red\x1b[0m\r\n");
    s.feed(b"\x1b[7;34;43minv\x1b[0m \x1b[7mdefault inv\x1b[0m");
    golden!("colors", dump(&s.frame()));
}

/// Wide characters end a segment, so each starts where its column is;
/// a combining accent joins its letter; a wide character that doesn't fit
/// at the end of a row leaves a blank there (a spacer) and wraps.
#[test]
fn wide_characters() {
    let mut s = session(10, 4);
    s.feed("日本X\r\ne\u{301}👍a\r\n123456789日".as_bytes());
    golden!("wide_characters", dump(&s.frame()));
}

/// A long line wraps; growing and shrinking the grid reflows it.
#[test]
fn wrap_and_resize() {
    let mut s = session(12, 3);
    s.feed(b"$ abcdefghijklmnopqrst\r\n$ ");
    let mut out = format!("at 12x3:\n{}", dump(&s.frame()));
    s.resize(16, 3);
    let _ = write!(out, "\nresized to 16x3:\n{}", dump(&s.frame()));
    s.resize(10, 4);
    let _ = write!(out, "\nresized to 10x4:\n{}", dump(&s.frame()));
    golden!("wrap_and_resize", out);
}

/// A full-screen program draws on the alternate screen; leaving it brings
/// the shell's screen and cursor back.
#[test]
fn alternate_screen() {
    let mut s = session(12, 3);
    s.feed(b"$ top\r\n");
    s.feed(b"\x1b[?1049h\x1b[H\x1b[2J\x1b[7m TOP       \x1b[0m\x1b[3;2Hfull");
    let mut out = format!("in the alternate screen:\n{}", dump(&s.frame()));
    s.feed(b"\x1b[?1049l");
    let _ = write!(out, "\nback on the main screen:\n{}", dump(&s.frame()));
    golden!("alternate_screen", out);
}

/// Lines that scroll off the top stay in scrollback; scrolling the view
/// shows them, and the cursor is hidden while its row is off screen.
#[test]
fn scrollback() {
    let mut s = session(10, 3);
    s.feed(b"line 1\r\nline 2\r\nline 3\r\nline 4\r\nline 5\r\nline 6\r\nline 7\r\nline 8");
    let mut out = format!("at the bottom:\n{}", dump(&s.frame()));
    s.scroll(-2);
    let _ = write!(out, "\nscrolled up 2:\n{}", dump(&s.frame()));
    s.scroll(-100);
    let _ = write!(out, "\nat the top:\n{}", dump(&s.frame()));
    golden!("scrollback", out);
}

/// A mouse drag from "world" on the first row to the second row, across
/// the wrap: the selected cells get the selection colors.
#[test]
fn selection() {
    let mut s = session(10, 3);
    s.feed(b"hello world wraps");
    let none = gpui::Modifiers::default();
    s.mouse_down(at(6, 0), gpui::MouseButton::Left, &none);
    s.mouse_move(at(2, 1), &none);
    s.mouse_up(at(2, 1), gpui::MouseButton::Left, &none);
    let text = s.selection_text().unwrap_or_default();
    golden!("selection", format!("selection text {text:?}\n{}", dump(&s.frame())));
}

/// Where the cursor is and each shape a program can ask for (DECSCUSR), a
/// cursor color (OSC 12), and a hidden cursor.
#[test]
fn cursor() {
    let mut s = session(10, 3);
    s.feed(b"ab\r\ncd");
    let mut out = format!("after \"ab\\r\\ncd\":\n{}\nshapes:\n", dump(&s.frame()));
    for (name, bytes) in [
        ("CSI 1 SP q (blinking block)", &b"\x1b[1 q"[..]),
        ("CSI 2 SP q (block)", b"\x1b[2 q"),
        ("CSI 3 SP q (blinking underline)", b"\x1b[3 q"),
        ("CSI 4 SP q (underline)", b"\x1b[4 q"),
        ("CSI 5 SP q (blinking bar)", b"\x1b[5 q"),
        ("CSI 6 SP q (bar)", b"\x1b[6 q"),
        ("CSI 0 SP q (default)", b"\x1b[0 q"),
        ("OSC 12 #ff8800 (color)", b"\x1b]12;#ff8800\x1b\\"),
        ("CSI 1;5 H (moved)", b"\x1b[1;5H"),
        ("CSI ? 25 l (hidden)", b"\x1b[?25l"),
    ] {
        s.feed(bytes);
        let _ = writeln!(out, "{name}: {}", cursor_line(&mut s));
    }
    golden!("cursor", out);
}

/// A 2x1 RGBA image (red, green) placed at row 1, col 3 with a pixel offset
/// inside the cell, and placed again at the top left, two cells wide, below
/// the text. Sent again under the same id, the image replaces the old one
/// and its placements go (Kitty's rule); placed anew it shows the new
/// pixels, and the old picture waits to be freed at the next paint.
#[test]
fn kitty_image() {
    let mut s = session(10, 3);
    s.feed(b"text");
    s.feed(b"\x1b[2;4H\x1b_Ga=T,f=32,s=2,v=1,i=7,X=4,Y=2,q=2;/wAA/wD/AP8=\x1b\\");
    s.feed(b"\x1b[1;1H\x1b_Ga=p,i=7,p=2,c=2,r=1,z=-1,q=2\x1b\\");
    let mut out = format!("placed twice:\n{}", dump(&s.frame()));
    // Blue and white, same id, placed at row 2.
    s.feed(b"\x1b[3;1H\x1b_Ga=T,f=32,s=2,v=1,i=7,q=2;AAD///////8=\x1b\\");
    let _ = write!(out, "\nsent again and placed:\n{}", dump(&s.frame()));
    golden!("kitty_image", out);
}

/// A short shell session (`recordings/shell.bytes`, 40x8): colored `ls`, a
/// colored test summary, a `\r` progress line (typed with one blank too few,
/// so a `%` is left over), readline wrapping a long command, then the shell
/// exits. The first commands are in scrollback by then.
#[test]
fn recording_shell() {
    let bytes = include_bytes!("recordings/shell.bytes");
    let mut s = session(40, 8);
    s.feed(bytes);
    s.feed(&[]);
    let end = dump(&s.frame());
    // Fed one byte at a time, the frame is the same.
    let mut t = session(40, 8);
    for b in bytes {
        t.feed(std::slice::from_ref(b));
    }
    t.feed(&[]);
    assert_eq!(dump(&t.frame()), end, "the frame depends on how the bytes were split");
    s.scroll(-100);
    golden!("recording_shell", format!("at the end:\n{end}\nscrolled to the top:\n{}", dump(&s.frame())));
}

/// `less` on a short file (`recordings/less.bytes`, 30x6): it takes the
/// alternate screen, draws man-page bold and underline with its status line
/// in inverse, pages to `(END)`, and quits back to the prompt.
#[test]
fn recording_less() {
    let bytes: &[u8] = include_bytes!("recordings/less.bytes");
    // Up to and including the end of `mark`.
    let through = |mark: &[u8]| bytes.windows(mark.len()).position(|w| w == mark).map(|i| i + mark.len()).expect("the recording has the mark");
    let first = through(b"page.txt\x1b[27m\x1b[K");
    let end = through(b"(END)\x1b[27m\x1b[K");
    let mut s = session(30, 6);
    s.feed(&bytes[..first]);
    let mut out = format!("first page:\n{}", dump(&s.frame()));
    s.feed(&bytes[first..end]);
    let _ = write!(out, "\nat (END):\n{}", dump(&s.frame()));
    s.feed(&bytes[end..]);
    let _ = write!(out, "\nafter q:\n{}", dump(&s.frame()));
    golden!("recording_less", out);
}

//! Pasting what isn't text. An image, or files copied in Finder, are sent
//! beside the terminal on its machine (`terminal.put`) and their paths are
//! pasted, so a program there can open them (Claude Code attaches an image
//! whose path is pasted). Files pasted into a terminal on this computer
//! are already here: only their paths are pasted.
//!
//! The other way: files a terminal's program offers (`bgr offer`, the
//! `bg.offer` label) show as a chip on its header, and a click saves them to
//! Downloads, read through `machine.exec` in pieces and checked.

use std::path::{Path, PathBuf};

use battleground_hcclient::{self as hc, Addr, Client, Machine, PUT_MAX};
use battleground_state::labels::{Offer, OfferedFile};
use gpui::{ClipboardEntry, ClipboardItem, Context, ExternalPaths, ImageFormat, Window};

use super::{CanvasView, panels, writes};
use crate::remote;

/// The most files one paste sends.
const MAX_FILES: usize = 16;

/// One file to send: its name there, and where its bytes are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Upload {
    /// An image from the clipboard.
    Bytes { name: String, data: Vec<u8> },
    /// A file on this computer, read when it is sent.
    File(PathBuf),
}

/// What ⌘V does with the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Pasted {
    Text(String),
    Send(Vec<Upload>),
    Nothing,
}

/// Decide from what the clipboard holds. `local`: the terminal is on this
/// computer. Copied files come first (their names are also there as text),
/// then text, then an image.
pub(super) fn pasted(item: &ClipboardItem, local: bool) -> Pasted {
    let paths: Vec<&PathBuf> = item.entries().iter().filter_map(|e| if let ClipboardEntry::ExternalPaths(p) = e { Some(p.paths()) } else { None }).flatten().collect();
    if !paths.is_empty() {
        return files(&paths, local);
    }
    if let Some(text) = item.text().filter(|t| !t.is_empty()) {
        return Pasted::Text(text);
    }
    let image = item.entries().iter().find_map(|e| if let ClipboardEntry::Image(i) = e { Some(i) } else { None });
    match image {
        Some(i) => Pasted::Send(vec![Upload::Bytes { name: format!("pasted.{}", image_ext(i.format)), data: i.bytes.clone() }]),
        None => Pasted::Nothing,
    }
}

/// Files of this computer, copied or dropped: named for a terminal here,
/// sent to one on another machine.
pub(super) fn files(paths: &[&PathBuf], local: bool) -> Pasted {
    if paths.is_empty() {
        return Pasted::Nothing;
    }
    if local {
        return Pasted::Text(paths.iter().map(|p| shell_quote(&p.to_string_lossy())).collect::<Vec<_>>().join(" "));
    }
    Pasted::Send(paths.iter().map(|p| Upload::File((*p).clone())).collect())
}

fn image_ext(f: ImageFormat) -> &'static str {
    match f {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Webp => "webp",
        ImageFormat::Gif => "gif",
        ImageFormat::Svg => "svg",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Tiff => "tiff",
        ImageFormat::Ico => "ico",
        ImageFormat::Pnm => "pnm",
    }
}

/// A file name safe to send and to type: ASCII letters, digits, `.`, `-`
/// and `_`; anything else becomes `_`. At most 64 characters, the end (the
/// extension) kept. Never empty, never starting with a dot.
pub(super) fn clean_name(name: &str) -> String {
    let mapped: Vec<char> = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let skip = mapped.len().saturating_sub(64);
    let kept: String = mapped.into_iter().skip(skip).collect();
    let kept = kept.trim_start_matches('.');
    if kept.is_empty() { "file".into() } else { kept.into() }
}

/// `path` as one shell word: as it is when plainly safe, else in single quotes.
pub(super) fn shell_quote(path: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+' | ':' | '@' | '%' | ',');
    if !path.is_empty() && path.chars().all(safe) { path.into() } else { format!("'{}'", path.replace('\'', "'\\''")) }
}

/// The paths to type for what landed, or `None` when one of them can't be
/// typed safely. They come from another machine: a control character in
/// one (a newline would run a command) refuses them all.
pub(super) fn paths_to_type(paths: &[String]) -> Option<String> {
    if paths.is_empty() || paths.iter().any(|p| p.is_empty() || p.chars().any(char::is_control)) {
        return None;
    }
    Some(paths.iter().map(|p| shell_quote(p)).collect::<Vec<_>>().join(" "))
}

/// Read one upload: its clean name and bytes, or why not. Nothing is sent
/// unless every file of the paste reads.
fn load(u: Upload) -> Result<(String, Vec<u8>), String> {
    let (name, data) = match u {
        Upload::Bytes { name, data } => (name, data),
        Upload::File(path) => {
            let shown = remote::clean(&path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            let meta = std::fs::metadata(&path).map_err(|e| format!("{shown}: {e}"))?;
            if !meta.is_file() {
                return Err(format!("{shown} is a folder: only files can be pasted"));
            }
            if meta.len() > PUT_MAX as u64 {
                return Err(too_big(&shown, meta.len()));
            }
            (name_of(&path), std::fs::read(&path).map_err(|e| format!("{shown}: {e}"))?)
        }
    };
    if data.len() > PUT_MAX {
        return Err(too_big(&name, data.len() as u64));
    }
    Ok((clean_name(&name), data))
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn too_big(name: &str, bytes: u64) -> String {
    format!("{name} is {:.1} MB: at most {} MB can be pasted", bytes as f64 / (1 << 20) as f64, PUT_MAX >> 20)
}

/// Send every upload beside `addr`, in order: the paths they landed at, or
/// the status line that says what went wrong.
async fn send(client: &Client, addr: &Addr, uploads: Vec<Upload>) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    for u in uploads {
        files.push(load(u)?);
    }
    let mut paths = Vec::new();
    for (name, data) in files {
        match client.put(addr, &name, &data).await {
            Ok(put) => paths.push(put.path),
            Err(e) => return Err(refused(&name, &e, paths.len())),
        }
    }
    Ok(paths)
}

/// Why a file wasn't sent, keeping "nothing was sent" apart from "it may be there".
fn refused(name: &str, e: &hc::Error, sent_before: usize) -> String {
    let before = if sent_before > 0 { format!(" ({sent_before} sent before it)") } else { String::new() };
    if e.may_have_happened() {
        return format!("The line dropped while sending {name}{before}: it may have arrived. Nothing was pasted; paste again to retry");
    }
    let why = match e {
        hc::Error::MachineSilent { machine, .. } => format!("{} is not answering", remote::clean(machine)),
        hc::Error::MachineUnreachable { machine, .. } => format!("{} is unreachable", remote::clean(machine)),
        hc::Error::MachineTooOld { machine, .. } => format!("{}'s herdr-core is too old", remote::clean(machine)),
        hc::Error::NotConnected => "herdr-core isn't connected (reconnecting)".into(),
        hc::Error::NotFound { .. } => "the program has ended".into(),
        e => remote::clean(&e.to_string()),
    };
    format!("{name} not sent{before}: {why}")
}

impl CanvasView {
    /// ⌘V on terminal session `s`, the one keys go to.
    pub(super) fn paste_clipboard(&mut self, s: usize, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else { return };
        let (addr, local) = self.paste_target();
        self.paste(s, pasted(&item, local), addr, cx);
    }

    /// Where a paste goes: the focused terminal, and whether it is on this computer.
    fn paste_target(&self) -> (Option<Addr>, bool) {
        let addr = self.focused_node.and_then(|id| self.node_index(id)).and_then(|i| self.nodes[i].addr.clone());
        let local = addr.as_ref().is_none_or(|a| a.machine == Machine::Local);
        (addr, local)
    }

    fn paste(&mut self, s: usize, what: Pasted, addr: Option<Addr>, cx: &mut Context<Self>) {
        match what {
            Pasted::Text(text) => self.terminals[s].paste(&text),
            Pasted::Send(uploads) => self.paste_files(addr, uploads, cx),
            Pasted::Nothing => {}
        }
    }

    /// Files dropped on the window (from Finder). On a terminal, they are
    /// pasted there as ⌘V pastes copied files, and the terminal takes the
    /// keyboard. Anywhere else nothing happens.
    pub(super) fn on_file_drop(&mut self, dropped: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_help || self.palette.is_some() || self.node_menu.is_some() || self.side_menu.is_some() || self.fleet.settings_open {
            return;
        }
        let at = window.mouse_position();
        if self.over_other_split(at) {
            self.commit_card_edit(cx);
            self.commit_side_rename(cx);
            self.activate_other_split(cx);
        }
        let screen = self.local(at);
        let world = self.camera.screen_to_world(screen);
        let on = if panels::is_over(self, screen) { None } else { self.node_at(world).filter(|&i| self.session_of(i).is_some()) };
        let Some(i) = on else {
            self.status = "Drop files on a terminal to paste them there".into();
            cx.notify();
            return;
        };
        window.focus(&self.focus, cx);
        let id = self.nodes[i].id;
        self.set_focused_node(Some(id));
        self.user_focused = true;
        self.mark_seen(id, cx);
        match self.typing_terminal() {
            Some(s) => {
                let (addr, local) = self.paste_target();
                let paths: Vec<&PathBuf> = dropped.paths().iter().collect();
                self.paste(s, files(&paths, local), addr, cx);
                self.after_input();
            }
            None => self.status = "Open the terminal to drop files on it".into(),
        }
        cx.notify();
    }

    /// Send `uploads` beside the focused terminal, then paste their paths
    /// there, if it still has the keyboard: the paste is the user's, and
    /// is not typed into whatever they moved on to.
    fn paste_files(&mut self, addr: Option<Addr>, uploads: Vec<Upload>, cx: &mut Context<Self>) {
        let (Some(addr), Some(client), Some(node)) = (addr, self.hc.clone(), self.focused_node) else {
            self.status = "Only text can be pasted here".into();
            return;
        };
        if self.records.get(&addr).is_some_and(|t| !t.is_live()) {
            self.status = "The program has ended: nothing sent".into();
            return;
        }
        if uploads.len() > MAX_FILES {
            self.status = format!("{} files copied: at most {MAX_FILES} can be pasted at once", uploads.len());
            return;
        }
        let n = uploads.len();
        let what = if n == 1 { "1 file".to_string() } else { format!("{n} files") };
        let to = self.addr_name(&addr);
        self.status = format!("Sending {what} to {to}…");
        let target = addr.clone();
        self.run(cx, async move { send(&client, &target, uploads).await }, move |v, r, _| {
            let paths = match r {
                Ok(paths) => paths,
                Err(line) => {
                    v.status = line;
                    return;
                }
            };
            let Some(text) = paths_to_type(&paths) else {
                v.status = format!("Sent {what} to {to}, but the path that came back can't be typed safely");
                return;
            };
            let still = v.focused_node == Some(node) && v.node_index(node).is_some_and(|i| v.nodes[i].addr.as_ref() == Some(&addr));
            match v.typing_terminal().filter(|_| still) {
                Some(s) => {
                    v.terminals[s].paste(&text);
                    v.after_input();
                    v.status = format!("Sent {what} to {to} and pasted {}", if n == 1 { "its path" } else { "their paths" });
                }
                None => v.status = format!("Sent {what} to {to}, not pasted (the terminal lost focus): {}", remote::clean(&text)),
            }
        });
    }
}

// ----- fetching offered files -----

/// The most one fetched file may hold, whatever its offer says.
const MAX_FETCH: u64 = 1 << 30;

/// `1.2 MB`, `340 KB`, `12 bytes`.
pub(super) fn size_words(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{:.0} KB", b as f64 / 1024.),
        b => format!("{b} bytes"),
    }
}

/// An offer in a few words, for its chip: `build.tar.gz · 1.2 MB`, `3 files · 4.5 MB`.
pub(super) fn offer_words(o: &Offer) -> String {
    let what = match o.files.as_slice() {
        [one] => {
            let name = clean_name(one.path.rsplit('/').next().unwrap_or(""));
            let n = name.chars().count();
            if n > 28 { format!("…{}", name.chars().skip(n - 27).collect::<String>()) } else { name }
        }
        many => format!("{} files", many.len()),
    };
    format!("{what} · {}", size_words(o.total_bytes()))
}

/// Link `tmp` into `dir` as `name`, or `name-2`, `name-3`… before the
/// extension when that is taken: never over a file that is there.
fn keep_as(tmp: &Path, dir: &Path, name: &str) -> Result<PathBuf, String> {
    let (stem, ext) = match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => name.split_at(i),
        None => (name, ""),
    };
    for n in 1..1000 {
        let dest = dir.join(if n == 1 { name.to_string() } else { format!("{stem}-{n}{ext}") });
        match std::fs::hard_link(tmp, &dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("{name} not saved: {e}")),
        }
    }
    Err(format!("{name} not saved: too many files by that name"))
}

/// Fetch one offered file from `machine` into `dir`: where it was saved,
/// or the status line that says why not. It is read in pieces into a
/// hidden file there and checked against the machine's own checksum before
/// it gets its name, so a half-fetched or changed file is never kept.
async fn fetch(client: &Client, machine: &Machine, file: &OfferedFile, dir: &Path) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let name = clean_name(file.path.rsplit('/').next().unwrap_or(""));
    let not = |why: String| format!("{name} not fetched: {why}");
    let why = |e: &hc::Error| match e {
        hc::Error::NotFound { message, .. } => remote::clean(message),
        hc::Error::MachineSilent { machine, .. } => format!("{} is not answering", remote::clean(machine)),
        hc::Error::MachineUnreachable { machine, .. } | hc::Error::LineLost { machine, .. } => format!("the line to {} dropped", remote::clean(machine)),
        e => remote::clean(&e.to_string()),
    };
    std::fs::create_dir_all(dir).map_err(|e| not(e.to_string()))?;
    let tmp = dir.join(format!(".{name}.{}.part", std::process::id()));
    let got = async {
        let mut out = std::fs::File::create(&tmp).map_err(|e| not(e.to_string()))?;
        let mut sum = hc::Cksum::default();
        let mut total = 0u64;
        for n in 0.. {
            let piece = client.file_piece(machine, &file.path, n).await.map_err(|e| not(why(&e)))?;
            total = total.saturating_add(piece.len() as u64);
            if total > MAX_FETCH {
                return Err(not(format!("it is over {}", size_words(MAX_FETCH))));
            }
            out.write_all(&piece).map_err(|e| not(e.to_string()))?;
            sum.update(&piece);
            if piece.len() < hc::PIECE {
                break;
            }
        }
        out.flush().map_err(|e| not(e.to_string()))?;
        let there = client.file_cksum(machine, &file.path).await.map_err(|e| not(why(&e)))?;
        if there != sum.finish() {
            return Err(not("it changed while it was being fetched; try again".into()));
        }
        keep_as(&tmp, dir, &name)
    }
    .await;
    let _ = std::fs::remove_file(&tmp);
    got
}

impl CanvasView {
    /// The files terminal `a`'s program offers now (`bgr offer`): only
    /// while that program is the one running.
    pub(super) fn file_offer(&self, a: &Addr) -> Option<Offer> {
        let t = self.records.get(a).filter(|t| t.is_live())?;
        Offer::current(&t.labels, t.pid)
    }

    /// A click on an offer's chip: save its files to Downloads, then take
    /// the offer off the terminal.
    pub(super) fn fetch_offer(&mut self, a: &Addr, cx: &mut Context<Self>) {
        let (Some(offer), Some(client)) = (self.file_offer(a), self.hc.clone()) else { return };
        if !self.fetching.insert(a.clone()) {
            return;
        }
        let words = offer_words(&offer);
        self.status = format!("Fetching {words} from {}…", self.addr_name(a));
        let (addr, dir, machine) = (a.clone(), self.downloads.clone(), a.machine.clone());
        self.run(
            cx,
            async move {
                let mut saved = Vec::new();
                for f in &offer.files {
                    match fetch(&client, &machine, f, &dir).await {
                        Ok(p) => saved.push(p),
                        Err(line) => return Err(if saved.is_empty() { line } else { format!("{line} ({} saved before it)", saved.len()) }),
                    }
                }
                Ok(saved)
            },
            move |v, r: Result<Vec<PathBuf>, String>, cx| {
                v.fetching.remove(&addr);
                match r {
                    Ok(saved) => {
                        let names: Vec<String> = saved.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                        v.status = format!("Saved {} to {}", names.join(", "), v.downloads.display());
                        v.clear_offer(&addr, cx);
                    }
                    Err(line) => v.status = line,
                }
            },
        );
    }

    /// Take the offer off `a` (fetched, or its × pressed).
    pub(super) fn clear_offer(&mut self, a: &Addr, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        let a = a.clone();
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "a cleared offer", &lanes, async move { s.offer(&a, None).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("offer not cleared: {}", remote::clean(&e.to_string()));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui::{ClipboardString, Image};

    use super::*;

    fn item(entries: Vec<ClipboardEntry>) -> ClipboardItem {
        ClipboardItem { entries }
    }

    fn files(paths: &[&str]) -> ClipboardEntry {
        ClipboardEntry::ExternalPaths(ExternalPaths(paths.iter().map(PathBuf::from).collect()))
    }

    fn text(t: &str) -> ClipboardEntry {
        ClipboardEntry::String(ClipboardString::new(t.into()))
    }

    #[test]
    fn text_is_pasted_as_text() {
        assert_eq!(pasted(&item(vec![text("echo hi")]), false), Pasted::Text("echo hi".into()));
        assert_eq!(pasted(&item(vec![]), false), Pasted::Nothing);
    }

    #[test]
    fn an_image_is_sent_wherever_the_terminal_is() {
        let png = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
        let want = Pasted::Send(vec![Upload::Bytes { name: "pasted.png".into(), data: vec![1, 2, 3] }]);
        assert_eq!(pasted(&item(vec![ClipboardEntry::Image(png.clone())]), false), want);
        assert_eq!(pasted(&item(vec![ClipboardEntry::Image(png.clone())]), true), want);
        // Text beside an image wins: that is what the user sees as copied.
        assert_eq!(pasted(&item(vec![text("caption"), ClipboardEntry::Image(png)]), false), Pasted::Text("caption".into()));
    }

    #[test]
    fn copied_files_are_sent_to_another_machine_and_named_here() {
        // Finder puts the names on the clipboard as text too.
        let copied = item(vec![files(&["/Users/n/a.png", "/Users/n/my notes.txt"]), text("a.png\nmy notes.txt")]);
        assert_eq!(pasted(&copied, false), Pasted::Send(vec![Upload::File("/Users/n/a.png".into()), Upload::File("/Users/n/my notes.txt".into())]));
        assert_eq!(pasted(&copied, true), Pasted::Text("/Users/n/a.png '/Users/n/my notes.txt'".into()));
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name("Screenshot 2027-01-01 at 10.00.png"), "Screenshot_2027-01-01_at_10.00.png");
        assert_eq!(clean_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(clean_name(".env"), "env");
        assert_eq!(clean_name("日本.png"), "__.png");
        assert_eq!(clean_name(""), "file");
        assert_eq!(clean_name("..."), "file");
        let long = clean_name(&format!("{}.tar.gz", "x".repeat(200)));
        assert_eq!(long.len(), 64);
        assert!(long.ends_with(".tar.gz"));
    }

    #[test]
    fn paths_are_quoted_and_control_characters_refuse_them() {
        assert_eq!(shell_quote("/tmp/hc/t7/shot.png"), "/tmp/hc/t7/shot.png");
        assert_eq!(shell_quote("/tmp/my dir/it's.png"), "'/tmp/my dir/it'\\''s.png'");
        assert_eq!(shell_quote("/tmp/$(reboot).png"), "'/tmp/$(reboot).png'");
        assert_eq!(paths_to_type(&["/a/b.png".into(), "/a/c d.png".into()]).as_deref(), Some("/a/b.png '/a/c d.png'"));
        assert_eq!(paths_to_type(&["/a/b.png\nrm -rf ~".into()]), None);
        assert_eq!(paths_to_type(&["/a/\x1b[201~x".into()]), None);
        assert_eq!(paths_to_type(&[String::new()]), None);
        assert_eq!(paths_to_type(&[]), None);
    }

    #[test]
    fn an_offer_in_a_few_words() {
        let file = |path: &str, bytes: u64| OfferedFile { path: path.into(), bytes };
        let offer = |files: Vec<OfferedFile>| Offer { files, ms: 0, pid: Some(1) };
        assert_eq!(offer_words(&offer(vec![file("/srv/out/build.tar.gz", 1_300_000)])), "build.tar.gz · 1.2 MB");
        assert_eq!(offer_words(&offer(vec![file("/a/x.log", 12), file("/a/y.log", 2048)])), "2 files · 2 KB");
        // Another machine's name: cleaned, and only its end shown when long.
        assert_eq!(offer_words(&offer(vec![file("/a/\u{202e}evil name.txt", 1)])), "_evil_name.txt · 1 bytes");
        let long = offer_words(&offer(vec![file(&format!("/a/{}.tar.gz", "x".repeat(60)), 3 << 30)]));
        assert_eq!(long, format!("…{}.tar.gz · 3.0 GB", "x".repeat(20)));
    }

    #[test]
    fn a_fetched_file_never_replaces_one_that_is_there() {
        let dir = std::env::temp_dir().join(format!("bg-keep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join(".part");
        for (want, bytes) in [("out.tar.gz", "one"), ("out.tar-2.gz", "two"), ("out.tar-3.gz", "three")] {
            std::fs::write(&tmp, bytes).unwrap();
            let kept = keep_as(&tmp, &dir, "out.tar.gz").unwrap();
            assert_eq!(kept, dir.join(want));
            // As `fetch` does: the link keeps the bytes, the hidden file goes.
            std::fs::remove_file(&tmp).unwrap();
        }
        assert_eq!(std::fs::read_to_string(dir.join("out.tar.gz")).unwrap(), "one", "the first is untouched");
        std::fs::write(&tmp, "x").unwrap();
        assert_eq!(keep_as(&tmp, &dir, "Makefile").unwrap(), dir.join("Makefile"));
        assert_eq!(keep_as(&tmp, &dir, "Makefile").unwrap(), dir.join("Makefile-2"));
        assert_eq!(std::fs::read_to_string(dir.join("out.tar-3.gz")).unwrap(), "three");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_is_checked_before_anything_is_sent() {
        let dir = std::env::temp_dir().join(format!("bg-transfer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("my shot.png");
        std::fs::write(&small, b"png").unwrap();
        assert_eq!(load(Upload::File(small)).unwrap(), ("my_shot.png".into(), b"png".to_vec()));
        assert!(load(Upload::File(dir.clone())).unwrap_err().contains("is a folder"));
        assert!(load(Upload::File(dir.join("missing.png"))).is_err());
        let big = Upload::Bytes { name: "pasted.png".into(), data: vec![0; PUT_MAX + 1] };
        assert!(load(big).unwrap_err().contains("at most 8 MB"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

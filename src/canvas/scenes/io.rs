//! Screenshot scenes: terminals and the Mac, for real: the clipboard, offered files, links,
//! a browser node.

use crate::canvas::*;

impl CanvasView {
    pub(super) fn scenes_io(&mut self, scene: &str, step: usize, viewport: Size<f32>, cx: &mut Context<Self>) -> Option<(&'static str, u64)> {
        match (scene, step) {
            // The clipboard and files, for real: a program's copy (OSC 52),
            // the focus rule, ⌘V of an image, and files dropped on a
            // terminal. It uses this Mac's clipboard and puts it back.
            // Prints `clipboard scene: PASS` or what failed.
            ("clipboard", 0) => {
                self.show_minimap = false;
                self.scene_clip = (cx.read_from_clipboard(), Vec::new());
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create(Some(point(c.x - 300., c.y - 200.)), battleground_hcclient::Spec { argv: vec!["sh".into()], ..Default::default() }, cx);
                Some(("start", 5000))
            }
            ("clipboard", 1) => {
                // The focused terminal's program copies.
                let (i, _) = self.scene_shell()?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.demo_fit_all(viewport);
                self.scene_type("printf '\\033]52;c;YmctY29weS1vaw==\\a'\r");
                Some(("copied", 1500))
            }
            ("clipboard", 2) => {
                let got = cx.read_from_clipboard().and_then(|c| c.text());
                self.scene_check(got.as_deref() == Some("bg-copy-ok"), format!("focused copy: clipboard is {got:?}, status {:?}", self.status));
                // Without the keyboard, its copy is refused.
                self.set_focused_node(None);
                self.scene_type("printf '\\033]52;c;aGlqYWNr\\a'\r");
                Some(("refused", 1500))
            }
            ("clipboard", 3) => {
                let got = cx.read_from_clipboard().and_then(|c| c.text());
                self.scene_check(
                    got.as_deref() == Some("bg-copy-ok") && self.status.contains("tried to copy"),
                    format!("unfocused copy: clipboard is {got:?}, status {:?}", self.status),
                );
                // ⌘V of an image: it lands beside the terminal and its path is pasted.
                let (i, s) = self.scene_shell()?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.scene_type("clear\r");
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, SCENE_PNG.to_vec())));
                self.paste_clipboard(s, cx);
                Some(("image-pasted", 2500))
            }
            ("clipboard", 4) => {
                let (i, s) = self.scene_shell()?;
                let screen: String = self.terminals[s].frame().lines.iter().map(|l| l.text()).collect();
                let path = screen.split_whitespace().find(|w| w.ends_with("pasted.png")).map(String::from);
                let landed = path.as_ref().and_then(|p| std::fs::read(p).ok());
                self.scene_check(landed.as_deref() == Some(SCENE_PNG), format!("image paste: path {path:?}, status {:?}", self.status));
                eprintln!("clipboard scene: image at {path:?}");
                // Two files dropped on the terminal, one with a space in its name.
                self.scene_type("\x15clear\r");
                let dir = std::env::temp_dir().join(format!("bg-scene-drop-{}", std::process::id()));
                let files = vec![dir.join("a.txt"), dir.join("two words.txt")];
                let _ = std::fs::create_dir_all(&dir);
                for f in &files {
                    let _ = std::fs::write(f, b"dropped");
                }
                self.set_focused_node(None);
                let n = &self.nodes[i];
                let at = self.camera.world_to_screen(point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.));
                self.scene_drop = Some((point(at.x + self.pane_origin.x, at.y + self.pane_origin.y), files));
                Some(("dropped", 2000))
            }
            ("clipboard", 5) => {
                let (i, s) = self.scene_shell()?;
                let screen: String = self.terminals[s].frame().lines.iter().map(|l| l.text()).collect();
                let focused = self.focused_node == Some(self.nodes[i].id);
                self.scene_check(
                    focused && screen.contains("/a.txt") && screen.contains("/two words.txt'"),
                    format!("drop: focused {focused}, status {:?}, screen {:?}", self.status, screen.trim()),
                );
                if let Some(was) = self.scene_clip.0.take() {
                    cx.write_to_clipboard(was);
                }
                let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!("bg-scene-drop-{}", std::process::id())));
                match self.scene_clip.1.as_slice() {
                    [] => eprintln!("clipboard scene: PASS"),
                    failed => eprintln!("clipboard scene: FAIL\n  {}", failed.join("\n  ")),
                }
                Some(("done", 300))
            }
            ("clipboard", 6) => None,
            // A file offered with `bgr offer` and fetched, for real: the
            // chip, the click's fetch into a folder of the scene's own (not
            // your Downloads), the checksum, and the offer going away.
            // Needs `bgr` built beside the app. Prints `offer scene: PASS`
            // or what failed.
            ("offer", 0) => {
                self.show_minimap = false;
                self.scene_clip = (None, Vec::new());
                self.downloads = std::env::temp_dir().join(format!("bg-scene-offer-{}", std::process::id())).join("Downloads");
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create(Some(point(c.x - 300., c.y - 200.)), battleground_hcclient::Spec { argv: vec!["sh".into()], ..Default::default() }, cx);
                Some(("start", 5000))
            }
            ("offer", 1) => {
                let (i, _) = self.scene_shell()?;
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.demo_fit_all(viewport);
                // Over one piece, so the fetch joins two; a name with a space in it.
                let from = self.downloads.parent()?.join("the build.bin");
                let _ = std::fs::create_dir_all(self.downloads.parent()?);
                let _ = std::fs::write(&from, scene_offer_bytes());
                let bgr = std::env::current_exe().ok()?.with_file_name("bgr");
                self.scene_check(bgr.is_file(), format!("bgr is built at {}", bgr.display()));
                self.scene_type(&format!("'{}' offer '{}'\r", bgr.display(), from.display()));
                Some(("offered", 3000))
            }
            ("offer", 2) => {
                let (i, _) = self.scene_shell()?;
                let addr = self.nodes[i].addr.clone()?;
                let offer = self.file_offer(&addr);
                let want = scene_offer_bytes().len() as u64;
                self.scene_check(
                    offer.as_ref().is_some_and(|o| o.files.len() == 1 && o.total_bytes() == want),
                    format!("the offer shows: {:?}", offer.as_ref().map(transfer::offer_words)),
                );
                // The chip's click.
                self.fetch_offer(&addr, cx);
                Some(("fetching", 5000))
            }
            ("offer", 3) => {
                let (i, _) = self.scene_shell()?;
                let addr = self.nodes[i].addr.clone()?;
                let saved = std::fs::read(self.downloads.join("the_build.bin")).ok();
                self.scene_check(
                    saved.as_deref() == Some(scene_offer_bytes().as_slice()),
                    format!("fetched whole: {:?} bytes, status {:?}", saved.as_ref().map(Vec::len), self.status),
                );
                let left: Vec<String> = std::fs::read_dir(&self.downloads).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                self.scene_check(left == ["the_build.bin"], format!("nothing else is left in the folder: {left:?}"));
                self.scene_check(self.file_offer(&addr).is_none() && !self.fetching.contains(&addr), "the offer is gone once fetched".into());
                if let Some(dir) = self.downloads.parent() {
                    let _ = std::fs::remove_dir_all(dir);
                }
                match self.scene_clip.1.as_slice() {
                    [] => eprintln!("offer scene: PASS"),
                    failed => eprintln!("offer scene: FAIL\n  {}", failed.join("\n  ")),
                }
                Some(("fetched", 300))
            }
            ("offer", 4) => None,
            ("links", 0) => {
                self.show_minimap = false;
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                self.create_session(battleground_hcclient::Machine::Local, Some(point(c.x - 300., c.y - 200.)), cx);
                Some(("start", 6000))
            }
            ("links", 1) => {
                // A line with a link on it, and ⌘ held over the link.
                let i = self.nodes.iter().rposition(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
                let s = self.session_of(i)?;
                self.terminals[s].feed(b"\x1b[H\x1b[2J\x1b[2;1Hsee \x1b]8;;https://example.com/docs\x1b\\the docs\x1b]8;;\x1b\\ for more\r\n");
                let id = self.nodes[i].id;
                self.set_focused_node(Some(id));
                self.demo_fit_all(viewport);
                self.link_hover = Some(links::LinkHover { node: id, link: terminal::Link { row: 1, start: 4, end: 12, uri: "https://example.com/docs".into() } });
                self.status = "https://example.com/docs  ·  ⌘-click: your browser, ⌘⇧-click: a browser node".into();
                Some(("hover", 800))
            }
            ("links", 2) => None,
            ("browser", 0) => {
                // Give terminal-browser time to redraw at the app's cell size.
                self.fly_to_fit_all();
                Some(("fit", 4000))
            }
            ("browser", 1) => {
                let web = self.nodes.iter().find(|n| self.tags_of(n).iter().any(|t| t == "browser"))?.id;
                self.fly_to_node(web, cx);
                Some(("close", 2500))
            }
            ("browser", 2) => {
                // Zoomed out, the page scales with the node.
                self.camera.zoom *= 0.45;
                Some(("zoomed-out", 800))
            }
            _ => None,
        }
    }

    /// The `clipboard` scene's shell: its node and session.
    fn scene_shell(&self) -> Option<(usize, usize)> {
        let i = self.nodes.iter().rposition(|n| matches!(n.kind, NodeKind::Terminal { .. }))?;
        Some((i, self.session_of(i)?))
    }

    /// Type into the `clipboard` scene's shell, focused or not.
    fn scene_type(&mut self, text: &str) {
        use crate::pty::PtyBackend as _;
        let pty = self.scene_shell().and_then(|(i, _)| self.nodes[i].addr.clone()).and_then(|a| self.links.get(&a).map(|l| l.pty.clone()));
        match pty {
            Some(pty) => pty.write(text.as_bytes()),
            None => self.scene_clip.1.push(format!("the shell isn't attached: {text:?} not typed")),
        }
    }

    fn scene_check(&mut self, ok: bool, what: String) {
        eprintln!("scene check: {} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.scene_clip.1.push(what);
        }
    }
}

/// A 1x1 PNG, for the `clipboard` scene.
const SCENE_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00,
    0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x56, 0xc7, 0x2f, 0x0d,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// The `offer` scene's file: a little over one fetched piece.
fn scene_offer_bytes() -> Vec<u8> {
    (0..(battleground_hcclient::PIECE + 4321) as u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect()
}

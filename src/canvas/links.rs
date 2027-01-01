//! Links in terminals (OSC 8 hyperlinks, which programs such as Claude Code,
//! `ls --hyperlink` and `gh` print). Hold ⌘ over one: it is underlined and
//! its address shows in the status bar. ⌘-click opens it where
//! `browser links=` says (your default browser, or a Battleground browser
//! node); ⌘⇧-click opens it in the other.
//!
//! herdr-core passes links through in live output but not in the screen it
//! restores on attach, so a link printed before the app attached is plain
//! text.

use battleground_config::LinkOpen;
use gpui::{Context, Modifiers, Pixels, Point};

use super::{CanvasView, Zone};
use crate::terminal::Link;

/// The link ⌘ is held over: the node it is in, and where it is.
pub(super) struct LinkHover {
    pub node: usize,
    pub link: Link,
}

/// Where a clicked link opens.
#[derive(Debug, PartialEq)]
enum Opens {
    System,
    Battleground,
}

/// Where `uri` opens, or why it doesn't. Only web and mail links open: a
/// program chooses the URI, so a `file:` link could start an app and other
/// schemes hand it to whatever claims them. A browser node takes web links
/// only (and a URI that is never an option to terminal-browser).
fn where_to(uri: &str, setting: LinkOpen, flip: bool) -> Result<Opens, String> {
    let scheme = uri.split_once(':').map(|(s, _)| s.to_ascii_lowercase()).unwrap_or_default();
    let web = scheme == "http" || scheme == "https";
    if !web && scheme != "mailto" {
        let shown = if scheme.is_empty() || scheme.len() > 20 { "this".to_string() } else { format!("{}:", crate::remote::clean(&scheme)) };
        return Err(format!("Not opening {shown} links: only http, https and mailto ones"));
    }
    let node = (setting == LinkOpen::Battleground) != flip;
    Ok(if node && web { Opens::Battleground } else { Opens::System })
}

/// A URI as the status bar shows it: cleaned, and cut short.
fn shown(uri: &str) -> String {
    let s = crate::remote::clean(uri);
    if s.chars().count() > 120 { format!("{}…", s.chars().take(120).collect::<String>()) } else { s }
}

/// ⌘ without ⌃ or ⌥ (⇧ flips where it opens).
fn link_modifiers(m: &Modifiers) -> bool {
    m.platform && !m.control && !m.alt
}

impl CanvasView {
    /// The link under a window position, in a terminal's text.
    fn link_under(&self, position: Point<Pixels>) -> Option<(usize, Link)> {
        let world = self.camera.screen_to_world(self.local(position));
        let i = self.node_at(world)?;
        if self.zone(i, world) != Zone::Body {
            return None;
        }
        let s = self.session_of(i)?;
        let link = self.terminals[s].link_at(self.grid_local(i, world))?;
        Some((self.nodes[i].id, link))
    }

    /// After the pointer moved or a modifier changed: underline the link ⌘
    /// is held over, and say in the status bar where a click opens it.
    pub(super) fn hover_link(&mut self, position: Point<Pixels>, m: &Modifiers, cx: &mut Context<Self>) {
        self.pointer = position;
        let idle = self.drag.is_none() && self.palette.is_none() && self.node_menu.is_none() && !self.show_help;
        let now = if idle && link_modifiers(m) { self.link_under(position) } else { None };
        let was = self.link_hover.as_ref().map(|h| (h.node, &h.link));
        if was == now.as_ref().map(|(n, l)| (*n, l)) {
            return;
        }
        if let Some((_, link)) = &now {
            let setting = crate::settings::get().links;
            let place = |o: Opens| if o == Opens::Battleground { "a browser node" } else { "your browser" };
            self.status = match (where_to(&link.uri, setting, false), where_to(&link.uri, setting, true)) {
                (Ok(a), Ok(b)) if a != b => format!("{}  ·  ⌘-click: {}, ⌘⇧-click: {}", shown(&link.uri), place(a), place(b)),
                (Ok(a), _) => format!("{}  ·  ⌘-click: {}", shown(&link.uri), place(a)),
                (Err(why), _) => format!("{}  ·  {why}", shown(&link.uri)),
            };
        }
        self.link_hover = now.map(|(node, link)| LinkHover { node, link });
        cx.notify();
    }

    /// A press in terminal `i`'s text at grid-local `local`: with ⌘ over a
    /// link, open it and take the click (the terminal never sees it).
    pub(super) fn click_link(&mut self, i: usize, local: (f32, f32), m: &Modifiers, cx: &mut Context<Self>) -> bool {
        if !link_modifiers(m) {
            return false;
        }
        let Some(s) = self.session_of(i) else { return false };
        let Some(link) = self.terminals[s].link_at(local) else { return false };
        match where_to(&link.uri, crate::settings::get().links, m.shift) {
            Ok(Opens::System) => {
                cx.open_url(&link.uri);
                self.status = format!("Opened {} in your browser", shown(&link.uri));
            }
            // It opens through the clicked terminal's machine: the click
            // focused it, and start_browser goes through the focused one.
            Ok(Opens::Battleground) => self.start_browser(link.uri, cx),
            Err(why) => self.status = why,
        }
        self.link_hover = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_open_where_the_setting_says_and_shift_flips_it() {
        let u = "https://example.com/a";
        assert_eq!(where_to(u, LinkOpen::System, false), Ok(Opens::System));
        assert_eq!(where_to(u, LinkOpen::System, true), Ok(Opens::Battleground));
        assert_eq!(where_to(u, LinkOpen::Battleground, false), Ok(Opens::Battleground));
        assert_eq!(where_to(u, LinkOpen::Battleground, true), Ok(Opens::System));
        assert_eq!(where_to("HTTP://x", LinkOpen::Battleground, false), Ok(Opens::Battleground));
        // A browser node takes web links only.
        assert_eq!(where_to("mailto:a@b.c", LinkOpen::Battleground, false), Ok(Opens::System));
    }

    #[test]
    fn only_web_and_mail_links_open() {
        for uri in ["file:///Applications/Calculator.app", "javascript:alert(1)", "x-apple.systempreferences:", "-o/etc/passwd", ""] {
            assert!(where_to(uri, LinkOpen::System, false).is_err(), "{uri}");
            assert!(where_to(uri, LinkOpen::Battleground, true).is_err(), "{uri}");
        }
    }

    #[test]
    fn long_or_hostile_uris_are_shown_short_and_clean() {
        let long = format!("https://example.com/{}", "a".repeat(300));
        assert_eq!(shown(&long).chars().count(), 121);
        assert!(!shown("https://x/\u{1b}[2J").contains('\u{1b}'));
    }
}

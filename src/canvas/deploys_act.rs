//! The Deploys region's actions (protocol D2, `docs/design/deploys.md`):
//! the buttons a node shows for what its `actions` list, pressed twice.
//!
//! - **Press again** (mockup 8A): the first press arms the button for 5 s
//!   and says what it will do; only a second press within that sends it.
//!   Every action changes a deploy, so each takes the two presses.
//! - **One attempt id per arming**, sent as `attempt_id`. A lost reply is
//!   "may have happened": the app never resends by itself, and the pushed
//!   record settles whether it did.
//! - **While the restore fence holds** the buttons are drawn disabled; the
//!   service refuses anyway.
//! - **`release_start`** sends nothing to the source. It opens a terminal
//!   on this computer running the app's own fixed command,
//!   `deployctl release prepare --target <target> --wait 600`, beside the
//!   card and linked to it, because a release needs your fresh Tailscale
//!   identity, which only a request from your device carries. Pressed again
//!   while that terminal is open, it flies there instead. If herdr-core
//!   cannot start it (deployctl not installed), the card's note says so.
//! - **Open in browser** changes nothing, so one press: deploy-control's
//!   page for the node, on the source's own host.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use battleground_hcclient::{Machine, Spec};
use battleground_source::NodeAddr;
use gpui::{AnyElement, Context, FontWeight, MouseButton, MouseDownEvent, Point, div, point, prelude::*, px, rgb};
use serde_json::{Value, json};

use super::CanvasView;
use super::fleetviz::pal;
use super::palette::Cmd;
use crate::terminal::Mono as _;

/// How long a first press stays armed.
pub const ARM: Duration = Duration::from_secs(5);
const REPLY: Duration = Duration::from_secs(15);
/// The actions that create a record take an attempt id.
const KEYED: &[&str] = &["request_staging", "promotion_prepare", "ship"];
/// The release terminal's role label.
pub const RELEASE_ROLE: &str = "release-start";

/// A first press waiting for the second.
#[derive(Clone, Debug)]
pub struct Armed {
    pub node: NodeAddr,
    pub action: String,
    pub args: Value,
    pub label: String,
    pub until: Instant,
    generation: u64,
}

#[derive(Default)]
pub struct DeployActs {
    pub armed: Option<Armed>,
    generation: u64,
    /// Nodes with an action on its way.
    pub busy: HashSet<NodeAddr>,
    /// The last reply per node, shown on it.
    pub notes: HashMap<NodeAddr, String>,
    /// The target the palette's ask line is typing a commit for.
    pub asking: Option<NodeAddr>,
}

fn new_attempt() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("bg-{t:x}")
}

/// A target name as deploy-control's registry allows it: `^[a-z0-9][a-z0-9-]{0,62}$`.
pub fn valid_target(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 63
        && t.bytes().next().is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A full commit SHA, lowercased; `None` unless 40 hex digits.
pub fn full_sha(s: &str) -> Option<String> {
    let s = s.trim().to_ascii_lowercase();
    (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())).then_some(s)
}

/// deploy-control's web page for a node, from the source's websocket URL
/// (the same host): a deployment's own page, else the overview. `None` for
/// a URL that is not `ws://` or `wss://`.
pub fn web_page(ws_url: &str, kind: &str, record_id: &str) -> Option<String> {
    let (scheme, rest) = if let Some(r) = ws_url.strip_prefix("wss://") { ("https", r) } else { ("http", ws_url.strip_prefix("ws://")?) };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return None;
    }
    // A record id from the source goes into the path only when it is plainly an id.
    let id_ok = !record_id.is_empty() && record_id.len() <= 64 && record_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let path = match kind {
        "deployment" if id_ok => format!("/deployments/{record_id}"),
        "deployment" => "/deployments".into(),
        _ => "/".into(),
    };
    Some(format!("{scheme}://{host}{path}"))
}

/// The card's note when the release terminal could not start: herdr-core's
/// reason (cleaned), with what to do when the program is missing.
pub fn release_failed(why: &str) -> String {
    // herdr-core: `cannot start "deployctl": No such file or directory (os error 2)`.
    if why.contains("deployctl") && why.contains("No such file") {
        "release not started: deployctl is not installed on this computer (herdr-core could not find it on its PATH)".into()
    } else {
        format!("release not started: {why}")
    }
}

/// The fixed release command for a target (no shell; the name is one argument).
pub fn release_argv(target: &str) -> Vec<String> {
    ["deployctl", "release", "prepare", "--target", target, "--wait", "600"].iter().map(|s| s.to_string()).collect()
}

impl CanvasView {
    fn deploy_fenced(&self, source: &str) -> bool {
        self.fleet_model(source).is_some_and(|m| m.fenced)
    }

    /// A press on an action button: arm it, or send it if it is armed.
    pub(super) fn press_deploy(&mut self, node: NodeAddr, action: &str, args: Value, label: String, cx: &mut Context<Self>) {
        // An open release terminal: one press flies there.
        if action == "release_start"
            && let Some(id) = self.release_terminal(&node)
        {
            self.fly_to_node(id, cx);
            self.status = format!("{node}: its release terminal is open");
            return;
        }
        if self.deploy_fenced(&node.source) {
            self.status = format!("{node}: a restore fence holds; nothing is sent");
            return;
        }
        let armed = self.deploy_acts.armed.as_ref().is_some_and(|a| a.node == node && a.action == action && a.until > Instant::now());
        if armed {
            let a = self.deploy_acts.armed.take().expect("armed");
            self.send_deploy(a, cx);
            return;
        }
        let mut args = args;
        if KEYED.contains(&action) {
            args["attempt_id"] = json!(new_attempt());
        }
        self.deploy_acts.generation += 1;
        let generation = self.deploy_acts.generation;
        self.status = crate::remote::clean(&format!("{node}: press again within {} s to {label}", ARM.as_secs()));
        self.deploy_acts.armed = Some(Armed { node, action: action.to_string(), args, label, until: Instant::now() + ARM, generation });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ARM).await;
            let _ = this.update(cx, |v, cx| {
                if v.deploy_acts.armed.take_if(|a| a.generation == generation).is_some() {
                    v.status = "Not sent (it needs a second press)".into();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn send_deploy(&mut self, a: Armed, cx: &mut Context<Self>) {
        if a.action == "release_start" {
            self.start_release(&a.node, cx);
            return;
        }
        let Some(src) = self.fleet_source(&a.node.source) else { return };
        let node = a.node.clone();
        let attempt = a.args.get("attempt_id").and_then(Value::as_str).map(String::from);
        self.deploy_acts.busy.insert(node.clone());
        self.status = crate::remote::clean(&format!("{node}: {}…", a.label));
        let pending = src.action(&node.path, &a.action, a.args);
        let label = a.label;
        self.run(cx, async move { pending.within(REPLY).await }, move |v, r, _| {
            v.deploy_acts.busy.remove(&node);
            let lost = |why: &str| {
                format!("{label}: {why}; it may have happened{}", attempt.as_ref().map(|a| format!(" (attempt {a}); its record shows up if it did")).unwrap_or_default())
            };
            let line = match r {
                Ok(reply) if reply.accepted() => {
                    format!("{label}: {}{}", reply.message, reply.extra.get("node").and_then(Value::as_str).map(|n| format!(" · {n}")).unwrap_or_default())
                }
                Ok(reply) => {
                    let code = reply.extra.get("code").and_then(Value::as_str).map(|c| format!(" ({c})")).unwrap_or_default();
                    format!("{label} refused{code}: {}", reply.message)
                }
                Err(battleground_source::Error::Timeout) => lost(&format!("no reply in {} s", REPLY.as_secs())),
                Err(battleground_source::Error::MayHaveHappened(why)) => lost(&format!("the line went before the reply ({why})")),
                Err(e) => format!("{label}: {e}"),
            };
            let line = crate::remote::clean(&line);
            v.status = format!("{node}: {line}");
            v.deploy_acts.notes.insert(node, line);
        });
    }

    /// The release terminal for a target, if one is open: its node id.
    pub(super) fn release_terminal(&self, target: &NodeAddr) -> Option<usize> {
        let want = target.to_string();
        self.nodes
            .iter()
            .find(|n| self.record_of(n).is_some_and(|t| t.labels.get("bg.role").map(String::as_str) == Some(RELEASE_ROLE) && t.labels.get("bg.source") == Some(&want)))
            .map(|n| n.id)
    }

    /// Open `deployctl release prepare` for the target in a terminal beside
    /// its card (or fly to the one open).
    fn start_release(&mut self, target: &NodeAddr, cx: &mut Context<Self>) {
        if let Some(id) = self.release_terminal(target) {
            self.fly_to_node(id, cx);
            self.status = format!("{target}: its release terminal is open");
            return;
        }
        let name = target.path.trim_start_matches("target/").to_string();
        if !valid_target(&name) {
            self.status = format!("{}: not a target name; nothing run", crate::remote::clean(&name));
            return;
        }
        let Some(pos) = self.release_spot(target) else {
            self.status = format!("{target}: its card is not on the canvas");
            return;
        };
        let argv = release_argv(&name);
        let shown = argv.join(" ");
        if self.hc.is_none() {
            self.status = format!("{target}: no herdr-core, so no terminal; run it yourself: {shown}");
            return;
        }
        let mut spec = Spec { machine: Machine::Local, argv, size: Some((100, 28)), ..Spec::default() };
        spec.labels.insert("bg.source".into(), target.to_string());
        spec.labels.insert("bg.role".into(), RELEASE_ROLE.into());
        spec.labels.insert("bg.name".into(), format!("release {name}"));
        self.deploy_acts.notes.remove(target);
        let node = target.clone();
        // A program that cannot start (deployctl not installed) says so on
        // the card, where the press was, not only in the status line.
        self.create_or(
            Some(pos),
            spec,
            move |v, why| {
                let line = release_failed(&why);
                v.status = format!("{node}: {line}");
                v.deploy_acts.notes.insert(node, line);
            },
            cx,
        );
        self.status = format!("{target}: running {shown} on this computer (with your Tailscale login)");
    }

    /// Beside the target's row: right of its card and deployments.
    fn release_spot(&self, target: &NodeAddr) -> Option<Point<f32>> {
        let ci = self.source_node_index(target)?;
        let (card, id) = (&self.nodes[ci], self.nodes[ci].id);
        let row_y = card.pos.y;
        let right = self
            .nodes
            .iter()
            .filter(|n| (n.pos.y - row_y).abs() < 1. && n.id != id && self.source_node_of(n).is_some_and(|a| a.source == target.source && a.kind() == "deployment"))
            .map(|n| n.pos.x + n.size.width)
            .fold(card.pos.x + card.size.width, f32::max);
        Some(point(right + 28., row_y))
    }

    /// Ask for the commit to request staging of, in the palette.
    pub(super) fn ask_staging_commit(&mut self, target: NodeAddr) {
        self.deploy_acts.asking = Some(target);
        self.open_palette_asking(Cmd::DeployStagingCommit, "Request staging: the full commit SHA");
    }

    /// The palette's ask line came back with a commit: arm the request.
    pub(super) fn deploy_typed(&mut self, text: String, cx: &mut Context<Self>) {
        let target = self.deploy_acts.asking.take().or_else(|| {
            let i = self.focused_node.and_then(|id| self.node_index(id))?;
            self.source_node_of(&self.nodes[i]).filter(|a| a.kind() == "target").cloned()
        });
        let Some(target) = target else {
            self.status = "Focus a target card first".into();
            return;
        };
        let Some(sha) = full_sha(&text) else {
            self.status = "A full 40-character commit SHA, please; nothing armed".into();
            return;
        };
        let label = format!("request staging of {}", &sha[..7]);
        self.press_deploy(target, "request_staging", json!({ "commit": sha }), label, cx);
    }

    /// An action button for `node`: armed, busy, disabled (fence), or plain.
    pub(super) fn deploy_button(&self, node: &NodeAddr, action: &'static str, args: Value, label: String, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let c = |hex: u32| -> gpui::Hsla { rgb(hex).into() };
        let armed = self.deploy_acts.armed.as_ref().filter(|a| &a.node == node && a.action == action && a.until > Instant::now());
        let busy = self.deploy_acts.busy.contains(node);
        let fenced = self.deploy_fenced(&node.source);
        let shown = if fenced {
            format!("{text} (fenced)")
        } else if busy {
            "sending…".into()
        } else if let Some(a) = armed {
            format!("Press again: {} ({} s)", a.label, a.until.saturating_duration_since(Instant::now()).as_secs() + 1)
        } else {
            text.to_string()
        };
        let (bg, fg, border) = if armed.is_some() {
            (pal::fail(), crate::theme::t().on_color, pal::fail())
        } else if fenced || busy {
            (pal::panel2(), pal::faint(), pal::line())
        } else {
            (pal::panel2(), pal::text(), pal::line())
        };
        let el = div()
            .flex_none()
            .px(u(9.))
            .py(u(4.))
            .rounded(u(6.))
            .border_1()
            .border_color(c(border))
            .bg(c(bg))
            .text_size(px(11.5 * z))
            .text_color(c(fg))
            .mono()
            .when(armed.is_some(), |d| d.font_weight(FontWeight::SEMIBOLD))
            .whitespace_nowrap()
            .child(crate::remote::clean(&shown));
        if fenced || busy {
            return el.into_any_element();
        }
        let n = node.clone();
        el.cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    if action == "request_staging" && v.deploy_acts.armed.as_ref().is_none_or(|a| a.node != n || a.action != action) {
                        v.ask_staging_commit(n.clone());
                    } else {
                        v.press_deploy(n.clone(), action, args.clone(), label.clone(), cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// "Open in browser": the node's page on deploy-control, when its source
    /// is configured with a URL (not the scene's in-process fake).
    pub(super) fn web_button(&self, node: &NodeAddr, record_id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let settings = crate::settings::get();
        let ws = settings.sources.iter().find(|s| s.name == node.source)?.url.as_deref()?;
        let url = web_page(ws, node.kind(), record_id)?;
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let c = |hex: u32| -> gpui::Hsla { rgb(hex).into() };
        Some(
            div()
                .flex_none()
                .px(u(9.))
                .py(u(4.))
                .rounded(u(6.))
                .border_1()
                .border_color(c(pal::line()))
                .bg(c(pal::panel2()))
                .text_size(px(11.5 * z))
                .text_color(c(pal::text()))
                .mono()
                .whitespace_nowrap()
                .cursor_pointer()
                .child("Open in browser ↗")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        cx.open_url(&url);
                        v.status = crate::remote::clean(&format!("opened {url}"));
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        )
    }

    /// The last reply on a node, if any.
    pub(super) fn deploy_note(&self, node: &NodeAddr) -> Option<String> {
        self.deploy_acts.notes.get(node).cloned()
    }

    /// The release terminals' link lines: from a target card's right edge to
    /// its terminal, under the nodes (screen coordinates).
    pub(super) fn render_release_links(&self) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let mut out = Vec::new();
        // Target cards on this canvas (a target in two widgets here: from each).
        for (ci, card) in self.nodes.iter().enumerate() {
            let Some(addr) = self.source_node_of(card).filter(|a| a.kind() == "target" && self.shown(card)) else { continue };
            let Some(term) = self.release_terminal(addr) else { continue };
            let Some(ti) = self.node_index(term).filter(|&ti| self.shown(&self.nodes[ti])) else { continue };
            let (card, t) = (&self.nodes[ci], &self.nodes[ti]);
            let a = self.camera.world_to_screen(point(card.pos.x + card.size.width, card.pos.y + 20.));
            let b = self.camera.world_to_screen(point(t.pos.x, t.pos.y + 20.));
            let col: gpui::Hsla = rgb(pal::accent()).into();
            let mid = (a.x + b.x) / 2.;
            // Horizontal from the card, vertical at the middle, horizontal to the terminal.
            out.push(div().absolute().left(px(a.x.min(mid))).top(px(a.y)).w(px((mid - a.x).abs().max(1.))).h(px((2. * z).max(1.))).bg(col.opacity(0.6)).into_any_element());
            out.push(div().absolute().left(px(mid)).top(px(a.y.min(b.y))).w(px((2. * z).max(1.))).h(px((a.y - b.y).abs().max(1.))).bg(col.opacity(0.6)).into_any_element());
            out.push(div().absolute().left(px(mid.min(b.x))).top(px(b.y)).w(px((b.x - mid).abs().max(1.))).h(px((2. * z).max(1.))).bg(col.opacity(0.6)).into_any_element());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_release_command_is_fixed_and_the_target_is_one_argument() {
        assert_eq!(release_argv("cms-production"), ["deployctl", "release", "prepare", "--target", "cms-production", "--wait", "600"]);
        assert!(valid_target("cms-production"));
        for bad in ["", "-x", "Cms", "a b", "a;rm -rf /", &"a".repeat(64)] {
            assert!(!valid_target(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_web_page_is_on_the_sources_host() {
        let ws = "wss://deploy-control.example.ts.net/deploy/socket/websocket";
        assert_eq!(web_page(ws, "target", "").as_deref(), Some("https://deploy-control.example.ts.net/"));
        assert_eq!(web_page(ws, "deployment", "0193f0b9-0000-7000").as_deref(), Some("https://deploy-control.example.ts.net/deployments/0193f0b9-0000-7000"));
        // An id that is not plainly an id stays out of the path.
        assert_eq!(web_page(ws, "deployment", "../x?y").as_deref(), Some("https://deploy-control.example.ts.net/deployments"));
        assert_eq!(web_page("ws://127.0.0.1:4000/deploy/socket/websocket", "target", "").as_deref(), Some("http://127.0.0.1:4000/"));
        assert_eq!(web_page("http://x/", "target", ""), None);
        assert_eq!(web_page("wss:///x", "target", ""), None);
    }

    #[test]
    fn a_missing_deployctl_says_so() {
        assert!(release_failed("cannot start \"deployctl\": No such file or directory (os error 2)").contains("not installed"));
        assert_eq!(release_failed("boom"), "release not started: boom");
    }

    #[test]
    fn only_a_full_sha_arms_a_staging_request() {
        let sha = "C81D0B47E2A9F05B1C3D6E8A0F2B4C6D8E0A1B3C";
        assert_eq!(full_sha(sha).as_deref(), Some(sha.to_ascii_lowercase().as_str()));
        assert_eq!(full_sha("c81d0b4"), None);
        assert_eq!(full_sha(&"g".repeat(40)), None);
    }
}

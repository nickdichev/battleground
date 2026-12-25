//! Source nodes on the canvas (`docs/design/sources.md`): each configured
//! source's agents, with their live and latest runs beside them, in a
//! computed "Fleet" region to the right of everything else. Nothing here is
//! stored: the layout is recomputed from the source's model, and an agent
//! the user moved keeps its place until the app restarts.
//!
//! - A failed or interrupted run that is its agent's latest needs the user
//!   (⌘J) until it is focused.
//! - "Step in" sends `step_in`; the reply's spawn spec becomes an ordinary
//!   terminal through the state layer, on its host when hc has that machine.
//!   A spec whose host isn't one (empty, `local`, unknown) is only shown,
//!   with its argv, until the user clicks "Run here" on the card. Only a
//!   `step_in` reply's spec is opened at all.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use battleground_hcclient::{Machine, Spec};
use battleground_source::{self as source, Model, NodeAddr, Run, Source, Spawn, Status, text};
use gpui::{AnyElement, Context, Hsla, IntoElement, MouseButton, MouseDownEvent, ParentElement, Point, Size, Styled, div, point, prelude::*, px, rgb, size};
use serde_json::json;

use super::{CanvasView, HEADER_H, Node, NodeKind};

const AGENT_W: f32 = 460.;
const RUN_W: f32 = 400.;
const NODE_H: f32 = 220.;
const GAP: f32 = 30.;
const ROW_GAP: f32 = 50.;
const PAD: f32 = 40.;
const LABEL_H: f32 = 44.;
/// Runs drawn beside an agent: live ones, then its latest, then any that
/// needs the user.
const RUNS_SHOWN: usize = 3;
/// How long the app waits for an action's reply; a later one is dropped.
const REPLY: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct Fleet {
    pub sources: Vec<Arc<dyn Source>>,
    /// Node address → canvas node id.
    pub nodes: HashMap<NodeAddr, usize>,
    /// Runs the user has looked at (in memory: `sources.md`, Open 3).
    pub seen: HashSet<NodeAddr>,
    /// Where the Fleet region starts (fixed at the first sync).
    origin: Option<Point<f32>>,
    /// Per source: the region drawn around its nodes, and its label.
    pub regions: Vec<(Point<f32>, Size<f32>, String, bool)>,
    /// A spawn spec that would run on this computer, waiting for "Run here"
    /// on the node it came from: (canvas node id, node, spec).
    pub pending_spawn: Option<(usize, NodeAddr, Spawn)>,
    /// The `fleet` scene's in-memory source, to play updates into.
    #[cfg(feature = "screenshot")]
    pub scene: Option<Arc<battleground_source::StaticSource>>,
}

/// The ledger's outcomes as colours.
pub fn outcome_color(outcome: &str) -> Hsla {
    rgb(match outcome {
        "running" | "" => 0x89b4fa,
        "succeeded" => 0xa6e3a1,
        "failed" => 0xf38ba8,
        "interrupted" => 0xfab387,
        _ => 0x7f849c,
    })
    .into()
}

/// The runs drawn with an agent.
fn shown_runs<'m>(m: &'m Model, agent: &str) -> Vec<&'m Run> {
    let runs = m.runs_of(agent);
    let mut out: Vec<&Run> = runs.iter().copied().filter(|r| r.is_running()).collect();
    if let Some(latest) = runs.iter().find(|r| !r.is_running()) {
        out.push(latest);
    }
    for r in m.needing_attention() {
        if r.agent == agent && !out.iter().any(|x| x.id == r.id) {
            out.push(r);
        }
    }
    out.truncate(RUNS_SHOWN);
    out
}

impl CanvasView {
    /// Start the configured sources (or the scene's), and follow each.
    pub(super) fn init_fleet(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "screenshot")]
        if std::env::var("BG_SHOT_SCENE").as_deref() == Ok("fleet") {
            let src = Arc::new(scene_source());
            self.fleet.scene = Some(src.clone());
            self.fleet.sources.push(src);
        }
        if self.fleet.sources.is_empty() {
            for e in &crate::settings::get().sources {
                self.fleet.sources.push(Arc::new(source::start(e)));
            }
        }
        for src in self.fleet.sources.clone() {
            let updates = src.subscribe();
            cx.spawn(async move |this, cx| {
                while updates.recv().await.is_ok() {
                    // Coalesce a burst into one rebuild.
                    while updates.try_recv().is_ok() {}
                    if this
                        .update(cx, |v, cx| {
                            v.sync_fleet();
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        self.sync_fleet();
    }

    fn fleet_source(&self, name: &str) -> Option<Arc<dyn Source>> {
        self.fleet.sources.iter().find(|s| s.name() == name).cloned()
    }

    /// The source node behind a canvas node.
    pub(super) fn source_node_of<'a>(&self, n: &'a Node) -> Option<&'a NodeAddr> {
        match &n.kind {
            NodeKind::Source { node } => Some(node),
            _ => None,
        }
    }

    /// Rebuild the source nodes from the models.
    pub(super) fn sync_fleet(&mut self) {
        if self.fleet.sources.is_empty() {
            return;
        }
        // To the right of everything else; when that moves, the fleet moves along.
        // Terminals opened from a source node (`bg.source`) sit with the fleet.
        let others = || self.nodes.iter().filter(|n| !matches!(n.kind, NodeKind::Source { .. }) && !self.record_of(n).is_some_and(|t| t.labels.contains_key("bg.source")));
        let right = others().map(|n| n.pos.x + n.shown_size().width).chain(self.regions.iter().map(|r| r.pos.x + r.size.width)).fold(0f32, f32::max);
        let top = others().map(|n| n.pos.y).chain(self.regions.iter().map(|r| r.pos.y)).fold(f32::MAX, f32::min);
        let origin = point(right + 300., if top == f32::MAX { 0. } else { top });
        if let Some(old) = self.fleet.origin
            && old != origin
        {
            let d = point(origin.x - old.x, origin.y - old.y);
            for n in self.nodes.iter_mut().filter(|n| matches!(n.kind, NodeKind::Source { .. })) {
                n.pos = point(n.pos.x + d.x, n.pos.y + d.y);
            }
        }
        self.fleet.origin = Some(origin);
        let mut want: HashSet<NodeAddr> = HashSet::new();
        let mut regions = Vec::new();
        let mut y = origin.y;
        let dragged = self.dragged_node();
        for src in self.fleet.sources.clone() {
            let m = src.model();
            let name = src.name().to_string();
            let down = !matches!(src.status(), Status::Connected);
            let top = y;
            let mut agents: Vec<_> = m.agents.values().collect();
            agents.sort_by(|a, b| (a.host.as_deref(), &a.name).cmp(&(b.host.as_deref(), &b.name)));
            let mut row_y = y + LABEL_H + 20.;
            let mut right = origin.x + PAD + AGENT_W;
            for a in agents {
                let addr = NodeAddr::new(&name, &a.id);
                want.insert(addr.clone());
                let live = m.runs_of(&a.name).iter().any(|r| r.is_running());
                let last = m.runs_of(&a.name).into_iter().find(|r| !r.is_running()).map(|r| r.outcome.clone()).or_else(|| a.last_run.as_ref().map(|l| l.outcome.clone()));
                let accent = if live { outcome_color("running") } else { last.as_deref().map(outcome_color).unwrap_or_else(|| rgb(0x7f849c).into()) };
                let title = format!("{}{}", a.name, a.host.as_ref().map(|h| format!(" · {h}")).unwrap_or_default());
                let pos = self.upsert_source_node(addr.clone(), title, accent, point(origin.x + PAD, row_y), size(AGENT_W, NODE_H), &name);
                for (j, r) in shown_runs(&m, &a.name).into_iter().enumerate() {
                    let raddr = NodeAddr::new(&name, &r.id);
                    want.insert(raddr.clone());
                    let at = point(pos.x + AGENT_W + GAP + j as f32 * (RUN_W + GAP), pos.y);
                    self.upsert_source_node(raddr, format!("{} · {}", r.agent, text::run_label(r)), outcome_color(&r.outcome), at, size(RUN_W, NODE_H), &name);
                    // Runs follow their agent, unless the user holds one.
                    if let Some(i) = self.fleet_index(&NodeAddr::new(&name, &r.id))
                        && dragged != Some(i)
                    {
                        self.nodes[i].pos = at;
                    }
                    right = right.max(at.x + RUN_W);
                }
                row_y += NODE_H + ROW_GAP;
            }
            let label = match src.status() {
                Status::Connected => format!("{name} · fleet · {}", src.describe()),
                s => format!("{name} · fleet · {}", s.describe()),
            };
            let h = (row_y - top).max(LABEL_H + 80.);
            regions.push((point(origin.x, top), size(right - origin.x + PAD, h), label, down));
            y = top + h + 80.;
        }
        self.fleet.regions = regions;
        let gone: Vec<NodeAddr> = self.fleet.nodes.keys().filter(|k| !want.contains(*k)).cloned().collect();
        for k in gone {
            if let Some(id) = self.fleet.nodes.remove(&k) {
                self.remove_node(id);
            }
        }
    }

    fn dragged_node(&self) -> Option<usize> {
        match &self.drag {
            Some(super::Drag::Node { index, .. }) => Some(*index),
            _ => None,
        }
    }

    fn fleet_index(&self, a: &NodeAddr) -> Option<usize> {
        self.fleet.nodes.get(a).and_then(|id| self.node_index(*id))
    }

    /// Add or update one source node; returns where it is.
    fn upsert_source_node(&mut self, addr: NodeAddr, title: String, accent: Hsla, at: Point<f32>, sz: Size<f32>, src: &str) -> Point<f32> {
        if let Some(i) = self.fleet_index(&addr) {
            let n = &mut self.nodes[i];
            n.title = title;
            n.accent = accent;
            return n.pos;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut n = Node::new(id, title, NodeKind::Source { node: addr.clone() }, at, sz, accent);
        n.badge = Some(src.to_string());
        self.nodes.push(n);
        self.fleet.nodes.insert(addr, id);
        at
    }

    /// Whether a source run node needs the user, and why.
    pub(super) fn source_attention(&self, n: &Node) -> Option<(String, u64)> {
        let a = self.source_node_of(n)?;
        if a.kind() != "run" || self.fleet.seen.contains(a) {
            return None;
        }
        let m = self.fleet_source(&a.source)?.model();
        let r = m.needing_attention().into_iter().find(|r| r.id == a.path)?.clone();
        let why = r.attention.as_ref().map(|x| if x.text.is_empty() { x.reason.clone() } else { format!("{}: {}", x.reason, x.text) }).unwrap_or_else(|| r.outcome.clone());
        let since = text::num(&r.ended_at).or(text::num(&r.started_at)).unwrap_or(0.0);
        Some((crate::remote::clean(&why), (since * 1000.) as u64))
    }

    /// The user looked at it (focus, ⌘J).
    pub(super) fn source_seen(&mut self, node_id: usize) {
        if let Some(a) = self.node_index(node_id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()) {
            self.fleet.seen.insert(a);
        }
    }

    /// Send an action; show the reply; open a `step_in` reply's spawn spec.
    pub(super) fn source_action(&mut self, node_id: usize, action: &'static str, cx: &mut Context<Self>) {
        let Some(addr) = self.node_index(node_id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()) else { return };
        let Some(src) = self.fleet_source(&addr.source) else { return };
        self.status = format!("{action} on {addr}…");
        let pending = src.action(&addr.path, action, json!({}));
        self.run(cx, async move { pending.within(REPLY).await }, move |v, r, cx| match r {
            Ok(reply) if reply.accepted() => {
                v.status = format!("{action} on {addr}: {}", crate::remote::clean(&reply.message));
                match reply.spawn {
                    Some(spawn) if action == "step_in" => v.open_spawn(node_id, &addr, &spawn, false, cx),
                    Some(_) => v.status.push_str(" (its spawn spec is ignored: only step_in opens one)"),
                    None => {}
                }
            }
            Ok(reply) => v.status = format!("{action} on {addr} {}: {}", reply.status, crate::remote::clean(&reply.message)),
            Err(source::Error::Timeout) => v.status = format!("{action} on {addr}: no reply in {} s; it may have happened", REPLY.as_secs()),
            Err(e) => v.status = format!("{action} on {addr}: {}", crate::remote::clean(&e.to_string())),
        });
    }

    /// The hc machine a spawn spec's host names, if it names one.
    fn spawn_machine(&self, s: &Spawn) -> Option<Machine> {
        let named = !s.host.is_empty() && s.host != "local";
        (named && self.hc.is_some() && self.machines.get(&s.host).is_some_and(|r| r.info.is_some())).then(|| Machine::named(s.host.clone()))
    }

    /// "Run here" (`confirm`) or "Dismiss" on the card of a spec held back.
    pub(super) fn answer_pending_spawn(&mut self, confirm: bool, cx: &mut Context<Self>) {
        let Some((node_id, addr, s)) = self.fleet.pending_spawn.take() else { return };
        if confirm {
            self.open_spawn(node_id, &addr, &s, true, cx);
        } else {
            self.status = format!("not started: the spawn spec from {addr}");
        }
    }

    /// A spawn spec as a terminal, below the node it came from: on its host
    /// when that is one of hc's machines; on this computer only when the
    /// user confirmed (`here_ok`), else held on the card with its argv.
    fn open_spawn(&mut self, node_id: usize, addr: &NodeAddr, s: &Spawn, here_ok: bool, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        let pos = point(self.nodes[ni].pos.x, self.nodes[ni].pos.y + self.nodes[ni].size.height + 40.);
        let Some((prog, args)) = s.argv.split_first() else {
            self.status = format!("the spawn spec from {addr} has no argv");
            return;
        };
        let argv = crate::remote::clean(&s.argv.join(" "));
        let resolved = self.spawn_machine(s);
        if resolved.is_none() && !here_ok {
            let why = if s.host.is_empty() || s.host == "local" { "names no host".to_string() } else { format!("names {}, which isn't one of hc's machines", crate::remote::clean(&s.host)) };
            self.status = format!("{addr}: the spawn spec {why}; it would run on this computer: {argv} · \"Run here\" on the card starts it");
            self.fleet.pending_spawn = Some((node_id, addr.clone(), s.clone()));
            return;
        }
        let machine = resolved.unwrap_or(Machine::Local);
        let note = format!(" on {}: {argv}", if machine.is_local() { "this computer".to_string() } else { crate::remote::clean(&s.host) });
        if self.hc.is_none() {
            // BG_NO_DAEMON: a terminal the app runs itself.
            let id = self.next_id;
            self.next_id += 1;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            self.add_terminal(id, crate::remote::clean(&s.title), pos, (100, 28), prog, &args, cx);
            self.status = format!("stepped in to {addr}{note} (no herdr-core: a terminal of the app's own)");
            return;
        }
        let cwd = s.cwd.clone().filter(|d| !machine.is_local() || std::path::Path::new(d).is_dir());
        let mut spec = Spec { machine, argv: s.argv.clone(), cwd, size: Some((100, 28)), ..Spec::default() };
        spec.labels.insert("bg.source".into(), addr.to_string());
        spec.labels.insert("bg.role".into(), "step-in".into());
        if !s.title.is_empty() {
            spec.labels.insert("bg.name".into(), s.title.chars().take(64).collect());
        }
        self.create(Some(pos), spec, cx);
        self.status = format!("stepped in to {addr}{note}");
    }

    /// The Fleet regions, drawn under the nodes.
    pub(super) fn render_fleet_regions(&self) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        self.fleet
            .regions
            .iter()
            .map(|(pos, sz, label, down)| {
                let p = self.camera.world_to_screen(*pos);
                let color: Hsla = rgb(0x94e2d5).into();
                div()
                    .absolute()
                    .left(px(p.x))
                    .top(px(p.y))
                    .w(px(sz.width * z))
                    .h(px(sz.height * z))
                    .rounded(px(12. * z))
                    .bg(color.opacity(if *down { 0.03 } else { 0.06 }))
                    .border_1()
                    .border_color(color.opacity(0.3))
                    .text_size(px(16. * z))
                    .text_color(if *down { rgb(0xf38ba8).into() } else { color })
                    .child(div().h(px(LABEL_H * z)).px(px(12. * z)).flex().items_center().overflow_hidden().whitespace_nowrap().child(crate::remote::clean(label)))
                    .into_any_element()
            })
            .collect()
    }

    /// A source node's body: badges, lines, actions.
    pub(super) fn source_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let n = &self.nodes[i];
        let id = n.id;
        let Some(addr) = self.source_node_of(n).cloned() else { return div().into_any_element() };
        let Some(src) = self.fleet_source(&addr.source) else { return div().into_any_element() };
        let m = src.model();
        let chip = move |t: String, c: Hsla| div().flex_none().px(px(6. * z)).rounded(px(4. * z)).bg(c.opacity(0.18)).text_color(c).text_size(px(11. * z)).child(t);
        let grey: Hsla = rgb(0xa6adc8).into();
        let mut badges: Vec<AnyElement> = Vec::new();
        let mut lines: Vec<(String, Hsla)> = Vec::new();
        let mut actions: Vec<String> = Vec::new();
        if let Some(a) = m.agents.get(&addr.path) {
            badges.push(chip(text::trigger(a), rgb(0xcba6f7).into()).into_any_element());
            if let Some(x) = &a.model {
                badges.push(chip(x.clone(), grey).into_any_element());
            }
            if !a.slots.is_null() {
                badges.push(chip(format!("slots {}", a.slots), grey).into_any_element());
            }
            let runs = m.runs_of(&a.name);
            match runs.iter().find(|r| r.is_running()) {
                Some(r) => badges.push(chip(text::run_status(r), outcome_color("running")).into_any_element()),
                None => badges.push(chip("idle".into(), grey).into_any_element()),
            }
            let list = |v: &[serde_json::Value]| v.iter().map(|x| x.as_str().map(String::from).or_else(|| x.get("name").and_then(|n| n.as_str()).map(String::from)).unwrap_or_else(|| x.to_string())).collect::<Vec<_>>().join(", ");
            lines.push((format!("riglets  {}", list(&a.riglets)), grey));
            lines.push((format!("outputs  {}", list(&a.outputs)), grey));
            for r in runs.iter().take(4) {
                lines.push((format!("{}  {}", text::run_label(r), text::run_status(r)), outcome_color(&r.outcome)));
            }
            actions = a.actions.clone();
        } else if let Some(r) = m.runs.get(&addr.path) {
            badges.push(chip(if r.is_running() { "running".into() } else { r.outcome.clone() }, outcome_color(&r.outcome)).into_any_element());
            if let Some(t) = r.live.as_ref().and_then(|l| l.turn).or(r.turns) {
                badges.push(chip(format!("turn {t}"), grey).into_any_element());
            }
            if let Some(t) = r.live.as_ref().and_then(|l| l.tool.clone()) {
                badges.push(chip(t, rgb(0xf9e2af).into()).into_any_element());
            }
            if let Some(c) = r.live.as_ref().and_then(|l| l.cost_usd).or(r.cost_usd) {
                badges.push(chip(text::cost(c), grey).into_any_element());
            }
            if let Some(at) = &r.attention {
                lines.push((format!("{}: {}", at.reason, at.text), outcome_color("failed")));
            }
            let events = m.events_of(&r.id);
            let room = (((NODE_H - HEADER_H - 64.) / 19.) as usize).saturating_sub(lines.len()).max(1);
            for e in events.iter().rev().take(room).rev() {
                lines.push((text::event_line(e), rgb(0xcdd6f4).into()));
            }
            if events.is_empty() && r.attention.is_none() {
                lines.push((r.failure_reason.clone().unwrap_or_else(|| "no events yet".into()), grey));
            }
            actions = m.agents.get(&r.agent_path()).map(|a| a.actions.iter().filter(|x| *x == "step_in").cloned().collect()).unwrap_or_default();
        } else {
            lines.push(("not in the source's model".into(), grey));
        }
        let held = self.fleet.pending_spawn.as_ref().filter(|(nid, ..)| *nid == id).map(|(_, _, s)| s.argv.join(" "));
        if let Some(argv) = &held {
            lines.insert(0, (format!("would run on this computer: {argv}"), rgb(0xf9e2af).into()));
        }
        let mut buttons: Vec<AnyElement> = actions
            .iter()
            .filter_map(|a| match a.as_str() {
                "step_in" => Some(("Step in", "step_in")),
                "run_now" => Some(("Run now", "run_now")),
                _ => None,
            })
            .map(|(label, action)| {
                div()
                    .flex_none()
                    .px(px(8. * z))
                    .py(px(2. * z))
                    .rounded(px(4. * z))
                    .bg(Hsla::from(rgb(0x45475a)))
                    .text_size(px(12. * z))
                    .text_color(rgb(0xcdd6f4))
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.source_action(id, action, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect();
        if held.is_some() {
            for (label, confirm) in [("Run here", true), ("Dismiss", false)] {
                buttons.push(
                    div()
                        .flex_none()
                        .px(px(8. * z))
                        .py(px(2. * z))
                        .rounded(px(4. * z))
                        .bg(Hsla::from(rgb(if confirm { 0x8a6d1f } else { 0x45475a })))
                        .text_size(px(12. * z))
                        .text_color(rgb(0xcdd6f4))
                        .cursor_pointer()
                        .child(label)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                v.answer_pending_spawn(confirm, cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                );
            }
        }
        div()
            .flex_1()
            .w_full()
            .p(px(10. * z))
            .flex()
            .flex_col()
            .gap(px(6. * z))
            .overflow_hidden()
            .child(div().flex().flex_wrap().gap(px(6. * z)).children(badges))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .text_size(px(12. * z))
                    .font_family("Menlo")
                    .children(lines.into_iter().map(|(l, c)| div().whitespace_nowrap().text_color(c).child(crate::remote::clean(&l)))),
            )
            .child(div().flex().gap(px(8. * z)).children(buttons))
            .into_any_element()
    }
}

/// The `fleet` scene's source: the demo fleet in memory; `step_in` opens a
/// stand-in for the agent's interactive launcher.
#[cfg(feature = "screenshot")]
pub fn scene_source() -> battleground_source::StaticSource {
    use battleground_source::fake::{Control, act, demo_model};
    battleground_source::StaticSource::new("portal", demo_model()).with_actions(|m, node, action, _| {
        let mut r = act(m, Control::Refuse, node, action).map_err(battleground_source::Error::Reply)?;
        if let Some(s) = r.spawn.as_mut() {
            let real = s.argv.join(" ");
            s.argv = vec!["/bin/sh".into(), "-c".into(), format!("printf '%s\\n' 'stand-in for: {real}' 'same settings, MCP config and system prompt as the headless run'; exec cat")];
        }
        Ok(r)
    })
}

/// The scene's live update: the running run moves on a turn.
#[cfg(feature = "screenshot")]
pub fn scene_tick(src: &dyn Source, k: u64) -> Option<battleground_source::Update> {
    let m = src.model();
    let mut r = m.runs.values().find(|r| r.is_running())?.clone();
    let turn = r.live.as_ref().and_then(|l| l.turn).unwrap_or(0) + k;
    if let Some(l) = r.live.as_mut() {
        l.turn = Some(turn);
        l.tool = Some("Edit".into());
        l.cost_usd = l.cost_usd.map(|c| c + 0.07 * k as f64);
    }
    Some(battleground_source::Update::Run(r))
}

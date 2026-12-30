//! A Deploys source's records on the canvas (`docs/design/deploys.md`):
//! deploy-control's targets as status cards in a "Deploys" region under the
//! Fleet and Desk regions, each unfinished deployment as a step-list node
//! beside its target. Nodes show buttons for the actions their record lists
//! (`deploys_act.rs`, protocol D2); a promotion's Review button opens its
//! approval page in the browser, where the passkey ceremony is.
//!
//! - **One row per target**, production first: its card, then its unfinished
//!   deployments (and any finished one `bgr open` asked for, until closed).
//!   Recomputed from the source's model; a node the user moved keeps its
//!   place until the app restarts.
//! - **Cards say only what the records say**: the observation and its age
//!   (stale after 15 minutes, unknown when nothing was recorded), the last
//!   deployment and who asked, the recorded waits (an empty list promises
//!   nothing), the release train's requests on a staging card, and the
//!   release stepper (candidate, promotion, passkey, ship) on a production
//!   card. State words are shown as sent.
//! - **⌘J** takes what the source flagged (`attention`): a held deployment
//!   and a promotion waiting for a passkey come with the blocked terminals;
//!   a failure that is still its target's latest and a refused request
//!   after. A flag that arrives by push also raises a toast.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use battleground_source::deploys::short;
use battleground_source::{DeployRecord, Deployment, NodeAddr, Promotion, Request, Source, Step, Target, text};
use serde_json::json;
use gpui::{AnyElement, Context, FontWeight, Hsla, MouseButton, MouseDownEvent, Point, Size, div, point, prelude::*, px, rgb, size};

use super::fleetviz::{MONO, pal};
use super::{CanvasView, Node, NodeKind};
use crate::camera::CameraFlight;
use crate::theme::Tone;

/// A target card and a deployment node, in world units.
pub const CARD_W: f32 = 470.;
pub const CARD_H: f32 = 320.;
pub const DEPLOY_W: f32 = 430.;
pub const DEPLOY_H: f32 = 320.;
const GAP: f32 = 28.;
const PAD: f32 = 30.;
const LABEL_H: f32 = 40.;
/// Requests listed on a staging card.
const REQUESTS_SHOWN: usize = 5;

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn now_secs() -> f64 {
    super::fleet::now_secs()
}

/// One Deploys source's region (world units).
#[derive(Clone, Debug)]
pub struct DeploysRegion {
    pub source: String,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub label: String,
    pub down: bool,
    pub fenced: bool,
    pub deploying: usize,
    pub flagged: usize,
}

#[derive(Default)]
pub struct Deploys {
    pub regions: Vec<DeploysRegion>,
    /// Where each node was last put: one elsewhere was moved by the user.
    pub placed: HashMap<NodeAddr, Point<f32>>,
    /// Finished deployments `bgr open` showed, until their node is closed.
    pub opened: Vec<NodeAddr>,
}

/// A deployment's state as a tone: final ok, final bad, in progress, held.
fn deployment_tone(d: &Deployment) -> Tone {
    match d.state.as_str() {
        "succeeded" => Tone::Ok,
        "failed" | "needs_revalidation" => Tone::Err,
        "needs_operator" | "reconciling" => Tone::Warn,
        "cancelled" | "restored" => Tone::TextFaint,
        _ => Tone::Info,
    }
}

fn step_color(s: &Step) -> u32 {
    match s.state.as_str() {
        "succeeded" => pal::ok(),
        "failed" => pal::fail(),
        "running" | "dispatched" => pal::run(),
        "uncertain" | "needs_operator" => pal::timeout(),
        _ => pal::faint(),
    }
}

/// Production first, then by name.
fn order(targets: &mut [Target]) {
    targets.sort_by(|a, b| b.is_production().cmp(&a.is_production()).then_with(|| a.name.cmp(&b.name)));
}

impl CanvasView {
    pub(super) fn is_deploys(&self, src: &str) -> bool {
        self.fleet_source(src).is_some_and(|s| s.topic() == "deploys")
    }

    /// The Deploys sources.
    pub(super) fn deploys_sources(&self) -> Vec<std::sync::Arc<dyn Source>> {
        self.fleet.sources.iter().filter(|s| s.topic() == "deploys").cloned().collect()
    }

    /// Lay the targets out from `origin` down and add the addresses kept to
    /// `want`. Returns the bottom.
    pub(super) fn sync_deploys(&mut self, origin: Point<f32>, want: &mut HashSet<NodeAddr>) -> f32 {
        let mut y = origin.y;
        let mut regions = Vec::new();
        for src in self.deploys_sources() {
            let name = src.name().to_string();
            let Some(m) = self.fleet_model(&name) else { continue };
            let mut targets: Vec<Target> = m.targets.values().cloned().collect();
            order(&mut targets);
            let top = y;
            let row_top = top + LABEL_H + 12.;
            let mut widest = 0usize;
            for (k, t) in targets.iter().enumerate() {
                let row_y = row_top + k as f32 * (CARD_H + GAP);
                let addr = NodeAddr::new(&name, &t.id);
                want.insert(addr.clone());
                let tone = self.target_tone(&m, t);
                self.upsert_deploy_node(&addr, crate::remote::clean(&t.name), tone, point(origin.x + PAD, row_y), size(CARD_W, CARD_H));
                let shown: Vec<Deployment> = m
                    .deployments_of(&t.name)
                    .into_iter()
                    .filter(|d| !d.is_final() || self.deploys.opened.iter().any(|o| o.source == name && o.path == d.id))
                    .cloned()
                    .collect();
                for (j, d) in shown.iter().enumerate() {
                    let a = NodeAddr::new(&name, &d.id);
                    want.insert(a.clone());
                    let at = point(origin.x + PAD + CARD_W + GAP + j as f32 * (DEPLOY_W + GAP), row_y);
                    let title = crate::remote::clean(&format!("{} {} · {}", d.deployment_kind, t.name, d.commit.as_deref().map(short).unwrap_or("")));
                    self.upsert_deploy_node(&a, title, deployment_tone(d), at, size(DEPLOY_W, DEPLOY_H));
                }
                widest = widest.max(shown.len());
            }
            let rows = targets.len().max(1);
            let w = 2. * PAD + CARD_W + widest as f32 * (DEPLOY_W + GAP);
            let h = LABEL_H + 12. + rows as f32 * (CARD_H + GAP) - GAP + PAD;
            let down = !matches!(src.status(), battleground_source::Status::Connected);
            let label = format!("{name} · deploys · {}", if down { src.status().describe() } else { src.describe() });
            regions.push(DeploysRegion {
                source: name,
                pos: point(origin.x, top),
                size: size(w.max(560.), h),
                label,
                down,
                fenced: m.fenced,
                deploying: m.deployments.values().filter(|d| !d.is_final()).count(),
                flagged: m.deploy_attention().len(),
            });
            y = top + h + 80.;
        }
        self.deploys.regions = regions;
        // An opened deployment the model no longer has (pruned, a source gone) closes.
        self.deploys.opened.retain(|a| want.contains(a));
        self.deploys.placed.retain(|a, _| want.contains(a));
        y
    }

    /// A target card's accent: flagged work (red), deploying (blue), a fresh
    /// coherent observation (green), else faint.
    fn target_tone(&self, m: &battleground_source::Model, t: &Target) -> Tone {
        let flagged = m.deployments_of(&t.name).iter().any(|d| d.attention.is_some()) || m.promotions_of(&t.name).iter().any(|p| p.attention.is_some());
        if flagged {
            Tone::Err
        } else if m.deployments_of(&t.name).iter().any(|d| !d.is_final()) {
            Tone::Info
        } else if t.freshness(now_secs()) == "fresh" && t.observed.as_ref().is_some_and(|o| o.state == "coherent") {
            Tone::Ok
        } else {
            Tone::TextFaint
        }
    }

    fn upsert_deploy_node(&mut self, addr: &NodeAddr, title: String, accent: Tone, at: Point<f32>, sz: Size<f32>) {
        if let Some(i) = self.fleet.nodes.get(addr).and_then(|id| self.node_index(*id)) {
            let moved = self.deploys.placed.get(addr).is_some_and(|p| *p != self.nodes[i].pos);
            let n = &mut self.nodes[i];
            n.title = title;
            n.accent = accent;
            if !moved {
                n.pos = at;
                self.deploys.placed.insert(addr.clone(), at);
            }
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut n = Node::new(id, title, NodeKind::Source { node: addr.clone() }, at, sz, accent);
        n.badge = Some(addr.source.clone());
        self.nodes.push(n);
        self.fleet.nodes.insert(addr.clone(), id);
        self.deploys.placed.insert(addr.clone(), at);
    }

    /// The deploy node behind a canvas node, and its source's model.
    fn deploy_of(&self, n: &Node) -> Option<(NodeAddr, std::sync::Arc<battleground_source::Model>)> {
        let a = self.source_node_of(n).filter(|a| matches!(a.kind(), "target" | "deployment"))?.clone();
        let m = self.fleet_model(&a.source)?;
        Some((a, m))
    }

    /// What on this node the source flagged for an operator: (reason, text, since ms).
    fn deploy_flag(&self, n: &Node) -> Option<(String, String, u64)> {
        let (a, m) = self.deploy_of(n)?;
        match a.kind() {
            "deployment" => {
                let d = m.deployments.get(&a.path)?;
                d.attention.as_ref().map(|at| (at.reason.clone(), at.text.clone(), (d.inserted() * 1000.) as u64))
            }
            _ => {
                let t = m.targets.get(&a.path)?;
                let p = m.promotions_of(&t.name).into_iter().find(|p| p.attention.is_some()).map(|p| (p.attention.clone().unwrap_or_default(), p.inserted()));
                let r = m.requests_of(&t.name).into_iter().find(|r| r.attention.is_some()).map(|r| (r.attention.clone().unwrap_or_default(), r.inserted()));
                p.or(r).map(|(at, since)| (at.reason, at.text, (since * 1000.) as u64))
            }
        }
    }

    /// A deploy node needs the user while the source flags it: why, and
    /// since when (ms).
    pub(super) fn deploy_attention(&self, n: &Node) -> Option<(String, u64)> {
        let (reason, text, since) = self.deploy_flag(n)?;
        let verb = match reason.as_str() {
            "awaiting_approval" => "approve",
            "needs_operator" => "held",
            "failed" => "failed",
            "refused" => "refused",
            other => other,
        };
        Some((crate::remote::clean(&format!("{verb} · {text}")), since))
    }

    /// A held deployment or a promotion waiting for a passkey: queued with
    /// the blocked terminals.
    pub(super) fn deploy_pressing(&self, n: &Node) -> bool {
        self.deploy_flag(n).is_some_and(|(r, _, _)| matches!(r.as_str(), "needs_operator" | "awaiting_approval"))
    }

    /// `bgr open deploy:…`: a target's card, a deployment's node (a finished
    /// one is opened beside its target), a promotion's or request's target.
    pub(super) fn open_deploy(&mut self, addr: &NodeAddr, cx: &mut Context<Self>) {
        let Some(m) = self.fleet_model(&addr.source) else {
            self.status = format!("{addr}: {} isn't connected", addr.source);
            return;
        };
        let target = match addr.kind() {
            "target" => Some(addr.path.clone()),
            "deployment" => m.deployments.get(&addr.path).map(|d| format!("target/{}", d.target)),
            "promotion" => m.promotions.get(&addr.path).map(|p| format!("target/{}", p.target)),
            "request" => m.requests.get(&addr.path).map(|r| format!("target/{}", r.target)),
            _ => None,
        };
        if addr.kind() == "deployment" && m.deployments.get(&addr.path).is_some_and(Deployment::is_final) && !self.deploys.opened.contains(addr) {
            self.deploys.opened.push(addr.clone());
            self.sync_fleet();
        }
        let at = if addr.kind() == "deployment" { addr.clone() } else { NodeAddr::new(&addr.source, target.as_deref().unwrap_or("")) };
        match self.fleet.nodes.get(&at).copied().filter(|id| self.node_index(*id).is_some()) {
            Some(id) => {
                self.fly_to_node(id, cx);
                self.status = format!("{addr}");
            }
            None => self.status = format!("{addr}: not in the source's snapshot (`bgr read {addr}`)"),
        }
    }

    /// The × on an opened (finished) deployment's node.
    pub(super) fn close_deploy_node(&mut self, node_id: usize) {
        let Some(addr) = self.node_index(node_id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()) else { return };
        self.deploys.opened.retain(|a| a != &addr);
        self.fleet.nodes.remove(&addr);
        self.remove_node(node_id);
    }

    /// Whether this node is a deployment `bgr open` opened (it has a ×).
    pub(super) fn is_opened_deploy(&self, n: &Node) -> bool {
        self.source_node_of(n).is_some_and(|a| self.deploys.opened.contains(a))
    }

    /// Fly to a Deploys source's region. False when the source is no Deploys source.
    pub(super) fn go_to_deploys(&mut self, source: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_deploys(source) {
            return false;
        }
        let Some((pos, area)) = self.deploys.regions.iter().find(|r| r.source == source).map(|r| (r.pos, r.size)) else {
            self.status = format!("{}: not connected yet", crate::remote::clean(source));
            return true;
        };
        self.restore_maximized();
        if self.project.is_some() {
            self.switch_project(None, cx);
        }
        let target = self.framing(point(pos.x - 40., pos.y - 40.), (area.width + 80., area.height + 80.));
        self.flight = Some(CameraFlight::new(self.camera, target));
        self.status = format!("{} deploys", crate::remote::clean(source));
        true
    }

    /// A pushed record: a flag it newly carries raises a toast. `before` is
    /// the record's flag as the last sync saw it.
    pub(super) fn deploys_update(&mut self, src: &str, r: &DeployRecord, before: Option<String>) {
        if !self.is_deploys(src) {
            return;
        }
        let (id, target, attention) = match r {
            DeployRecord::Deployment(d) => (d.id.clone(), d.target.clone(), d.attention.clone()),
            DeployRecord::Promotion(p) => (p.id.clone(), p.target.clone(), p.attention.clone()),
            DeployRecord::Request(q) => (q.id.clone(), q.target.clone(), q.attention.clone()),
            DeployRecord::Target(_) => return,
        };
        let Some(a) = attention else { return };
        if before.as_deref() == Some(a.reason.as_str()) {
            return;
        }
        let addr = NodeAddr::new(src, &id);
        let head = match a.reason.as_str() {
            "awaiting_approval" => format!("approve · {target}"),
            "needs_operator" => format!("held · {target}"),
            "failed" => format!("failed · {target}"),
            "refused" => format!("refused · {target}"),
            other => format!("{other} · {target}"),
        };
        self.status = crate::remote::clean(&format!("{src}: {head} · {}", a.text));
        self.fleet.toasts.retain(|t| t.run != addr);
        self.fleet.toasts.push(super::fleet::Toast {
            run: addr,
            agent: target,
            class: battleground_source::viz::Class::Fail,
            line: a.text,
            at: Instant::now(),
            head: Some(head),
        });
    }

    /// The Deploys regions, under the nodes.
    pub(super) fn render_deploys_regions(&self) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let accent = c(pal::accent());
        let mut out = Vec::new();
        for r in &self.deploys.regions {
            let p = self.camera.world_to_screen(r.pos);
            let mut summary = vec![(format!("{} deploying", r.deploying), pal::dim())];
            if r.flagged > 0 {
                summary.push((format!("{} need you", r.flagged), pal::fail()));
            }
            if r.fenced {
                summary.push(("restore fence holds".into(), pal::timeout()));
            }
            out.push(
                div()
                    .absolute()
                    .left(px(p.x))
                    .top(px(p.y))
                    .w(px(r.size.width * z))
                    .h(px(r.size.height * z))
                    .rounded(px(14. * z))
                    .bg(c(pal::canvas()).opacity(if r.down { 0.35 } else { 0.7 }))
                    .border_1()
                    .border_color(accent.opacity(0.3))
                    .child(
                        div()
                            .h(px(LABEL_H * z))
                            .px(px(14. * z))
                            .flex()
                            .items_center()
                            .gap(px(10. * z))
                            .font_family(MONO)
                            .text_size(px((13. * z).max(9.)))
                            .child(div().text_color(if r.down { c(pal::fail()) } else { accent }).truncate().child(crate::remote::clean(&r.label)))
                            .children(summary.into_iter().map(|(t, col)| div().flex_none().text_color(c(col)).child(t))),
                    )
                    .into_any_element(),
            );
        }
        out
    }

    /// A deploy node's body: a target's status card or a deployment's steps.
    pub(super) fn deploy_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let mono = move |fs: f32, col: u32| div().font_family(MONO).text_size(px(fs * z)).text_color(c(col));
        let Some((addr, m)) = self.deploy_of(&self.nodes[i]) else {
            return div().flex_1().p(px(14. * z)).child(mono(12., pal::dim()).child("no longer in the source's snapshot")).into_any_element();
        };
        let body = match addr.kind() {
            "deployment" => m.deployments.get(&addr.path).map(|d| self.deployment_body(&addr, d, cx)),
            _ => m.targets.get(&addr.path).map(|t| self.target_body(&addr, &m, t, cx)),
        };
        body.unwrap_or_else(|| div().flex_1().p(px(14. * z)).child(mono(12., pal::dim()).child("no longer in the source's snapshot")).into_any_element())
    }

    fn target_body(&self, addr: &NodeAddr, m: &battleground_source::Model, t: &Target, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |fs: f32, col: u32| div().font_family(MONO).text_size(px(fs * z)).text_color(c(col));
        let clean = |s: &str| crate::remote::clean(s);
        let now = now_secs();
        let chip = move |t: String, col: Hsla| div().flex_none().px(u(6.)).rounded(u(4.)).text_size(px(11. * z)).font_family(MONO).border_1().border_color(col.opacity(0.6)).text_color(col).child(t);
        let row = move |k: &str, v: String, col: u32| div().flex().gap(u(8.)).child(mono(11.5, pal::faint()).flex_none().w(u(78.)).child(k.to_string())).child(mono(11.5, col).flex_1().min_w_0().truncate().child(v));

        // Chips: environment, freshness, a legacy owner, the fence.
        let fresh = t.freshness(now);
        let mut chips = vec![chip(t.environment.clone().unwrap_or_else(|| "?".into()), c(if t.is_production() { pal::fail() } else { pal::accent() }))];
        chips.push(chip(fresh.to_string(), c(if fresh == "fresh" { pal::ok() } else { pal::timeout() })));
        if t.owner != "deploy_control" && !t.owner.is_empty() {
            chips.push(chip(format!("owner {}", t.owner), c(pal::faint())));
        }
        if m.fenced {
            chips.push(chip("restore fence".into(), c(pal::timeout())));
        }

        let observed = match &t.observed {
            Some(o) => format!("{} {}{}", o.release.as_deref().map(short).unwrap_or("—"), o.state, t.observed_age(now).map(|a| format!(" · {} ago", text::duration(a))).unwrap_or_default()),
            None => "nothing recorded".into(),
        };
        let observed_col = if t.observed.as_ref().is_some_and(|o| o.state == "coherent") && fresh == "fresh" { pal::text() } else { pal::timeout() };
        let mut rows: Vec<AnyElement> = vec![row("observed", clean(&observed), observed_col).into_any_element()];
        if let Some(d) = &t.last_deployment {
            rows.push(row("last", clean(&format!("{} {} {}{}", d.kind, d.state, d.commit.as_deref().map(short).unwrap_or(""), d.requested_by.as_ref().map(|b| format!(" · {b}")).unwrap_or_default())), pal::dim()).into_any_element());
        }
        for d in m.deployments_of(&t.name).into_iter().filter(|d| !d.is_final()) {
            rows.push(row("deploying", clean(&text::deployment_status(d)), pal::run()).into_any_element());
        }
        rows.push(row("waits", if t.waits.is_empty() { "none recorded".into() } else { clean(&t.waits.join(", ")) }, pal::dim()).into_any_element());

        // Production: the release stepper; staging: the train's requests.
        let lower: AnyElement = if t.is_production() { self.stepper(addr, m, t, cx) } else { self.request_list(&m.requests_of(&t.name)) };

        // The card's own actions, and the last reply.
        let mut buttons: Vec<AnyElement> = Vec::new();
        if t.actions.iter().any(|a| a == "request_staging") {
            buttons.push(self.deploy_button(addr, "request_staging", json!({}), "request staging".into(), "Request staging…", cx));
        }
        if t.actions.iter().any(|a| a == "release_start") {
            let open = self.release_terminal(addr).is_some();
            buttons.push(self.deploy_button(addr, "release_start", json!({}), format!("start a release of {}", t.name), if open { "Release terminal" } else { "Start release" }, cx));
        }
        let note = self.deploy_note(addr);

        div()
            .flex_1()
            .w_full()
            .min_h_0()
            .bg(c(pal::panel()))
            .p(u(12.))
            .flex()
            .flex_col()
            .gap(u(8.))
            .overflow_hidden()
            .child(div().flex_none().flex().gap(u(6.)).children(chips))
            .child(div().flex_none().flex().flex_col().gap(u(4.)).children(rows))
            .child(div().flex_1().min_h_0().overflow_hidden().child(lower))
            .when_some(note, |d, n| d.child(mono(11., pal::dim()).flex_none().truncate().child(n)))
            .when(!buttons.is_empty(), |d| d.child(div().flex_none().flex().flex_wrap().gap(u(6.)).children(buttons)))
            .into_any_element()
    }

    /// Candidate → promotion → passkey → ship, from the newest records.
    fn stepper(&self, addr: &NodeAddr, m: &battleground_source::Model, t: &Target, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |fs: f32, col: u32| div().font_family(MONO).text_size(px(fs * z)).text_color(c(col));
        let clean = |s: &str| crate::remote::clean(s);
        let requests = m.requests_of(&t.name);
        let candidate = requests.iter().find(|r| r.request_kind == "candidate");
        let promotion: Option<&Promotion> = m.promotions_of(&t.name).into_iter().next();
        let shipping = m.deployments_of(&t.name).into_iter().find(|d| !d.is_final() && matches!(d.deployment_kind.as_str(), "promote" | "hotfix"));
        // (label, detail, state): 0 not yet, 1 now, 2 done, 3 refused.
        let cand = match candidate {
            Some(r) if r.state == "refused" => (3, r.refusal.clone().unwrap_or_else(|| "refused".into())),
            Some(r) if r.is_decided() => (2, r.commit().map(short).unwrap_or("prepared").to_string()),
            Some(r) => (1, format!("preparing {}", r.commit().map(short).unwrap_or(""))),
            None if promotion.is_some() => (2, "prepared".into()),
            None => (0, "none asked".into()),
        };
        let prom = match promotion {
            Some(p) => (2, format!("{} {}", p.promotion_action, short(&p.record_id))),
            None => (0, "none open".into()),
        };
        let pass = match promotion.map(|p| p.state.as_str()) {
            Some("open") => (1, "waits for your passkey".to_string()),
            Some("approved") => (2, "approved".into()),
            _ => (0, String::new()),
        };
        let ship = match (shipping, promotion.map(|p| p.state.as_str())) {
            (Some(d), _) => (1, text::deployment_status(d)),
            (None, Some("approved")) => (1, "waits to ship".into()),
            _ => (0, String::new()),
        };
        let steps = [("candidate", cand), ("promotion", prom), ("passkey", pass), ("ship", ship)];
        let lines: Vec<AnyElement> = steps
            .into_iter()
            .map(|(label, (state, detail))| {
                let (mark, col) = match state {
                    2 => ("●", pal::ok()),
                    1 => ("◐", pal::run()),
                    3 => ("✕", pal::fail()),
                    _ => ("○", pal::faint()),
                };
                div()
                    .flex()
                    .gap(u(8.))
                    .child(mono(12., col).flex_none().child(mark))
                    .child(mono(11.5, pal::text()).flex_none().w(u(78.)).child(label))
                    .child(mono(11.5, if state == 0 { pal::faint() } else { pal::dim() }).flex_1().min_w_0().truncate().child(clean(&detail)))
                    .into_any_element()
            })
            .collect();
        let review = promotion.filter(|p| p.state == "open").and_then(|p| p.review_link().map(String::from));
        // Prepare a promotion of the newest prepared candidate, when none is on its way.
        let prepare = candidate
            .filter(|r| r.state == "prepared" && promotion.is_none() && t.actions.iter().any(|a| a == "promotion_prepare"))
            .and_then(|r| r.candidate_id.clone())
            .map(|cand| self.deploy_button(addr, "promotion_prepare", json!({"candidate_id": cand, "action": "promote"}), format!("prepare a promotion of {}", short(&cand)), "Prepare promotion", cx));
        // Ship an approved promotion.
        let ship = promotion.filter(|p| p.actions.iter().any(|a| a == "ship")).map(|p| {
            let node = NodeAddr::new(&addr.source, &p.id);
            self.deploy_button(&node, "ship", json!({}), format!("ship {} to {}", short(&p.record_id), p.target), "Ship to production", cx)
        });
        let ship_note = promotion.and_then(|p| self.deploy_note(&NodeAddr::new(&addr.source, &p.id)));
        div()
            .flex()
            .flex_col()
            .gap(u(5.))
            .child(mono(11., pal::faint()).child("release to production"))
            .children(lines)
            .when(prepare.is_some() || ship.is_some(), |d| d.child(div().mt(u(4.)).flex().gap(u(6.)).children(prepare).children(ship)))
            .when_some(ship_note, |d, n| d.child(mono(11., pal::dim()).truncate().child(n)))
            .when_some(review, |d, url| {
                d.child(
                    div()
                        .mt(u(4.))
                        .flex_none()
                        .w_full()
                        .flex()
                        .child(
                            div()
                                .px(u(9.))
                                .py(u(4.))
                                .rounded(u(6.))
                                .bg(c(pal::run()))
                                .text_size(px(11.5 * z))
                                .text_color(c(crate::theme::t().on_color))
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .child("Review and approve ↗")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        cx.open_url(&url);
                                        v.status = format!("opened {} (the passkey ceremony is there)", crate::remote::clean(&url));
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ),
                        ),
                )
            })
            .into_any_element()
    }

    /// A staging target's newest requests: the release train's and by hand.
    fn request_list(&self, requests: &[&Request]) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |fs: f32, col: u32| div().font_family(MONO).text_size(px(fs * z)).text_color(c(col));
        let now = now_secs();
        let lines: Vec<AnyElement> = requests
            .iter()
            .filter(|r| r.request_kind == "staging")
            .take(REQUESTS_SHOWN)
            .map(|r| {
                let col = match r.state.as_str() {
                    "requested" => pal::run(),
                    "refused" => pal::fail(),
                    _ => pal::dim(),
                };
                let who = r.requested_by_id.as_deref().unwrap_or("");
                let line = format!("{} {} · {} · {} ago", r.commit().map(short).unwrap_or("—"), text::request_status(r), who, text::duration(now - r.inserted()));
                mono(11.5, col).truncate().child(crate::remote::clean(&line)).into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(u(4.))
            .child(mono(11., pal::faint()).child("staging requests"))
            .when(lines.is_empty(), |d| d.child(mono(11.5, pal::faint()).child("none recorded")))
            .children(lines)
            .into_any_element()
    }

    /// A deployment's step list: each step's state, what it is, how long.
    fn deployment_body(&self, addr: &NodeAddr, d: &Deployment, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |fs: f32, col: u32| div().font_family(MONO).text_size(px(fs * z)).text_color(c(col));
        let clean = |s: &str| crate::remote::clean(s);
        let now = now_secs();
        let state_col = c(deployment_tone(d).token());
        let head = div()
            .flex()
            .gap(u(8.))
            .items_center()
            .child(div().flex_none().px(u(6.)).rounded(u(4.)).border_1().border_color(state_col.opacity(0.7)).text_color(state_col).font_family(MONO).text_size(px(11. * z)).child(d.state.clone()))
            .child(mono(11.5, pal::dim()).flex_1().min_w_0().truncate().child(clean(&format!("{} · asked by {}", d.commit.as_deref().map(short).unwrap_or("—"), d.requested_by_id.as_deref().unwrap_or("?")))));
        let steps: Vec<AnyElement> = d
            .steps
            .iter()
            .map(|s| {
                let took = match (s.started(), s.finished()) {
                    (Some(a), Some(b)) => text::duration(b - a),
                    (Some(a), None) => format!("{}…", text::duration(now - a)),
                    _ => String::new(),
                };
                let what = format!("{} {}{}", s.family, s.subject.as_deref().unwrap_or(""), s.error_code.as_ref().map(|e| format!(" ({e})")).unwrap_or_default());
                let book = s.category.as_deref() == Some("bookkeeping");
                div()
                    .flex()
                    .gap(u(8.))
                    .child(mono(11., pal::faint()).flex_none().w(u(18.)).child(format!("{}", s.position)))
                    .child(mono(11.5, step_color(s)).flex_none().w(u(84.)).child(s.state.clone()))
                    .child(mono(11.5, if book { pal::faint() } else { pal::text() }).flex_1().min_w_0().truncate().child(clean(&what)))
                    .child(mono(11., pal::dim()).flex_none().child(took))
                    .into_any_element()
            })
            .collect();
        div()
            .flex_1()
            .w_full()
            .min_h_0()
            .bg(c(pal::panel()))
            .p(u(12.))
            .flex()
            .flex_col()
            .gap(u(8.))
            .overflow_hidden()
            .child(div().flex_none().child(head))
            .when_some(d.attention.clone(), |el, a| el.child(mono(11.5, pal::fail()).flex_none().truncate().child(clean(&format!("needs you: {}", a.text)))))
            .child(div().flex_1().min_h_0().overflow_hidden().flex().flex_col().gap(u(3.)).children(steps))
            .child(mono(10.5, pal::faint()).flex_none().child("bookkeeping steps (faint) never change the outcome"))
            .when_some(self.deploy_note(addr), |el, n| el.child(mono(11., pal::dim()).flex_none().truncate().child(n)))
            .when(d.actions.iter().any(|a| a == "cancel"), |el| {
                el.child(div().flex_none().flex().child(self.deploy_button(addr, "cancel", json!({}), format!("cancel this {} deployment", d.deployment_kind), "Cancel deployment", cx)))
            })
            .into_any_element()
    }
}

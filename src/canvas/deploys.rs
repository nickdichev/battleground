//! A Deploys source's records on the canvas (`docs/design/deploys.md`):
//! deploy-control's targets as status cards in deploys widgets
//! (`widgets.rs`), each unfinished deployment as a step-list node beside its
//! target. A widget's filter picks targets by name, `env:`, `owner:`,
//! `state:` (deploying, flagged, idle) and `observed:`, and with `kind:` the
//! deployments shown. Nodes show buttons for the actions their record lists
//! (`deploys_act.rs`, protocol D2); a promotion's Review button opens its
//! approval page in the browser, where the passkey ceremony is.
//!
//! - **One row per target**, production first: its card, then its unfinished
//!   deployments (and any finished one `bgr open` asked for, until closed).
//!   Recomputed from the source's model; deployments wrap under one another
//!   when the widget is narrower than the row.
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

use std::time::Instant;

use battleground_source::deploys::short;
use battleground_source::{DeployRecord, Deployment, NodeAddr, Promotion, Request, Step, Target, text};
use gpui::{AnyElement, Context, FontWeight, Hsla, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};
use serde_json::json;

use super::fleetviz::pal;
use super::{CanvasView, Node};
use crate::terminal::Mono as _;
use crate::theme::Tone;
use crate::ui::chip::{Chip, Look};
use crate::ui::text::{TextSize, TextStyle as _};

/// A target card and a deployment node, in world units.
pub const CARD_W: f32 = 470.;
pub const CARD_H: f32 = 320.;
pub const DEPLOY_W: f32 = 430.;
pub const DEPLOY_H: f32 = 320.;
pub const GAP: f32 = 28.;
/// Requests listed on a staging card.
const REQUESTS_SHOWN: usize = 5;

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

fn now_secs() -> f64 {
    super::fleet::now_secs()
}

#[derive(Default)]
pub struct Deploys {
    /// Finished deployments `bgr open` showed, until their node is closed.
    pub opened: Vec<NodeAddr>,
}

/// A deployment's state as a tone: final ok, final bad, in progress, held.
pub(super) fn deployment_tone(d: &Deployment) -> Tone {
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

impl CanvasView {
    pub(super) fn is_deploys(&self, src: &str) -> bool {
        self.fleet_source(src).is_some_and(|s| s.topic() == "deploys")
    }

    /// A target card's accent: flagged work (red), deploying (blue), a fresh
    /// coherent observation (green), else faint.
    pub(super) fn target_tone(&self, m: &battleground_source::Model, t: &Target) -> Tone {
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
        match self.source_node_index(&at).map(|i| self.nodes[i].id) {
            Some(id) => {
                self.fly_to_node(id, cx);
                self.status = format!("{addr}");
            }
            None => self.status = format!("{addr}: not in the source's snapshot, or no deploys widget shows it (`bgr read {addr}`)"),
        }
    }

    /// The × on an opened (finished) deployment's node.
    pub(super) fn close_deploy_node(&mut self, node_id: usize) {
        let Some(addr) = self.node_index(node_id).and_then(|i| self.source_node_of(&self.nodes[i]).cloned()) else { return };
        self.deploys.opened.retain(|a| a != &addr);
        self.sync_fleet_nodes();
    }

    /// Whether this node is a deployment `bgr open` opened (it has a ×).
    pub(super) fn is_opened_deploy(&self, n: &Node) -> bool {
        self.source_node_of(n).is_some_and(|a| self.deploys.opened.contains(a))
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
        self.fleet.toasts.push(super::fleet::Toast { run: addr, agent: target, class: battleground_source::viz::Class::Fail, line: a.text, at: Instant::now(), head: Some(head) });
    }

    /// A deploy node's body: a target's status card or a deployment's steps.
    pub(super) fn deploy_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
        let Some((addr, m)) = self.deploy_of(&self.nodes[i]) else {
            return div().flex_1().p(px(14. * z)).child(mono(TextSize::Body, pal::dim()).child("no longer in the source's snapshot")).into_any_element();
        };
        let body = match addr.kind() {
            "deployment" => m.deployments.get(&addr.path).map(|d| self.deployment_body(&addr, d, cx)),
            _ => m.targets.get(&addr.path).map(|t| self.target_body(&addr, &m, t, cx)),
        };
        body.unwrap_or_else(|| div().flex_1().p(px(14. * z)).child(mono(TextSize::Body, pal::dim()).child("no longer in the source's snapshot")).into_any_element())
    }

    fn target_body(&self, addr: &NodeAddr, m: &battleground_source::Model, t: &Target, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
        let clean = |s: &str| crate::remote::clean(s);
        let now = now_secs();
        let row = move |k: &str, v: String, col: u32| {
            div()
                .flex()
                .gap(u(8.))
                .child(mono(TextSize::Meta, pal::faint()).flex_none().w(u(78.)).child(k.to_string()))
                .child(mono(TextSize::Meta, col).flex_1().min_w_0().truncate().child(v))
        };

        // Chips: environment, freshness, a legacy owner, the fence.
        let fresh = t.freshness(now);
        let mut chips =
            vec![Chip::new(t.environment.clone().unwrap_or_else(|| "?".into()), c(if t.is_production() { pal::fail() } else { pal::accent() }), Look::Outline).zoom(z).build()];
        chips.push(Chip::new(fresh.to_string(), c(if fresh == "fresh" { pal::ok() } else { pal::timeout() }), Look::Outline).zoom(z).build());
        if t.owner != "deploy_control" && !t.owner.is_empty() {
            chips.push(Chip::new(format!("owner {}", t.owner), c(pal::faint()), Look::Outline).zoom(z).build());
        }
        if m.fenced {
            chips.push(Chip::new("restore fence", c(pal::timeout()), Look::Outline).zoom(z).build());
        }

        let observed = match &t.observed {
            Some(o) => format!(
                "{} {}{}",
                o.release.as_deref().map(short).unwrap_or("—"),
                o.state,
                t.observed_age(now).map(|a| format!(" · {} ago", text::duration(a))).unwrap_or_default()
            ),
            None => "nothing recorded".into(),
        };
        let observed_col = if t.observed.as_ref().is_some_and(|o| o.state == "coherent") && fresh == "fresh" { pal::text() } else { pal::timeout() };
        let mut rows: Vec<AnyElement> = vec![row("observed", clean(&observed), observed_col).into_any_element()];
        if let Some(d) = &t.last_deployment {
            rows.push(
                row(
                    "last",
                    clean(&format!(
                        "{} {} {}{}",
                        d.kind,
                        d.state,
                        d.commit.as_deref().map(short).unwrap_or(""),
                        d.requested_by.as_ref().map(|b| format!(" · {b}")).unwrap_or_default()
                    )),
                    pal::dim(),
                )
                .into_any_element(),
            );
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
            buttons.push(self.deploy_button(
                addr,
                "release_start",
                json!({}),
                format!("start a release of {}", t.name),
                if open { "Release terminal" } else { "Start release" },
                cx,
            ));
        }
        buttons.extend(self.web_button(addr, "", cx));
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
            .when_some(note, |d, n| d.child(mono(TextSize::Small, pal::dim()).flex_none().truncate().child(n)))
            .when(!buttons.is_empty(), |d| d.child(div().flex_none().flex().flex_wrap().gap(u(6.)).children(buttons)))
            .into_any_element()
    }

    /// Candidate → promotion → passkey → ship, from the newest records.
    fn stepper(&self, addr: &NodeAddr, m: &battleground_source::Model, t: &Target, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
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
                    .child(mono(TextSize::Body, col).flex_none().child(mark))
                    .child(mono(TextSize::Meta, pal::text()).flex_none().w(u(78.)).child(label))
                    .child(mono(TextSize::Meta, if state == 0 { pal::faint() } else { pal::dim() }).flex_1().min_w_0().truncate().child(clean(&detail)))
                    .into_any_element()
            })
            .collect();
        let review = promotion.filter(|p| p.state == "open").and_then(|p| p.review_link().map(String::from));
        // Prepare a promotion of the newest prepared candidate, when none is on its way.
        let prepare = candidate
            .filter(|r| r.state == "prepared" && promotion.is_none() && t.actions.iter().any(|a| a == "promotion_prepare"))
            .and_then(|r| r.candidate_id.clone())
            .map(|cand| {
                self.deploy_button(
                    addr,
                    "promotion_prepare",
                    json!({"candidate_id": cand, "action": "promote"}),
                    format!("prepare a promotion of {}", short(&cand)),
                    "Prepare promotion",
                    cx,
                )
            });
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
            .child(mono(TextSize::Small, pal::faint()).child("release to production"))
            .children(lines)
            .when(prepare.is_some() || ship.is_some(), |d| d.child(div().mt(u(4.)).flex().gap(u(6.)).children(prepare).children(ship)))
            .when_some(ship_note, |d, n| d.child(mono(TextSize::Small, pal::dim()).truncate().child(n)))
            .when_some(review, |d, url| {
                d.child(
                    div().mt(u(4.)).flex_none().w_full().flex().child(
                        div()
                            .px(u(9.))
                            .py(u(4.))
                            .rounded(u(6.))
                            .bg(c(pal::run()))
                            .text_scaled(TextSize::Meta, z)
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
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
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
                mono(TextSize::Meta, col).truncate().child(crate::remote::clean(&line)).into_any_element()
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(u(4.))
            .child(mono(TextSize::Small, pal::faint()).child("staging requests"))
            .when(lines.is_empty(), |d| d.child(mono(TextSize::Meta, pal::faint()).child("none recorded")))
            .children(lines)
            .into_any_element()
    }

    /// A deployment's step list: each step's state, what it is, how long.
    fn deployment_body(&self, addr: &NodeAddr, d: &Deployment, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
        let clean = |s: &str| crate::remote::clean(s);
        let now = now_secs();
        let state_col = c(deployment_tone(d).token());
        let mut buttons: Vec<AnyElement> = Vec::new();
        if d.actions.iter().any(|a| a == "cancel") {
            buttons.push(self.deploy_button(addr, "cancel", json!({}), format!("cancel this {} deployment", d.deployment_kind), "Cancel deployment", cx));
        }
        buttons.extend(self.web_button(addr, &d.record_id, cx));
        let head = div()
            .flex()
            .gap(u(8.))
            .items_center()
            .child(
                div()
                    .flex_none()
                    .px(u(6.))
                    .rounded(u(4.))
                    .border_1()
                    .border_color(state_col.opacity(0.7))
                    .text_color(state_col)
                    .mono()
                    .text_scaled(TextSize::Small, z)
                    .child(d.state.clone()),
            )
            .child(mono(TextSize::Meta, pal::dim()).flex_1().min_w_0().truncate().child(clean(&format!(
                "{} · asked by {}",
                d.commit.as_deref().map(short).unwrap_or("—"),
                d.requested_by_id.as_deref().unwrap_or("?")
            ))));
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
                    .child(mono(TextSize::Small, pal::faint()).flex_none().w(u(18.)).child(format!("{}", s.position)))
                    .child(mono(TextSize::Meta, step_color(s)).flex_none().w(u(84.)).child(s.state.clone()))
                    .child(mono(TextSize::Meta, if book { pal::faint() } else { pal::text() }).flex_1().min_w_0().truncate().child(clean(&what)))
                    .child(mono(TextSize::Small, pal::dim()).flex_none().child(took))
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
            .when_some(d.attention.clone(), |el, a| el.child(mono(TextSize::Meta, pal::fail()).flex_none().truncate().child(clean(&format!("needs you: {}", a.text)))))
            .child(div().flex_1().min_h_0().overflow_hidden().flex().flex_col().gap(u(3.)).children(steps))
            .child(mono(TextSize::Caption, pal::faint()).flex_none().child("bookkeeping steps (faint) never change the outcome"))
            .when_some(self.deploy_note(addr), |el, n| el.child(mono(TextSize::Small, pal::dim()).flex_none().truncate().child(n)))
            .when(!buttons.is_empty(), |el| el.child(div().flex_none().flex().flex_wrap().gap(u(6.)).children(buttons)))
            .into_any_element()
    }
}

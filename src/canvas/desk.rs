//! A Desk source's items on the canvas (`docs/design/desk.md`): agent-desk's
//! decision queue as cards in a "Desk" region under the Fleet regions, each
//! answerable in place. The app connects without a token, so through
//! Tailscale Serve it is the queue's owner (agent-desk KTD13).
//!
//! - **One card per active item** (open or sent back), urgent first, then the
//!   oldest, in a grid. Nothing is stored: the grid is recomputed from the
//!   source's model, and a card the user moved keeps its place until the app
//!   restarts.
//! - **Answers are held for 5 s** with Undo (as the web inbox does): a click
//!   or a key makes a hold; only when it runs out is the `answer` action
//!   sent. Another answer on the same item replaces the hold; one on another
//!   item sends the held one first.
//! - **Text answers** (own words, send back) are typed in the palette's ask
//!   line.
//! - **⌘J**: every item waiting on the user's answer needs them; urgent ones,
//!   those that block an orchestrator and those with a deadline come with
//!   the blocked terminals, the rest after.
//! - **Keys** on a focused card: `a` accept the recommendation, `1`–`9` an
//!   option, `w` own words, `r` send back, `s` close as stale, `d` let the
//!   agent decide, `u` undo.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use battleground_source::{Item, NodeAddr, Source, text};
use gpui::{AnyElement, Context, FontWeight, Hsla, MouseButton, MouseDownEvent, Point, Size, div, point, prelude::*, px, rgb, size};
use serde_json::{Value, json};

use super::fleetviz::{MONO, pal};
use super::palette::Cmd;
use super::{CanvasView, Node, NodeKind};
use crate::camera::CameraFlight;
use crate::theme::Tone;

/// A card, in world units.
pub const ITEM_W: f32 = 470.;
pub const ITEM_H: f32 = 430.;
const GAP: f32 = 28.;
const COLS: usize = 3;
const PAD: f32 = 30.;
const LABEL_H: f32 = 40.;
/// How long an answer is held before it is sent.
pub const HOLD: Duration = Duration::from_secs(5);
/// How long the app waits for an action's reply.
const REPLY: Duration = Duration::from_secs(15);

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// An answer waiting out its hold.
#[derive(Clone, Debug)]
pub struct Held {
    pub item: NodeAddr,
    pub args: Value,
    /// What it does, for the card and the status line.
    pub label: String,
    pub due: Instant,
    /// Which hold this is (a timer for an older one does nothing).
    pub generation: u64,
}

/// One Desk source's region (world units).
#[derive(Clone, Debug)]
pub struct DeskRegion {
    pub source: String,
    pub pos: Point<f32>,
    pub size: Size<f32>,
    pub label: String,
    pub down: bool,
    pub open: usize,
    pub to_answer: usize,
}

#[derive(Default)]
pub struct Desk {
    pub regions: Vec<DeskRegion>,
    pub held: Option<Held>,
    generation: u64,
    /// The item the palette's ask line is typing for.
    pub asking: Option<NodeAddr>,
    /// Where each card was last put: a card elsewhere was moved by the user.
    pub placed: HashMap<NodeAddr, Point<f32>>,
    /// Items with an answer on its way.
    pub busy: HashSet<NodeAddr>,
    /// The last reply per item, shown on its card.
    pub notes: HashMap<NodeAddr, String>,
}

/// An answer form's words, for the card and the status line.
fn form_label(args: &Value, i: Option<&Item>) -> String {
    let form = args.get("form").and_then(Value::as_str).unwrap_or("");
    let opt = args.get("option").and_then(Value::as_str);
    match form {
        "accept_recommendation" => match i.and_then(Item::recommended_option) {
            Some(o) => format!("accept \u{201c}{}\u{201d}", o.label),
            None => "accept the recommendation".into(),
        },
        "choose_option" => format!("choose \u{201c}{}\u{201d}", opt.unwrap_or("?")),
        "own_words" => "answer in your words".into(),
        "send_back" => "send back to the agent".into(),
        "close_stale" => "close as stale".into(),
        "decide_yourself" => "let the agent decide".into(),
        f => f.to_string(),
    }
}

fn urgency_tone(u: &str) -> Tone {
    match u {
        "urgent" => Tone::Err,
        "low" => Tone::TextFaint,
        _ => Tone::Info,
    }
}

fn urgency_color(u: &str) -> Hsla {
    c(urgency_tone(u).token())
}

/// A chosen option's or held answer's background: the run color, faint.
fn chosen_bg() -> Hsla {
    c(pal::run()).opacity(0.18)
}

fn now_secs() -> f64 {
    super::fleet::now_secs()
}

impl CanvasView {
    fn is_desk(&self, src: &str) -> bool {
        self.fleet_source(src).is_some_and(|s| s.topic() == "queue")
    }

    /// The Desk sources.
    pub(super) fn desk_sources(&self) -> Vec<std::sync::Arc<dyn Source>> {
        self.fleet.sources.iter().filter(|s| s.topic() == "queue").cloned().collect()
    }

    /// Lay the cards out from `origin` down (under the Fleet regions), and
    /// add the addresses kept to `want`. Returns the bottom.
    pub(super) fn sync_desk(&mut self, origin: Point<f32>, want: &mut HashSet<NodeAddr>) -> f32 {
        let mut y = origin.y;
        let mut regions = Vec::new();
        for src in self.desk_sources() {
            let name = src.name().to_string();
            let Some(m) = self.fleet_model(&name) else { continue };
            let items: Vec<Item> = m.active_items().into_iter().cloned().collect();
            let top = y;
            let row_top = top + LABEL_H + 12.;
            for (k, it) in items.iter().enumerate() {
                let addr = NodeAddr::new(&name, &it.id);
                want.insert(addr.clone());
                let at = point(origin.x + PAD + (k % COLS) as f32 * (ITEM_W + GAP), row_top + (k / COLS) as f32 * (ITEM_H + GAP));
                self.upsert_item_node(&addr, it, at);
            }
            let rows = items.len().div_ceil(COLS).max(1);
            let cols = items.len().clamp(1, COLS);
            let w = 2. * PAD + cols as f32 * ITEM_W + (cols - 1) as f32 * GAP;
            let h = LABEL_H + 12. + rows as f32 * (ITEM_H + GAP) - GAP + PAD;
            let down = !matches!(src.status(), battleground_source::Status::Connected);
            let label = format!("{name} · decisions · {}", if down { src.status().describe() } else { src.describe() });
            regions.push(DeskRegion { source: name, pos: point(origin.x, top), size: size(w.max(560.), h), label, down, open: items.len(), to_answer: items.iter().filter(|i| i.needs_answer()).count() });
            y = top + h + 80.;
        }
        self.desk.regions = regions;
        // A held answer whose item went (answered elsewhere, withdrawn): dropped.
        if let Some(h) = &self.desk.held
            && !want.contains(&h.item)
        {
            self.status = format!("{}: no longer open; the held answer was not sent", h.item);
            self.desk.held = None;
        }
        self.desk.placed.retain(|a, _| want.contains(a));
        y
    }

    /// Add or update an item's card: put in its grid slot unless the user
    /// moved it.
    fn upsert_item_node(&mut self, addr: &NodeAddr, it: &Item, at: Point<f32>) {
        let accent = urgency_tone(&it.urgency);
        let title = crate::remote::clean(&it.title);
        if let Some(i) = self.fleet.nodes.get(addr).and_then(|id| self.node_index(*id)) {
            let moved = self.desk.placed.get(addr).is_some_and(|p| *p != self.nodes[i].pos);
            let n = &mut self.nodes[i];
            n.title = title;
            n.accent = if it.state == "sent_back" { Tone::TextFaint } else { accent };
            if !moved {
                n.pos = at;
                self.desk.placed.insert(addr.clone(), at);
            }
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut n = Node::new(id, title, NodeKind::Source { node: addr.clone() }, at, size(ITEM_W, ITEM_H), accent);
        n.badge = Some(addr.source.clone());
        self.nodes.push(n);
        self.fleet.nodes.insert(addr.clone(), id);
        self.desk.placed.insert(addr.clone(), at);
    }

    /// The item behind a canvas node.
    pub(super) fn item_of(&self, n: &Node) -> Option<(NodeAddr, Item)> {
        let a = self.source_node_of(n).filter(|a| a.kind() == "item")?.clone();
        let it = self.fleet_model(&a.source)?.items.get(&a.path)?.clone();
        Some((a, it))
    }

    /// An item card needs the user while it waits on their answer: why, and
    /// since when (ms).
    pub(super) fn item_attention(&self, n: &Node) -> Option<(String, u64)> {
        let (_, it) = self.item_of(n)?;
        if !it.needs_answer() {
            return None;
        }
        let why = match &it.attention {
            Some(a) if !a.text.is_empty() => format!("decide · {}", a.text),
            _ => format!("decide · {}", it.title),
        };
        Some((crate::remote::clean(&why), (it.created() * 1000.) as u64))
    }

    /// Urgent, blocks an orchestrator, or has a deadline: queued with the
    /// blocked terminals.
    pub(super) fn item_pressing(&self, n: &Node) -> bool {
        self.item_of(n).is_some_and(|(_, it)| it.needs_answer() && it.attention.is_some())
    }

    /// Hold an answer (5 s, Undo), then send it.
    pub(super) fn hold_answer(&mut self, item: NodeAddr, args: Value, cx: &mut Context<Self>) {
        let it = self.fleet_model(&item.source).and_then(|m| m.items.get(&item.path).cloned());
        if !it.as_ref().is_some_and(Item::needs_answer) && !it.as_ref().is_some_and(|i| i.state == "sent_back" && i.has_action("answer")) {
            self.status = format!("{item}: not yours to answer now");
            return;
        }
        if let Some(prev) = self.desk.held.take()
            && prev.item != item
        {
            self.send_answer(prev, cx);
        }
        self.desk.generation += 1;
        let generation = self.desk.generation;
        let label = form_label(&args, it.as_ref());
        self.status = format!("{item}: {label} in {} s · u or Undo on the card to take it back", HOLD.as_secs());
        self.desk.held = Some(Held { item, args, label, due: Instant::now() + HOLD, generation });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOLD).await;
            let _ = this.update(cx, |v, cx| {
                if let Some(h) = v.desk.held.take_if(|h| h.generation == generation) {
                    v.send_answer(h, cx);
                }
                cx.notify();
            });
        })
        .detach();
        // The countdown on the card.
        cx.spawn(async move |this, cx| {
            for _ in 0..HOLD.as_secs() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let Ok(still) = this.update(cx, |v, cx| {
                    cx.notify();
                    v.desk.held.as_ref().is_some_and(|h| h.generation == generation)
                }) else {
                    return;
                };
                if !still {
                    return;
                }
            }
        })
        .detach();
    }

    /// Undo: the held answer is not sent.
    pub(super) fn undo_answer(&mut self) {
        match self.desk.held.take() {
            Some(h) => self.status = format!("{}: not sent ({})", h.item, h.label),
            None => self.status = "Nothing held to undo".into(),
        }
    }

    fn send_answer(&mut self, h: Held, cx: &mut Context<Self>) {
        let Some(src) = self.fleet_source(&h.item.source) else { return };
        let addr = h.item.clone();
        self.desk.busy.insert(addr.clone());
        self.status = format!("{addr}: {}…", h.label);
        let pending = src.action(&addr.path, "answer", h.args);
        let label = h.label;
        self.run(cx, async move { pending.within(REPLY).await }, move |v, r, _| {
            v.desk.busy.remove(&addr);
            let line = match r {
                Ok(reply) if reply.accepted() => format!("{label}: {}", crate::remote::clean(&reply.message)),
                Ok(reply) => format!("{label} {}: {}", reply.status, crate::remote::clean(&reply.message)),
                Err(battleground_source::Error::Timeout) => format!("{label}: no reply in {} s; it may have happened", REPLY.as_secs()),
                Err(e) => format!("{label}: {}", crate::remote::clean(&e.to_string())),
            };
            v.status = format!("{addr}: {line}");
            v.desk.notes.insert(addr, line);
        });
    }

    /// The focused node's item, if it is one.
    fn focused_item(&self) -> Option<(NodeAddr, Item)> {
        let i = self.focused_node.and_then(|id| self.node_index(id))?;
        self.item_of(&self.nodes[i])
    }

    /// Ask for text in the palette (own words, send back) for an item.
    pub(super) fn ask_item_text(&mut self, item: NodeAddr, cmd: Cmd) {
        self.desk.asking = Some(item);
        let prompt = match cmd {
            Cmd::DeskSendBack => "Send back: what the agent should answer first",
            _ => "Your answer, in your words",
        };
        self.open_palette_asking(cmd, prompt);
    }

    /// The palette's ask line came back with `text` for [`Cmd::DeskOwnWords`]
    /// or [`Cmd::DeskSendBack`].
    pub(super) fn desk_typed(&mut self, cmd: Cmd, text: String, cx: &mut Context<Self>) {
        let target = self.desk.asking.take().or_else(|| self.focused_item().map(|(a, _)| a));
        let Some(item) = target else {
            self.status = "Focus a decision card first".into();
            return;
        };
        let text = text.trim().to_string();
        if text.is_empty() {
            self.status = "Nothing typed; nothing sent".into();
            return;
        }
        let args = match cmd {
            Cmd::DeskSendBack => json!({"form": "send_back", "question": text}),
            _ => json!({"form": "own_words", "text": text}),
        };
        self.hold_answer(item, args, cx);
    }

    /// Plain keys on a focused card. Returns whether the key was the card's.
    pub(super) fn handle_desk_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some((addr, it)) = self.focused_item() else { return false };
        let form = |f: &str| json!({ "form": f });
        let open = it.needs_answer();
        match key {
            "u" => self.undo_answer(),
            "a" if open => self.hold_answer(addr, form("accept_recommendation"), cx),
            "w" if open => self.ask_item_text(addr, Cmd::DeskOwnWords),
            "r" if open => self.ask_item_text(addr, Cmd::DeskSendBack),
            "s" => self.hold_answer(addr, form("close_stale"), cx),
            "d" => self.hold_answer(addr, form("decide_yourself"), cx),
            k if open && k.len() == 1 && k.chars().all(|c| c.is_ascii_digit()) => {
                let n: usize = k.parse().unwrap_or(0);
                match n.checked_sub(1).and_then(|k| it.options.get(k)) {
                    Some(o) => self.hold_answer(addr, json!({"form": "choose_option", "option": o.label}), cx),
                    None => self.status = format!("{addr} has {} options", it.options.len()),
                }
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// `bgr open desk:item/<id>`: fly to its card.
    pub(super) fn fly_to_item(&mut self, item: &NodeAddr, cx: &mut Context<Self>) {
        match self.fleet.nodes.get(item).copied().filter(|id| self.node_index(*id).is_some()) {
            Some(id) => {
                self.fly_to_node(id, cx);
                self.status = format!("{item}");
            }
            None => self.status = format!("{item}: not open on the desk (answered, or not yours)"),
        }
    }

    /// Fly to a Desk source's region, on the Home canvas. False when the
    /// source is no desk.
    pub(super) fn go_to_desk(&mut self, source: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_desk(source) {
            return false;
        }
        let Some((pos, area)) = self.desk.regions.iter().find(|r| r.source == source).map(|r| (r.pos, r.size)) else {
            self.status = format!("{}: not connected yet", crate::remote::clean(source));
            return true;
        };
        self.restore_maximized();
        if self.project.is_some() {
            self.switch_project(None, cx);
        }
        let target = self.framing(point(pos.x - 40., pos.y - 40.), (area.width + 80., area.height + 80.));
        self.flight = Some(CameraFlight::new(self.camera, target));
        self.status = format!("{} decisions", crate::remote::clean(source));
        true
    }

    /// The Desk regions, under the nodes.
    pub(super) fn render_desk_regions(&self) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let accent = c(pal::accent());
        let mut out = Vec::new();
        for r in &self.desk.regions {
            let p = self.camera.world_to_screen(r.pos);
            let mut summary = vec![(format!("{} open", r.open), pal::dim())];
            if r.to_answer > 0 {
                summary.push((format!("{} for you", r.to_answer), pal::fail()));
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
                    .when(r.open == 0, |d| {
                        d.child(div().px(px(14. * z)).pt(px(20. * z)).font_family(MONO).text_size(px(13. * z)).text_color(c(pal::faint())).child("Nothing is waiting on you."))
                    })
                    .into_any_element(),
            );
        }
        out
    }

    /// An item card's body: what is asked, the options, the recommendation,
    /// and the answers (held for 5 s with Undo).
    pub(super) fn item_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |fs: f32, col: u32| div().font_family(MONO).text_size(px(fs * z)).text_color(c(col));
        let Some((addr, it)) = self.item_of(&self.nodes[i]) else {
            return div().flex_1().p(u(14.)).child(mono(12., pal::dim()).child("no longer on the desk")).into_any_element();
        };
        let clean = |s: &str| crate::remote::clean(s);
        let now = now_secs();
        let open = it.needs_answer();
        let sent_back = it.state == "sent_back";
        let held = self.desk.held.as_ref().filter(|h| h.item == addr).cloned();
        let busy = self.desk.busy.contains(&addr);

        // Meta: urgency, blocks, deadline, who and when.
        let chip = move |t: String, col: Hsla, solid: bool| {
            div().flex_none().px(u(6.)).rounded(u(4.)).text_size(px(11. * z)).font_family(MONO).when(solid, |d| d.bg(col.opacity(0.85)).text_color(c(crate::theme::t().on_color))).when(!solid, |d| d.border_1().border_color(col.opacity(0.6)).text_color(col)).child(t)
        };
        let mut meta: Vec<AnyElement> = vec![chip(it.urgency.clone(), urgency_color(&it.urgency), it.urgency == "urgent").into_any_element()];
        if it.blocks_orchestrator {
            meta.push(chip("blocks its orchestrator".into(), c(pal::timeout()), false).into_any_element());
        }
        if let Some(d) = it.deadline() {
            let left = d - now;
            let col = if left < 300. { pal::fail() } else { pal::timeout() };
            meta.push(chip(if left > 0. { format!("due in {}", text::duration(left)) } else { "past due".into() }, c(col), left < 300.).into_any_element());
        } else if let Some(left) = text::num(&it.deadline_remaining_s) {
            meta.push(chip(format!("paused · {} left", text::duration(left)), c(pal::faint()), false).into_any_element());
        }
        if sent_back {
            meta.push(chip("sent back".into(), c(pal::faint()), false).into_any_element());
        }
        let age = text::duration(now - it.created());
        let who = mono(11., pal::dim()).truncate().child(clean(&format!("{} · {} ago", it.filer, age)));

        // Options: a click chooses one (held).
        let rec = it.recommended_option().map(|o| o.label.clone());
        let mut opts: Vec<AnyElement> = Vec::new();
        for (k, o) in it.options.iter().enumerate().take(9) {
            let is_rec = rec.as_deref() == Some(o.label.as_str());
            let chosen = held.as_ref().is_some_and(|h| h.args.get("option").and_then(Value::as_str) == Some(o.label.as_str()) || (is_rec && h.args.get("form").and_then(Value::as_str) == Some("accept_recommendation")));
            let label = o.label.clone();
            let a = addr.clone();
            let row = div()
                .flex()
                .gap(u(8.))
                .items_start()
                .px(u(8.))
                .py(u(5.))
                .rounded(u(6.))
                .border_1()
                .border_color(c(if chosen { pal::run() } else if is_rec { pal::accent() } else { pal::line() }))
                .bg(if chosen { chosen_bg() } else { c(pal::panel2()) })
                .child(mono(11., pal::faint()).flex_none().child(format!("{}", k + 1)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5 * z))
                        .text_color(c(pal::text()))
                        .child(clean(&o.label))
                        .when_some(o.detail.clone(), |d, det| d.child(div().text_size(px(11. * z)).text_color(c(pal::dim())).child(clean(&det)))),
                )
                .when(is_rec, |d| d.child(mono(10.5, pal::accent()).flex_none().child("recommended")))
                .when(open, |d| {
                    d.cursor_pointer().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.hold_answer(a.clone(), json!({"form": "choose_option", "option": label}), cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                });
            opts.push(row.into_any_element());
        }

        // The conversation, when it was sent back.
        let msgs: Vec<AnyElement> = it
            .messages
            .iter()
            .rev()
            .take(2)
            .rev()
            .map(|m| mono(11., if m.kind == "question" { pal::timeout() } else { pal::ok() }).flex_none().whitespace_normal().line_clamp(2).child(clean(&format!("{} {}: {}", if m.kind == "question" { "→" } else { "←" }, m.author, m.body))).into_any_element())
            .collect();

        // Buttons.
        let btn = move |label: &str, keyc: &str, primary: bool| {
            div()
                .flex_none()
                .px(u(9.))
                .py(u(4.))
                .rounded(u(6.))
                .border_1()
                .border_color(c(if primary { pal::run() } else { pal::line() }))
                .bg(c(if primary { pal::run() } else { pal::panel2() }))
                .text_size(px(11.5 * z))
                .text_color(c(if primary { crate::theme::t().on_color } else { pal::text() }))
                .when(primary, |d| d.font_weight(FontWeight::SEMIBOLD))
                .cursor_pointer()
                .whitespace_nowrap()
                .flex()
                .gap(u(5.))
                .child(label.to_string())
                .child(div().opacity(0.6).child(keyc.to_string()))
        };
        type Act = fn(&mut CanvasView, NodeAddr, &mut Context<CanvasView>);
        let mut acts: Vec<(&str, &str, bool, Act)> = Vec::new();
        if open {
            acts.push(("Accept", "a", true, |v, a, cx| v.hold_answer(a, json!({"form": "accept_recommendation"}), cx)));
            acts.push(("Own words…", "w", false, |v, a, _| v.ask_item_text(a, Cmd::DeskOwnWords)));
            acts.push(("Send back…", "r", false, |v, a, _| v.ask_item_text(a, Cmd::DeskSendBack)));
        }
        if it.has_action("answer") {
            acts.push(("Stale", "s", false, |v, a, cx| v.hold_answer(a, json!({"form": "close_stale"}), cx)));
            acts.push(("Agent decides", "d", false, |v, a, cx| v.hold_answer(a, json!({"form": "decide_yourself"}), cx)));
        }
        let buttons: Vec<AnyElement> = acts
            .into_iter()
            .map(|(label, k, primary, f)| {
                let a = addr.clone();
                btn(label, k, primary)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            f(v, a.clone(), cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            })
            .collect();

        // The footer: a held answer and Undo, an answer on its way, the last reply, or the buttons.
        let footer = if let Some(h) = &held {
            let left = h.due.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u64;
            div()
                .flex()
                .items_center()
                .gap(u(8.))
                .px(u(10.))
                .py(u(6.))
                .rounded(u(6.))
                .bg(chosen_bg())
                .border_1()
                .border_color(c(pal::run()))
                .child(mono(12., pal::text()).flex_1().min_w_0().truncate().child(clean(&format!("{} in {left} s", h.label))))
                .child(btn("Undo", "u", true).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _: &MouseDownEvent, _, cx| {
                        v.undo_answer();
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
                .into_any_element()
        } else if busy {
            mono(12., pal::dim()).child("sending…").into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(u(6.))
                .when_some(self.desk.notes.get(&addr).cloned(), |d, n| d.child(mono(11., pal::dim()).truncate().child(n)))
                .when(sent_back && !open, |d| d.child(mono(11., pal::faint()).child(clean(&format!("with {}: waiting for its reply", it.filer)))))
                .child(div().flex().flex_wrap().gap(u(6.)).children(buttons))
                .into_any_element()
        };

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
            .child(div().flex_none().flex().items_center().gap(u(6.)).children(meta).child(div().flex_1().min_w_0().child(who)))
            // The middle is clipped when it doesn't fit; nothing in it shrinks
            // into its neighbours. The footer always shows.
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(u(8.))
                    .child(div().flex_none().text_size(px(13. * z)).text_color(c(pal::text())).whitespace_normal().line_clamp(4).child(clean(&it.question)))
                    .child(div().flex_none().flex().flex_col().gap(u(5.)).children(opts))
                    .when(!it.recommendation_reason.is_empty(), |d| d.child(mono(11., pal::accent()).flex_none().whitespace_normal().line_clamp(2).child(clean(&format!("why recommended: {}", it.recommendation_reason)))))
                    .when(!it.blocks.is_empty(), |d| d.child(mono(11., pal::dim()).flex_none().truncate().child(clean(&format!("blocks: {}", it.blocks)))))
                    .children(msgs),
            )
            .child(div().flex_none().child(footer))
            .into_any_element()
    }

    /// A new item filed (or one coming back from its agent): say so.
    pub(super) fn desk_update(&mut self, src: &str, it: &Item, known: bool) {
        if !self.is_desk(src) || !it.needs_answer() {
            return;
        }
        let what = if known { "back with you" } else { "new decision" };
        self.status = crate::remote::clean(&format!("{src}: {what} · {} ({})", it.title, it.urgency));
    }
}

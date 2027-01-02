//! A Desk source's items on the canvas (`docs/design/desk.md`): agent-desk's
//! decision queue as cards in desk widgets (`widgets.rs`), each answerable
//! in place. The app connects without a token, so through
//! Tailscale Serve it is the queue's owner (agent-desk KTD13).
//!
//! - **One card per active item** (open or sent back), urgent first, then the
//!   oldest, in a grid as wide as the widget. Nothing is stored but the
//!   widget: the grid is recomputed from the source's model and the
//!   widget's filter.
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
//!   agent decide, `u` undo, `o` open its page in the browser.
//! - **Kinds** (agent-desk's attention queue): an FYI or a reminder shows its
//!   note, no options, and only Stale and Agent decides (agent-desk takes no
//!   other answer for them over the socket; the rest is done on the page). A
//!   snoozed item is dimmed, says until when, and neither needs the user nor
//!   counts as theirs until then, whatever `attention` the source sends.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use battleground_source::{Item, NodeAddr, text};
use gpui::{AnyElement, Context, FontWeight, Hsla, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};
use serde_json::{Value, json};

use super::fleetviz::pal;
use super::palette::Cmd;
use super::{CanvasView, Node};
use crate::terminal::Mono as _;
use crate::theme::Tone;
use crate::ui::chip::{Chip, Look};
use crate::ui::text::{TextSize, TextStyle as _};

/// A card, in world units.
pub const ITEM_W: f32 = 470.;
pub const ITEM_H: f32 = 430.;
pub const GAP: f32 = 28.;
/// Columns of cards in a desk widget with no width of its own.
pub const COLS: usize = 3;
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

#[derive(Default)]
pub struct Desk {
    pub held: Option<Held>,
    generation: u64,
    /// The item the palette's ask line is typing for.
    pub asking: Option<NodeAddr>,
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

pub(super) fn urgency_tone(u: &str) -> Tone {
    match u {
        "urgent" => Tone::Err,
        "low" => Tone::TextFaint,
        _ => Tone::Info,
    }
}

/// What became of a decision no longer on the desk (answered, withdrawn,
/// expired, closed), as one word; `None` while it is open or sent back.
/// Only one placed on its own is drawn then: the widgets show active ones.
pub(super) fn decided_word(it: &Item) -> Option<String> {
    (!it.is_active()).then(|| crate::remote::clean(&it.state.replace('_', " ")))
}

/// A decided decision's card body, instead of its question and buttons.
pub(super) fn decided_text(it: &Item) -> Option<String> {
    decided_word(it).map(|w| format!("{w} · no longer on the desk (⋯ → Back in its widgets clears it)"))
}

/// A non-decision's kind in a word for status lines (`fyi`, `reminder`);
/// `None` for a decision.
fn kind_word(it: &Item) -> Option<&'static str> {
    match it.kind.as_str() {
        _ if it.is_decision() => None,
        "fyi" => Some("fyi"),
        "reminder" => Some("reminder"),
        _ => Some("note"),
    }
}

/// A non-decision's chip: `FYI`, `Reminder`, or the kind as sent.
fn kind_label(it: &Item) -> Option<String> {
    match it.kind.as_str() {
        _ if it.is_decision() => None,
        "fyi" => Some("FYI".into()),
        "reminder" => Some("Reminder".into()),
        k => Some(crate::remote::clean(k)),
    }
}

/// Why an answer of `form` is not sent, if it isn't: agent-desk refuses
/// all but `close_stale` and `decide_yourself` on an FYI, a reminder or a
/// sent-back item, so the app says so instead of sending a refused action.
pub(super) fn refused_form(it: Option<&Item>, form: &str) -> Option<String> {
    let Some(it) = it else { return Some("no longer on the desk".into()) };
    let forms = it.answer_forms();
    if forms.contains(&form) {
        return None;
    }
    Some(if forms.is_empty() {
        "not yours to answer now".into()
    } else if let Some(k) = kind_word(it) {
        let what = match k {
            "fyi" => "an FYI",
            "reminder" => "a reminder",
            _ => "this item",
        };
        format!("{what} has no options to answer: s closes it as stale, d lets the agent decide, o opens its page to mark it done")
    } else {
        "sent back: only Stale or Agent decides until its agent replies".into()
    })
}

/// Every answer form is open: an open decision the owner may answer
/// (snoozed or not: answering early is allowed).
fn full_answer(it: &Item) -> bool {
    it.answer_forms().contains(&"accept_recommendation")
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

    /// The item behind a canvas node.
    pub(super) fn item_of(&self, n: &Node) -> Option<(NodeAddr, Item)> {
        let a = self.source_node_of(n).filter(|a| a.kind() == "item")?.clone();
        let it = self.fleet_model(&a.source)?.items.get(&a.path)?.clone();
        Some((a, it))
    }

    /// An item card needs the user while it is in their queue (open, theirs,
    /// not snoozed): a decision to answer, an FYI or a reminder to look at.
    /// Why, and since when (ms).
    pub(super) fn item_attention(&self, n: &Node) -> Option<(String, u64)> {
        let (_, it) = self.item_of(n)?;
        if !it.wants_owner() {
            return None;
        }
        let verb = kind_word(&it).unwrap_or("decide");
        let why = match &it.attention {
            Some(a) if !a.text.is_empty() => format!("{verb} · {}", a.text),
            _ => format!("{verb} · {}", it.title),
        };
        Some((crate::remote::clean(&why), (it.created() * 1000.) as u64))
    }

    /// Urgent, blocks an orchestrator, or has a deadline: queued with the
    /// blocked terminals. Never while snoozed.
    pub(super) fn item_pressing(&self, n: &Node) -> bool {
        self.item_of(n).is_some_and(|(_, it)| it.wants_owner() && it.attention.is_some())
    }

    /// Hold an answer (5 s, Undo), then send it.
    pub(super) fn hold_answer(&mut self, item: NodeAddr, args: Value, cx: &mut Context<Self>) {
        let it = self.fleet_model(&item.source).and_then(|m| m.items.get(&item.path).cloned());
        let form = args.get("form").and_then(Value::as_str).unwrap_or("");
        if let Some(why) = refused_form(it.as_ref(), form) {
            self.status = format!("{item}: {why}");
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
        let open = full_answer(&it);
        let digit = key.len() == 1 && key.chars().all(|c| c.is_ascii_digit());
        match key {
            "u" => self.undo_answer(),
            "o" => self.open_item_page(&addr, cx),
            // An FYI or a reminder: say why instead of sending what agent-desk refuses.
            "a" | "w" | "r" if !it.is_decision() => self.status = format!("{addr}: {}", refused_form(Some(&it), "accept_recommendation").unwrap_or_default()),
            _ if digit && !it.is_decision() => self.status = format!("{addr}: {}", refused_form(Some(&it), "choose_option").unwrap_or_default()),
            "a" if open => self.hold_answer(addr, form("accept_recommendation"), cx),
            "w" if open => self.ask_item_text(addr, Cmd::DeskOwnWords),
            "r" if open => self.ask_item_text(addr, Cmd::DeskSendBack),
            "s" => self.hold_answer(addr, form("close_stale"), cx),
            "d" => self.hold_answer(addr, form("decide_yourself"), cx),
            k if open && digit => {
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
        match self.source_node_index(item).map(|i| self.nodes[i].id) {
            Some(id) => {
                self.fly_to_node(id, cx);
                self.status = format!("{item}");
            }
            None => self.status = format!("{item}: not on the canvas (answered, not yours, or filtered out)"),
        }
    }

    /// Open an item's page on the agent-desk web app in the browser: its
    /// `url`, else one made from the source's socket URL
    /// ([`Item::page_url`]). Snooze, move to the end and done are there.
    pub(super) fn open_item_page(&mut self, item: &NodeAddr, cx: &mut Context<Self>) {
        let Some(it) = self.fleet_model(&item.source).and_then(|m| m.items.get(&item.path).cloned()) else {
            self.status = format!("{item}: no longer on the desk");
            return;
        };
        let socket = self.fleet_source(&item.source).map(|s| s.describe());
        match it.page_url(socket.as_deref()) {
            Some(u) => {
                cx.open_url(&u);
                self.status = format!("{item}: opened {} in your browser", crate::remote::clean(&u));
            }
            None => self.status = format!("{item}: no page to open (the source sends no url, and isn't reached by a ws:// or wss:// URL)"),
        }
    }

    /// An item card's body: what is asked, the options, the recommendation,
    /// and the answers (held for 5 s with Undo).
    pub(super) fn item_body(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let z = self.camera.zoom;
        let u = |v: f32| px(v * z);
        let mono = move |size: TextSize, col: u32| div().mono().text_scaled(size, z).text_color(c(col));
        let Some((addr, it)) = self.item_of(&self.nodes[i]) else {
            return div().flex_1().p(u(14.)).child(mono(TextSize::Body, pal::dim()).child("no longer on the desk")).into_any_element();
        };
        // Decided while placed on its own: what became of it, not the question.
        if let Some(t) = decided_text(&it) {
            return div().flex_1().p(u(14.)).child(mono(TextSize::Body, pal::dim()).whitespace_normal().child(t)).into_any_element();
        }
        let clean = |s: &str| crate::remote::clean(s);
        let now = now_secs();
        let open = full_answer(&it);
        let decision = it.is_decision();
        let snoozed = it.snoozed_at(now);
        let sent_back = it.state == "sent_back";
        let held = self.desk.held.as_ref().filter(|h| h.item == addr).cloned();
        let busy = self.desk.busy.contains(&addr);

        // Meta: the kind (an FYI, a reminder), urgency, blocks, deadline, who and when.
        let look = |solid: bool| if solid { Look::Solid } else { Look::Outline };
        let mut meta: Vec<AnyElement> = Vec::new();
        if let Some(k) = kind_label(&it) {
            meta.push(Chip::new(k, c(pal::accent()), look(true)).zoom(z).build().into_any_element());
        }
        meta.push(Chip::new(it.urgency.clone(), urgency_color(&it.urgency), look(it.urgency == "urgent")).zoom(z).build().into_any_element());
        if it.blocks_orchestrator {
            meta.push(Chip::new("blocks its orchestrator", c(pal::timeout()), look(false)).zoom(z).build().into_any_element());
        }
        if let Some(d) = it.deadline() {
            let left = d - now;
            let col = if left < 300. { pal::fail() } else { pal::timeout() };
            meta.push(
                Chip::new(if left > 0. { format!("due in {}", text::duration(left)) } else { "past due".into() }, c(col), look(left < 300.)).zoom(z).build().into_any_element(),
            );
        } else if let Some(left) = text::num(&it.deadline_remaining_s) {
            meta.push(Chip::new(format!("paused · {} left", text::duration(left)), c(pal::faint()), look(false)).zoom(z).build().into_any_element());
        }
        if sent_back {
            meta.push(Chip::new("sent back", c(pal::faint()), look(false)).zoom(z).build().into_any_element());
        }
        let age = text::duration(now - it.created());
        let who = mono(TextSize::Small, pal::dim()).truncate().child(clean(&format!("{} · {} ago", it.filer, age)));
        // Snoozed (until when, local time) or pushed back (how long ago).
        let deferred = match (it.deferred_until(), it.deferred_at()) {
            (Some(t), at) if snoozed => Some(format!(
                "snoozed until {}{}",
                text::clock(t, self.fleet.tz_offset, now),
                at.map(|a| format!(" · pushed back {} ago", text::duration((now - a).max(0.)))).unwrap_or_default()
            )),
            (_, Some(a)) => Some(format!("pushed back {} ago", text::duration((now - a).max(0.)))),
            _ => None,
        };

        // Options: a click chooses one (held). An FYI or a reminder has none (and takes no choice).
        let rec = it.recommended_option().map(|o| o.label.clone());
        let mut opts: Vec<AnyElement> = Vec::new();
        for (k, o) in it.options.iter().enumerate().take(9).filter(|_| decision) {
            let is_rec = rec.as_deref() == Some(o.label.as_str());
            let chosen = held.as_ref().is_some_and(|h| {
                h.args.get("option").and_then(Value::as_str) == Some(o.label.as_str()) || (is_rec && h.args.get("form").and_then(Value::as_str) == Some("accept_recommendation"))
            });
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
                .border_color(c(if chosen {
                    pal::run()
                } else if is_rec {
                    pal::accent()
                } else {
                    pal::line()
                }))
                .bg(if chosen { chosen_bg() } else { c(pal::panel2()) })
                .child(mono(TextSize::Small, pal::faint()).flex_none().child(format!("{}", k + 1)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_scaled(TextSize::Lead, z)
                        .text_color(c(pal::text()))
                        .child(clean(&o.label))
                        .when_some(o.detail.clone(), |d, det| d.child(div().text_scaled(TextSize::Small, z).text_color(c(pal::dim())).child(clean(&det)))),
                )
                .when(is_rec, |d| d.child(mono(TextSize::Caption, pal::accent()).flex_none().child("recommended")))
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
            .map(|m| {
                mono(TextSize::Small, if m.kind == "question" { pal::timeout() } else { pal::ok() })
                    .flex_none()
                    .whitespace_normal()
                    .line_clamp(2)
                    .child(clean(&format!("{} {}: {}", if m.kind == "question" { "→" } else { "←" }, m.author, m.body)))
                    .into_any_element()
            })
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
                .text_scaled(TextSize::Meta, z)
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
        // Every card: its page on the web app (snooze, move to the end, done are there).
        acts.push(("Open in browser", "o", false, |v, a, cx| v.open_item_page(&a, cx)));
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
                .child(mono(TextSize::Body, pal::text()).flex_1().min_w_0().truncate().child(clean(&format!("{} in {left} s", h.label))))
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
            mono(TextSize::Body, pal::dim()).child("sending…").into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(u(6.))
                .when_some(self.desk.notes.get(&addr).cloned(), |d, n| d.child(mono(TextSize::Small, pal::dim()).truncate().child(n)))
                .when(sent_back && !open, |d| d.child(mono(TextSize::Small, pal::faint()).child(clean(&format!("with {}: waiting for its reply", it.filer)))))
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
            // Snoozed: dimmed until it is back in the queue.
            .when(snoozed, |d| d.opacity(0.55))
            .child(div().flex_none().flex().items_center().gap(u(6.)).children(meta).child(div().flex_1().min_w_0().child(who)))
            .when_some(deferred, |d, t| d.child(mono(TextSize::Small, pal::faint()).flex_none().truncate().child(t)))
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
                    // A decision asks its question; an FYI or a reminder shows its note as text.
                    .child(if decision {
                        div().flex_none().text_scaled(TextSize::Title, z).text_color(c(pal::text())).whitespace_normal().line_clamp(4).child(clean(&it.question))
                    } else {
                        div().flex_none().text_scaled(TextSize::Body, z).text_color(c(pal::text())).whitespace_normal().line_clamp(10).child(clean(&it.question))
                    })
                    .child(div().flex_none().flex().flex_col().gap(u(5.)).children(opts))
                    .when(decision && !it.recommendation_reason.is_empty(), |d| {
                        d.child(
                            mono(TextSize::Small, pal::accent())
                                .flex_none()
                                .whitespace_normal()
                                .line_clamp(2)
                                .child(clean(&format!("why recommended: {}", it.recommendation_reason))),
                        )
                    })
                    .when(!it.blocks.is_empty(), |d| d.child(mono(TextSize::Small, pal::dim()).flex_none().truncate().child(clean(&format!("blocks: {}", it.blocks)))))
                    .children(msgs),
            )
            .child(div().flex_none().child(footer))
            .into_any_element()
    }

    /// A new item filed (or one coming back from its agent): say so.
    pub(super) fn desk_update(&mut self, src: &str, it: &Item, known: bool) {
        if !self.is_desk(src) || !it.wants_owner() {
            return;
        }
        let what = match (known, kind_word(it)) {
            (true, _) => "back with you".to_string(),
            (false, Some(k)) => format!("new {k}"),
            (false, None) => "new decision".to_string(),
        };
        self.status = crate::remote::clean(&format!("{src}: {what} · {} ({})", it.title, it.urgency));
    }
}

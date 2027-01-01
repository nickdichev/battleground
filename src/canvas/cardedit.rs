//! Typing into cards where they are: a note's or blocked card's text, a
//! todo item's words, a new item at the bottom of a todo list. Enter
//! saves (on a new item: saves and opens the next one), Esc leaves it as
//! it was, a click elsewhere saves. ⇧Enter is a new line in a card's text.

use battleground_state::{CardChange, CardRef, keys, ops};
use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};

use super::{CanvasView, Node, NodeKind};
use crate::theme;

/// What is being typed into.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Editing {
    /// The whole text (notes, blocked cards).
    Body,
    /// Todo item `k`'s words.
    Item(usize),
    /// A new item at the bottom of a todo list.
    NewItem,
}

pub struct CardEdit {
    /// Node id.
    pub node: usize,
    pub what: Editing,
    pub text: String,
    /// The card was just made for this: its text so far is a stand-in.
    fresh: bool,
}

impl CanvasView {
    /// Start typing into a card (saving any other card being typed into).
    pub(super) fn edit_card(&mut self, node_id: usize, what: Editing, cx: &mut Context<Self>) {
        self.commit_card_edit(cx);
        let Some(ni) = self.node_index(node_id) else { return };
        let NodeKind::Card { ref body, .. } = self.nodes[ni].kind else { return };
        let text = match what {
            Editing::Body => body.clone(),
            Editing::Item(k) => ops::items(body).get(k).map(|(_, t)| t.to_string()).unwrap_or_default(),
            Editing::NewItem => String::new(),
        };
        self.node_menu = None;
        self.set_focused_node(Some(node_id));
        self.card_edit = Some(CardEdit { node: node_id, what, text, fresh: false });
    }

    /// A card made to be typed into (⌘B, a new note or todo card): once it
    /// is on the canvas, start typing into it with nothing typed yet.
    pub(super) fn edit_when_made(&mut self, card: CardRef, what: Editing) {
        self.card_edit_pending = Some((card, what));
    }

    /// After the documents are read: a card waiting to be typed into is here.
    pub(super) fn start_pending_edit(&mut self, cx: &mut Context<Self>) {
        let Some((card, what)) = &self.card_edit_pending else { return };
        let Some(id) = self.nodes.iter().find(|n| n.card.as_ref() == Some(card)).map(|n| n.id) else { return };
        let what = *what;
        self.card_edit_pending = None;
        self.edit_card(id, what, cx);
        if let Some(e) = &mut self.card_edit {
            e.fresh = true;
            if what == Editing::Body {
                e.text.clear();
            }
        }
    }

    /// Save what was typed. An emptied item is taken out; an emptied
    /// text, or a just-made card left empty, keeps what it had.
    pub(super) fn commit_card_edit(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.card_edit.take() else { return };
        let Some(ni) = self.node_index(e.node) else { return };
        let (Some(card), NodeKind::Card { body, .. }) = (self.nodes[ni].card.clone(), &self.nodes[ni].kind) else { return };
        let text = e.text.trim_end().to_string();
        let change = match e.what {
            Editing::Body if text.trim().is_empty() || &text == body => None,
            Editing::Body => {
                // Shown at once; the documents confirm (or put it back).
                if let NodeKind::Card { body, .. } = &mut self.nodes[ni].kind {
                    *body = text.clone();
                }
                Some(CardChange::Text(text))
            }
            Editing::Item(k) => {
                let Some((was, nth)) = ops::item_ref(body, k) else { return };
                let words = text.trim();
                if words == was { None } else { Some(CardChange::EditItem { text: was, k: nth, new: (!words.is_empty()).then(|| words.to_string()) }) }
            }
            Editing::NewItem if text.trim().is_empty() => None,
            Editing::NewItem => Some(CardChange::AddItem { text: text.trim().to_string(), token: keys::new_token() }),
        };
        if let Some(ch) = change {
            self.change_cards(vec![(card, Some(ch))], cx);
        }
    }

    /// Keys while typing into a card. Returns false for a key it leaves to
    /// the canvas (⌘K and other ⌘/⌃ keys, after saving).
    pub(super) fn handle_card_edit_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(e) = &mut self.card_edit else { return false };
        let m = &ks.modifiers;
        match ks.key.as_str() {
            "escape" => {
                self.status = match (e.what, e.fresh) {
                    (Editing::NewItem, _) => "Done adding items".into(),
                    (_, true) => "Card made · click its text to write in it".into(),
                    _ => "Left as it was".into(),
                };
                self.card_edit = None;
            }
            "enter" if m.shift && e.what == Editing::Body => e.text.push('\n'),
            "enter" => {
                let (node, what) = (e.node, e.what);
                self.commit_card_edit(cx);
                // A list: straight on to the next item.
                if what == Editing::NewItem {
                    self.card_edit = Some(CardEdit { node, what, text: String::new(), fresh: false });
                }
            }
            "backspace" if m.platform => e.text.clear(),
            "backspace" if m.alt => {
                let keep = e.text.trim_end().rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
                e.text.truncate(keep);
            }
            "backspace" => {
                e.text.pop();
            }
            "v" if m.platform => {
                if let Some(t) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    // An item is one line.
                    let t = if e.what == Editing::Body { t } else { t.replace(['\n', '\r'], " ") };
                    e.text.push_str(&t);
                }
            }
            _ if m.platform || m.control => {
                self.commit_card_edit(cx);
                return false;
            }
            "tab" => {}
            _ => {
                if let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) {
                    e.text.push_str(ch);
                }
            }
        }
        true
    }

    /// The text being typed, with its caret, or a hint while it is empty.
    pub(super) fn edit_field(&self, node_id: usize, what: Editing, hint: &str) -> Option<AnyElement> {
        let e = self.card_edit.as_ref().filter(|e| e.node == node_id && e.what == what)?;
        // At the card's text size (the header stays as it is).
        let z = self.camera.zoom * self.card_scale(node_id);
        let caret = || div().flex_none().w(px(1.5 * z)).h(px(14. * z)).bg(rgb(theme::t().accent));
        let lines: Vec<&str> = if e.text.is_empty() { vec![""] } else { e.text.split('\n').collect() };
        let last = lines.len() - 1;
        let field = div().flex_1().min_w(px(0.)).flex().flex_col().children(lines.into_iter().enumerate().map(|(k, l)| {
            div()
                .flex()
                .items_center()
                .min_h(px(16. * z))
                .when(e.text.is_empty(), |d| d.child(caret()).child(div().text_color(rgb(theme::t().text_faint)).child(hint.to_string())))
                .when(!e.text.is_empty(), |d| d.child(l.to_string()).when(k == last, |d| d.child(caret())))
        }));
        Some(field.into_any_element())
    }

    /// Under a todo list: "+ Add item", or the new item being typed.
    pub(super) fn add_item_row(&self, node_id: usize, cx: &mut Context<Self>) -> AnyElement {
        // At the card's text size (the header stays as it is).
        let z = self.camera.zoom * self.card_scale(node_id);
        let faint = rgb(theme::t().text_faint);
        let box_ = |d: gpui::Div| d.flex_none().size(px(14. * z)).mt(px(2. * z)).rounded(px(3. * z)).border_1().border_color(faint).border_dashed();
        match self.edit_field(node_id, Editing::NewItem, "New item · Enter adds · Esc stops") {
            Some(field) => div().flex().gap(px(6. * z)).child(box_(div())).child(field).into_any_element(),
            None => div()
                .flex()
                .items_center()
                .gap(px(6. * z))
                .text_color(faint)
                .cursor_pointer()
                .hover(|d| d.text_color(rgb(theme::t().text_dim)))
                .child(div().w(px(14. * z)).flex().justify_center().child("+"))
                .child("Add item")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.edit_card(node_id, Editing::NewItem, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        }
    }

    /// A note's or blocked card's text: click it to type into it.
    pub(super) fn card_text(&self, node_id: usize, body: &str, blocked: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let hint = if blocked { "Why is it blocked? · Enter saves · ⇧Enter new line" } else { "Write something · Enter saves · ⇧Enter new line" };
        if let Some(field) = self.edit_field(node_id, Editing::Body, hint) {
            return vec![field];
        }
        let text = div().flex().flex_col().cursor_text().children(body.lines().map(|l| div().min_h(px(4.)).child(l.to_string()))).on_mouse_down(
            MouseButton::Left,
            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                v.edit_card(node_id, Editing::Body, cx);
                cx.stop_propagation();
                cx.notify();
            }),
        );
        vec![text.into_any_element()]
    }
}

/// The text size a card's body is laid out for: its gaps, boxes and
/// guessed line heights are given at this size and scale with its own.
pub const CARD_TEXT: f32 = 13.;

/// A card's text size in points: its own, else `base` (the configured
/// `font` size).
pub(super) fn card_points(n: &Node, base: f32) -> f32 {
    n.font.unwrap_or(base)
}

/// Rough height of a card's text lines, in world units (at 13 pt, a 20 px
/// line and 7.4 px characters, times `scale`; wrapped at `width`): enough
/// that nothing is cut off.
fn text_height(lines: &[&str], width: f32, scale: f32) -> f32 {
    let line = 20. * scale;
    let per_line = ((width / (7.4 * scale)).floor() as usize).max(1);
    lines.iter().map(|l| (l.chars().count().max(1)).div_ceil(per_line) as f32 * line).sum()
}

/// The height card `n` needs to show all it holds (and what is being typed
/// into it) at its text size, and never less than the size it was given.
/// `base`: the configured text size. `None`: not a card, or minimized.
pub(super) fn card_fit_height(n: &Node, editing: Option<&CardEdit>, base: f32) -> Option<f32> {
    let (NodeKind::Card { body, todo }, false) = (&n.kind, n.minimized) else { return None };
    let editing = editing.filter(|e| e.node == n.id);
    let s = card_points(n, base) / CARD_TEXT;
    let w = n.size.width;
    let content = if *todo {
        let mut rows: Vec<String> = ops::items(body).iter().map(|(_, t)| t.to_string()).collect();
        if let Some(e) = editing {
            match e.what {
                Editing::Item(k) if k < rows.len() => rows[k] = e.text.clone(),
                Editing::NewItem => rows.push(e.text.clone()),
                _ => {}
            }
        }
        // "+ Add item" when no new item is being typed.
        if !editing.is_some_and(|e| e.what == Editing::NewItem) {
            rows.push("Add item".into());
        }
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        // Box and × take ~44 of the width; rows are 2 taller than a line, 4 apart.
        text_height(&refs, w - 64. * s, s) + rows.len() as f32 * 6. * s
    } else {
        let text = match editing {
            Some(e) if e.what == Editing::Body => {
                if e.text.is_empty() {
                    "Why is it blocked? · Enter saves · ⇧Enter new line".to_string()
                } else {
                    e.text.clone()
                }
            }
            _ => body.clone(),
        };
        let lines: Vec<&str> = text.split('\n').collect();
        text_height(&lines, w - 20. * s, s) + lines.len() as f32 * 4. * s
    };
    // The body's padding, and a little to spare.
    let need = super::HEADER_H + 20. * s + content + 8. * s;
    let given = n.saved.size.map(|g| g.height).unwrap_or(super::hosts::CARD_SIZE.1);
    Some(given.max(need))
}

impl CanvasView {
    /// A card's body scale: its text size over the size it is laid out for.
    pub(super) fn card_scale(&self, node_id: usize) -> f32 {
        let base = crate::terminal::base_font_size();
        self.node_index(node_id).map(|ni| card_points(&self.nodes[ni], base) / CARD_TEXT).unwrap_or(1.)
    }

    /// Cards grow to show all they hold at their text size (and what is
    /// being typed into them); they never shrink below the size they were
    /// given, and the height they grew to is never saved as their size.
    pub(super) fn fit_cards(&mut self) {
        let base = crate::terminal::base_font_size();
        for i in 0..self.nodes.len() {
            let Some(h) = card_fit_height(&self.nodes[i], self.card_edit.as_ref(), base) else { continue };
            if (self.nodes[i].size.height - h).abs() > 0.5 && self.drag.is_none() {
                self.nodes[i].size.height = h;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::sync::{card_changes, card_from_data};
    use super::*;
    use battleground_state::doc;
    use battleground_state::ops::{Cur, Edit, card_set};
    use gpui::{point, size};
    use serde_json::{Value, json};

    fn card() -> Node {
        Node::new(1, String::new(), NodeKind::Card { body: String::new(), todo: false }, point(0., 0.), size(1., 1.), crate::theme::Tone::CardYellow)
    }

    /// Card 1 of a `bg-cards` document, as the canvas reads it, then fitted
    /// as a frame fits it (the configured size: 13).
    fn read(v: &Value, n: &mut Node) {
        let d = doc::cards(v).into_iter().find(|d| d.n == 1).expect("card 1");
        card_from_data(n, &d, false);
        n.size.height = card_fit_height(n, None, 13.).expect("a card");
    }

    /// What a save writes, applied to the document.
    fn save(v: &Value, n: &Node) -> Value {
        let mut v = v.clone();
        for ch in card_changes(n) {
            if let Edit::Write(w, _) = card_set(Cur::new(1, &v), 1, &ch, 1).unwrap() {
                v = w;
            }
        }
        v
    }

    fn cards(c: Value) -> Value {
        json!({"bg": "cards", "v": 1, "next": 2, "cards": {"1": c}})
    }

    #[test]
    fn text_up_and_back_down_with_a_save_between_gets_the_height_back() {
        let todo = "[ ] wire the index\n[x] name rules\n[ ] write the tests for the whole of it, all of them";
        for c in [json!({"text": todo, "color": "blue", "w": 220, "h": 84}), json!({"text": "why it is blocked, at some length", "color": "red"})] {
            let mut v = cards(c);
            let mut n = card();
            read(&v, &mut n);
            let first = n.size.height;
            // Two steps up: it grows, and the save carries the size, not the height.
            n.font = Some(16.);
            n.size.height = card_fit_height(&n, None, 13.).unwrap();
            n.font = Some(24.);
            n.size.height = card_fit_height(&n, None, 13.).unwrap();
            assert!(n.size.height > first + 20., "{} > {first}", n.size.height);
            assert_eq!(card_changes(&n), vec![battleground_state::CardChange::Font(Some(24.))]);
            v = save(&v, &n);
            read(&v, &mut n);
            assert_eq!(n.font, Some(24.));
            assert!(n.size.height > first + 20.);
            // A move saves again, the card still grown: the height isn't saved either.
            assert!(card_changes(&n).is_empty());
            // Back to the configured size, saved: the height it had.
            n.font = None;
            v = save(&v, &n);
            read(&v, &mut n);
            assert_eq!(n.font, None);
            assert!(v["cards"]["1"].get("font").is_none());
            assert_eq!(n.size.height, first);
        }
    }

    #[test]
    fn a_size_the_user_gave_is_saved_and_then_the_least_it_is() {
        let mut v = cards(json!({"text": "a note"}));
        let mut n = card();
        read(&v, &mut n);
        n.size = size(300., 240.);
        n.user_sized = true;
        v = save(&v, &n);
        assert_eq!((v["cards"]["1"]["w"].as_f64(), v["cards"]["1"]["h"].as_f64()), (Some(300.), Some(240.)));
        n.user_sized = false;
        read(&v, &mut n);
        assert_eq!(n.size, size(300., 240.));
        // Bigger text than it holds: it grows; smaller again: back to 240.
        n.font = Some(48.);
        assert!(card_fit_height(&n, None, 13.).unwrap() >= 240.);
        n.font = Some(8.);
        assert_eq!(card_fit_height(&n, None, 13.), Some(240.));
    }

    #[test]
    fn the_fit_follows_the_text_size() {
        let mut n = card();
        read(&cards(json!({"text": "one line\nanother line\nand a third line of it"})), &mut n);
        let at = |n: &mut Node, pt: Option<f32>, base: f32| {
            n.font = pt;
            card_fit_height(n, None, base).unwrap()
        };
        let (small, default, large) = (at(&mut n, Some(9.), 13.), at(&mut n, None, 13.), at(&mut n, Some(28.), 13.));
        assert!(small <= default && default < large, "{small} {default} {large}");
        // No size of its own: the configured one.
        assert_eq!(at(&mut n, None, 28.), large);
    }
}

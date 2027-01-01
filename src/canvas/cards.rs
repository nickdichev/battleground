//! Archiving and deleting cards. Archived cards leave the canvas but stay in
//! their machine's `bg-cards`, listed at the bottom of the agents panel,
//! where they can be restored or deleted for good (× asks first: deleting
//! can't be undone).

use battleground_state::{CardChange, CardRef, keys, ops};
use gpui::{AnyElement, Context, Hsla, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};

use super::CanvasView;
use super::cardedit::Editing;
use super::hosts::card_color;
use crate::ui::confirm::{self, Act, Press, Target};
use crate::{remote, theme};

/// Items typed in one go: split on newlines or `;`.
pub fn todo_from_input(input: &str) -> String {
    input.split(['\n', ';']).map(str::trim).filter(|s| !s.is_empty()).map(|s| format!("[ ] {s}")).collect::<Vec<_>>().join("\n")
}

impl CanvasView {
    /// Cards to act on: the selected ones, else the focused one.
    pub(super) fn card_targets(&self) -> Vec<usize> {
        let is_card = |id: &usize| self.node_index(*id).is_some_and(|ni| self.nodes[ni].card.is_some());
        let selected: Vec<usize> = self.selected.iter().copied().filter(is_card).collect();
        if !selected.is_empty() {
            return selected;
        }
        self.focused_node.into_iter().filter(is_card).collect()
    }

    fn card_ids(&self, node_ids: &[usize]) -> Vec<CardRef> {
        node_ids.iter().filter_map(|&id| self.nodes[self.node_index(id)?].card.clone()).collect()
    }

    /// Change cards; the canvas follows the documents (and is read again
    /// if a change is refused, so nothing drawn early stays).
    pub(super) fn change_cards(&mut self, cards: Vec<(CardRef, Option<CardChange>)>, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            self.status = "Not connected to herdr-core yet".into();
            return;
        };
        let lanes: Vec<String> = cards.iter().map(|(c, _)| super::writes::card_lane(c)).collect();
        let machines: Vec<battleground_hcclient::Machine> = cards.iter().map(|(c, _)| c.machine.clone()).collect();
        self.run_write(
            cx,
            "a card",
            &lanes,
            async move {
                for (c, ch) in cards {
                    match ch {
                        Some(ch) => s.update_card(&c, ch).await?,
                        None => s.remove_card(&c).await?,
                    }
                }
                Ok::<(), battleground_state::Error>(())
            },
            move |v, r, cx| {
                if let Err(e) = r {
                    v.status = format!("card: {}", remote::clean(&e.to_string()));
                    v.stop_quitting();
                    v.canvas_dirty = true;
                    let mut done = Vec::new();
                    for m in machines {
                        if !done.contains(&m) {
                            done.push(m.clone());
                            v.refresh_cards(m, cx);
                        }
                    }
                }
            },
        );
    }

    /// Hide cards from the canvas (the documents' change removes the nodes).
    pub(super) fn archive_cards(&mut self, node_ids: Vec<usize>, cx: &mut Context<Self>) {
        let cards = self.card_ids(&node_ids);
        if cards.is_empty() {
            self.status = "Focus or select a card first".into();
            return;
        }
        self.status = format!("Archived {} — restore from the agents panel (⌘\\)", plural(cards.len()));
        self.change_cards(cards.into_iter().map(|c| (c, Some(CardChange::Archived(true)))).collect(), cx);
    }

    pub(super) fn delete_cards(&mut self, node_ids: Vec<usize>, cx: &mut Context<Self>) {
        let cards = self.card_ids(&node_ids);
        if cards.is_empty() {
            self.status = "Focus or select a card first".into();
            return;
        }
        self.status = format!("Deleted {}", plural(cards.len()));
        self.change_cards(cards.into_iter().map(|c| (c, None)).collect(), cx);
    }

    /// An archived card's ×: deletes it for good after a second click on
    /// the same card (Esc or a click elsewhere cancels).
    fn archived_delete_click(&mut self, card: CardRef, cx: &mut Context<Self>) {
        let asks = confirm::needs_confirm(Act::Delete, &[Target::Card]);
        if asks && self.archived_confirm.press(Act::Delete, vec![card.clone()], false) == Press::Armed {
            self.status = "Deleting this card can't be undone · click delete? again, or Esc".into();
            return;
        }
        self.change_cards(vec![(card, None)], cx);
        self.status = "Card deleted".into();
    }

    /// Disarm the archived list's Delete if its card left the list (another
    /// client restored or deleted it), so it can't come back armed.
    pub(super) fn sync_archived_confirm(&mut self) {
        let archived: Vec<CardRef> = self.archived_cards().into_iter().map(|c| c.card.clone()).collect();
        if self.archived_confirm.keep_while(|c| archived.contains(c)) && self.status.starts_with("Deleting this card") {
            self.status.clear();
        }
    }

    /// The agents panel's ARCHIVED section: each card with restore and delete.
    pub(super) fn render_archived(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dim = theme::c(theme::t().text_faint);
        let all: Vec<(CardRef, Hsla, String)> = self.archived_cards().into_iter().map(|c| (c.card.clone(), card_color(&c.data.color), c.data.text.clone())).collect();
        if all.is_empty() {
            return Vec::new();
        }
        let button =
            |label: &'static str, tip: Hsla| div().flex_none().px_1().rounded(px(3.)).text_color(tip).cursor_pointer().hover(|d| d.bg(rgb(theme::t().border))).child(label);
        // Under the ARCHIVED CARDS section's header (`render_sidebar`).
        let mut out = Vec::new();
        for (card, color, text) in all {
            // Todo cards: the first item, without its box.
            let line = remote::clean(ops::items(&text).first().map(|(_, t)| *t).unwrap_or_default());
            let (restore, delete) = (card.clone(), card);
            out.push(
                super::panels::side_row()
                    .cursor_default()
                    .items_center()
                    .gap_2()
                    .child(super::panels::side_fold_gap())
                    .child(super::panels::side_glyph(div().size(px(6.)).rounded(px(2.)).bg(color.opacity(0.6))))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(dim).child(line))
                    .child(button("restore", theme::c(theme::t().text_faint)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.change_cards(vec![(restore.clone(), Some(CardChange::Archived(false)))], cx);
                            v.archived_confirm.clear();
                            v.status = "Card restored".into();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
                    .child({
                        // Deleting can't be undone: the first click arms it.
                        let armed = self.archived_confirm.is(Act::Delete, std::slice::from_ref(&delete));
                        let x = if armed { button("delete?", theme::c(theme::t().err)) } else { button("×", theme::c(theme::t().err).opacity(0.8)) };
                        x.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                v.archived_delete_click(delete.clone(), cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                    })
                    .into_any_element(),
            );
        }
        out
    }
}

fn plural(n: usize) -> String {
    if n == 1 { "1 card".into() } else { format!("{n} cards") }
}

impl CanvasView {
    /// A todo card's items: a checkbox each (click to tick), done ones
    /// struck through; click an item's words to change them, its × (under
    /// the pointer) to take it out; "+ Add item" under them.
    pub(super) fn todo_rows(&self, node_id: usize, body: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        // At the card's text size (the header stays as it is).
        let z = self.camera.zoom * self.card_scale(node_id);
        let items = ops::items(body);
        let accent = theme::c(theme::t().accent);
        let mut out: Vec<AnyElement> = items
            .into_iter()
            .enumerate()
            .map(|(k, (done, text))| {
                let check = div()
                    .flex_none()
                    .size(px(14. * z))
                    .mt(px(2. * z))
                    .rounded(px(3. * z))
                    .border_1()
                    .border_color(if done { accent } else { theme::c(theme::t().text_faint) })
                    .when(done, |d| d.bg(accent))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10. * z))
                    .text_color(rgb(theme::t().on_color))
                    .when(done, |d| d.child("✓"))
                    .cursor_pointer()
                    .hover(|d| d.border_color(accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.set_todo_item(node_id, k, !done, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    );
                let group: gpui::SharedString = format!("todo-{node_id}-{k}").into();
                let words = match self.edit_field(node_id, Editing::Item(k), "Empty takes it out · Enter saves") {
                    Some(field) => field,
                    None => div()
                        .flex_1()
                        // Long items wrap rather than run out of the card.
                        .min_w(px(0.))
                        .cursor_text()
                        .when(done, |d| d.line_through().text_color(rgb(theme::t().text_faint)))
                        .child(text.to_string())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                v.edit_card(node_id, Editing::Item(k), cx);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                        .into_any_element(),
                };
                let remove = div()
                    .flex_none()
                    .px(px(4. * z))
                    .rounded(px(3. * z))
                    .text_color(rgb(theme::t().text_faint))
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.))
                    .cursor_pointer()
                    .hover(|d| d.text_color(rgb(theme::t().err)).bg(rgb(theme::t().surface_hi)))
                    .child("×")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.remove_todo_item(node_id, k, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    );
                div().group(group).flex().gap(px(6. * z)).child(check).child(words).child(remove).into_any_element()
            })
            .collect();
        out.push(self.add_item_row(node_id, cx));
        out
    }

    /// Take item `k` out of a todo card (by its words, as a tick finds it).
    pub(super) fn remove_todo_item(&mut self, node_id: usize, k: usize, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        let super::NodeKind::Card { ref body, .. } = self.nodes[ni].kind else { return };
        let Some((text, nth)) = ops::item_ref(body, k) else { return };
        let Some(card) = self.nodes[ni].card.clone() else { return };
        if self.card_edit.as_ref().is_some_and(|e| e.node == node_id) {
            self.card_edit = None;
        }
        // Gone at once; the documents confirm (or put it back).
        let kept: Vec<&str> = {
            let mut seen = 0;
            body.lines()
                .filter(|line| {
                    if ops::items(line).is_empty() {
                        return true;
                    }
                    seen += 1;
                    seen - 1 != k
                })
                .collect()
        };
        let new = kept.join("\n");
        self.nodes[ni].kind = super::NodeKind::Card { body: new, todo: true };
        self.status = format!("Took out {:?}", remote::clean(&text));
        self.change_cards(vec![(card, Some(CardChange::EditItem { text, k: nth, new: None }))], cx);
    }

    /// Tick or untick item `k` of a todo card, by its text and which line
    /// with that text it is, so a re-apply or someone adding an item can't
    /// hit another line. Agents see it too; the canvas follows the documents.
    pub(super) fn set_todo_item(&mut self, node_id: usize, k: usize, done: bool, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        let super::NodeKind::Card { ref body, .. } = self.nodes[ni].kind else { return };
        let Some((text, nth)) = ops::item_ref(body, k) else { return };
        let Some(card) = self.nodes[ni].card.clone() else { return };
        // Shown at once; the documents confirm (or put it back).
        if let Some(new) = tick_local(body, k, done) {
            self.nodes[ni].kind = super::NodeKind::Card { body: new, todo: true };
        }
        self.change_cards(vec![(card, Some(CardChange::Tick { text, k: nth, done }))], cx);
    }

    /// Add an item to the focused (or only selected) todo card.
    pub(super) fn add_todo_item(&mut self, item: String, cx: &mut Context<Self>) {
        let item = item.trim().to_string();
        let target = self.card_targets().into_iter().find_map(|id| {
            let ni = self.node_index(id)?;
            matches!(self.nodes[ni].kind, super::NodeKind::Card { todo: true, .. }).then_some(ni)
        });
        let Some(ni) = target else {
            self.status = "Focus a todo card first".into();
            return;
        };
        if item.is_empty() {
            // Type it into the card.
            let id = self.nodes[ni].id;
            self.edit_card(id, Editing::NewItem, cx);
            return;
        }
        let Some(card) = self.nodes[ni].card.clone() else { return };
        self.change_cards(vec![(card, Some(CardChange::AddItem { text: item, token: keys::new_token() }))], cx);
    }
}

/// `body` with item `k` set, for drawing before the documents answer.
fn tick_local(body: &str, k: usize, done: bool) -> Option<String> {
    let mut seen = 0;
    let mut hit = false;
    let lines: Vec<String> = body
        .lines()
        .map(|line| {
            if ops::items(line).is_empty() {
                return line.to_string();
            }
            let me = seen;
            seen += 1;
            if me != k {
                return line.to_string();
            }
            hit = true;
            let (_, t) = ops::items(line)[0];
            format!("[{}] {t}", if done { "x" } else { " " })
        })
        .collect();
    hit.then(|| lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_input_and_local_ticks() {
        assert_eq!(todo_from_input("a; b ;;c"), "[ ] a\n[ ] b\n[ ] c");
        let t = "☐ prove canvas\n[x] embed libghostty\n\n- [ ] hotkeys";
        assert_eq!(tick_local(t, 2, true).as_deref(), Some("☐ prove canvas\n[x] embed libghostty\n\n[x] hotkeys"));
        assert_eq!(tick_local(t, 1, false).as_deref(), Some("☐ prove canvas\n[ ] embed libghostty\n\n- [ ] hotkeys"));
        assert_eq!(tick_local(t, 9, true), None);
        // Item 1 of "x, x" is the second line with that text.
        assert_eq!(ops::item_ref("[ ] x\n[ ] x", 1), Some(("x".to_string(), 1)));
    }
}

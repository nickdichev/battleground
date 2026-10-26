//! Archiving and deleting cards. Archived cards leave the canvas but stay in
//! the daemon, listed at the bottom of the agents panel, where they can be
//! restored or deleted for good.

use battleground_proto::{CardId, ClientMsg};
use gpui::{AnyElement, Context, Hsla, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};

use super::CanvasView;
use super::hosts::card_color;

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

    fn card_ids(&self, node_ids: &[usize]) -> Vec<(usize, CardId)> {
        node_ids.iter().filter_map(|&id| self.nodes[self.node_index(id)?].card).collect()
    }

    /// Hide cards from the canvas (the daemon's new card list removes the nodes).
    pub(super) fn archive_cards(&mut self, node_ids: Vec<usize>) {
        let cards = self.card_ids(&node_ids);
        if cards.is_empty() {
            self.status = "Focus or select a card first".into();
            return;
        }
        for &(host, id) in &cards {
            self.send(host, ClientMsg::ArchiveCard { id, archived: true });
        }
        self.status = format!("Archived {} — restore from the agents panel (⌘\\)", plural(cards.len()));
    }

    pub(super) fn delete_cards(&mut self, node_ids: Vec<usize>) {
        let cards = self.card_ids(&node_ids);
        if cards.is_empty() {
            self.status = "Focus or select a card first".into();
            return;
        }
        for &(host, id) in &cards {
            self.send(host, ClientMsg::RemoveCard { id });
        }
        self.status = format!("Deleted {}", plural(cards.len()));
    }

    /// The agents panel's ARCHIVED section: each card with restore and delete.
    pub(super) fn render_archived(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dim: Hsla = rgb(0x6c7086).into();
        let all: Vec<(usize, CardId, Hsla, String)> = self
            .hosts
            .iter()
            .enumerate()
            .flat_map(|(h, host)| host.archived.iter().map(move |c| (h, c.id, card_color(c.color), c.text.clone())))
            .collect();
        if all.is_empty() {
            return Vec::new();
        }
        let button = |label: &'static str, tip: Hsla| {
            div()
                .flex_none()
                .px_1()
                .rounded(px(3.))
                .text_color(tip)
                .cursor_pointer()
                .hover(|d| d.bg(rgb(0x45475a)))
                .child(label)
        };
        let mut out = vec![
            div()
                .pt_3()
                .pb_1()
                .px_3()
                .text_size(px(11.))
                .text_color(dim)
                .child(format!("ARCHIVED CARDS · {}", all.len()))
                .into_any_element(),
        ];
        for (host, id, color, text) in all {
            // Todo cards: the first item, without its box.
            let line = battleground_proto::todo_items(&text).first().map(|(_, t)| t.to_string()).unwrap_or_default();
            out.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .hover(|d| d.bg(rgb(0x313244)))
                    .child(div().size(px(8.)).flex_none().rounded(px(2.)).bg(color.opacity(0.6)))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(dim).child(line))
                    .child(button("restore", rgb(0xa6adc8).into()).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.send(host, ClientMsg::ArchiveCard { id, archived: false });
                            v.status = "Card restored".into();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
                    .child(button("×", rgb(0xf38ba8).into()).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.send(host, ClientMsg::RemoveCard { id });
                            v.status = "Card deleted".into();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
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
    /// A todo card's items: a checkbox each (click to tick), done ones struck through.
    pub(super) fn todo_rows(&self, node_id: usize, body: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let items = battleground_proto::todo_items(body);
        if items.is_empty() {
            return vec![div().text_color(rgb(0x6c7086)).child("No items yet. ⌘K → Add item").into_any_element()];
        }
        let accent: Hsla = rgb(0x89b4fa).into();
        items
            .into_iter()
            .enumerate()
            .map(|(k, (done, text))| {
                let check = div()
                    .flex_none()
                    .size(px(14. * z))
                    .mt(px(2. * z))
                    .rounded(px(3. * z))
                    .border_1()
                    .border_color(if done { accent } else { Hsla::from(rgb(0x7f849c)) })
                    .when(done, |d| d.bg(accent))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10. * z))
                    .text_color(rgb(0x11111b))
                    .when(done, |d| d.child("✓"))
                    .cursor_pointer()
                    .hover(|d| d.border_color(accent))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.set_todo_item(node_id, k, !done);
                        cx.stop_propagation();
                        cx.notify();
                    }));
                div()
                    .flex()
                    .gap(px(6. * z))
                    .child(check)
                    .child(
                        div()
                            .flex_1()
                            .when(done, |d| d.line_through().text_color(rgb(0x7f849c)))
                            .child(text.to_string()),
                    )
                    .into_any_element()
            })
            .collect()
    }

    /// Tick or untick item `k` of a todo card. Daemon cards change in the
    /// daemon (agents see it too); the canvas follows its broadcast.
    pub(super) fn set_todo_item(&mut self, node_id: usize, k: usize, done: bool) {
        let Some(ni) = self.node_index(node_id) else { return };
        let super::NodeKind::Card { ref body, .. } = self.nodes[ni].kind else { return };
        let Some(text) = battleground_proto::set_todo(body, k, done) else { return };
        match self.nodes[ni].card {
            Some((host, id)) => self.send(host, ClientMsg::SetCardText { id, text }),
            None => {
                let items = battleground_proto::todo_items(&text);
                self.nodes[ni].title = format!("Todo {}/{}", items.iter().filter(|i| i.0).count(), items.len());
                self.nodes[ni].kind = super::NodeKind::Card { body: text, todo: true };
            }
        }
    }

    /// Add an item to the focused (or only selected) todo card.
    pub(super) fn add_todo_item(&mut self, item: String) {
        let item = item.trim();
        let target = self.card_targets().into_iter().find_map(|id| {
            let ni = self.node_index(id)?;
            matches!(self.nodes[ni].kind, super::NodeKind::Card { todo: true, .. }).then_some(ni)
        });
        let Some(ni) = target else {
            self.status = "Focus a todo card first".into();
            return;
        };
        if item.is_empty() {
            return;
        }
        let super::NodeKind::Card { ref body, .. } = self.nodes[ni].kind else { return };
        let mut items = battleground_proto::todo_items(body);
        items.push((false, item));
        let text = battleground_proto::todo_text(&items);
        match self.nodes[ni].card {
            Some((host, id)) => self.send(host, ClientMsg::SetCardText { id, text }),
            None => self.nodes[ni].kind = super::NodeKind::Card { body: text, todo: true },
        }
    }
}

//! Folding the sidebar, level by level: a section (PROJECTS, MACHINES,
//! WORKSPACES, WIDGETS, AGENTS, ARCHIVED CARDS), an agent group, a fleet's
//! agents, what is in a workspace. Click a header (or a row's ▸) to fold
//! it; its ⋯ or a right-click opens its menu. The headers drag like rows:
//! sections among sections, agent groups among agent groups. What is
//! folded is `bg-view`'s `sidebar_fold`, so it survives restarts.

use std::collections::BTreeMap;

use gpui::{AnyElement, ClickEvent, Context, Hsla, MouseButton, MouseDownEvent, SharedString, div, prelude::*, px, rgb};
use serde_json::Value;

use super::sidemenu::SideItem;
use super::sideorder::{Shown, SideDrag};
use super::{CanvasView, writes};
use crate::{remote, theme};

/// The `bg-view` field.
pub const VIEW_KEY: &str = "sidebar_fold";

/// The sidebar's sections, in their usual order: (key, title).
pub const SECTIONS: [(&str, &str); 6] =
    [("projects", "PROJECTS"), ("machines", "MACHINES"), ("workspaces", "WORKSPACES"), ("widgets", "WIDGETS"), ("agents", "AGENTS"), ("archived", "ARCHIVED CARDS")];

/// What is folded: a key per thing whose state differs from its level's
/// usual one is enough, but every toggled key is kept (as `true`/`false`)
/// so a change of the usual state never flips what the user chose.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct SideFold(BTreeMap<String, bool>);

impl SideFold {
    pub fn from_view(view: &Value) -> Option<Self> {
        let m = view.get(VIEW_KEY)?.as_object()?;
        Some(Self(m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_bool()?))).collect()))
    }

    pub fn to_json(&self) -> Value {
        Value::Object(self.0.iter().map(|(k, v)| (k.clone(), Value::Bool(*v))).collect())
    }

    /// Whether `key` is folded (`usual`: when it was never toggled).
    pub fn folded(&self, key: &str, usual: bool) -> bool {
        self.0.get(key).copied().unwrap_or(usual)
    }

    pub fn set(&mut self, key: &str, folded: bool) -> bool {
        self.0.insert(key.to_string(), folded) != Some(folded)
    }
}

/// The fold key of a section, an agent group, a fleet, a workspace; and
/// whether it is folded when never toggled (a workspace's contents are).
pub fn section_fold(key: &str) -> (String, bool) {
    (format!("s:{key}"), false)
}
pub fn group_fold(title: &str) -> (String, bool) {
    (format!("g:{title}"), false)
}
pub fn workspace_fold(key: &battleground_state::RegionKey) -> (String, bool) {
    (format!("w:{key}"), true)
}

/// A header to render: a section or an agent group.
pub struct Head {
    pub fold: (String, bool),
    pub title: String,
    pub count: Option<usize>,
    pub color: Hsla,
    /// What its menu acts on.
    pub item: SideItem,
    /// Where it drags (sections among sections, groups among groups).
    pub drag: SideDrag,
    pub shown: Shown,
    /// A level under a section (an agent group): indented, less room above.
    pub sub: bool,
}

impl CanvasView {
    pub(super) fn is_folded(&self, fold: &(String, bool)) -> bool {
        self.side_fold.folded(&fold.0, fold.1)
    }

    /// Fold or unfold one thing.
    pub(super) fn toggle_fold(&mut self, fold: &(String, bool), cx: &mut Context<Self>) {
        let now = !self.is_folded(fold);
        self.set_folds(&[(fold.0.clone(), now)], cx);
    }

    /// Fold (`true`) or unfold these, and save.
    pub(super) fn set_folds(&mut self, folds: &[(String, bool)], cx: &mut Context<Self>) {
        let mut changed = false;
        for (k, f) in folds {
            changed |= self.side_fold.set(k, *f);
        }
        if !changed {
            return;
        }
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::View { key: VIEW_KEY, value: self.side_fold.to_json() });
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let v = self.side_fold.to_json();
        self.run_write(cx, "the sidebar's folds", &[writes::VIEW_LANE.to_string()], async move { s.set_view(VIEW_KEY, v).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("Sidebar folds not saved: {}", remote::clean(&e.to_string()));
            }
        });
    }

    /// `sidebar_fold` from `bg-view`.
    pub(super) fn apply_side_fold(&mut self, view: &Value) {
        if let Some(f) = SideFold::from_view(view) {
            self.side_fold = f;
        }
    }

    /// ▾ / ▸: fold what is under a row (its click does something else).
    pub(super) fn fold_chevron(&self, fold: (String, bool), cx: &mut Context<Self>) -> gpui::Div {
        let folded = self.is_folded(&fold);
        div()
            .flex_none()
            .w(px(12.))
            .flex()
            .justify_center()
            .text_size(px(9.))
            .text_color(rgb(theme::t().text_faint))
            .cursor_pointer()
            .hover(|d| d.text_color(rgb(theme::t().text)))
            .child(if folded { "▸" } else { "▾" })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.toggle_fold(&fold, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
    }

    /// A section's or agent group's header: ▾ TITLE · n, then `extra`, then
    /// ⋯ under the pointer. Click folds it; drag reorders it; right-click
    /// or ⋯ opens its menu.
    pub(super) fn side_head(&self, h: Head, extra: Option<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        let folded = self.is_folded(&h.fold);
        let group: SharedString = format!("side-head-{}", h.drag.key).into();
        let title = match h.count {
            Some(n) if folded || h.sub => format!("{} · {n}", h.title),
            _ => h.title.clone(),
        };
        let (fold, item, menu_item, place) = (h.fold.clone(), h.item.clone(), h.item.clone(), h.drag.clone());
        let place2 = place.clone();
        let row = div()
            .group(group.clone())
            .flex()
            .items_center()
            .gap_2()
            .mx_2()
            .pl(px(2.))
            .pr_2()
            .pt(px(if h.sub { 8. } else { 14. }))
            .pb(px(3.))
            .rounded(px(4.))
            .text_size(px(10.5))
            .text_color(h.color)
            .cursor_pointer()
            .hover(|d| d.text_color(rgb(theme::t().text_dim)))
            // The fold column; a section's title in the glyph column, a
            // group's (under a section) in the text column (`panels::side_row`).
            .child(div().flex_none().w(px(super::panels::SIDE_FOLD_W)).flex().justify_center().text_size(px(9.)).child(if folded { "▸" } else { "▾" }))
            .when(h.sub, |d| d.child(super::panels::side_glyph(div())))
            .child(div().flex_1().overflow_hidden().whitespace_nowrap().child(title))
            .children(extra)
            .child(self.side_row_actions(item, group, Some(place), cx))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    v.toggle_side_menu(menu_item.clone(), v.side_menu_at(ev), Some(place2.clone()));
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        self.sortable(row, h.drag, &h.shown, cx)
            .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                v.toggle_fold(&fold, cx);
                cx.notify();
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_keep_what_was_chosen_and_round_trip() {
        let mut f = SideFold::default();
        assert!(!f.folded("s:projects", false));
        assert!(f.folded("w:x", true), "a workspace's contents start folded");
        assert!(f.set("s:projects", true));
        assert!(!f.set("s:projects", true), "no change");
        assert!(f.set("w:x", false));
        assert!(f.folded("s:projects", false) && !f.folded("w:x", true));
        let view = serde_json::json!({ VIEW_KEY: f.to_json() });
        assert_eq!(SideFold::from_view(&view), Some(f));
        assert_eq!(SideFold::from_view(&serde_json::json!({})), None);
    }
}

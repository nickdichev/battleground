//! Dragging sidebar rows to reorder them: projects, machines, workspaces,
//! widgets and agents. The order is `bg-view`'s `sidebar_order`, one list
//! of keys per section; rows it doesn't name keep their usual order after
//! the ones it does.
//!
//! A drag only lands within its scope: an agent among the agents of its
//! group, a fleet's agent among that fleet's agents. Scopes that share a
//! list (agents of every group) keep one list, and a move only swaps the
//! slots its scope's rows hold there, so each group keeps its own order.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{App, Context, Div, Render, SharedString, Stateful, Window, div, prelude::*, px, rgb};
use serde_json::{Map, Value};

use super::{CanvasView, writes};
use crate::{remote, theme};

/// Screenshot scenes: the Inbox row's middle and the project rows' pitch,
/// in window pixels.
pub const INBOX_ROW_Y: f32 = 54.;
pub const PROJECT_ROW_H: f32 = 27.;

/// The `bg-view` field.
pub const VIEW_KEY: &str = "sidebar_order";
/// Keys a list keeps at most: the ones not on screen go first.
const KEEP: usize = 400;

/// The saved order of each sidebar list.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct SideOrder(HashMap<String, Vec<String>>);

impl SideOrder {
    pub fn from_view(view: &Value) -> Option<Self> {
        let m = view.get(VIEW_KEY)?.as_object()?;
        Some(Self(
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_array()?.iter().filter_map(Value::as_str).map(String::from).collect())))
                .collect(),
        ))
    }

    pub fn to_json(&self) -> Value {
        let mut lists: Vec<_> = self.0.iter().collect();
        lists.sort_by(|a, b| a.0.cmp(b.0));
        Value::Object(lists.into_iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect::<Map<_, _>>())
    }

    /// Sort rows by the saved order (stable: rows it doesn't name keep
    /// their order, after the rest).
    pub fn sort<T>(&self, list: &str, items: &mut [T], key: impl Fn(&T) -> String) {
        let Some(saved) = self.0.get(list).filter(|s| !s.is_empty()) else { return };
        let at: HashMap<&str, usize> = saved.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
        items.sort_by_cached_key(|t| at.get(key(t).as_str()).copied().unwrap_or(usize::MAX));
    }

    /// A key's place in the saved order (`usize::MAX`: not in it).
    pub fn rank(&self, list: &str, key: &str) -> usize {
        self.0.get(list).and_then(|s| s.iter().position(|k| k == key)).unwrap_or(usize::MAX)
    }

    /// `from` dropped on `to`, among the rows `shown` (in their order on
    /// screen): `from` takes `to`'s place. False when nothing moved.
    pub fn moved(&mut self, list: &str, shown: &[String], from: &str, to: &str) -> bool {
        let Some(new) = reorder(shown, from, to) else { return false };
        merge(self.0.entry(list.to_string()).or_default(), &new);
        true
    }
}

/// `shown` with `from` moved to `to`'s index.
fn reorder(shown: &[String], from: &str, to: &str) -> Option<Vec<String>> {
    let i = shown.iter().position(|k| k == from)?;
    let j = shown.iter().position(|k| k == to)?;
    if i == j {
        return None;
    }
    let mut v = shown.to_vec();
    let k = v.remove(i);
    v.insert(j, k);
    Some(v)
}

/// Put `new` (one scope's rows, in their new order) into the saved list:
/// the slots its rows hold there take them in order, rows not yet in it
/// are added at the end first.
fn merge(saved: &mut Vec<String>, new: &[String]) {
    let have: HashSet<String> = saved.iter().cloned().collect();
    saved.extend(new.iter().filter(|k| !have.contains(*k)).cloned());
    let mine: HashSet<&String> = new.iter().collect();
    let slots: Vec<usize> = (0..saved.len()).filter(|i| mine.contains(&saved[*i])).collect();
    for (slot, k) in slots.into_iter().zip(new) {
        saved[slot] = k.clone();
    }
    if saved.len() > KEEP {
        let mut extra = saved.len() - KEEP;
        saved.retain(|k| {
            let drop = extra > 0 && !mine.contains(k);
            extra -= usize::from(drop);
            !drop
        });
    }
}

/// What a sidebar row carries while it's dragged.
#[derive(Clone)]
pub struct SideDrag {
    /// The saved list it is in.
    list: &'static str,
    /// Where it may be dropped (rows with the same scope).
    scope: SharedString,
    key: String,
    label: String,
}

impl SideDrag {
    /// Row `key` (shown as `label`) of saved list `list`, dropped among the rows of `scope`.
    pub fn new(list: &'static str, scope: impl Into<SharedString>, key: String, label: &str) -> Self {
        Self { list, scope: scope.into(), key, label: remote::clean(label) }
    }
}

/// The row under the pointer while dragging.
struct SideGhost(String);

impl Render for SideGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(4.))
            .bg(rgb(theme::t().surface_hi))
            .border_1()
            .border_color(rgb(theme::t().border))
            .text_size(px(12.))
            .text_color(rgb(theme::t().text))
            .opacity(0.9)
            .child(self.0.clone())
    }
}

/// One section's rows as they are on screen, for the drop to reorder.
pub type Shown = Rc<Vec<String>>;

impl CanvasView {
    /// Make a sidebar row draggable within `scope`, and a place to drop
    /// the rows of that scope. Its click must be an `on_click` (a mouse
    /// down would fire before the drag starts).
    pub(super) fn sortable(&self, row: Div, drag: SideDrag, shown: &Shown, cx: &mut Context<Self>) -> Stateful<Div> {
        let (scope, key) = (drag.scope.clone(), drag.key.clone());
        let (over, drop_scope, shown) = (scope.clone(), scope.clone(), shown.clone());
        row.id(SharedString::from(format!("side:{scope}:{key}")))
            .on_drag(drag, |d: &SideDrag, _, _, cx: &mut App| cx.new(|_| SideGhost(d.label.clone())))
            .drag_over::<SideDrag>(move |s, d, _, _| if d.scope == over { s.bg(rgb(theme::t().border)) } else { s })
            .on_drop(cx.listener(move |v, d: &SideDrag, _, cx| {
                if d.scope == drop_scope && v.side_order.moved(d.list, &shown, &d.key, &key) {
                    v.side_order_changed(d.list, cx);
                }
                cx.notify();
            }))
    }

    /// The order changed: lists kept elsewhere follow it, and it is saved.
    fn side_order_changed(&mut self, list: &str, cx: &mut Context<Self>) {
        if list == "projects" {
            self.side_order.sort("projects", &mut self.projects, |(k, _)| super::projects::key_str(k));
        }
        let Some(s) = self.state.clone() else {
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let v = self.side_order.to_json();
        self.run_write(cx, "the sidebar's order", &[writes::VIEW_LANE.to_string()], async move { s.set_view(VIEW_KEY, v).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("Sidebar order not saved: {}", remote::clean(&e.to_string()));
            }
        });
    }

    /// `sidebar_order` from `bg-view`.
    pub(super) fn apply_side_order(&mut self, view: &Value) {
        if let Some(o) = SideOrder::from_view(view) {
            self.side_order = o;
            self.side_order.sort("projects", &mut self.projects, |(k, _)| super::projects::key_str(k));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn a_drop_takes_the_targets_place() {
        let shown = s(&["a", "b", "c", "d"]);
        assert_eq!(reorder(&shown, "a", "c"), Some(s(&["b", "c", "a", "d"])), "down: after it");
        assert_eq!(reorder(&shown, "d", "b"), Some(s(&["a", "d", "b", "c"])), "up: before it");
        assert_eq!(reorder(&shown, "b", "b"), None);
        assert_eq!(reorder(&shown, "x", "b"), None);
    }

    #[test]
    fn rows_not_saved_keep_their_order_after_the_rest() {
        let mut o = SideOrder::default();
        assert!(o.moved("p", &s(&["a", "b", "c"]), "c", "a"));
        let mut rows = s(&["new2", "a", "b", "new1", "c"]);
        o.sort("p", &mut rows, |r| r.clone());
        assert_eq!(rows, s(&["c", "a", "b", "new2", "new1"]));
    }

    #[test]
    fn a_scope_moves_only_its_own_slots() {
        // One list for the agents of every group: x, y are working; a, b, c waiting.
        let mut o = SideOrder(HashMap::from([("agents".to_string(), s(&["a", "x", "b", "y", "c"]))]));
        assert!(o.moved("agents", &s(&["x", "y"]), "y", "x"));
        assert_eq!(o.0["agents"], s(&["a", "y", "b", "x", "c"]));
        // A row the list didn't have joins it.
        assert!(o.moved("agents", &s(&["a", "b", "c", "z"]), "z", "a"));
        assert_eq!(o.0["agents"], s(&["z", "y", "a", "x", "b", "c"]));
    }

    #[test]
    fn it_round_trips_through_the_view() {
        let mut o = SideOrder::default();
        o.moved("widgets", &s(&["p", "q"]), "q", "p");
        let view = serde_json::json!({ VIEW_KEY: o.to_json() });
        assert_eq!(SideOrder::from_view(&view), Some(o));
        assert_eq!(SideOrder::from_view(&serde_json::json!({})), None);
    }

    #[test]
    fn old_keys_go_first_when_the_list_is_long() {
        let mut saved: Vec<String> = (0..KEEP).map(|i| format!("old{i}")).collect();
        merge(&mut saved, &s(&["n1", "n2"]));
        assert_eq!(saved.len(), KEEP);
        assert!(saved.ends_with(&s(&["n1", "n2"])));
        assert_eq!(saved[0], "old2");
    }
}

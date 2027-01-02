//! Dragging sidebar rows to reorder them: sections, projects, machines,
//! workspaces and what is in them, widgets, agent groups and agents; and
//! onto a row of another level (a terminal onto a workspace or project, a
//! workspace onto a project) to move it there. The order is `bg-view`'s `sidebar_order`, one list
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

use battleground_state::RegionKey;

use super::{CanvasView, writes};
use crate::{remote, theme};

/// Screenshot scenes: the Inbox row's middle and the project rows' pitch,
/// in window pixels.
#[cfg(test)]
pub const INBOX_ROW_Y: f32 = 54.;
#[cfg(test)]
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
        Some(Self(m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_array()?.iter().filter_map(Value::as_str).map(String::from).collect()))).collect()))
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

    /// Forget a list's order (its rows go back to their usual order).
    pub fn clear(&mut self, list: &str) -> bool {
        self.0.remove(list).is_some_and(|v| !v.is_empty())
    }

    /// Move `key` by `by` places among `shown` (clamped: `isize::MIN` is
    /// the top, `isize::MAX` the bottom). False when nothing moved.
    pub fn nudged(&mut self, list: &str, shown: &[String], key: &str, by: isize) -> bool {
        let Some(i) = shown.iter().position(|k| k == key) else { return false };
        let j = (i as isize).saturating_add(by).clamp(0, shown.len() as isize - 1) as usize;
        self.moved(list, shown, key, &shown[j])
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

/// What a sidebar row stands for, so it can be dropped on a row of
/// another level: a terminal on a workspace or a project, a workspace on
/// a project.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Carry {
    #[default]
    Nothing,
    /// A node on the canvas (its id).
    Node(usize),
    Workspace(RegionKey),
    /// A project (`None`: the Inbox).
    Project(Option<RegionKey>),
}

/// What a sidebar row carries while it's dragged, and where it is: the
/// row menu's Move up / Move down use it too.
#[derive(Clone)]
pub struct SideDrag {
    /// The saved list it is in.
    pub list: &'static str,
    /// Where it may be dropped (rows with the same scope).
    pub scope: SharedString,
    pub key: String,
    label: String,
    /// Its scope's rows as they are on screen (set by `sortable`).
    pub shown: Shown,
    pub carry: Carry,
}

impl SideDrag {
    /// Row `key` (shown as `label`) of saved list `list`, dropped among the rows of `scope`.
    pub fn new(list: &'static str, scope: impl Into<SharedString>, key: String, label: &str) -> Self {
        Self { list, scope: scope.into(), key, label: remote::clean(label), shown: Rc::default(), carry: Carry::Nothing }
    }

    pub fn carry(mut self, carry: Carry) -> Self {
        self.carry = carry;
        self
    }
}

/// Whether `d` may be dropped on a row standing for `on` (of another scope).
pub fn lands_on(d: &Carry, on: &Carry) -> bool {
    matches!((d, on), (Carry::Node(_), Carry::Workspace(_) | Carry::Project(_)) | (Carry::Workspace(_), Carry::Project(_)))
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
    pub(super) fn sortable(&self, row: Div, mut drag: SideDrag, shown: &Shown, cx: &mut Context<Self>) -> Stateful<Div> {
        drag.shown = shown.clone();
        let id = SharedString::from(format!("side:{}:{}", drag.scope, drag.key));
        let target = drag.clone();
        self.side_drop_target(row.id(id).on_drag(drag, |d: &SideDrag, _, _, cx: &mut App| cx.new(|_| SideGhost(d.label.clone()))), target, cx)
    }

    /// A place to drop sidebar rows on: one of the same scope takes its
    /// place there; one of another level goes into what it stands for
    /// (`lands_on`). The Inbox row is only this.
    pub(super) fn side_drop_target(&self, row: Stateful<Div>, target: SideDrag, cx: &mut Context<Self>) -> Stateful<Div> {
        // A read-only (or unreadable) workspace takes nothing, as in the
        // node menu's "Move to workspace".
        let takes = match &target.carry {
            Carry::Workspace(k) => self.regions.iter().any(|r| &r.key == k && r.editable()),
            _ => true,
        };
        let over = target.clone();
        row.drag_over::<SideDrag>(move |s, d, _, _| if d.scope == over.scope || (takes && lands_on(&d.carry, &over.carry)) { s.bg(rgb(theme::t().border)) } else { s }).on_drop(
            cx.listener(move |v, d: &SideDrag, _, cx| {
                if d.scope == target.scope {
                    if v.side_order.moved(d.list, &target.shown, &d.key, &target.key) {
                        v.side_order_changed(d.list, cx);
                    }
                } else if takes && lands_on(&d.carry, &target.carry) {
                    v.side_carry(d.carry.clone(), target.carry.clone(), cx);
                }
                cx.notify();
            }),
        )
    }

    /// A row of another level dropped on `on`.
    pub(super) fn side_carry(&mut self, what: Carry, on: Carry, cx: &mut Context<Self>) {
        match (what, on) {
            (Carry::Node(id), Carry::Project(p)) => self.move_node_to_project(id, p, cx),
            (Carry::Node(id), Carry::Workspace(k)) => {
                if let Some(r) = self.regions.iter().find(|r| r.key == k).filter(|r| !r.editable()) {
                    self.status = format!("{} is read-only here", r.label);
                } else if self.node_index(id).is_some_and(|i| self.nodes[i].project != self.project) {
                    self.status = "It is on another project's canvas: drop it on this project first".into();
                } else {
                    self.move_node_to_region(id, k, cx);
                }
            }
            (Carry::Workspace(w), Carry::Project(p)) => self.move_workspace_to_project(w, p, cx),
            _ => {}
        }
    }

    /// Move a row by `by` places in its scope (the row menu).
    pub(super) fn side_nudge(&mut self, place: &SideDrag, by: isize, cx: &mut Context<Self>) {
        if self.side_order.nudged(place.list, &place.shown, &place.key, by) {
            self.side_order_changed(place.list, cx);
        }
    }

    /// A list back in its usual order.
    pub(super) fn side_order_reset(&mut self, list: &str, cx: &mut Context<Self>) {
        if self.side_order.clear(list) {
            self.side_order_changed(list, cx);
        }
    }

    /// The order changed: lists kept elsewhere follow it, and it is saved.
    fn side_order_changed(&mut self, list: &str, cx: &mut Context<Self>) {
        if list == "projects" {
            // Their usual order first (the documents'), for a reset: `sort`
            // leaves them as they are when nothing is saved.
            if let Some(c) = &self.last_canvas {
                let usual: Vec<&RegionKey> = c.projects().map(|p| &p.key).collect();
                self.projects.sort_by_cached_key(|(k, _)| usual.iter().position(|q| *q == k).unwrap_or(usize::MAX));
            }
            self.side_order.sort("projects", &mut self.projects, |(k, _)| super::projects::key_str(k));
        }
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::View { key: VIEW_KEY, value: self.side_order.to_json() });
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
    fn nudges_move_by_places_and_stop_at_the_ends() {
        let shown = s(&["a", "b", "c", "d"]);
        let mut o = SideOrder::default();
        assert!(o.nudged("l", &shown, "b", 1));
        assert_eq!(o.0["l"], s(&["a", "c", "b", "d"]));
        let shown = o.0["l"].clone();
        assert!(o.nudged("l", &shown, "d", isize::MIN), "to the top");
        assert_eq!(o.0["l"], s(&["d", "a", "c", "b"]));
        let shown = o.0["l"].clone();
        assert!(!o.nudged("l", &shown, "b", 1), "already last");
        assert!(!o.nudged("l", &shown, "x", 1));
        assert!(o.clear("l"));
        assert!(!o.clear("l"));
    }

    #[test]
    fn rows_land_only_on_the_levels_that_hold_them() {
        let k = RegionKey::new(battleground_hcclient::Machine::Local, "k3f9x2qa");
        assert!(lands_on(&Carry::Node(1), &Carry::Workspace(k.clone())));
        assert!(lands_on(&Carry::Node(1), &Carry::Project(None)));
        assert!(lands_on(&Carry::Workspace(k.clone()), &Carry::Project(Some(k.clone()))));
        assert!(!lands_on(&Carry::Workspace(k.clone()), &Carry::Workspace(k.clone())));
        assert!(!lands_on(&Carry::Project(None), &Carry::Workspace(k)));
        assert!(!lands_on(&Carry::Nothing, &Carry::Project(None)));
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

//! A node's menu (⋯ in its header): rename a terminal, move a node to a
//! workspace (of the project on screen) or to another project, close it. ↑↓ Enter Esc work while it is open; a click
//! outside closes it.

use battleground_hcclient::Machine;
use battleground_state::{self as st, RegionKey};
use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, Point, Size, div, point, prelude::*, px, rgb, size};

use super::{CanvasView, HEADER_H, Key, NODE_HEADER, NodeKind, STATUS_H, workspaces};
use crate::ui::confirm::{self, Act, Confirm, Press, Target};
use crate::ui::icon_button::{IconButton, Tone};
use crate::ui::menu;
use crate::{remote, theme};

/// Space kept between a moved node and its new neighbours, in world units.
const GAP: f32 = 24.;
/// Space kept between a moved node and its workspace's edge.
const PAD: f32 = 24.;

pub struct NodeMenu {
    /// Node id.
    pub node: usize,
    cursor: usize,
    view: View,
    /// Close or Delete, armed on its exact targets: the next press does it.
    confirm: Confirm<usize>,
    /// More nodes a move or close applies to (a selection; `node` is its first).
    pub extra: Vec<usize>,
    /// Where it opens, in screen points (the sidebar, the selection bar);
    /// `None`: under its node's header.
    pub at: Option<Point<f32>>,
}

impl NodeMenu {
    fn new(node: usize, view: View) -> NodeMenu {
        NodeMenu { node, cursor: 0, view, confirm: Confirm::default(), extra: Vec::new(), at: None }
    }

    /// Every node it applies to.
    fn targets(&self) -> Vec<usize> {
        std::iter::once(self.node).chain(self.extra.iter().copied()).collect()
    }
}

#[derive(Clone, PartialEq)]
enum View {
    Main,
    Move,
    /// The projects (and the Inbox) to move it to.
    Project,
    /// Typing a new name.
    Rename(String),
    /// A terminal's text size.
    Text,
}

#[derive(Clone)]
enum Item {
    Rename,
    /// Type into a card: its text, or a new item on a todo card.
    EditCard,
    /// A terminal's text size: the list of steps.
    TextSize,
    /// A terminal's box and its program's size put right again.
    Refit,
    /// One step of it (the menu stays open to step again).
    Text(super::windows::TextStep),
    Move,
    MoveProject,
    Close,
    /// A card, deleted for good (Close archives it).
    DeleteCard,
    /// A widget's filter, typed in the palette.
    WidgetFilter,
    /// Another widget of the same source (and filter) on this canvas.
    WidgetAdd,
    WidgetRemove,
    /// A widget's pins taken out: its items back in their slots.
    WidgetReset,
    /// A pinned item's pin taken out.
    Unpin,
    /// A thing placed on its own: its entry removed, back in its widgets.
    Unplace,
    /// `None`: no workspace (the project on screen, or the node's
    /// machine's home on the Inbox).
    Region(Option<RegionKey>),
    /// `None`: the Inbox.
    Project(Option<RegionKey>),
}

struct Row {
    item: Item,
    label: String,
    right: String,
    /// Close, armed.
    danger: bool,
}

impl CanvasView {
    /// Open a node's menu (or close it, if it is open on that node already).
    pub(super) fn toggle_node_menu(&mut self, node_id: usize) {
        if self.node_menu.as_ref().is_some_and(|m| m.node == node_id) {
            self.node_menu = None;
        } else {
            self.node_menu = Some(NodeMenu::new(node_id, View::Main));
        }
    }

    /// The node's menu, open on its workspace list.
    pub(super) fn open_move_menu(&mut self, node_id: usize) {
        let mut m = NodeMenu::new(node_id, View::Move);
        m.cursor = self.menu_rows(&m).iter().position(|r| r.right == "✓").unwrap_or(0);
        self.node_menu = Some(m);
    }

    /// The node's menu, open on the projects (palette, scenes).
    #[cfg_attr(not(test), allow(dead_code, reason = "only the tests call it"))]
    pub(super) fn open_project_menu(&mut self, node_id: usize) {
        let mut m = NodeMenu::new(node_id, View::Project);
        m.cursor = self.menu_rows(&m).iter().position(|r| r.right == "✓").unwrap_or(0);
        self.node_menu = Some(m);
    }

    /// A node's menu opened somewhere other than its header (a sidebar row),
    /// at `at` in screen points; again on the same node closes it.
    pub(super) fn toggle_node_menu_at(&mut self, node_id: usize, at: Point<f32>) {
        if self.node_menu.as_ref().is_some_and(|m| m.node == node_id && m.extra.is_empty() && m.at.is_some()) {
            self.node_menu = None;
        } else {
            self.node_menu = Some(NodeMenu { at: Some(at), ..NodeMenu::new(node_id, View::Main) });
        }
    }

    /// A sidebar row's ×: as the header's, with its menu (if it asks
    /// first) at `at`.
    pub(super) fn close_button_at(&mut self, node_id: usize, at: Point<f32>, cx: &mut Context<Self>) {
        self.close_asking(vec![node_id], Some(at), false, cx);
    }

    /// The menu for a selection of nodes (move them all, close them all),
    /// at `at`.
    fn open_selection_menu(&mut self, ids: Vec<usize>, at: Point<f32>) {
        let Some((&first, rest)) = ids.split_first() else { return };
        self.node_menu = Some(NodeMenu { at: Some(at), extra: rest.to_vec(), ..NodeMenu::new(first, View::Main) });
    }

    /// The selection bar's Move: a menu of workspaces and projects for the
    /// selected nodes (again: closes it).
    pub(super) fn toggle_selection_menu(&mut self, at: Point<f32>) {
        if self.node_menu.as_ref().is_some_and(|m| !m.extra.is_empty() || (m.at.is_some() && self.selected.len() == 1 && self.selected[0] == m.node)) {
            self.node_menu = None;
            return;
        }
        let ids = self.selected_nodes();
        self.open_selection_menu(ids, at);
    }

    /// The selection bar's Close: closes the selected nodes, asking first
    /// when that ends running programs (a second click closes them).
    pub(super) fn close_selection(&mut self, at: Point<f32>, cx: &mut Context<Self>) {
        let ids = self.selected_nodes();
        self.close_asking(ids, Some(at), false, cx);
    }

    /// Selected nodes that can be moved or closed (not pinned cards).
    pub(super) fn selected_nodes(&self) -> Vec<usize> {
        self.selected.iter().copied().filter(|&id| self.node_index(id).is_some_and(|i| self.nodes[i].pin.is_none())).collect()
    }

    /// The header's ×: closes an exited terminal or a plain shell at once;
    /// a running program asks first (its menu opens with Close armed).
    pub(super) fn close_button(&mut self, node_id: usize, cx: &mut Context<Self>) {
        self.close_asking(vec![node_id], None, false, cx);
    }

    /// ⌘W on the focused node, as its ×. Asking leaves a maximized node
    /// as it is; only closing it restores the canvas (`close_node`).
    pub(super) fn close_key(&mut self, held: bool, cx: &mut Context<Self>) {
        let Some(id) = self.focused_node.filter(|&id| self.node_index(id).is_some()) else { return };
        self.close_asking(vec![id], None, held, cx);
    }

    /// Every path that closes (×, the sidebar's ×, ⋯ → Close, the selection
    /// bar, ⌘W) comes here. What needs no confirm closes at once; the rest
    /// opens the menu with Close armed on exactly `ids`, and the same press
    /// again closes them. `held`: a key repeat, which never closes.
    fn close_asking(&mut self, ids: Vec<usize>, at: Option<Point<f32>>, held: bool, cx: &mut Context<Self>) {
        let ids = self.present(ids);
        let Some((&first, rest)) = ids.split_first() else { return };
        let rest = rest.to_vec();
        if !self.needs_confirm(Act::Close, &ids) {
            if !held {
                self.node_menu = None;
                self.close_all(ids, cx);
            }
            return;
        }
        // The menu already open on these nodes keeps what it has armed (and
        // where it is); any other is replaced.
        let (mut confirm, open_at) = match self.node_menu.take() {
            Some(m) if m.targets() == ids => (m.confirm, m.at),
            _ => (Confirm::default(), None),
        };
        match confirm.press(Act::Close, ids.clone(), held) {
            Press::Confirmed => self.close_all(ids, cx),
            Press::Armed => {
                self.status = self.confirm_line(Act::Close, &ids);
                let mut m = NodeMenu { at: at.or(open_at), extra: rest, confirm, ..NodeMenu::new(first, View::Main) };
                m.cursor = self.menu_rows(&m).iter().position(|r| matches!(r.item, Item::Close)).unwrap_or(0);
                self.node_menu = Some(m);
            }
        }
    }

    /// ⌘K "Delete cards": the menu opens with Delete armed on them all.
    pub(super) fn ask_delete_cards(&mut self, ids: Vec<usize>) {
        let ids = self.present(ids);
        let Some((&first, rest)) = ids.split_first() else {
            self.status = "Focus or select a card first".into();
            return;
        };
        let mut m = NodeMenu { extra: rest.to_vec(), ..NodeMenu::new(first, View::Main) };
        if self.needs_confirm(Act::Delete, &ids) {
            m.confirm.press(Act::Delete, ids.clone(), false);
            self.status = self.confirm_line(Act::Delete, &ids);
        }
        m.cursor = self.menu_rows(&m).iter().position(|r| matches!(r.item, Item::DeleteCard)).unwrap_or(0);
        self.node_menu = Some(m);
    }

    /// The nodes of `ids` that are still here, in order.
    fn present(&self, ids: Vec<usize>) -> Vec<usize> {
        ids.into_iter().filter(|&id| self.node_index(id).is_some()).collect()
    }

    /// Close nodes, as one: a selection is cleared afterwards.
    fn close_all(&mut self, ids: Vec<usize>, cx: &mut Context<Self>) {
        let n = ids.len();
        for id in ids {
            self.close_node(id, cx);
        }
        if n > 1 {
            self.clear_selection();
            self.status = format!("Closed {n} things");
        }
    }

    /// What asking is about, for the confirm rule.
    fn confirm_target(&self, node_id: usize) -> Target<'_> {
        let Some(ni) = self.node_index(node_id) else { return Target::Other };
        let n = &self.nodes[ni];
        match (&n.card, &n.addr) {
            (Some(_), _) => Target::Card,
            (None, Some(a)) => Target::Terminal(self.records.get(a)),
            (None, None) => Target::Other,
        }
    }

    /// `act` on these nodes asks first ([`confirm::needs_confirm`]).
    fn needs_confirm(&self, act: Act, ids: &[usize]) -> bool {
        let targets: Vec<Target> = ids.iter().map(|&id| self.confirm_target(id)).collect();
        confirm::needs_confirm(act, &targets)
    }

    /// The status line while `act` is armed on `ids`.
    fn confirm_line(&self, act: Act, ids: &[usize]) -> String {
        match act {
            Act::Close => {
                let asking = ids.iter().filter(|&&id| self.needs_confirm(Act::Close, &[id])).count();
                let what = if asking == 1 && ids.len() == 1 {
                    "the program running in this terminal".to_string()
                } else if asking == 1 {
                    "the program running in 1 terminal".to_string()
                } else {
                    format!("the programs running in {asking} terminals")
                };
                format!("Closing ends {what} · ⌘W or click Close again, or Esc")
            }
            Act::Delete => {
                let what = if ids.len() == 1 { "this card".to_string() } else { format!("{} cards", ids.len()) };
                format!("Deleting {what} can't be undone · click Delete again, or Esc")
            }
        }
    }

    /// Close a node the way ⌘W does: a terminal ends its program and goes,
    /// a card is archived, a source's run is put away.
    pub(super) fn close_node(&mut self, node_id: usize, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        self.status = format!("Closed {}", self.node_label(ni));
        if self.maximized.as_ref().is_some_and(|m| m.node == node_id) {
            self.restore_maximized();
        }
        let ni = self.node_index(node_id).unwrap_or(ni);
        if self.source_node_of(&self.nodes[ni]).is_some_and(|a| a.kind() == "run") {
            self.close_run_node(node_id);
            return;
        }
        if self.is_opened_deploy(&self.nodes[ni]) {
            self.close_deploy_node(node_id);
            return;
        }
        if self.nodes[ni].card.is_some() {
            // Cards are archived, not deleted (restore them from the agents panel).
            self.archive_cards(vec![node_id], cx);
            return;
        }
        match self.nodes[ni].addr.clone() {
            Some(a) => self.close_terminal(a, cx),
            None if self.nodes[ni].key.is_none() => self.remove_node(node_id),
            None => self.status = "Nothing to close here (a member this computer can't reach)".into(),
        }
    }

    /// Set a terminal's name (its `bg.name` label, as `bgr set --name`
    /// does). Empty clears it.
    pub(super) fn rename_terminal(&mut self, node_id: usize, name: String, cx: &mut Context<Self>) {
        let Some(a) = self.node_index(node_id).and_then(|ni| self.nodes[ni].addr.clone()) else {
            self.status = "Only terminals have names".into();
            return;
        };
        let name: String = name.trim().chars().take(64).collect();
        let Some(c) = self.hc.clone() else {
            #[cfg(test)]
            self.unsent.push(super::writes::Unsent::RenameTerminal { addr: a, name });
            self.status = "Not connected to herdr-core yet".into();
            return;
        };
        let labels = std::collections::BTreeMap::from([("bg.name".to_string(), name.clone())]);
        let a2 = a.clone();
        let lanes = [super::writes::terminal_lane(&a)];
        self.run_write(cx, format!("renaming {a}"), &lanes, async move { c.label(&a2, &labels).await }, move |v, r, _| match r {
            Ok(labels) => {
                // The core's answer: the whole set. Its change event says the same.
                if let Some(t) = v.records.get_mut(&a) {
                    t.labels = labels;
                }
                v.status = if name.is_empty() { "Name cleared".into() } else { format!("Renamed to {:?}", remote::clean(&name)) };
            }
            Err(e) => {
                v.status = format!("rename {a}: {}", remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    /// Whether node `ni` is already where a move into `target` would put it
    /// (a project's or the Inbox's loose canvas counts as "no workspace").
    fn already_in_region(&self, ni: usize, target: &RegionKey) -> bool {
        let current = self.nodes[ni].region.clone().filter(|g| !g.is_home() && Some(g) != self.project.as_ref());
        let loose = target.is_home() || Some(target) == self.project.as_ref();
        current.as_ref() == Some(target) || (current.is_none() && loose)
    }

    /// Move a node into a workspace (`RegionKey::home` of its machine: out
    /// of every workspace), at a free spot inside it. Written like a drag
    /// into it: the target's entry first, then the source's is dropped.
    pub(super) fn move_node_to_region(&mut self, node_id: usize, target: RegionKey, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if let Some(ni) = self.node_index(node_id)
                && let Some(Key::Node(r)) = self.nodes[ni].key.clone()
                && !self.already_in_region(ni, &target)
            {
                self.unsent.push(super::writes::Unsent::MoveToWorkspace { node: r, target });
            }
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let Some(ni) = self.node_index(node_id) else { return };
        let Some(Key::Node(r)) = self.nodes[ni].key.clone() else {
            self.status = "This node can't go in a workspace".into();
            return;
        };
        if self.maximized.as_ref().is_some_and(|m| m.node == node_id) {
            self.restore_maximized();
        }
        let ni = self.node_index(node_id).unwrap_or(ni);
        let name = if target.is_home() || Some(&target) == self.project.as_ref() {
            "no workspace".to_string()
        } else {
            self.regions.iter().find(|g| g.key == target).map(|g| g.label.clone()).unwrap_or_else(|| target.to_string())
        };
        if self.already_in_region(ni, &target) {
            self.status = format!("Already in {}", remote::clean(&name));
            return;
        }
        let at = self.spot_in(ni, &target);
        self.nodes[ni].pos = at;
        self.nodes[ni].auto = false;
        self.hold_nodes(&[node_id]);
        let who = self.node_label(ni);
        self.status = format!("Moved {who} to {}", remote::clean(&name));
        let lanes = [super::writes::node_lane(&r), super::writes::region_lane(&target), super::writes::FLUSH_LANE.to_string()];
        let at = self.entry_at(ni);
        self.run_write(cx, format!("moving {who}"), &lanes, async move { super::sync::move_to(&s, &r, &target, at).await }, move |v, res: Result<(), st::Error>, _| {
            if let Err(e) = res {
                v.on_write_error(Some(node_id), format!("Not moved: {}", remote::clean(&e.to_string())));
            }
        });
    }

    /// A node's name for messages.
    fn node_label(&self, ni: usize) -> String {
        let n = &self.nodes[ni];
        match (&n.addr, &n.card) {
            (Some(a), _) => self.addr_name(a),
            (None, Some(_)) => "the card".into(),
            _ => remote::clean(&n.title),
        }
    }

    /// Where node `ni` goes in `target`: the first free spot inside it
    /// (row by row), else its top-left corner. Into home: just right of
    /// the workspace it is leaving, else where it is.
    fn spot_in(&self, ni: usize, target: &RegionKey) -> Point<f32> {
        let n = &self.nodes[ni];
        let sz = n.shown_size();
        let id = n.id;
        let taken: Vec<(Point<f32>, Size<f32>)> =
            self.nodes.iter().filter(|o| o.id != id && self.shown(o) && o.pin.as_ref().is_none_or(|p| p.anchor != id)).map(|o| (o.pos, o.shown_size())).collect();
        match self.regions.iter().find(|g| &g.key == target) {
            Some(g) => {
                let area = (point(g.pos.x + PAD, g.pos.y + workspaces::LABEL_H + PAD), size(g.size.width - 2. * PAD, g.size.height - workspaces::LABEL_H - 2. * PAD));
                free_spot(area, sz, &taken).unwrap_or(area.0)
            }
            None => {
                let from = n.region.as_ref().and_then(|k| self.regions.iter().find(|g| &g.key == k));
                match from {
                    Some(g) => {
                        let area = (point(g.pos.x + g.size.width + 2. * GAP, g.pos.y), size(sz.width, 100_000.));
                        free_spot(area, sz, &taken).unwrap_or(area.0)
                    }
                    None => n.pos,
                }
            }
        }
    }

    /// The name being typed, while the open menu is asking for one (the headless tests).
    #[cfg(test)]
    pub(super) fn rename_text(&self) -> Option<String> {
        match &self.node_menu.as_ref()?.view {
            View::Rename(t) => Some(t.clone()),
            _ => None,
        }
    }

    /// The open menu's rows, as (label, right-hand text), and the row under
    /// the cursor (the headless tests).
    #[cfg(test)]
    pub(super) fn menu_titles(&self) -> Option<(Vec<(String, String)>, usize)> {
        let m = self.node_menu.as_ref()?;
        Some((self.menu_rows(m).into_iter().map(|r| (r.label, r.right)).collect(), m.cursor))
    }

    fn menu_rows(&self, m: &NodeMenu) -> Vec<Row> {
        let Some(ni) = self.node_index(m.node) else { return Vec::new() };
        let n = &self.nodes[ni];
        let row = |item, label: &str, right: &str| Row { item, label: label.into(), right: right.into(), danger: false };
        let many = !m.extra.is_empty();
        let targets: Vec<&super::Node> = m.targets().into_iter().filter_map(|id| self.node_index(id)).map(|i| &self.nodes[i]).collect();
        match &m.view {
            View::Main if many => {
                let mut out = Vec::new();
                if self.state.is_some() && targets.iter().any(|t| matches!(t.key, Some(Key::Node(_)))) {
                    out.push(row(Item::Move, "Move to workspace", "▸"));
                    out.push(row(Item::MoveProject, "Move to project", "▸"));
                }
                let mut r = row(Item::Close, &format!("Close {}", targets.len()), "");
                if m.confirm.is_act(Act::Close) {
                    r.label = format!("Click again to close {}", targets.len());
                    r.right = "Esc".into();
                    r.danger = true;
                }
                out.push(r);
                // Delete only when every one of them is a card.
                if targets.iter().all(|t| t.card.is_some()) {
                    let mut r = row(Item::DeleteCard, &format!("Delete {} for good", targets.len()), "");
                    r.danger = true;
                    if m.confirm.is_act(Act::Delete) {
                        r.label = format!("Click again to delete {}", targets.len());
                        r.right = "Esc".into();
                    }
                    out.push(r);
                }
                out
            }
            View::Main => {
                let mut out = Vec::new();
                if n.addr.is_some() && n.card.is_none() {
                    out.push(row(Item::Rename, "Rename…", ""));
                }
                if self.session_of(ni).is_some() || n.card.is_some() {
                    let pt = n.font.unwrap_or(crate::terminal::base_font_size());
                    out.push(row(Item::TextSize, "Text size", &format!("{pt:.0} pt ▸")));
                }
                if self.session_of(ni).is_some() {
                    out.push(row(Item::Refit, "Refit (redraw at its size)", ""));
                }
                if let (Some(_), NodeKind::Card { todo, .. }) = (&n.card, &n.kind) {
                    out.push(row(Item::EditCard, if *todo { "Add item" } else { "Edit text" }, ""));
                }
                if let Some(w) = self.widget_of_node(n.id) {
                    out.push(row(Item::WidgetFilter, if w.filter.is_empty() { "Filter…" } else { "Edit filter…" }, ""));
                    out.push(row(Item::WidgetAdd, "Add another here", ""));
                    if self.widget_pins(w) > 0 {
                        out.push(row(Item::WidgetReset, "Reset layout", ""));
                    }
                }
                if self.item_pin(n.id).is_some() {
                    out.push(row(Item::Unpin, "Back to its slot", ""));
                }
                if self.is_loose(n.id) {
                    out.push(row(Item::Unplace, "Back in its widgets", ""));
                }
                if matches!(n.key, Some(Key::Node(_))) && self.state.is_some() {
                    out.push(row(Item::Move, "Move to workspace", "▸"));
                    out.push(row(Item::MoveProject, "Move to project", "▸"));
                }
                let closable = n.card.is_some() || n.addr.is_some() || n.key.is_none() || self.source_node_of(n).is_some_and(|a| a.kind() == "run");
                if closable {
                    let mut r = row(Item::Close, if n.card.is_some() { "Archive" } else { "Close" }, if n.card.is_some() { "⌘W" } else { "" });
                    if m.confirm.is_act(Act::Close) {
                        r.label = "Click again to close".into();
                        r.right = "Esc".into();
                        r.danger = true;
                    }
                    out.push(r);
                }
                if self.widget_of_node(n.id).is_some() {
                    out.push(row(Item::WidgetRemove, "Remove widget", ""));
                }
                if n.card.is_some() {
                    let armed = m.confirm.is_act(Act::Delete);
                    let label = if armed { "Click again to delete" } else { "Delete for good" };
                    out.push(Row { item: Item::DeleteCard, label: label.into(), right: if armed { "Esc".into() } else { String::new() }, danger: true });
                }
                out
            }
            View::Move => {
                // ✓ where they all are.
                let loose = |t: &super::Node| t.region.clone().filter(|g| !g.is_home() && Some(g) != self.project.as_ref());
                let current = loose(n);
                let same = targets.iter().all(|t| loose(t) == current);
                let mark = |here: bool| if here && same { "✓" } else { "" };
                let mut out: Vec<Row> = self
                    .regions
                    .iter()
                    .filter(|g| g.editable())
                    .map(|g| row(Item::Region(Some(g.key.clone())), &remote::clean(&g.label), mark(current.as_ref() == Some(&g.key))))
                    .collect();
                out.push(row(Item::Region(None), "No workspace", mark(current.is_none())));
                out
            }
            View::Project => {
                let same = targets.iter().all(|t| t.project == n.project);
                std::iter::once((None, super::projects::INBOX.to_string()))
                    .chain(self.projects.iter().map(|(k, name)| (Some(k.clone()), name.clone())))
                    .map(|(k, name)| {
                        let here = if same && n.project == k { "✓" } else { "" };
                        row(Item::Project(k), &name, here)
                    })
                    .collect()
            }
            View::Text => {
                use super::windows::TextStep;
                let base = crate::terminal::base_font_size();
                vec![
                    row(Item::Text(TextStep::Bigger), "Bigger", "⌘="),
                    row(Item::Text(TextStep::Smaller), "Smaller", "⌘−"),
                    row(Item::Text(TextStep::Reset), &format!("Back to {base:.0} pt"), "⌘0"),
                ]
            }
            View::Rename(_) => Vec::new(),
        }
    }

    /// Open a sub-list (workspaces, projects) in place, on its ✓ row.
    /// Leaving the list disarms Close or Delete.
    fn menu_view(&mut self, view: View) {
        if let Some(m) = &mut self.node_menu {
            m.view = view;
            m.confirm.clear();
        }
        let rows = self.node_menu.as_ref().map(|m| self.menu_rows(m)).unwrap_or_default();
        if let Some(m) = &mut self.node_menu {
            m.cursor = rows.iter().position(|r| r.right == "✓").unwrap_or(0);
        }
    }

    /// Pick row `k`. `held`: Enter held down, which never confirms.
    fn menu_pick(&mut self, k: usize, held: bool, cx: &mut Context<Self>) {
        let Some(m) = &self.node_menu else { return };
        let node = m.node;
        let targets = m.targets();
        let many = targets.len() > 1;
        let Some(row) = self.menu_rows(m).into_iter().nth(k) else { return };
        // Any other row disarms Close or Delete.
        if !matches!(row.item, Item::Close | Item::DeleteCard)
            && let Some(m) = &mut self.node_menu
        {
            m.confirm.clear();
        }
        match row.item {
            Item::Rename => {
                let ni = self.node_index(node);
                let now = ni.and_then(|ni| self.term_name(&self.nodes[ni])).unwrap_or_default();
                if let Some(m) = &mut self.node_menu {
                    m.view = View::Rename(now);
                }
            }
            Item::EditCard => {
                let todo = self.node_index(node).is_some_and(|ni| matches!(self.nodes[ni].kind, NodeKind::Card { todo: true, .. }));
                self.edit_card(node, if todo { super::cardedit::Editing::NewItem } else { super::cardedit::Editing::Body }, cx);
            }
            Item::TextSize => self.menu_view(View::Text),
            Item::Refit => {
                self.node_menu = None;
                self.refit_terminal(node, cx);
            }
            Item::Text(step) => self.step_text_size(node, step),
            Item::Move => self.menu_view(View::Move),
            Item::MoveProject => self.menu_view(View::Project),
            Item::Project(p) => {
                self.node_menu = None;
                let count = targets.len();
                for id in targets {
                    self.move_node_to_project(id, p.clone(), cx);
                }
                if many {
                    self.status = format!("Moved {count} things to {}", self.project_name(p.as_ref()));
                }
            }
            Item::Close => self.close_asking(targets, None, held, cx),
            Item::DeleteCard => {
                let ids = self.present(targets);
                let asks = self.needs_confirm(Act::Delete, &ids);
                let Some(m) = &mut self.node_menu else { return };
                if asks && m.confirm.press(Act::Delete, ids.clone(), held) == Press::Armed {
                    m.cursor = k;
                    self.status = self.confirm_line(Act::Delete, &ids);
                    return;
                }
                self.node_menu = None;
                self.delete_cards(ids, cx);
            }
            Item::WidgetFilter => self.ask_widget_filter(node),
            Item::WidgetAdd => {
                self.node_menu = None;
                if let Some(w) = self.widget_of_node(node).cloned() {
                    self.add_widget(&w.addr.source, &w.filter, cx);
                }
            }
            Item::WidgetRemove => {
                self.node_menu = None;
                self.remove_widget(node);
            }
            Item::WidgetReset => {
                self.node_menu = None;
                self.reset_widget_layout(node);
            }
            Item::Unpin => {
                self.node_menu = None;
                self.unpin_item(node);
            }
            Item::Unplace => {
                self.node_menu = None;
                self.back_in_widgets(node);
            }
            Item::Region(key) => {
                self.node_menu = None;
                for id in targets {
                    let target = match key.clone().or_else(|| self.project.clone()) {
                        Some(k) => k,
                        None => {
                            let machine = self.node_index(id).and_then(|ni| {
                                let n = &self.nodes[ni];
                                n.addr.as_ref().map(|a| a.machine.clone()).or_else(|| n.card.as_ref().map(|c| c.machine.clone()))
                            });
                            RegionKey::home(machine.unwrap_or(Machine::Local))
                        }
                    };
                    self.move_node_to_region(id, target, cx);
                }
            }
        }
    }

    /// Disarm the open menu's Close or Delete if its targets changed (one
    /// of them went away since it was armed).
    fn sync_menu_confirm(&mut self) {
        let Some(m) = &self.node_menu else { return };
        let present = self.present(m.targets());
        if let Some(m) = &mut self.node_menu {
            m.confirm.keep_if(&present);
        }
    }

    /// Keys while a node's menu is open. It takes them all. `held`: a key
    /// repeat, which never confirms.
    pub(super) fn handle_menu_key(&mut self, ks: &Keystroke, held: bool, cx: &mut Context<Self>) {
        self.sync_menu_confirm();
        let len = match &self.node_menu {
            Some(m) => self.menu_rows(m).len(),
            None => return,
        };
        let Some(m) = &mut self.node_menu else { return };
        let mods = &ks.modifiers;
        if let View::Rename(text) = &mut m.view {
            match ks.key.as_str() {
                "escape" => {
                    m.view = View::Main;
                    m.cursor = 0;
                }
                "enter" => {
                    let (node, name) = (m.node, std::mem::take(text));
                    self.node_menu = None;
                    self.rename_terminal(node, name, cx);
                }
                "backspace" if mods.platform || mods.alt => text.clear(),
                "backspace" => {
                    text.pop();
                }
                _ if mods.platform || mods.control => {}
                _ => {
                    if let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) {
                        text.push_str(ch);
                    }
                }
            }
            return;
        }
        match ks.key.as_str() {
            // ⌘W: as pressing Close (the second ⌘W closes what the first armed).
            "w" if mods.platform && !mods.shift && !mods.control && !mods.alt => {
                let targets = m.targets();
                self.close_asking(targets, None, held, cx);
            }
            "escape" | "left" if matches!(m.view, View::Move | View::Project | View::Text) => {
                m.view = View::Main;
                m.cursor = 0;
            }
            "escape" if m.confirm.is_armed() => m.confirm.clear(),
            "escape" => self.node_menu = None,
            "up" => m.cursor = m.cursor.saturating_sub(1),
            "down" => m.cursor = (m.cursor + 1).min(len.saturating_sub(1)),
            "enter" | "space" => {
                let k = m.cursor;
                self.menu_pick(k, held, cx);
            }
            "right" => {
                let k = m.cursor;
                if self.menu_rows(self.node_menu.as_ref().expect("open")).get(k).is_some_and(|r| matches!(r.item, Item::Move | Item::MoveProject | Item::TextSize)) {
                    self.menu_pick(k, false, cx);
                }
            }
            _ => {}
        }
    }

    /// The open menu, under its node's header (right-aligned to it).
    pub(super) fn render_node_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.sync_menu_confirm();
        let m = self.node_menu.as_ref()?;
        let Some(ni) = self.node_index(m.node) else {
            self.node_menu = None;
            return None;
        };
        let m = self.node_menu.as_ref()?;
        let n = &self.nodes[ni];
        let z = self.camera.zoom;
        let p = self.camera.world_to_screen(n.pos);
        let (vw, vh) = self.last_viewport;
        let (x, y) = match m.at {
            Some(at) => (at.x, at.y),
            None => (p.x + n.shown_size().width * z - menu::WIDTH - 4., p.y + HEADER_H * z + 2.),
        };
        let (x, y) = menu::place(x, y, self.menu_rows(m).len(), if self.widget_of_node(m.node).is_some() { 64. } else { 0. }, (vw, vh), STATUS_H);
        let text = theme::c(theme::t().text);
        let dim = theme::c(theme::t().text_faint);
        let head = match &m.view {
            // Away from its header: say what it is for.
            View::Main if !m.extra.is_empty() => Some(format!("{} selected", m.extra.len() + 1)),
            View::Main if m.at.is_some() => Some(self.node_label(ni)),
            View::Main => None,
            View::Move => Some("Move to workspace".to_string()),
            View::Project => Some("Move to project".to_string()),
            View::Rename(_) => Some("Rename".to_string()),
            View::Text => Some(format!("Text size · {:.0} pt", self.nodes[ni].font.unwrap_or(crate::terminal::base_font_size()))),
        };
        let rows = self.menu_rows(m);
        let cursor = m.cursor;
        let mut body: Vec<AnyElement> = Vec::new();
        if let Some(h) = head {
            body.push(menu::heading(
                h,
                match m.view {
                    View::Move | View::Project | View::Text => "← Esc",
                    View::Main => "Esc",
                    View::Rename(_) => "Enter · Esc",
                },
            ));
        }
        // A widget: what it shows, its filter as chips.
        if matches!(m.view, View::Main)
            && m.extra.is_empty()
            && let Some(w) = self.widget_of_node(m.node)
        {
            let chips = super::widgets::filter_chips(&w.filter, 11.);
            body.push(
                div()
                    .mx(px(4.))
                    .mt(px(2.))
                    .mb(px(4.))
                    .px(px(6.))
                    .py(px(6.))
                    .rounded(px(4.))
                    .bg(rgb(theme::t().bg))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(11.))
                            .child(div().text_color(text).child(w.title.clone()))
                            .child(div().text_color(dim).child(format!("{} shown", w.count))),
                    )
                    .child(if chips.is_empty() {
                        div().text_size(px(11.)).text_color(dim).child("Showing everything").into_any_element()
                    } else {
                        div().flex().flex_wrap().gap(px(4.)).children(chips).into_any_element()
                    })
                    .into_any_element(),
            );
        }
        if let View::Rename(t) = &m.view {
            body.push(
                div()
                    .mx(px(4.))
                    .my(px(2.))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(rgb(theme::t().border))
                    .bg(rgb(theme::t().bg))
                    .child(if t.is_empty() { div().text_color(dim).child("name (empty clears it)▏") } else { div().child(format!("{t}▏")) })
                    .into_any_element(),
            );
        }
        if matches!(m.view, View::Move) && rows.len() == 1 {
            body.push(div().px(px(8.)).py(px(3.)).text_size(px(11.)).text_color(dim).child("No workspaces yet (⌘K → Create workspace)").into_any_element());
        }
        for (k, r) in rows.into_iter().enumerate() {
            body.push(
                menu::row(r.label, r.right, k == cursor, r.danger)
                    .on_mouse_move(cx.listener(move |v, _: &MouseMoveEvent, _, cx| {
                        if let Some(m) = &mut v.node_menu
                            && m.cursor != k
                        {
                            m.cursor = k;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.menu_pick(k, false, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
        Some(menu::frame(x, y, body))
    }

    /// A header button that opens this menu (⋯) and, on terminals, a × to close.
    pub(super) fn menu_buttons(&self, i: usize, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let z = self.camera.zoom;
        let n = &self.nodes[i];
        let id = n.id;
        let open = self.node_menu.as_ref().is_some_and(|m| m.node == id);
        let flat = |text: &'static str, tone: Tone, on: bool| IconButton::new(text).scale(z).tone(tone).active(on).lit_by(NODE_HEADER).build();
        let mut out = vec![
            flat("⋯", Tone::Plain, open)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.toggle_node_menu(id);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .into_any_element(),
        ];
        let terminal = n.addr.is_some() && n.card.is_none() && matches!(n.kind, NodeKind::Terminal { .. } | NodeKind::Placeholder { .. });
        if terminal {
            out.push(
                flat("×", Tone::Danger, false)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.close_button(id, cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .into_any_element(),
            );
        }
        out
    }
}

/// The first spot (row by row, in steps) in `area` where a box of `sz`
/// fits without coming within `GAP` of any of `taken`. A box bigger than
/// the area only tries the area's corner.
pub fn free_spot(area: (Point<f32>, Size<f32>), sz: Size<f32>, taken: &[(Point<f32>, Size<f32>)]) -> Option<Point<f32>> {
    const STEP: f32 = 20.;
    let (o, a) = area;
    let free = |p: Point<f32>| taken.iter().all(|(q, s)| p.x + sz.width + GAP <= q.x || q.x + s.width + GAP <= p.x || p.y + sz.height + GAP <= q.y || q.y + s.height + GAP <= p.y);
    let (max_x, max_y) = ((a.width - sz.width).max(0.), (a.height - sz.height).max(0.));
    let mut y = 0.;
    while y <= max_y {
        let mut x = 0.;
        while x <= max_x {
            let p = point(o.x + x, o.y + y);
            if free(p) {
                return Some(p);
            }
            x += STEP;
        }
        y += STEP;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_spot_skips_taken_boxes() {
        let area = (point(0., 0.), size(1000., 600.));
        let sz = size(300., 200.);
        assert_eq!(free_spot(area, sz, &[]), Some(point(0., 0.)));
        // One box at the corner: the next free column to its right.
        let taken = [(point(0., 0.), size(300., 200.))];
        let p = free_spot(area, sz, &taken).unwrap();
        assert_eq!(p.y, 0.);
        assert!(p.x >= 300. + GAP);
        // Full: nothing.
        let full = [(point(-10., -10.), size(1100., 700.))];
        assert_eq!(free_spot(area, sz, &full), None);
        // Bigger than the area: only the corner.
        assert_eq!(free_spot(area, size(2000., 2000.), &[]), Some(point(0., 0.)));
    }
}

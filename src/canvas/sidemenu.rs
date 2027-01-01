//! The sidebar's row menus: ⋯ on a row or header under the pointer, or
//! right-click it. Projects and workspaces rename (typed into the row
//! itself: Enter saves, Esc leaves it) and delete (× too; a second click
//! deletes). Everything moves up and down its list and folds where there
//! is something under it; a section's menu also folds the other sections,
//! unfolds them all and puts them back in their usual order. Another
//! machine's menu also refreshes its connection (`refresh_machine`).

use battleground_hcclient::Machine;
use battleground_state::{self as st, RegionChange, RegionKey};
use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, Point, SharedString, div, point, prelude::*, px, rgb};

use super::sidefold::{self, SECTIONS};
use super::sideorder::SideDrag;
use super::{CanvasView, STATUS_H, writes};
use crate::ui::confirm::{self as rule, Confirm, Press, Target};
use crate::{remote, theme};

const MENU_W: f32 = 232.;

/// A sidebar row or header with a menu.
#[derive(Clone, PartialEq, Debug)]
pub enum SideItem {
    Project(RegionKey),
    Workspace(RegionKey),
    /// A section (key, as in `SECTIONS`).
    Section(&'static str),
    /// An agent status group (its title).
    Group(String),
    /// A machine.
    Machine(Machine),
}

/// What a menu row does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Rename,
    Refresh,
    Fold,
    FoldOthers,
    UnfoldAll,
    Up,
    Down,
    Top,
    Bottom,
    Reset,
    Delete,
}

impl SideItem {
    fn region(&self) -> Option<&RegionKey> {
        match self {
            SideItem::Project(k) | SideItem::Workspace(k) => Some(k),
            _ => None,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            SideItem::Project(_) => "project",
            SideItem::Workspace(_) => "workspace",
            SideItem::Section(_) => "section",
            SideItem::Group(_) => "group",
            SideItem::Machine(_) => "machine",
        }
    }

    /// Its fold key, when something folds under it.
    fn fold(&self) -> Option<(String, bool)> {
        match self {
            SideItem::Section(k) => Some(sidefold::section_fold(k)),
            SideItem::Group(t) => Some(sidefold::group_fold(t)),
            SideItem::Workspace(k) => Some(sidefold::workspace_fold(k)),
            _ => None,
        }
    }
}

pub struct SideMenu {
    pub item: SideItem,
    /// Where the row is (Move up / down); none for rows that stay put.
    place: Option<SideDrag>,
    at: Point<f32>,
    cursor: usize,
    /// Delete, armed on this row: the next press deletes.
    confirm: Confirm<SideItem>,
}

/// A row being renamed: what is typed so far.
pub struct SideRename {
    pub item: SideItem,
    pub text: String,
}

impl CanvasView {
    /// The name a row shows.
    fn side_name(&self, item: &SideItem) -> String {
        match item {
            SideItem::Project(k) => self.project_name(Some(k)),
            SideItem::Workspace(k) => self.regions.iter().find(|r| &r.key == k).map(|r| r.label.clone()).unwrap_or_default(),
            SideItem::Section(k) => SECTIONS.iter().find(|s| s.0 == *k).map_or(k.to_string(), |s| s.1.to_string()),
            SideItem::Group(t) => t.clone(),
            SideItem::Machine(m) => self.machine_label(m),
        }
    }

    /// Whether the user may rename and delete it.
    fn side_editable(&self, item: &SideItem) -> bool {
        match item {
            SideItem::Project(_) => true,
            SideItem::Workspace(k) => self.regions.iter().any(|r| &r.key == k && r.editable()),
            _ => false,
        }
    }

    /// A menu's rows, in order.
    fn side_acts(&self, m: &SideMenu) -> Vec<Act> {
        let mut out = Vec::new();
        let editable = self.side_editable(&m.item);
        if editable {
            out.push(Act::Rename);
        }
        if matches!(m.item, SideItem::Machine(Machine::Named(_))) {
            out.push(Act::Refresh);
        }
        if m.item.fold().is_some() {
            out.push(Act::Fold);
        }
        if matches!(m.item, SideItem::Section(_)) {
            out.extend([Act::FoldOthers, Act::UnfoldAll]);
        }
        if let Some(p) = &m.place
            && p.shown.len() > 1
        {
            let at = p.shown.iter().position(|k| *k == p.key);
            if at != Some(0) {
                out.extend([Act::Up, Act::Top]);
            }
            if at != Some(p.shown.len() - 1) {
                out.extend([Act::Down, Act::Bottom]);
            }
            out.push(Act::Reset);
        }
        if editable {
            out.push(Act::Delete);
        }
        out
    }

    fn act_label(&self, m: &SideMenu, a: Act) -> (String, &'static str, bool) {
        let folded = m.item.fold().is_some_and(|f| self.is_folded(&f));
        match a {
            Act::Rename => ("Rename…".into(), "", false),
            Act::Refresh => ("Refresh connection".into(), "", false),
            Act::Fold => match (&m.item, folded) {
                (SideItem::Workspace(_), true) => ("Show what is in it".into(), "", false),
                (SideItem::Workspace(_), false) => ("Hide what is in it".into(), "", false),
                (_, true) => ("Unfold".into(), "click", false),
                (_, false) => ("Fold".into(), "click", false),
            },
            Act::FoldOthers => ("Fold the other sections".into(), "", false),
            Act::UnfoldAll => ("Unfold every section".into(), "", false),
            Act::Up => ("Move up".into(), "", false),
            Act::Down => ("Move down".into(), "", false),
            Act::Top => ("Move to the top".into(), "", false),
            Act::Bottom => ("Move to the bottom".into(), "", false),
            Act::Reset => ("Usual order".into(), "", false),
            Act::Delete if m.confirm.is_armed() => ("Click again to delete".into(), "Esc", true),
            Act::Delete => (format!("Delete {}", m.item.kind()), "", false),
        }
    }

    /// ⋯ or right-click: the row's menu at `at` (again: closes it).
    pub(super) fn toggle_side_menu(&mut self, item: SideItem, at: Point<f32>, place: Option<SideDrag>) {
        if self.side_menu.as_ref().is_some_and(|m| m.item == item) {
            self.side_menu = None;
        } else {
            self.node_menu = None;
            self.side_menu = Some(SideMenu { item, place, at, cursor: 0, confirm: Confirm::default() });
        }
    }

    /// ×: delete, after a second click (the menu opens with Delete armed).
    /// ⌘K "Delete workspace" comes here too.
    pub(super) fn side_delete_click(&mut self, item: SideItem, at: Point<f32>, place: Option<SideDrag>, cx: &mut Context<Self>) {
        // The menu already open on this row keeps what it has armed.
        let (mut confirm, open_place) = match self.side_menu.take() {
            Some(m) if m.item == item => (m.confirm, m.place),
            _ => (Confirm::default(), None),
        };
        if !rule::needs_confirm(rule::Act::Delete, &[Target::Region]) || confirm.press(rule::Act::Delete, vec![item.clone()], false) == Press::Confirmed {
            self.delete_side_item(item, cx);
            return;
        }
        self.node_menu = None;
        self.status = self.delete_warning(&item);
        let mut m = SideMenu { item, place: place.or(open_place), at, cursor: 0, confirm };
        m.cursor = self.side_acts(&m).iter().position(|a| *a == Act::Delete).unwrap_or(0);
        self.side_menu = Some(m);
    }

    fn delete_warning(&self, item: &SideItem) -> String {
        let name = remote::clean(&self.side_name(item));
        match item {
            SideItem::Project(_) => format!("Delete project {name:?}? Its terminals and workspaces go to the Inbox · click again, or Esc"),
            _ => format!("Delete workspace {name:?}? What is in it stays where it is · click again, or Esc"),
        }
    }

    /// Start typing a row's new name, in the row.
    pub(super) fn start_side_rename(&mut self, item: SideItem) {
        self.side_menu = None;
        let text = self.side_name(&item);
        self.side_rename = Some(SideRename { item, text });
    }

    /// Save a rename being typed (an empty or unchanged name: nothing).
    pub(super) fn commit_side_rename(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.side_rename.take() else { return };
        let name = r.text.trim().to_string();
        if name.is_empty() || name == self.side_name(&r.item) {
            return;
        }
        if let Some(k) = r.item.region() {
            self.rename_region(k.clone(), r.item.kind(), name, cx);
        }
    }

    /// Rename a project or workspace (the names on one machine are unique).
    pub(super) fn rename_region(&mut self, key: RegionKey, kind: &'static str, name: String, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let lanes = [writes::region_lane(&key)];
        let shown = remote::clean(&name);
        // Shown at once; the documents confirm (or put it back).
        if let Some(r) = self.regions.iter_mut().find(|r| r.key == key) {
            r.label = shown.clone();
        }
        if let Some(p) = self.projects.iter_mut().find(|(k, _)| *k == key) {
            p.1 = shown.clone();
        }
        self.status = format!("Renamed the {kind} to {shown:?}");
        self.run_write(cx, format!("a {kind}'s name"), &lanes, async move { s.update_region(&key, RegionChange::Name(name)).await }, move |v, r, _| {
            match r {
                Ok(()) => {}
                Err(st::Error::NameTaken) => v.status = format!("Not renamed: something here is already called {shown:?}"),
                Err(e) => {
                    v.status = format!("rename: {}", remote::clean(&e.to_string()));
                    v.stop_quitting();
                }
            }
            v.canvas_dirty = true;
        });
    }

    /// Delete a project (its terminals and workspaces go to the Inbox) or a
    /// workspace (what is in it stays where it is).
    fn delete_side_item(&mut self, item: SideItem, cx: &mut Context<Self>) {
        match item {
            SideItem::Workspace(key) => match self.regions.iter().position(|r| r.key == key) {
                Some(k) => self.delete_workspace(k, cx),
                None => self.status = "That workspace is gone already".into(),
            },
            SideItem::Project(key) => {
                let Some(s) = self.state.clone() else {
                    self.status = super::sync::STILL_READING.into();
                    return;
                };
                let name = remote::clean(&self.project_name(Some(&key)));
                if self.project.as_ref() == Some(&key) {
                    self.switch_project(None, cx);
                }
                self.projects.retain(|(k, _)| *k != key);
                self.status = format!("Deleted project {name:?}: its terminals and workspaces are on the Inbox");
                // Its members go to home (the Inbox): not while a layout flush is out.
                let lanes = [writes::region_lane(&key), writes::FLUSH_LANE.to_string()];
                self.run_write(cx, format!("deleting project {name}"), &lanes, async move { s.delete_region(&key).await }, |v, r, _| {
                    if let Err(e) = r {
                        v.status = format!("delete project: {}", remote::clean(&e.to_string()));
                        v.stop_quitting();
                    }
                    v.canvas_dirty = true;
                });
            }
            _ => {}
        }
    }

    /// Keys while a row is being renamed. It takes them all.
    pub(super) fn handle_side_rename_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(r) = &mut self.side_rename else { return };
        let m = &ks.modifiers;
        match ks.key.as_str() {
            "escape" => self.side_rename = None,
            "enter" => self.commit_side_rename(cx),
            "backspace" if m.platform => r.text.clear(),
            "backspace" if m.alt => {
                let keep = r.text.trim_end().rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
                r.text.truncate(keep);
            }
            "backspace" => {
                r.text.pop();
            }
            "v" if m.platform => {
                if let Some(t) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    r.text.push_str(&t.replace(['\n', '\r'], " "));
                }
            }
            _ if m.platform || m.control => {}
            _ => {
                if let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) {
                    r.text.push_str(ch);
                }
            }
        }
    }

    /// Keys while a row's menu is open. It takes them all. `held`: a key
    /// repeat, which never confirms.
    pub(super) fn handle_side_menu_key(&mut self, ks: &Keystroke, held: bool, cx: &mut Context<Self>) {
        let Some(m) = &self.side_menu else { return };
        let n = self.side_acts(m).len();
        let Some(m) = &mut self.side_menu else { return };
        match ks.key.as_str() {
            "escape" if m.confirm.is_armed() => m.confirm.clear(),
            "escape" => self.side_menu = None,
            "up" | "k" => m.cursor = m.cursor.saturating_sub(1),
            "down" | "j" => m.cursor = (m.cursor + 1).min(n.saturating_sub(1)),
            "enter" | "space" => {
                let k = m.cursor;
                self.side_menu_pick(k, held, cx);
            }
            _ => {}
        }
    }

    fn side_menu_pick(&mut self, k: usize, held: bool, cx: &mut Context<Self>) {
        let Some(m) = &self.side_menu else { return };
        let Some(act) = self.side_acts(m).get(k).copied() else { return };
        let (item, place) = (m.item.clone(), m.place.clone());
        // Any other row disarms Delete.
        if act != Act::Delete
            && let Some(m) = &mut self.side_menu
        {
            m.confirm.clear();
        }
        // Moves and folds keep the menu open (to press again); the rest close it.
        match act {
            Act::Rename => self.start_side_rename(item),
            Act::Refresh => {
                self.side_menu = None;
                if let SideItem::Machine(m) = item {
                    self.refresh_machine(m, cx);
                }
            }
            Act::Delete => {
                let asks = rule::needs_confirm(rule::Act::Delete, &[Target::Region]);
                let Some(m) = &mut self.side_menu else { return };
                if asks && m.confirm.press(rule::Act::Delete, vec![item.clone()], held) == Press::Armed {
                    self.status = self.delete_warning(&item);
                } else {
                    self.side_menu = None;
                    self.delete_side_item(item, cx);
                }
            }
            Act::Fold => {
                if let Some(f) = item.fold() {
                    self.toggle_fold(&f, cx);
                }
            }
            Act::FoldOthers | Act::UnfoldAll => {
                let folds: Vec<(String, bool)> =
                    SECTIONS.iter().map(|(key, _)| (sidefold::section_fold(key).0, act == Act::FoldOthers && item != SideItem::Section(key))).collect();
                self.set_folds(&folds, cx);
                self.side_menu = None;
            }
            Act::Up | Act::Down | Act::Top | Act::Bottom => {
                let by = match act {
                    Act::Up => -1,
                    Act::Down => 1,
                    Act::Top => isize::MIN,
                    _ => isize::MAX,
                };
                if let Some(p) = place {
                    self.side_nudge(&p, by, cx);
                }
                self.side_menu = None;
            }
            Act::Reset => {
                if let Some(p) = place {
                    self.side_order_reset(p.list, cx);
                }
                self.side_menu = None;
            }
        }
        if let Some(m) = &self.side_menu {
            let n = self.side_acts(m).len();
            if let Some(m) = &mut self.side_menu {
                m.cursor = m.cursor.min(n.saturating_sub(1));
            }
        }
    }

    /// The open row menu.
    pub(super) fn render_side_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.side_menu.as_ref()?;
        let acts = self.side_acts(m);
        let (_, vh) = self.last_viewport;
        let height = 30. + acts.len() as f32 * 22.;
        let (x, y) = (m.at.x, m.at.y.clamp(8., (vh - STATUS_H - height - 8.).max(8.)));
        let t = theme::t();
        let body = acts.into_iter().enumerate().map(|(k, a)| {
            let (label, right, danger) = self.act_label(m, a);
            let color = if danger { rgb(t.err) } else { rgb(t.text) };
            div()
                .flex()
                .items_center()
                .gap_2()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(4.))
                .text_color(color)
                .when(k == m.cursor, |d| d.bg(rgb(t.surface_hi)))
                .cursor_pointer()
                .on_mouse_move(cx.listener(move |v, _: &MouseMoveEvent, _, cx| {
                    if let Some(m) = &mut v.side_menu
                        && m.cursor != k
                    {
                        m.cursor = k;
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                        v.side_menu_pick(k, false, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(div().flex_1().overflow_hidden().whitespace_nowrap().child(label))
                .child(div().flex_none().text_color(rgb(t.text_faint)).child(right))
        });
        Some(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(MENU_W))
                .p(px(4.))
                .rounded(px(6.))
                .bg(rgb(t.panel))
                .border_1()
                .border_color(rgb(t.border))
                .text_size(px(13.))
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px(px(8.))
                        .pt(px(4.))
                        .pb(px(2.))
                        .flex()
                        .justify_between()
                        .text_size(px(11.))
                        .text_color(rgb(t.text_faint))
                        .child(div().overflow_hidden().whitespace_nowrap().child(remote::clean(&self.side_name(&m.item))))
                        .child("Esc"),
                )
                .children(body)
                .into_any_element(),
        )
    }

    /// Where a row's menu opens: beside the sidebar, level with the click.
    pub(super) fn side_menu_at(&self, ev: &MouseDownEvent) -> Point<f32> {
        point(super::panels::SIDEBAR_W + 4., self.local(ev.position).y - 12.)
    }

    /// ⋯ (and × for what can be deleted) for a row, shown while the
    /// pointer is on it (`group`) or its menu is open.
    pub(super) fn side_row_actions(&self, item: SideItem, group: SharedString, place: Option<SideDrag>, cx: &mut Context<Self>) -> AnyElement {
        let t = theme::t();
        let open = self.side_menu.as_ref().is_some_and(|m| m.item == item);
        let deletable = self.side_editable(&item);
        let button = |label: &'static str, hover: u32| {
            div()
                .flex_none()
                .w(px(18.))
                .h(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(3.))
                .text_size(px(12.))
                .text_color(rgb(t.text_faint))
                .cursor_pointer()
                .hover(move |d| d.text_color(rgb(hover)).bg(rgb(t.border)))
                .child(label)
        };
        let (a, b) = (item.clone(), item);
        let (pa, pb) = (place.clone(), place);
        div()
            .flex()
            .flex_none()
            .gap(px(2.))
            .when(!open, |d| d.opacity(0.).group_hover(group, |s| s.opacity(1.)))
            .child(button("⋯", t.text).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    v.toggle_side_menu(a.clone(), v.side_menu_at(ev), pa.clone());
                    cx.stop_propagation();
                    cx.notify();
                }),
            ))
            .when(deletable, |d| {
                d.child(button("×", t.err).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        v.side_delete_click(b.clone(), v.side_menu_at(ev), pb.clone(), cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
            })
            .into_any_element()
    }

    /// The new name being typed into a row, with its caret, if this row is
    /// being renamed.
    pub(super) fn side_rename_field(&self, item: &SideItem) -> Option<AnyElement> {
        let r = self.side_rename.as_ref().filter(|r| &r.item == item)?;
        let t = theme::t();
        Some(
            div()
                .flex_1()
                .flex()
                .items_center()
                .gap_2()
                .overflow_hidden()
                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(rgb(t.text)).child(format!("{}▏", r.text)))
                .child(div().flex_none().text_size(px(10.)).text_color(rgb(t.text_faint)).child("↩ · esc"))
                .into_any_element(),
        )
    }
}

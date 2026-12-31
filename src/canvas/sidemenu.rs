//! Renaming and deleting projects and workspaces from the sidebar: ⋯ and ×
//! on a row under the pointer, or right-click it. Rename types into the
//! row itself (Enter saves, Esc leaves it); Delete asks for a second click.

use battleground_state::{self as st, RegionChange, RegionKey};
use gpui::{AnyElement, Context, Keystroke, MouseButton, MouseDownEvent, MouseMoveEvent, Point, SharedString, div, point, prelude::*, px, rgb};

use super::{CanvasView, STATUS_H, writes};
use crate::{remote, theme};

const MENU_W: f32 = 232.;

/// A sidebar row that can be renamed and deleted.
#[derive(Clone, PartialEq, Debug)]
pub enum SideItem {
    Project(RegionKey),
    Workspace(RegionKey),
}

impl SideItem {
    fn key(&self) -> &RegionKey {
        match self {
            SideItem::Project(k) | SideItem::Workspace(k) => k,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            SideItem::Project(_) => "project",
            SideItem::Workspace(_) => "workspace",
        }
    }
}

pub struct SideMenu {
    pub item: SideItem,
    at: Point<f32>,
    cursor: usize,
    /// Delete was picked once: the next pick deletes.
    confirm: bool,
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
        }
    }

    /// ⋯ or right-click: the row's menu at `at` (again: closes it).
    pub(super) fn toggle_side_menu(&mut self, item: SideItem, at: Point<f32>) {
        if self.side_menu.as_ref().is_some_and(|m| m.item == item) {
            self.side_menu = None;
        } else {
            self.node_menu = None;
            self.side_menu = Some(SideMenu { item, at, cursor: 0, confirm: false });
        }
    }

    /// ×: delete, after a second click (the menu opens with Delete armed).
    pub(super) fn side_delete_click(&mut self, item: SideItem, at: Point<f32>, cx: &mut Context<Self>) {
        if self.side_menu.as_ref().is_some_and(|m| m.item == item && m.confirm) {
            self.side_menu = None;
            self.delete_side_item(item, cx);
            return;
        }
        self.node_menu = None;
        self.status = self.delete_warning(&item);
        self.side_menu = Some(SideMenu { item, at, cursor: 1, confirm: true });
    }

    fn delete_warning(&self, item: &SideItem) -> String {
        let name = remote::clean(&self.side_name(item));
        match item {
            SideItem::Project(_) => format!("Delete project {name:?}? Its terminals and workspaces go to the Inbox · click again, or Esc"),
            SideItem::Workspace(_) => format!("Delete workspace {name:?}? What is in it stays where it is · click again, or Esc"),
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
        self.rename_region(r.item.key().clone(), r.item.kind(), name, cx);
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

    /// Keys while a row's menu is open. It takes them all.
    pub(super) fn handle_side_menu_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(m) = &mut self.side_menu else { return };
        match ks.key.as_str() {
            "escape" if m.confirm => m.confirm = false,
            "escape" => self.side_menu = None,
            "up" => m.cursor = 0,
            "down" => m.cursor = 1,
            "enter" | "space" => {
                let k = m.cursor;
                self.side_menu_pick(k, cx);
            }
            _ => {}
        }
    }

    fn side_menu_pick(&mut self, k: usize, cx: &mut Context<Self>) {
        let Some(m) = &mut self.side_menu else { return };
        let item = m.item.clone();
        match k {
            0 => self.start_side_rename(item),
            _ if m.confirm => {
                self.side_menu = None;
                self.delete_side_item(item, cx);
            }
            _ => {
                m.confirm = true;
                m.cursor = 1;
                self.status = self.delete_warning(&item);
            }
        }
    }

    /// The open row menu: Rename…, Delete.
    pub(super) fn render_side_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.side_menu.as_ref()?;
        let (_, vh) = self.last_viewport;
        let (x, y) = (m.at.x, m.at.y.clamp(8., (vh - STATUS_H - 110.).max(8.)));
        let t = theme::t();
        let kind = m.item.kind();
        let rows = [
            ("Rename…".to_string(), String::new(), false),
            if m.confirm { ("Click again to delete".to_string(), "Esc".to_string(), true) } else { (format!("Delete {kind}"), String::new(), false) },
        ];
        let body = rows.into_iter().enumerate().map(|(k, (label, right, danger))| {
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
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.side_menu_pick(k, cx);
                    cx.stop_propagation();
                    cx.notify();
                }))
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
    pub(super) fn side_menu_at(ev: &MouseDownEvent) -> Point<f32> {
        point(super::panels::SIDEBAR_W + 4., f32::from(ev.position.y) - 12.)
    }

    /// ⋯ and × for a row, shown while the pointer is on it (`group`) or
    /// its menu is open.
    pub(super) fn side_row_actions(&self, item: SideItem, group: SharedString, cx: &mut Context<Self>) -> AnyElement {
        let t = theme::t();
        let open = self.side_menu.as_ref().is_some_and(|m| m.item == item);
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
        div()
            .flex()
            .flex_none()
            .gap(px(2.))
            .when(!open, |d| d.opacity(0.).group_hover(group, |s| s.opacity(1.)))
            .child(button("⋯", t.text).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    v.toggle_side_menu(a.clone(), Self::side_menu_at(ev));
                    cx.stop_propagation();
                    cx.notify();
                }),
            ))
            .child(button("×", t.err).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    v.side_delete_click(b.clone(), Self::side_menu_at(ev), cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            ))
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

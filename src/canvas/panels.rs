//! Screen-space panels over the canvas: the sidebar (sections of projects,
//! machines, workspaces, widgets, agents grouped by what they need, and
//! archived cards; each section folds and drags, see `sidefold.rs`) and
//! the minimap.

use battleground_hcclient::Machine;
use battleground_state::Shown;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Hsla, MouseButton, MouseDownEvent, Point, Window, canvas, div, fill, point, prelude::*,
    px, rgb, size,
};

use super::sidefold::{self, Head, SECTIONS};
use super::sidemenu::SideItem;
use super::sideorder::{self, Carry, SideDrag};
use super::{CanvasView, STATUS_H, attention, hosts};
use crate::camera::{Camera, CameraFlight};
use crate::theme;

pub const SIDEBAR_W: f32 = 270.0;
pub(super) const MINIMAP: (f32, f32) = (240., 160.);
pub(super) const MINIMAP_MARGIN: f32 = 12.0;

/// How the minimap maps to the world, from the last render.
#[derive(Clone, Copy)]
pub struct MinimapXf {
    /// Screen position of the minimap's top-left corner.
    origin: Point<f32>,
    /// World point drawn at that corner.
    world: Point<f32>,
    scale: f32,
}

impl MinimapXf {
    fn to_world(self, screen: Point<f32>) -> Point<f32> {
        point(self.world.x + (screen.x - self.origin.x) / self.scale, self.world.y + (screen.y - self.origin.y) / self.scale)
    }
}

/// Which sidebar group an agent is in.
#[derive(Clone, Copy, PartialEq)]
enum Group {
    Blocked,
    Done,
    Waiting,
    Working,
    /// Done (or an error), and its live parent agent has it.
    Reported,
    Idle,
    Unknown,
}

/// One agent row in the sidebar.
struct Row {
    node: usize,
    /// Its terminal's address: its key in the sidebar's order.
    key: String,
    name: String,
    role: Option<String>,
    detail: String,
    group: Group,
    color: Option<Hsla>,
    /// The project it is in, when that isn't the one on screen.
    elsewhere: Option<String>,
}

impl CanvasView {
    /// Width the sidebar takes from the canvas (0 when hidden).
    pub(super) fn sidebar_width(&self) -> f32 {
        if self.show_sidebar && self.maximized.is_none() { SIDEBAR_W } else { 0. }
    }

    /// A camera showing this world rectangle in the part of the window the
    /// panels leave free.
    pub(super) fn framing(&self, origin: Point<f32>, size: (f32, f32)) -> Camera {
        let left = self.sidebar_width();
        let (vw, vh) = self.last_viewport;
        let mut cam = Camera::framing(origin, size, (vw - left, vh - STATUS_H), 1.0);
        cam.pos.x -= left / cam.zoom;
        cam
    }

    /// Fly to every node and workspace.
    pub(super) fn fly_to_fit_all(&mut self) {
        let rects = self
            .nodes
            .iter()
            .filter(|n| self.shown(n))
            .map(|n| (n.pos, n.shown_size()))
            .chain(self.regions.iter().map(|r| (r.pos, r.size)));
        let (mut a, mut b) = (point(f32::MAX, f32::MAX), point(f32::MIN, f32::MIN));
        for (p, s) in rects {
            a = point(a.x.min(p.x), a.y.min(p.y));
            b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
        }
        if a.x > b.x {
            return;
        }
        let target = self.framing(point(a.x - 40., a.y - 40.), (b.x - a.x + 80., b.y - a.y + 80.));
        self.flight = Some(CameraFlight::new(self.camera, target));
    }

    /// Center the camera on a world point (minimap clicks).
    fn center_on(&mut self, world: Point<f32>) {
        let left = self.sidebar_width();
        let (vw, vh) = self.last_viewport;
        let z = self.camera.zoom;
        self.flight = None;
        self.camera.pos = point(world.x - (left + (vw - left) / 2.) / z, world.y - (vh - STATUS_H) / 2. / z);
    }

    /// Mouse down or drag at a screen point on the minimap.
    pub(super) fn minimap_drag(&mut self, screen: Point<f32>) {
        if let Some(xf) = self.minimap_xf {
            self.center_on(xf.to_world(screen));
        }
    }

    fn agent_rows(&self) -> Vec<Row> {
        self.nodes
            .iter()
            .filter_map(|n| {
                let a = n.addr.as_ref()?;
                let t = self.records.get(a)?;
                let name = self.term_name(n).unwrap_or_else(|| a.to_string());
                let att = self.attention_of(n);
                let label = att.and_then(|x| attention::state_label(x, |t| self.addr_name(t)));
                let message = att.and_then(|x| x.message.clone()).filter(|m| !m.is_empty());
                let detail = crate::remote::clean(&match (label, message) {
                    (Some(l), Some(m)) => format!("{l}: {m}"),
                    (Some(l), None) if att.is_some_and(|x| x.reports_to.is_some() || x.waiting_on.is_some()) => l,
                    (_, Some(m)) => m,
                    _ => t.title.clone(),
                });
                let group = match att {
                    Some(x) if x.needs_user && x.state == Shown::Blocked => Group::Blocked,
                    Some(x) if x.needs_user => Group::Done,
                    Some(x) if x.reports_to.is_some() => Group::Reported,
                    Some(x) => match x.state {
                        Shown::Waiting => Group::Waiting,
                        Shown::Working => Group::Working,
                        Shown::Idle => Group::Idle,
                        _ => Group::Unknown,
                    },
                    None => Group::Unknown,
                };
                let elsewhere = (n.project != self.project).then(|| self.project_name(n.project.as_ref()));
                // Other projects' terminals only when they need you (tagged with their project).
                if elsewhere.is_some() && !matches!(group, Group::Blocked | Group::Done) {
                    return None;
                }
                Some(Row { node: n.id, key: a.to_string(), name, role: self.role_of(n), detail, group, color: att.and_then(attention::state_color), elsewhere })
            })
            .collect()
    }

    /// The ⌘T pill on a MACHINES row: on the machine new terminals and
    /// agents go to now (outlined while that follows the focused node,
    /// filled with a lock once locked there); on the others only under the
    /// pointer. Clicking it locks new terminals to that machine, or unlocks.
    fn new_terminals_pill(&self, m: &Machine, dest: &Machine, group: gpui::SharedString, cx: &mut Context<Self>) -> AnyElement {
        let t = theme::t();
        let locked = self.locked_machine.as_ref() == Some(m);
        let here = dest == m;
        let col = if locked { t.accent } else { t.text_dim };
        // A small lock, drawn: the shackle, then the body.
        let lock = div()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .child(div().w(px(5.)).h(px(4.)).border_1().border_b_0().border_color(rgb(col)).rounded_t(px(2.5)))
            .child(div().w(px(7.)).h(px(5.)).rounded(px(1.)).bg(rgb(col)));
        let target = m.clone();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(3.))
            .px(px(4.))
            .h(px(16.))
            .rounded(px(4.))
            .border_1()
            .text_size(px(10.))
            .cursor_pointer()
            .when(locked, |d| d.border_color(rgb(t.accent)).bg(theme::c(t.accent).opacity(0.18)).text_color(rgb(t.accent)))
            .when(!locked, |d| d.border_color(theme::c(t.text_faint).opacity(0.6)).text_color(rgb(t.text_faint)).hover(|d| d.text_color(rgb(t.text)).border_color(rgb(t.text_dim))))
            .when(!here && !locked, |d| d.opacity(0.).group_hover(group, |s| s.opacity(0.7)))
            .child("⌘T")
            .when(locked, |d| d.child(lock))
            .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                let next = if v.locked_machine.as_ref() == Some(&target) { None } else { Some(target.clone()) };
                v.lock_machine(next, cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .into_any_element()
    }

    /// MACHINES: each one hc reaches, its line, what to do when it can't be
    /// used, the ⌘T pill (where new terminals go), "+" (a terminal there), and "resume all" when terminals there are
    /// offered a resume. Clicking a row sends ⌘T and new agents there.
    fn render_machines(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dim = theme::c(theme::t().text_faint);
        let text = theme::c(theme::t().text);
        let soft = theme::c(theme::t().text_dim);
        let mut rows: Vec<(Machine, String, Option<&'static str>, Option<String>)> = vec![(Machine::Local, "local".into(), None, None)];
        for (name, row) in &self.machines {
            let word = crate::remote::link_word(row.info.as_ref()).filter(|_| row.info.is_some()).or(if row.info.is_none() { Some("not added") } else { None });
            rows.push((Machine::Named(name.clone()), crate::remote::clean(name), word, row.problem.clone()));
        }
        let key = |m: &Machine| match m {
            Machine::Local => "@local".to_string(),
            Machine::Named(n) => n.to_string(),
        };
        self.side_order.sort("machines", &mut rows, |r| key(&r.0));
        let shown: sideorder::Shown = Rc::new(rows.iter().map(|r| key(&r.0)).collect());
        let mut out = Vec::new();
        // Text buttons: dim until the pointer is on them.
        let chip = |label: String, color: u32| {
            div()
                .flex_none()
                .px_1()
                .rounded(px(4.))
                .text_size(px(11.))
                .text_color(rgb(color))
                .cursor_pointer()
                .hover(|d| d.text_color(rgb(theme::t().text)).bg(rgb(theme::t().border)))
                .child(label)
        };
        // Where ⌘T and new agents go now (its row shows the ⌘T pill).
        let dest = self.current_machine();
        for (m, name, word, problem) in rows {
            let offered = self.offered.iter().filter(|a| a.machine == m).count();
            let ok = word.is_none();
            let usable = ok && self.hc.is_some();
            let picked = self.target_machine.as_ref() == Some(&m) || self.board.open.as_ref() == Some(&m);
            let pick = m.clone();
            let new_on = m.clone();
            let mut place = SideDrag::new("machines", "machines", key(&m), &name);
            place.shown = shown.clone();
            let item = SideItem::Machine(name.clone());
            let group: gpui::SharedString = format!("side-machine-{}", key(&m)).into();
            let group_name = group.clone();
            let (menu_item, menu_place) = (item.clone(), place.clone());
            let actions = self.side_row_actions(item, group.clone(), Some(place.clone()), cx);
            let row = side_row()
                .group(group)
                .flex_col()
                .when(picked, |d| d.bg(rgb(theme::t().surface_hi)))
                .on_mouse_down(MouseButton::Right, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    v.toggle_side_menu(menu_item.clone(), v.side_menu_at(ev), Some(menu_place.clone()));
                    cx.stop_propagation();
                    cx.notify();
                }));
            out.push(
                self.sortable(row, place, &shown, cx)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.open_machine(pick.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(side_fold_gap())
                            .child(side_glyph(div().size(px(6.)).rounded_full().bg(if ok { rgb(theme::t().ok) } else { rgb(theme::t().err) })))
                            .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(if picked { text } else { soft }).child(name))
                            .children(word.map(|w| div().text_color(rgb(theme::t().err)).child(w)))
                            .children(if word.is_none() { self.machine_meter(&m) } else { None })
                            .when(usable, |d| d.child(self.new_terminals_pill(&m, &dest, group_name.clone(), cx)))
                            .when(usable, |d| {
                                d.child(chip("+".into(), theme::t().text_faint).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.new_terminal_on(new_on.clone(), cx);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ))
                            })
                            .when(offered > 0, |d| {
                                let m = m.clone();
                                d.child(chip(format!("⟲ resume all ({offered})"), theme::t().ok).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                        v.resume_all(m.clone(), cx);
                                        cx.stop_propagation();
                                        cx.notify();
                                    }),
                                ))
                            })
                            .child(actions),
                    )
                    .children(problem.map(|p| div().pl(px(SIDE_ROW_TEXT)).text_size(px(11.)).text_color(dim).child(p)))
                    .into_any_element(),
            );
        }
        // A broken config file stays in view (status lines come and go).
        if let Some(note) = &self.config_note {
            out.push(side_note().text_size(px(11.)).text_color(rgb(theme::t().warn)).child(format!("config: {note}")).into_any_element());
        }
        out
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.sidebar_width() == 0. {
            return None;
        }
        let dim = theme::c(theme::t().text_faint);
        let rows = self.agent_rows();
        let archived = self.archived_cards().len();
        // The sections there are now, in the order dragged; each folds.
        let mut sections: Vec<(&'static str, &'static str, Option<usize>)> = SECTIONS
            .iter()
            .filter(|(k, _)| match *k {
                "widgets" => !self.fleet.makers.is_empty(),
                "archived" => archived > 0,
                _ => true,
            })
            .map(|&(k, title)| {
                let count = match k {
                    "projects" => Some(self.projects.len() + 1),
                    "machines" => Some(self.machines.len() + 1),
                    "workspaces" => Some(self.regions.len()),
                    "agents" => Some(rows.len()),
                    "archived" => Some(archived),
                    _ => None,
                };
                (k, title, count)
            })
            .collect();
        self.side_order.sort("sections", &mut sections, |s| s.0.to_string());
        let shown: sideorder::Shown = Rc::new(sections.iter().map(|s| s.0.to_string()).collect());
        let mut out: Vec<AnyElement> = Vec::new();
        for (key, title, count) in sections {
            let fold = sidefold::section_fold(key);
            let folded = self.is_folded(&fold);
            let extra = (key == "projects").then(|| div().flex().flex_none().items_center().gap_2().child("⌘K · ⌘\\").child(self.settings_gear(cx)).into_any_element());
            let head = Head {
                fold,
                title: title.to_string(),
                count,
                color: dim,
                item: SideItem::Section(key),
                drag: SideDrag::new("sections", "sections", key.to_string(), title),
                shown: shown.clone(),
                sub: false,
            };
            out.push(self.side_head(head, extra, cx));
            if folded {
                continue;
            }
            match key {
                "projects" => out.extend(self.render_projects(cx)),
                "machines" => out.extend(self.render_machines(cx)),
                "workspaces" => out.extend(self.render_workspaces(&rows, cx)),
                "widgets" => out.extend(self.render_widgets(cx)),
                "agents" => out.extend(self.render_agents(&rows, cx)),
                "archived" => out.extend(self.render_archived(cx)),
                _ => {}
            }
        }

        Some(
            div()
                .id("sidebar")
                .absolute()
                .top_0()
                .left_0()
                .bottom(px(STATUS_H))
                .w(px(SIDEBAR_W))
                .overflow_y_scroll()
                .bg(rgb(theme::t().panel))
                .border_r_1()
                .border_color(rgb(theme::t().border))
                .text_size(px(12.))
                .pb(px(12.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .children(out)
                .into_any_element(),
        )
    }

    /// WORKSPACES: each with how many agents are in it, in the order
    /// dragged; ▸ shows what is in it (dragged among themselves, or onto
    /// another workspace or a project). A terminal dropped on a workspace
    /// goes in it; a workspace dropped on a project moves there.
    fn render_workspaces(&self, rows: &[Row], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dim = theme::c(theme::t().text_faint);
        let soft = theme::c(theme::t().text_dim);
        let text = theme::c(theme::t().text);
        let mut order: Vec<usize> = (0..self.regions.len()).collect();
        self.side_order.sort("workspaces", &mut order, |&k| self.regions[k].key.to_string());
        let shown_ws: sideorder::Shown = Rc::new(order.iter().map(|&k| self.regions[k].key.to_string()).collect());
        let mut out = Vec::new();
        if order.is_empty() {
            out.push(side_note().text_color(dim).child("None here · ⌘K → New workspace").into_any_element());
        }
        for k in order {
            let r = &self.regions[k];
            let inside = self.nodes_in_region(k);
            let agents = rows.iter().filter(|row| inside.contains(&row.node)).count();
            let blocked = rows.iter().filter(|row| inside.contains(&row.node) && row.group == Group::Blocked).count();
            // Rename and delete it from its row (⋯, ×, right-click); renamed in place.
            let item = SideItem::Workspace(r.key.clone());
            let group: gpui::SharedString = format!("side-ws-{k}").into();
            let field = self.side_rename_field(&item);
            let renaming = field.is_some();
            let fold = sidefold::workspace_fold(&r.key);
            let open = !self.is_folded(&fold);
            let drag = SideDrag::new("workspaces", "workspaces", r.key.to_string(), &r.label).carry(Carry::Workspace(r.key.clone()));
            let mut place = drag.clone();
            place.shown = shown_ws.clone();
            let (menu_item, menu_place) = (item.clone(), place.clone());
            let row = side_row()
                .group(group.clone())
                .items_center()
                .gap_2()
                .pl(px(2.))
                .child(self.fold_chevron(fold, cx))
                .child(side_glyph(div().size(px(6.)).rounded(px(2.)).bg(r.color.opacity(0.8))))
                .children(field)
                .when(!renaming, |d| {
                    d.child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(soft).child(r.label.clone()))
                        .when(blocked > 0, |d| d.child(div().text_color(rgb(theme::t().err)).child(format!("{blocked} blocked"))))
                        .child(div().text_color(dim).child(format!("{agents}")))
                        .child(self.side_row_actions(item.clone(), group.clone(), Some(place), cx))
                })
                .on_mouse_down(MouseButton::Right, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                    v.toggle_side_menu(menu_item.clone(), v.side_menu_at(ev), Some(menu_place.clone()));
                    cx.stop_propagation();
                    cx.notify();
                }));
            out.push(
                self.sortable(row, drag, &shown_ws, cx)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.fly_to_region(k);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
            if !open {
                continue;
            }
            // What is in it: terminals by name, cards by their first line.
            let mut members: Vec<(usize, String, String, Hsla)> = inside
                .iter()
                .filter_map(|&id| self.node_index(id))
                .map(|i| &self.nodes[i])
                .map(|n| {
                    let key = n.addr.as_ref().map(|a| a.to_string()).or_else(|| match &n.key {
                        Some(super::Key::Node(r)) => Some(r.key()),
                        _ => None,
                    });
                    let name = match (&n.addr, &n.card) {
                        // As the agent rows name it.
                        (Some(a), _) => self.term_name(n).unwrap_or_else(|| a.to_string()),
                        (None, Some(_)) => n.title.lines().next().map(crate::remote::clean).filter(|t| !t.is_empty()).unwrap_or_else(|| "card".into()),
                        _ => crate::remote::clean(&n.title),
                    };
                    let color = self.attention_of(n).and_then(attention::state_color).unwrap_or(if n.card.is_some() { n.accent.hsla().opacity(0.7) } else { dim });
                    (n.id, key.unwrap_or_else(|| format!("node{}", n.id)), name, color)
                })
                .collect();
            let list_scope: gpui::SharedString = format!("ws:{}", r.key).into();
            self.side_order.sort("ws_members", &mut members, |m| m.1.clone());
            let shown: sideorder::Shown = Rc::new(members.iter().map(|m| m.1.clone()).collect());
            if members.is_empty() {
                out.push(div().pl(px(SIDE_TEXT_X + SIDE_INDENT)).py(px(2.)).text_size(px(11.)).text_color(dim).child("Empty · drop a terminal here").into_any_element());
            }
            for (node, key, name, color) in members {
                let focused = self.focused_node == Some(node);
                let origin_y = self.pane_origin.y;
                let menu_at = move |ev: &MouseDownEvent| point(SIDEBAR_W + 4., f32::from(ev.position.y) - origin_y - 12.);
                let el = side_row()
                    .items_center()
                    .gap_2()
                    // One step in from its workspace.
                    .pl(px(2. + SIDE_INDENT))
                    .text_size(px(11.5))
                    .when(focused, |d| d.bg(rgb(theme::t().surface_hi)))
                    .child(side_fold_gap())
                    .child(side_glyph(div().size(px(5.)).rounded_full().bg(color)))
                    .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(if focused { text } else { soft }).child(name.clone()))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        v.toggle_node_menu_at(node, menu_at(ev));
                        cx.stop_propagation();
                        cx.notify();
                    }));
                out.push(
                    self.sortable(el, SideDrag::new("ws_members", list_scope.clone(), key, &name).carry(Carry::Node(node)), &shown, cx)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                            v.fly_to_node(node, cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
        }
        out
    }

    /// AGENTS: grouped by what they need; each group folds and drags among
    /// the groups, each agent drags within its group, or onto a workspace
    /// or a project to move it there.
    fn render_agents(&self, rows: &[Row], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dim = theme::c(theme::t().text_faint);
        let text = theme::c(theme::t().text);
        let soft = theme::c(theme::t().text_dim);
        let group = |title: &'static str, g: Group| {
            let mut items: Vec<&Row> = rows.iter().filter(|r| r.group == g).collect();
            self.side_order.sort("agents", &mut items, |r| r.key.clone());
            (title, items)
        };
        let mut groups: Vec<(&'static str, Vec<&Row>)> = [
            group("BLOCKED", Group::Blocked),
            group("DONE", Group::Done),
            group("WAITING", Group::Waiting),
            group("WORKING", Group::Working),
            group("DONE · REPORTED TO THEIR AGENT", Group::Reported),
            group("IDLE", Group::Idle),
            group("NO STATUS", Group::Unknown),
        ]
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .collect();
        self.side_order.sort("agent_groups", &mut groups, |g| g.0.to_string());
        let shown_groups: sideorder::Shown = Rc::new(groups.iter().map(|g| g.0.to_string()).collect());
        let mut agent_els: Vec<AnyElement> = Vec::new();
        for (title, items) in groups {
            let fold = sidefold::group_fold(title);
            let folded = self.is_folded(&fold);
            let head = Head {
                fold,
                title: title.to_string(),
                count: Some(items.len()),
                color: dim,
                item: SideItem::Group(title.to_string()),
                drag: SideDrag::new("agent_groups", "agent_groups", title.to_string(), title),
                shown: shown_groups.clone(),
                sub: true,
            };
            agent_els.push(self.side_head(head, None, cx));
            if folded {
                continue;
            }
            // Dragged within its group (each group keeps its own order).
            let shown: sideorder::Shown = Rc::new(items.iter().map(|r| r.key.clone()).collect());
            let scope: gpui::SharedString = format!("agents:{title}").into();
            for row in items {
                let node = row.node;
                let focused = self.focused_node == Some(node);
                let dot = row.color.unwrap_or(dim);
                let group: gpui::SharedString = format!("side-row-{node}").into();
                let menu_open = self.node_menu.as_ref().is_some_and(|m| m.node == node && m.at.is_some() && m.extra.is_empty());
                // ⋯ and ×: shown under the pointer (and while its menu is open).
                let row_button = |label: &'static str, hover: u32| {
                    div()
                        .flex_none()
                        .w(px(18.))
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(3.))
                        .text_size(px(12.))
                        .text_color(dim)
                        .cursor_pointer()
                        .hover(move |d| d.text_color(rgb(hover)).bg(rgb(theme::t().border)))
                        .child(label)
                };
                let origin_y = self.pane_origin.y;
                let menu_at = move |ev: &MouseDownEvent| point(SIDEBAR_W + 4., f32::from(ev.position.y) - origin_y - 12.);
                let el = side_row()
                    .group(group.clone())
                    .flex_col()
                    .when(focused || menu_open, |d| d.bg(rgb(theme::t().surface_hi)));
                agent_els.push(
                    self.sortable(el, SideDrag::new("agents", scope.clone(), row.key.clone(), &row.name).carry(Carry::Node(node)), &shown, cx)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                            v.fly_to_node(node, cx);
                            cx.notify();
                        }))
                        .on_mouse_down(MouseButton::Right, cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                            v.toggle_node_menu_at(node, menu_at(ev));
                            cx.stop_propagation();
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(side_fold_gap())
                                .child(side_glyph(div().size(px(6.)).rounded_full().bg(dot)))
                                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(if focused { text } else { soft }).child(row.name.clone()))
                                .children(row.elsewhere.clone().map(|p| div().flex_none().max_w(px(90.)).overflow_hidden().whitespace_nowrap().text_size(px(10.)).text_color(dim).child(p)))
                                .children(row.role.clone().map(|r| {
                                    div().flex_none().text_size(px(10.5)).text_color(hosts::role_color(&r).opacity(0.85)).child(r)
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .flex_none()
                                        .gap(px(2.))
                                        .when(!menu_open, |d| d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)))
                                        .child(row_button("⋯", theme::t().text).on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                                                v.toggle_node_menu_at(node, menu_at(ev));
                                                cx.stop_propagation();
                                                cx.notify();
                                            }),
                                        ))
                                        .child(row_button("×", theme::t().err).on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                                                v.close_button_at(node, menu_at(ev), cx);
                                                cx.stop_propagation();
                                                cx.notify();
                                            }),
                                        )),
                                ),
                        )
                        .when(!row.detail.is_empty(), |d| {
                            d.child(
                                div()
                                    .pl(px(SIDE_ROW_TEXT))
                                    .text_size(px(11.))
                                    .text_color(dim)
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .child(row.detail.clone()),
                            )
                        })
                        .into_any_element(),
                );
            }
        }
        if rows.is_empty() {
            agent_els.push(side_note().py_2().text_color(dim).child(if self.project.is_some() { "No terminals in this project yet · ⌘T" } else { "No terminals yet · ⌘T, or ⌘K → Start agent" }).into_any_element());
        }
        agent_els
    }

    /// Bottom-right overview of the whole canvas: workspaces, nodes colored by
    /// what they need, and the current view. Click or drag to move the camera.
    pub(super) fn render_minimap(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.show_minimap || self.maximized.is_some() {
            self.minimap_xf = None;
            return None;
        }
        let (vw, vh) = self.last_viewport;
        let left = self.sidebar_width();
        let view_a = self.camera.screen_to_world(point(left, 0.));
        let view_b = self.camera.screen_to_world(point(vw, vh - STATUS_H));
        let parked = &self.parked;
        let nodes: Vec<(Point<f32>, gpui::Size<f32>, Hsla, bool)> = self
            .nodes
            .iter()
            .filter(|n| self.shown(n))
            .map(|n| {
                let att = self.attention_of(n);
                let color = att
                    .filter(|a| (a.needs_user && !parked.contains(&n.id)) || matches!(a.state, Shown::Working | Shown::Waiting))
                    .and_then(attention::state_color)
                    .map(|c| c.opacity(0.65))
                    .unwrap_or(if n.card.is_some() { n.accent.hsla().opacity(0.5) } else { theme::c(theme::t().text_faint).opacity(0.7) });
                (n.pos, n.shown_size(), color, self.focused_node == Some(n.id))
            })
            .collect();
        let regions: Vec<(Point<f32>, gpui::Size<f32>, Hsla)> = self.regions.iter().map(|r| (r.pos, r.size, r.color)).collect();
        let (mut a, mut b) = (view_a, view_b);
        for (p, s) in nodes.iter().map(|n| (n.0, n.1)).chain(regions.iter().map(|r| (r.0, r.1))) {
            a = point(a.x.min(p.x), a.y.min(p.y));
            b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
        }
        let pad = 8.;
        let scale = ((MINIMAP.0 - 2. * pad) / (b.x - a.x)).min((MINIMAP.1 - 2. * pad) / (b.y - a.y));
        // Center the content in the minimap.
        let used = ((b.x - a.x) * scale, (b.y - a.y) * scale);
        let origin = point(vw - MINIMAP.0 - MINIMAP_MARGIN, vh - STATUS_H - MINIMAP.1 - MINIMAP_MARGIN);
        let inner = point(origin.x + (MINIMAP.0 - used.0) / 2., origin.y + (MINIMAP.1 - used.1) / 2.);
        let xf = MinimapXf { origin: inner, world: a, scale };
        self.minimap_xf = Some(xf);
        let po = self.pane_origin;
        let paint = move |_: Bounds<gpui::Pixels>, _: (), window: &mut Window, _: &mut gpui::App| {
            let to = |p: Point<f32>| point(px(po.x + xf.origin.x + (p.x - xf.world.x) * xf.scale), px(po.y + xf.origin.y + (p.y - xf.world.y) * xf.scale));
            let rect = |p: Point<f32>, s: gpui::Size<f32>| Bounds::new(to(p), size(px((s.width * xf.scale).max(2.)), px((s.height * xf.scale).max(2.))));
            for &(p, s, c) in &regions {
                window.paint_quad(fill(rect(p, s), c.opacity(0.08)));
            }
            for &(p, s, c, focused) in &nodes {
                let r = rect(p, s);
                window.paint_quad(fill(r, c));
                if focused {
                    window.paint_quad(gpui::outline(r, theme::c(theme::t().text).opacity(0.8), gpui::BorderStyle::Solid));
                }
            }
            let view = rect(view_a, gpui::Size { width: view_b.x - view_a.x, height: view_b.y - view_a.y });
            window.paint_quad(gpui::outline(view, theme::c(theme::t().text_dim).opacity(0.45), gpui::BorderStyle::Solid));
        };
        Some(
            div()
                .absolute()
                .left(px(origin.x))
                .top(px(origin.y))
                .w(px(MINIMAP.0))
                .h(px(MINIMAP.1))
                .rounded(px(6.))
                .bg(theme::c(theme::t().panel).opacity(0.7))
                .border_1()
                .border_color(theme::c(theme::t().border).opacity(0.6))
                .opacity(0.85)
                .overflow_hidden()
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    v.minimap_drag(v.local(ev.position));
                    v.drag = Some(super::Drag::Minimap);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(canvas(|_, _, _| {}, paint).absolute().size_full())
                .into_any_element(),
        )
    }
}

impl CanvasView {
    /// What the first-run import did, above the status bar until dismissed.
    pub(super) fn render_note(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = self.note.as_ref()?;
        // Wrapped, between the sidebar and the minimap.
        let left = self.sidebar_width() + MINIMAP_MARGIN;
        let right = if self.minimap_xf.is_some() { MINIMAP.0 + 2. * MINIMAP_MARGIN } else { MINIMAP_MARGIN };
        let w = (self.last_viewport.0 - left - right).clamp(240., 620.);
        Some(
            div()
                .absolute()
                .left(px(left))
                .bottom(px(STATUS_H + MINIMAP_MARGIN))
                .w(px(w))
                .p_3()
                .rounded(px(8.))
                .bg(rgb(theme::t().panel))
                .border_1()
                .border_color(rgb(theme::t().border))
                .text_size(px(12.))
                .text_color(rgb(theme::t().text))
                .flex()
                .flex_col()
                .gap_2()
                .items_end()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().w_full().whitespace_normal().child(note.clone()))
                .child(
                    div()
                        .flex_none()
                        .px_2()
                        .rounded(px(4.))
                        .bg(rgb(theme::t().surface))
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(theme::t().surface_hi)))
                        .child("OK")
                        .on_mouse_down(MouseButton::Left, cx.listener(|v, _: &MouseDownEvent, _, cx| {
                            v.note = None;
                            cx.stop_propagation();
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

/// True if a screen point is over a panel (so canvas clicks there are ignored).
pub fn is_over(view: &CanvasView, screen: Point<f32>) -> bool {
    let (vw, vh) = view.last_viewport;
    if screen.x < view.sidebar_width() || view.over_board(screen.x) {
        return true;
    }
    let inside = |r: Option<(Point<f32>, gpui::Size<f32>)>| r.is_some_and(|(p, s)| screen.x >= p.x && screen.x <= p.x + s.width && screen.y >= p.y && screen.y <= p.y + s.height);
    if inside(view.fleet.hud_rect) || inside(view.fleet.toast_rect) || inside(view.fleet.settings_rect) {
        return true;
    }
    view.minimap_xf.is_some()
        && screen.x >= vw - MINIMAP.0 - MINIMAP_MARGIN
        && screen.x <= vw - MINIMAP_MARGIN
        && screen.y >= vh - STATUS_H - MINIMAP.1 - MINIMAP_MARGIN
        && screen.y <= vh - STATUS_H - MINIMAP_MARGIN
}

/// A sidebar row: inset 8px, padded 8 × 4, rounded, lit under the pointer.
/// The sidebar's grid, the same in every section (pixels from its left
/// edge): a row starts at 10 with a fold column (▸, 12 wide), then after
/// an 8 gap a glyph column (a dot or a square, 8 wide) at 30, then the
/// text at 46. A section's title sits in the glyph column, so its rows
/// read as under it; a nested row moves right by [`SIDE_INDENT`].
pub const SIDE_FOLD_W: f32 = 12.;
pub const SIDE_GLYPH_W: f32 = 8.;
pub const SIDE_TEXT_X: f32 = 46.;
pub const SIDE_INDENT: f32 = 16.;
/// Inside a row: from its own left edge to the text column (second lines).
pub const SIDE_ROW_TEXT: f32 = SIDE_TEXT_X - 10.;

/// A sidebar row: content from x = 10 (8 margin, 2 padding).
pub(super) fn side_row() -> gpui::Div {
    div().flex().mx_2().pl(px(2.)).pr_2().py_1().rounded(px(4.)).cursor_pointer().hover(|d| d.bg(rgb(theme::t().surface_hi)))
}

/// An empty fold column (a row with nothing to fold).
pub(super) fn side_fold_gap() -> gpui::Div {
    div().flex_none().w(px(SIDE_FOLD_W))
}

/// The glyph column, holding `glyph` centred (or nothing).
pub(super) fn side_glyph(glyph: impl IntoElement) -> gpui::Div {
    div().flex_none().w(px(SIDE_GLYPH_W)).flex().items_center().justify_center().child(glyph)
}

/// A line of text in the text column (empty states, notes).
pub(super) fn side_note() -> gpui::Div {
    div().pl(px(SIDE_TEXT_X)).pr(px(16.)).py_1()
}

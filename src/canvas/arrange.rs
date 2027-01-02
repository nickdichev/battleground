//! Arranging groups of nodes: multi-select (drag the empty canvas with the
//! magic wand, ⌥-drag a lasso, ⇧-click a header), moving a selection together, and snapping it to a column, a row, or a
//! grid with N columns. With nothing selected, layouts apply to the focused
//! node's workers.

use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, Point, Size, div, point, prelude::*, px, rgb};

use super::CanvasView;
use crate::theme;
use crate::ui::icon_button::IconButton;

/// Space between arranged nodes, in world units.
const GAP: f32 = 32.0;
const GLIDE: Duration = Duration::from_millis(260);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Arrangement {
    /// One column, top to bottom.
    Column,
    /// One row, left to right.
    Row,
    /// A grid as close to square as possible.
    Tidy,
    /// A grid with this many columns.
    Columns(usize),
}

impl Arrangement {
    fn columns(self, n: usize) -> usize {
        match self {
            Arrangement::Column => 1,
            Arrangement::Row => n,
            Arrangement::Tidy => (n as f32).sqrt().ceil() as usize,
            Arrangement::Columns(c) => c,
        }
        .clamp(1, n.max(1))
    }

    fn label(self) -> String {
        match self {
            Arrangement::Column => "a column".into(),
            Arrangement::Row => "a row".into(),
            Arrangement::Tidy => "a grid".into(),
            Arrangement::Columns(c) => format!("{c} columns"),
        }
    }
}

/// Offsets from the group's top-left corner for nodes of these sizes, filled
/// row by row. Each column is as wide as its widest node and each row as tall
/// as its tallest, so nothing overlaps.
pub fn arrange(sizes: &[Size<f32>], a: Arrangement, gap: f32) -> Vec<Point<f32>> {
    let cols = a.columns(sizes.len());
    let rows = sizes.len().div_ceil(cols);
    let mut col_w = vec![0f32; cols];
    let mut row_h = vec![0f32; rows];
    for (k, s) in sizes.iter().enumerate() {
        col_w[k % cols] = col_w[k % cols].max(s.width);
        row_h[k / cols] = row_h[k / cols].max(s.height);
    }
    let offset = |v: &[f32], upto: usize| v[..upto].iter().sum::<f32>() + gap * upto as f32;
    (0..sizes.len()).map(|k| point(offset(&col_w, k % cols), offset(&row_h, k / cols))).collect()
}

/// Something that can be selected and arranged.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Item {
    Node(usize),
    /// A workspace, by index into `regions`.
    Region(usize),
}

/// A node or workspace moving to a new spot (animation). A workspace carries
/// `riders`: the nodes inside it, with their offsets from its corner.
pub struct Glide {
    item: Item,
    riders: Vec<(usize, Point<f32>)>,
    from: Point<f32>,
    to: Point<f32>,
    start: Instant,
}

impl Glide {
    /// The workspace it moves, by index.
    pub fn region(&self) -> Option<usize> {
        match self.item {
            Item::Region(k) => Some(k),
            Item::Node(_) => None,
        }
    }

    /// The workspace's index after the list was rebuilt.
    pub fn set_region(&mut self, k: usize) {
        if let Item::Region(old) = &mut self.item {
            *old = k;
        }
    }

    /// Node ids it moves.
    pub fn node_ids(&self) -> impl Iterator<Item = usize> + '_ {
        let own = match self.item {
            Item::Node(id) => Some(id),
            Item::Region(_) => None,
        };
        own.into_iter().chain(self.riders.iter().map(|r| r.0))
    }
}

impl CanvasView {
    pub(super) fn is_selected(&self, node_id: usize) -> bool {
        self.selected.contains(&node_id)
    }

    pub(super) fn toggle_selected(&mut self, node_id: usize) {
        if let Some(k) = self.selected.iter().position(|&id| id == node_id) {
            self.selected.remove(k);
        } else {
            self.selected.push(node_id);
        }
    }

    pub(super) fn toggle_selected_region(&mut self, k: usize) {
        if let Some(at) = self.selected_regions.iter().position(|&r| r == k) {
            self.selected_regions.remove(at);
        } else {
            self.selected_regions.push(k);
        }
    }

    pub(super) fn clear_selection(&mut self) {
        self.selected.clear();
        self.selected_regions.clear();
    }

    /// How many things are selected, nodes and workspaces.
    pub(super) fn selection_count(&self) -> usize {
        self.selected.iter().filter(|&&id| self.node_index(id).is_some()).count() + self.selected_regions.len()
    }

    /// Nodes that move when the selection moves: the selected ones and
    /// everything inside a selected workspace (pinned cards follow their
    /// node; an item follows its widget, when that moves too).
    pub(super) fn selection_movers(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self.selected.clone();
        for &k in &self.selected_regions {
            out.extend(self.nodes_in_region(k));
        }
        out.sort_unstable();
        out.dedup();
        out.retain(|&id| self.node_index(id).is_some_and(|i| self.nodes[i].pin.is_none()));
        let riding = self.riding_items(&out);
        out.retain(|id| !riding.contains(id));
        out
    }

    /// Of `ids`, the items in a widget that is among them too: they are
    /// carried by it (their places are offsets from its corner), not moved
    /// or dropped on their own.
    pub(super) fn riding_items(&self, ids: &[usize]) -> Vec<usize> {
        let nodes = || ids.iter().filter_map(|&id| self.node_index(id)).map(|i| &self.nodes[i]);
        let widgets: Vec<&battleground_source::NodeAddr> = nodes().filter(|n| self.is_widget_node(n)).filter_map(|n| self.source_node_of(n)).collect();
        nodes().filter(|n| n.in_widget.as_ref().is_some_and(|w| widgets.contains(&w))).map(|n| n.id).collect()
    }

    /// Select the nodes (and loose cards) the lasso touches: its line passes
    /// over them, or its loop takes in any part of them. A workspace is in
    /// when the lasso touches its label strip (not its body: a loop inside
    /// a workspace selects what is in it, not the workspace). A source
    /// widget is in by its header strip too (`pick_size`), for the same
    /// reason.
    pub(super) fn select_in_lasso(&mut self, lasso: &[Point<f32>]) {
        if lasso.is_empty() {
            return;
        }
        // A few screen points of slack, so brushing an edge counts.
        let slack = 4. / self.camera.zoom;
        self.selected_regions = self
            .regions
            .iter()
            .enumerate()
            .filter(|(_, r)| r.editable())
            .filter(|(_, r)| lasso_touches(lasso, r.pos, Size { width: r.size.width, height: super::workspaces::LABEL_H }, slack))
            .map(|(k, _)| k)
            .collect();
        self.selected = self.nodes.iter().filter(|n| n.pin.is_none() && self.shown(n)).filter(|n| lasso_touches(lasso, n.pos, self.pick_size(n), slack)).map(|n| n.id).collect();
    }

    /// What a layout applies to: the selection, else the focused node's
    /// workers, else the focused worker and its siblings. Returns node ids,
    /// and where the group's top-left corner goes.
    fn layout_targets(&self) -> Option<(Vec<Item>, Point<f32>)> {
        let items = self.selected_items();
        if items.len() >= 2 {
            let (x, y) = items.iter().filter_map(|&it| self.item_rect(it)).map(|(p, _)| p).fold((f32::MAX, f32::MAX), |(x, y), p| (x.min(p.x), y.min(p.y)));
            return Some((items, point(x, y)));
        }
        let fi = self.node_index(self.focused_node?)?;
        let workers = self.workers_of(fi);
        // A worker: arrange it with its siblings, next to their parent.
        let (parent, workers) = if workers.is_empty() {
            let parent = self.parent_of(&self.nodes[fi])?;
            let pi = self.node_index(self.terminal_node(&parent)?)?;
            (pi, self.workers_of(pi))
        } else {
            (fi, workers)
        };
        let p = &self.nodes[parent];
        let anchor = point(p.pos.x + p.size.width + 80., p.pos.y);
        Some((workers.into_iter().map(|i| Item::Node(self.nodes[i].id)).collect(), anchor))
    }

    /// The selection as things to arrange: selected workspaces, and selected
    /// nodes that aren't inside one of them (those move with their
    /// workspace), nor items of a widget that moves (they ride with it).
    fn selected_items(&self) -> Vec<Item> {
        let mut carried: Vec<usize> = self.selected_regions.iter().flat_map(|&k| self.nodes_in_region(k)).collect();
        let all: Vec<usize> = carried.iter().chain(&self.selected).copied().collect();
        carried.extend(self.riding_items(&all));
        let regions = self.selected_regions.iter().filter(|&&k| k < self.regions.len()).map(|&k| Item::Region(k));
        let nodes = self.selected.iter().filter(|&&id| self.node_index(id).is_some() && !carried.contains(&id)).map(|&id| Item::Node(id));
        regions.chain(nodes).collect()
    }

    /// Where an item is and how big it looks, in world units.
    fn item_rect(&self, item: Item) -> Option<(Point<f32>, Size<f32>)> {
        match item {
            Item::Node(id) => self.node_index(id).map(|i| (self.nodes[i].pos, self.nodes[i].shown_size())),
            Item::Region(k) => self.regions.get(k).map(|r| (r.pos, r.size)),
        }
    }

    fn set_item_pos(&mut self, item: Item, p: Point<f32>) {
        match item {
            Item::Node(id) => {
                if let Some(i) = self.node_index(id) {
                    self.nodes[i].pos = p;
                }
            }
            Item::Region(k) => {
                if let Some(r) = self.regions.get_mut(k) {
                    r.pos = p;
                }
            }
        }
    }

    pub(super) fn apply_arrangement(&mut self, a: Arrangement) {
        let Some((items, anchor)) = self.layout_targets() else {
            self.status = "Select things first (drag the empty canvas over them, or ⇧-click headers), or focus an orchestrator".into();
            return;
        };
        if self.maximized.is_some() {
            self.restore_maximized();
        }
        // Keep the current reading order: rows for a row, columns for a column.
        let mut order: Vec<(Item, Point<f32>, Size<f32>)> = items.iter().filter_map(|&it| self.item_rect(it).map(|(p, s)| (it, p, s))).collect();
        match a {
            Arrangement::Row => order.sort_by(|a, b| a.1.x.total_cmp(&b.1.x).then(a.1.y.total_cmp(&b.1.y))),
            _ => order.sort_by(|a, b| a.1.y.total_cmp(&b.1.y).then(a.1.x.total_cmp(&b.1.x))),
        }
        let sizes: Vec<Size<f32>> = order.iter().map(|o| o.2).collect();
        let now = Instant::now();
        for ((item, from, _), off) in order.iter().zip(arrange(&sizes, a, GAP)) {
            let riders = match *item {
                Item::Region(k) => self
                    .nodes_in_region(k)
                    .into_iter()
                    .filter_map(|id| self.node_index(id).map(|i| (id, point(self.nodes[i].pos.x - from.x, self.nodes[i].pos.y - from.y))))
                    .collect(),
                Item::Node(_) => Vec::new(),
            };
            // A node now riding a workspace stops its own glide.
            let rider_ids: Vec<usize> = riders.iter().map(|r| r.0).collect();
            self.glides.retain(|g| g.item != *item && !matches!(g.item, Item::Node(id) if rider_ids.contains(&id)));
            self.glides.push(Glide { item: *item, riders, from: *from, to: point(anchor.x + off.x, anchor.y + off.y), start: now });
        }
        self.status = format!("Arranged {} in {}", plural(order.len()), a.label());
        self.layout_keys = false;
    }

    /// Move gliding nodes along; save each one's spot when it lands.
    /// Returns true while any are still moving.
    pub(super) fn step_glides(&mut self) -> bool {
        let glides = std::mem::take(&mut self.glides);
        let mut landed: Vec<usize> = Vec::new();
        let mut riders: Vec<usize> = Vec::new();
        let mut regions: Vec<usize> = Vec::new();
        for g in glides {
            let t = (g.start.elapsed().as_secs_f32() / GLIDE.as_secs_f32()).min(1.);
            let t = 1. - (1. - t) * (1. - t) * (1. - t);
            let p = point(g.from.x + (g.to.x - g.from.x) * t, g.from.y + (g.to.y - g.from.y) * t);
            self.set_item_pos(g.item, p);
            for &(id, off) in &g.riders {
                self.set_item_pos(Item::Node(id), point(p.x + off.x, p.y + off.y));
            }
            if t < 1. {
                self.glides.push(g);
                continue;
            }
            match g.item {
                Item::Node(id) => landed.push(id),
                Item::Region(k) => regions.push(k),
            }
            // Members move with their workspace: nothing of theirs to write.
            riders.extend(g.riders.iter().map(|r| r.0));
        }
        // Items landing in their widget are pinned in one write per widget.
        self.save_layouts(&landed);
        self.fit_after_drop(&landed);
        for k in regions {
            self.save_region(k);
        }
        self.hold_nodes(&riders);
        !self.glides.is_empty()
    }

    /// The headless tests: every glide lands now, as if its time were up
    /// (glides are timed by the wall clock), and is saved as it lands.
    #[cfg(test)]
    pub(super) fn finish_glides(&mut self) {
        for g in &mut self.glides {
            g.start = g.start.checked_sub(GLIDE).expect("a clock older than a glide");
        }
        self.step_glides();
    }

    /// Glide nodes to new spots (by id); each is saved when it lands.
    pub(super) fn glide_nodes(&mut self, moves: &[(usize, Point<f32>)]) {
        let now = Instant::now();
        for &(id, to) in moves {
            let Some(i) = self.node_index(id) else { continue };
            let item = Item::Node(id);
            self.glides.retain(|g| g.item != item);
            self.glides.push(Glide { item, riders: Vec::new(), from: self.nodes[i].pos, to, start: now });
        }
    }

    /// ⌘L, then a key. Returns true if the key was used.
    pub(super) fn handle_layout_key(&mut self, key: &str) -> bool {
        let a = match key {
            // Sizes (sizes.rs).
            "s" => return self.layout_size_key(super::sizes::Sizing::Same),
            "=" | "+" => return self.layout_size_key(super::sizes::Sizing::Larger),
            "-" => return self.layout_size_key(super::sizes::Sizing::Smaller),
            "f" => return self.layout_size_key(super::sizes::Sizing::Fit),
            "o" => return self.layout_size_key(super::sizes::Sizing::Reflow),
            "v" | "c" => Arrangement::Column,
            "h" | "r" => Arrangement::Row,
            "g" | "t" => Arrangement::Tidy,
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0" => Arrangement::Columns(d.parse().unwrap()),
            _ => {
                self.layout_keys = false;
                self.status = "Layout cancelled".into();
                return key == "escape";
            }
        };
        self.apply_arrangement(a);
        true
    }

    fn layout_size_key(&mut self, how: super::sizes::Sizing) -> bool {
        self.size_selection(how);
        true
    }

    /// The magic wand moved from `a` to `b` (world units): select every
    /// node it touches on the way (a source widget: its header strip), and
    /// every workspace whose label strip it touches. Adds to the
    /// selection; nothing is taken out.
    pub(super) fn wand_touch(&mut self, a: Point<f32>, b: Point<f32>) {
        let r = WAND_R / self.camera.zoom;
        // Points along the stroke, close enough that the brush leaves no gaps.
        let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
        let steps = (len / (r * 0.5)).ceil().max(1.) as usize;
        let pts: Vec<Point<f32>> = (0..=steps).map(|k| k as f32 / steps as f32).map(|t| point(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)).collect();
        let touches = |p: Point<f32>, s: Size<f32>| pts.iter().any(|q| circle_hits(*q, r, p, s));
        let nodes: Vec<usize> =
            self.nodes.iter().filter(|n| n.pin.is_none() && self.shown(n) && !self.selected.contains(&n.id)).filter(|n| touches(n.pos, self.pick_size(n))).map(|n| n.id).collect();
        self.selected.extend(nodes);
        let regions: Vec<usize> = self
            .regions
            .iter()
            .enumerate()
            .filter(|(k, g)| g.editable() && !self.selected_regions.contains(k))
            .filter(|(_, g)| touches(g.pos, Size { width: g.size.width, height: super::workspaces::LABEL_H }))
            .map(|(k, _)| k)
            .collect();
        self.selected_regions.extend(regions);
    }

    /// The wand's trail: a soft accent stroke as wide as the brush, and
    /// the brush itself at its tip.
    pub(super) fn render_wand(&self, trail: &[Point<f32>]) -> AnyElement {
        let cam = self.camera;
        let o = self.pane_origin;
        let pts: Vec<Point<f32>> = trail.iter().map(|&p| cam.world_to_screen(p)).map(|s| point(s.x + o.x, s.y + o.y)).collect();
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let Some(&tip) = pts.last() else { return };
                let c = theme::c(theme::t().accent);
                let to = |p: Point<f32>| point(px(p.x), px(p.y));
                if pts.len() >= 2 {
                    let mut line = gpui::PathBuilder::stroke(px(WAND_R * 2.));
                    line.move_to(to(pts[0]));
                    for &p in &pts[1..] {
                        line.line_to(to(p));
                    }
                    if let Ok(path) = line.build() {
                        window.paint_path(path, c.opacity(0.10));
                    }
                }
                let ring = gpui::Bounds::new(point(px(tip.x - WAND_R), px(tip.y - WAND_R)), gpui::size(px(WAND_R * 2.), px(WAND_R * 2.)));
                window.paint_quad(gpui::quad(ring, px(WAND_R), c.opacity(0.18), px(1.5), c.opacity(0.8), gpui::BorderStyle::Solid));
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }

    /// Screen-space box around the selection, if anything is selected.
    pub(super) fn selection_bounds(&self) -> Option<(Point<f32>, Point<f32>)> {
        let items = self.selected_items();
        if items.is_empty() {
            return None;
        }
        let (mut a, mut b) = (point(f32::MAX, f32::MAX), point(f32::MIN, f32::MIN));
        for (p, s) in items.into_iter().filter_map(|it| self.item_rect(it)) {
            a = point(a.x.min(p.x), a.y.min(p.y));
            b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
        }
        Some((self.camera.world_to_screen(a), self.camera.world_to_screen(b)))
    }

    /// The bar floating above a selection. Top row: how many, Group, Move,
    /// Close. With two or more: arranging them (column, row, grid, N
    /// columns) and sizing them (same size, larger, smaller, fit to view,
    /// reflow).
    pub(super) fn render_selection_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use super::sizes::Sizing;
        let (a, b) = self.selection_bounds()?;
        let count = self.selection_count();
        let nodes = self.selected_nodes().len();
        let t = theme::t();
        let two = self.selected_items().len() >= 2;
        // Bar's spot: above the selection; below it when that is off screen; else just above the status bar.
        let (vw, vh) = self.last_viewport;
        let (width, height) = if two { (600., 72.) } else { (260., 36.) };
        let x = ((a.x + b.x) / 2. - width / 2.).clamp(8. + self.sidebar_width(), (vw - width - 8.).max(8.));
        let y = if a.y - height - 8. >= 8. {
            a.y - height - 8.
        } else if b.y + height + 8. <= vh - super::STATUS_H {
            b.y + 8.
        } else {
            vh - super::STATUS_H - height - 8.
        };
        let menu_y = y + 34.;
        let tool_in = |label: &'static str, tip: &'static str, hover: u32| {
            div()
                .flex_none()
                .h(px(24.))
                .px(px(7.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded(px(5.))
                .text_color(rgb(t.text_dim))
                .cursor_pointer()
                .hover(move |d| d.bg(rgb(t.surface_hi)).text_color(rgb(hover)))
                .child(label)
                .when(!tip.is_empty(), |d| d.child(div().text_color(rgb(t.text_faint)).child(tip)))
        };
        let tool = |label: &'static str, tip: &'static str| tool_in(label, tip, t.text);
        let arrange = |label: &'static str, tip: &'static str, arr: Arrangement| {
            tool(label, tip).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.apply_arrangement(arr);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
        };
        let sizing = |label: &'static str, tip: &'static str, how: Sizing| {
            tool(label, tip).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.size_selection(how);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
        };
        let sep = || div().flex_none().w(px(1.)).h(px(16.)).mx(px(3.)).bg(rgb(t.border));
        let label = |s: &'static str| div().flex_none().px(px(4.)).text_size(px(10.5)).text_color(rgb(t.text_faint)).child(s);
        let cols = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.))
            .rounded(px(5.))
            .border_1()
            .border_color(rgb(t.border))
            .child(div().px(px(6.)).text_color(rgb(t.text_faint)).child("cols"))
            .children([2usize, 3, 4].map(|c| {
                div()
                    .h_full()
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .border_l_1()
                    .border_color(rgb(t.border))
                    .text_color(rgb(t.text_dim))
                    .cursor_pointer()
                    .hover(|d| d.bg(rgb(t.surface_hi)).text_color(rgb(t.text)))
                    .child(c.to_string())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                            v.apply_arrangement(Arrangement::Columns(c));
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
            }));
        let menu_open = self.node_menu.as_ref().is_some_and(|m| !m.extra.is_empty() || (m.at.is_some() && self.selected.contains(&m.node)));
        let row = || div().flex().items_center().gap(px(2.));
        let top = row()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .h(px(24.))
                    .pl(px(8.))
                    .pr(px(4.))
                    .text_color(rgb(t.text))
                    .child(div().size(px(6.)).rounded_full().bg(rgb(t.accent)))
                    .child(format!("{count} selected"))
                    .child(IconButton::new("×").build().on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _: &MouseDownEvent, _, cx| {
                            v.clear_selection();
                            v.node_menu = None;
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )),
            )
            .when(nodes > 0 && self.state.is_some(), |d| {
                d.child(sep())
                    .child(tool("▢", "Group").on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|v, _: &MouseDownEvent, _, cx| {
                            v.group_selection(cx);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
                    .child(tool("Move", "▸").when(menu_open, |d| d.bg(rgb(t.surface_hi)).text_color(rgb(t.text))).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                            v.toggle_selection_menu(point(v.local(ev.position).x - 20., menu_y));
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ))
            })
            .when(nodes > 0, |d| {
                d.child(tool_in("Close", "", t.err).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                        v.close_selection(point(v.local(ev.position).x - 20., menu_y), cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                ))
            });
        let tools = two.then(|| {
            row()
                .pt(px(3.))
                .border_t_1()
                .border_color(rgb(t.border))
                .child(label("ARRANGE"))
                .child(arrange("↓", "Column", Arrangement::Column))
                .child(arrange("→", "Row", Arrangement::Row))
                .child(arrange("▦", "Grid", Arrangement::Tidy))
                .child(cols)
                .child(sep())
                .child(label("SIZE"))
                .child(sizing("▣", "Same", Sizing::Same))
                .child(sizing("+", "", Sizing::Larger))
                .child(sizing("−", "", Sizing::Smaller))
                .child(sizing("⛶", "Fit", Sizing::Fit))
                .child(sizing("↺", "Reflow", Sizing::Reflow))
        });
        Some(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .flex()
                .flex_col()
                .gap(px(3.))
                .p(px(3.))
                .rounded(px(8.))
                .bg(rgb(t.panel))
                .border_1()
                .border_color(rgb(t.border))
                .text_size(px(12.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(top)
                .children(tools)
                .into_any_element(),
        )
    }

    /// The lasso being drawn with ⌥-drag.
    pub(super) fn render_lasso(&self, lasso: &[Point<f32>]) -> AnyElement {
        let cam = self.camera;
        let o = self.pane_origin;
        let pts: Vec<Point<f32>> = lasso.iter().map(|&p| cam.world_to_screen(p)).map(|s| point(s.x + o.x, s.y + o.y)).collect();
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if pts.len() < 2 {
                    return;
                }
                let c = theme::c(theme::t().accent);
                let to = |p: Point<f32>| point(px(p.x), px(p.y));
                let mut fill = gpui::PathBuilder::fill();
                let mut line = gpui::PathBuilder::stroke(px(1.5));
                fill.move_to(to(pts[0]));
                line.move_to(to(pts[0]));
                for &p in &pts[1..] {
                    fill.line_to(to(p));
                    line.line_to(to(p));
                }
                // Close the loop back to the start.
                fill.line_to(to(pts[0]));
                line.line_to(to(pts[0]));
                if let Ok(path) = fill.build() {
                    window.paint_path(path, c.opacity(0.08));
                }
                if let Ok(path) = line.build() {
                    window.paint_path(path, c);
                }
            },
        )
        .absolute()
        .size_full()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::size;

    use super::*;

    fn sizes() -> Vec<Size<f32>> {
        vec![size(100., 50.), size(200., 30.), size(80., 70.), size(120., 40.), size(90., 20.)]
    }

    #[test]
    fn column_and_row_stack_with_gaps() {
        let col = arrange(&sizes(), Arrangement::Column, 10.);
        assert_eq!(col.iter().map(|p| p.x).collect::<Vec<_>>(), vec![0.; 5]);
        assert_eq!(col.iter().map(|p| p.y).collect::<Vec<_>>(), vec![0., 60., 100., 180., 230.]);
        let row = arrange(&sizes(), Arrangement::Row, 10.);
        assert_eq!(row.iter().map(|p| p.x).collect::<Vec<_>>(), vec![0., 110., 320., 410., 540.]);
        assert!(row.iter().all(|p| p.y == 0.));
    }

    #[test]
    fn grids_size_columns_and_rows_to_fit() {
        // 5 nodes tidy → 3 columns, 2 rows.
        let g = arrange(&sizes(), Arrangement::Tidy, 10.);
        // Column widths: max(100,120)=120, max(200,90)=200, 80.
        assert_eq!(g[0], point(0., 0.));
        assert_eq!(g[1], point(130., 0.));
        assert_eq!(g[2], point(340., 0.));
        // Row 0 height is the tallest of the first three (70).
        assert_eq!(g[3], point(0., 80.));
        assert_eq!(g[4], point(130., 80.));
        // More columns than nodes acts like a row.
        assert_eq!(arrange(&sizes()[..2], Arrangement::Columns(9), 10.), arrange(&sizes()[..2], Arrangement::Row, 10.));
        assert!(arrange(&[], Arrangement::Tidy, 10.).is_empty());
    }
}

/// Even-odd point-in-polygon test.
pub fn inside(poly: &[Point<f32>], p: Point<f32>) -> bool {
    let mut odd = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            odd = !odd;
        }
        j = i;
    }
    odd
}

#[cfg(test)]
mod lasso_tests {
    use super::*;

    #[test]
    fn point_in_lasso() {
        // An L shape.
        let l = [point(0., 0.), point(10., 0.), point(10., 4.), point(4., 4.), point(4., 10.), point(0., 10.)];
        assert!(inside(&l, point(2., 2.)));
        assert!(inside(&l, point(8., 2.)));
        assert!(inside(&l, point(2., 8.)));
        assert!(!inside(&l, point(8., 8.)));
        assert!(!inside(&l, point(-1., 5.)));
    }
}

fn plural(n: usize) -> String {
    if n == 1 { "1 thing".into() } else { format!("{n} things") }
}

/// The magic wand's radius, in screen points.
const WAND_R: f32 = 14.0;

/// Whether a circle (center `c`, radius `r`) touches the box at `p` of size `s`.
fn circle_hits(c: Point<f32>, r: f32, p: Point<f32>, s: Size<f32>) -> bool {
    let (nx, ny) = (c.x.clamp(p.x, p.x + s.width), c.y.clamp(p.y, p.y + s.height));
    (c.x - nx).powi(2) + (c.y - ny).powi(2) <= r * r
}

#[cfg(test)]
mod wand_tests {
    use gpui::size;

    use super::*;

    #[test]
    fn brush_touches_boxes_it_overlaps() {
        let (p, s) = (point(0., 0.), size(100., 50.));
        assert!(circle_hits(point(50., 25.), 1., p, s), "inside");
        assert!(circle_hits(point(-10., 25.), 10., p, s), "touching the left edge");
        assert!(!circle_hits(point(-10.1, 25.), 10., p, s));
        // Near a corner: the distance to the corner counts, not to the edges' lines.
        assert!(!circle_hits(point(-8., -8.), 10., p, s));
        assert!(circle_hits(point(-7., -7.), 10., p, s));
    }
}

/// Whether a lasso (a closed freehand loop, world units) touches the box at
/// `p` of size `s`: its line comes within `slack` of the box, or the loop
/// takes in any of nine points spread over the box.
pub fn lasso_touches(lasso: &[Point<f32>], p: Point<f32>, s: Size<f32>, slack: f32) -> bool {
    let near = |q: Point<f32>| q.x >= p.x - slack && q.x <= p.x + s.width + slack && q.y >= p.y - slack && q.y <= p.y + s.height + slack;
    // The line as drawn (not the closing edge back to its start, which would
    // sweep over things while it is drawn), in steps no longer than the slack.
    let step = slack.max(0.5);
    let n = lasso.len();
    let on_line = (0..n).any(|i| {
        let (a, b) = (lasso[i], lasso[(i + 1).min(n - 1)]);
        let len = ((b.x - a.x).powi(2) + (b.y - a.y).powi(2)).sqrt();
        let k = (len / step).ceil().max(1.) as usize;
        (0..=k).any(|j| {
            let t = j as f32 / k as f32;
            near(point(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t))
        })
    });
    on_line || (n >= 3 && [0., 0.5, 1.].iter().any(|&fx| [0., 0.5, 1.].iter().any(|&fy| inside(lasso, point(p.x + s.width * fx, p.y + s.height * fy)))))
}

#[cfg(test)]
mod lasso_touch_tests {
    use gpui::size;

    use super::*;

    #[test]
    fn lasso_takes_what_it_touches() {
        let (p, s) = (point(100., 100.), size(400., 300.));
        // A small loop around the box's top-left corner only (its center is outside).
        let corner = [point(80., 80.), point(150., 80.), point(150., 150.), point(80., 150.)];
        assert!(lasso_touches(&corner, p, s, 2.));
        // A stroke straight across the box, never closing around anything.
        let across = [point(0., 250.), point(300., 250.), point(600., 250.)];
        assert!(lasso_touches(&across, p, s, 2.));
        // A fast stroke: two points far apart either side of the box.
        assert!(lasso_touches(&[point(0., 200.), point(700., 200.)], p, s, 2.));
        // Nowhere near.
        assert!(!lasso_touches(&[point(0., 0.), point(50., 0.), point(50., 50.)], p, s, 2.));
        // A loop wholly inside the box still touches it.
        assert!(lasso_touches(&[point(200., 200.), point(250., 200.), point(250., 250.)], p, s, 2.));
    }
}

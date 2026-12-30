//! Arranging groups of nodes: multi-select (⇧-click a header, ⇧-drag a box),
//! moving a selection together, and snapping it to a column, a row, or a
//! grid with N columns. With nothing selected, layouts apply to the focused
//! node's workers.

use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, Point, Size, div, point, prelude::*, px, rgb};

use super::CanvasView;
use crate::theme;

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
    /// everything inside a selected workspace (pinned cards follow their node).
    pub(super) fn selection_movers(&self) -> Vec<usize> {
        let mut out: Vec<usize> = self.selected.clone();
        for &k in &self.selected_regions {
            out.extend(self.nodes_in_region(k));
        }
        out.sort_unstable();
        out.dedup();
        out.retain(|&id| self.node_index(id).is_some_and(|i| self.nodes[i].pin.is_none()));
        out
    }

    /// Select the nodes (and loose cards) the lasso goes around: a node is in
    /// when its center or the middle of its header is inside. A workspace is
    /// in when the middle of its label strip is.
    pub(super) fn select_in_lasso(&mut self, lasso: &[Point<f32>]) {
        if lasso.len() < 3 {
            return;
        }
        self.selected_regions = self
            .regions
            .iter()
            .enumerate()
            .filter(|(_, r)| r.editable())
            .filter(|(_, r)| inside(lasso, point(r.pos.x + r.size.width / 2., r.pos.y + super::workspaces::LABEL_H / 2.)))
            .map(|(k, _)| k)
            .collect();
        self.selected = self
            .nodes
            .iter()
            .filter(|n| n.pin.is_none() && self.shown(n))
            .filter(|n| {
                let s = n.shown_size();
                let center = point(n.pos.x + s.width / 2., n.pos.y + s.height / 2.);
                let header = point(n.pos.x + s.width / 2., n.pos.y + super::HEADER_H / 2.);
                inside(lasso, center) || inside(lasso, header)
            })
            .map(|n| n.id)
            .collect();
    }


    /// What a layout applies to: the selection, else the focused node's
    /// workers, else the focused worker and its siblings. Returns node ids,
    /// and where the group's top-left corner goes.
    fn layout_targets(&self) -> Option<(Vec<Item>, Point<f32>)> {
        let items = self.selected_items();
        if items.len() >= 2 {
            let (x, y) = items
                .iter()
                .filter_map(|&it| self.item_rect(it))
                .map(|(p, _)| p)
                .fold((f32::MAX, f32::MAX), |(x, y), p| (x.min(p.x), y.min(p.y)));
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
    /// nodes that aren't inside one of them (those move with their workspace).
    fn selected_items(&self) -> Vec<Item> {
        let carried: Vec<usize> = self.selected_regions.iter().flat_map(|&k| self.nodes_in_region(k)).collect();
        let regions = self.selected_regions.iter().filter(|&&k| k < self.regions.len()).map(|&k| Item::Region(k));
        let nodes = self
            .selected
            .iter()
            .filter(|&&id| self.node_index(id).is_some() && !carried.contains(&id))
            .map(|&id| Item::Node(id));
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
            self.status = "Select things first (⇧-click headers or workspace labels, or ⇧-drag a lasso), or focus an orchestrator".into();
            return;
        };
        if self.maximized.is_some() {
            self.restore_maximized();
        }
        // Keep the current reading order: rows for a row, columns for a column.
        let mut order: Vec<(Item, Point<f32>, Size<f32>)> =
            items.iter().filter_map(|&it| self.item_rect(it).map(|(p, s)| (it, p, s))).collect();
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
        for id in landed {
            if let Some(i) = self.node_index(id) {
                self.save_layout(i);
            }
        }
        for k in regions {
            self.save_region(k);
        }
        self.hold_nodes(&riders);
        !self.glides.is_empty()
    }

    /// ⌘L, then a key. Returns true if the key was used.
    pub(super) fn handle_layout_key(&mut self, key: &str) -> bool {
        let a = match key {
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

    /// Screen-space box around the selection, if 2+ things are selected.
    fn selection_bounds(&self) -> Option<(Point<f32>, Point<f32>)> {
        let items = self.selected_items();
        if items.len() < 2 {
            return None;
        }
        let (mut a, mut b) = (point(f32::MAX, f32::MAX), point(f32::MIN, f32::MIN));
        for (p, s) in items.into_iter().filter_map(|it| self.item_rect(it)) {
            a = point(a.x.min(p.x), a.y.min(p.y));
            b = point(b.x.max(p.x + s.width), b.y.max(p.y + s.height));
        }
        Some((self.camera.world_to_screen(a), self.camera.world_to_screen(b)))
    }

    /// The layout bar floating above a selection.
    pub(super) fn render_selection_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (a, b) = self.selection_bounds()?;
        let count = self.selection_count();
        let button = |label: &'static str, arr: Arrangement| {
            div()
                .px_2()
                .py(px(2.))
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme::t().surface_hi)))
                .child(label)
                .on_mouse_down(MouseButton::Left, cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                    v.apply_arrangement(arr);
                    cx.stop_propagation();
                    cx.notify();
                }))
        };
        let x = ((a.x + b.x) / 2. - 190.).max(8.);
        // Above the selection; below it when that is off screen; else just above the status bar.
        let vh = self.last_viewport.1;
        let y = if a.y - 40. >= 8. {
            a.y - 40.
        } else if b.y + 40. <= vh - super::STATUS_H {
            b.y + 8.
        } else {
            vh - super::STATUS_H - 40.
        };
        Some(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .rounded(px(8.))
                .bg(rgb(theme::t().panel))
                .border_1()
                .border_color(rgb(theme::t().border))
                .text_size(px(12.))
                .text_color(rgb(theme::t().text_dim))
                .child(div().px_1().text_color(rgb(theme::t().accent)).child(format!("{count} selected")))
                .child(button("↓ Column", Arrangement::Column))
                .child(button("→ Row", Arrangement::Row))
                .child(button("▦ Tidy", Arrangement::Tidy))
                .child(button("2 cols", Arrangement::Columns(2)))
                .child(button("3 cols", Arrangement::Columns(3)))
                .child(button("4 cols", Arrangement::Columns(4)))
                .into_any_element(),
        )
    }

    /// The lasso being drawn with ⇧-drag.
    pub(super) fn render_lasso(&self, lasso: &[Point<f32>]) -> AnyElement {
        let cam = self.camera;
        let pts: Vec<Point<f32>> = lasso.iter().map(|&p| cam.world_to_screen(p)).collect();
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

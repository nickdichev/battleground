//! Sizing a selection of panes together: all the same size, a step larger
//! or smaller, fitted into the view as an even grid, and reflowed (rows
//! kept, gaps closed, nothing overlapping). Terminals snap to whole cells
//! (their programs reflow); cards take any size; other nodes keep theirs.

use gpui::{Point, Size, point, size};

use super::{CanvasView, HEADER_H, NodeKind, STATUS_H};

/// Space between panes, in world units (as `arrange`).
const GAP: f32 = 32.0;
/// One step of Larger / Smaller.
const STEP: f32 = 1.2;
/// The shape a fitted pane aims for (a default terminal is about 3:2).
const ASPECT: f32 = 1.5;

/// How a selection's sizes change.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Sizing {
    /// All the size of the focused pane (if selected), else the largest.
    Same,
    Larger,
    Smaller,
    /// An even grid filling the view.
    Fit,
    /// Sizes kept: rows kept, gaps closed, overlaps undone.
    Reflow,
}

/// Where each box goes when reflowed: grouped into rows by where they are
/// now (a box starts a new row when its top is below the middle of the
/// row's first box), each row left to right from the group's left edge,
/// rows stacked `gap` apart. Returned in the input's order.
pub fn reflow(rects: &[(Point<f32>, Size<f32>)], gap: f32) -> Vec<Point<f32>> {
    if rects.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..rects.len()).collect();
    order.sort_by(|&a, &b| rects[a].0.y.total_cmp(&rects[b].0.y).then(rects[a].0.x.total_cmp(&rects[b].0.x)));
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for k in order {
        match rows.last_mut() {
            Some(row) if rects[k].0.y < rects[row[0]].0.y + rects[row[0]].1.height / 2. => row.push(k),
            _ => rows.push(vec![k]),
        }
    }
    let left = rects.iter().map(|r| r.0.x).fold(f32::MAX, f32::min);
    let mut y = rects.iter().map(|r| r.0.y).fold(f32::MAX, f32::min);
    let mut out = vec![point(0., 0.); rects.len()];
    for mut row in rows {
        row.sort_by(|&a, &b| rects[a].0.x.total_cmp(&rects[b].0.x));
        let mut x = left;
        for &k in &row {
            out[k] = point(x, y);
            x += rects[k].1.width + gap;
        }
        y += row.iter().map(|&k| rects[k].1.height).fold(0., f32::max) + gap;
    }
    out
}

/// The grid for `n` panes in `area`: (columns, rows, each pane's size).
/// The column count whose panes are nearest `aspect`, fewer empty cells
/// breaking ties.
pub fn fit_grid(n: usize, area: Size<f32>, gap: f32, aspect: f32) -> (usize, usize, Size<f32>) {
    let n = n.max(1);
    let cell = |c: usize| {
        let r = n.div_ceil(c);
        let w = (area.width - gap * (c - 1) as f32) / c as f32;
        let h = (area.height - gap * (r - 1) as f32) / r as f32;
        (r, size(w.max(1.), h.max(1.)))
    };
    let score = |c: usize| {
        let (r, s) = cell(c);
        (s.width / s.height / aspect).ln().abs() + 0.15 * (r * c - n) as f32
    };
    let c = (1..=n).min_by(|&a, &b| score(a).total_cmp(&score(b))).unwrap_or(1);
    let (r, s) = cell(c);
    (c, r, s)
}

impl CanvasView {
    /// Selected panes that can be sized: terminals and cards, shown, not
    /// pinned, not minimized.
    fn sizable_selection(&self) -> Vec<usize> {
        self.selected_nodes()
            .into_iter()
            .filter(|&id| {
                self.node_index(id).is_some_and(|i| {
                    let n = &self.nodes[i];
                    !n.minimized && self.shown(n) && (self.session_of(i).is_some() || matches!(n.kind, NodeKind::Card { .. }))
                })
            })
            .collect()
    }

    /// Give node `ni` about `want` (world units, header included): a
    /// terminal to the nearest whole cells (`floor`: never larger), a card
    /// exactly. Saved with its layout.
    fn set_box(&mut self, ni: usize, want: Size<f32>, floor: bool) {
        match self.session_of(ni) {
            Some(s) => {
                let (cw, ch) = self.cell_of(ni);
                let (w, h) = (want.width, want.height - HEADER_H);
                let (w, h) = if floor { (w, h) } else { (w + cw / 2., h + ch / 2.) };
                let (cols, rows) = self.grid_fitting(ni, w, h);
                self.terminals[s].resize(cols, rows);
                let (c, r) = self.terminals[s].grid_size();
                self.nodes[ni].size = self.grid_node_size(ni, c, r);
            }
            None => {
                self.nodes[ni].size = size(want.width.max(140.), want.height.max(HEADER_H + 50.));
                self.nodes[ni].user_sized = true;
            }
        }
        self.save_layout(ni);
    }

    /// The selection bar's sizes and ⌘L's: see [`Sizing`].
    pub(super) fn size_selection(&mut self, how: Sizing) {
        let ids = self.sizable_selection();
        if ids.len() < if how == Sizing::Fit { 1 } else { 2 } {
            self.status = "Select two or more terminals or cards first".into();
            return;
        }
        if self.maximized.is_some() {
            self.restore_maximized();
        }
        let idx: Vec<usize> = ids.iter().filter_map(|&id| self.node_index(id)).collect();
        match how {
            Sizing::Same => {
                let area = |i: usize| self.nodes[i].size.width * self.nodes[i].size.height;
                let target = self
                    .focused_node
                    .and_then(|f| idx.iter().copied().find(|&i| self.nodes[i].id == f))
                    .or_else(|| idx.iter().copied().max_by(|&a, &b| area(a).total_cmp(&area(b))));
                let Some(t) = target else { return };
                let want = self.nodes[t].size;
                for &i in idx.iter().filter(|&&i| i != t) {
                    self.set_box(i, want, false);
                }
                self.reflow_nodes(&ids);
                self.status = format!("{} panes the same size · ⌘L S", ids.len());
            }
            Sizing::Larger | Sizing::Smaller => {
                let f = if how == Sizing::Larger { STEP } else { 1. / STEP };
                for &i in &idx {
                    let s = self.nodes[i].size;
                    self.set_box(i, size(s.width * f, HEADER_H + (s.height - HEADER_H) * f), false);
                }
                self.reflow_nodes(&ids);
                self.status = format!("{} panes {} · ⌘L {}", ids.len(), if how == Sizing::Larger { "larger" } else { "smaller" }, if how == Sizing::Larger { "=" } else { "−" });
            }
            Sizing::Fit => {
                // The canvas on screen, inside the sidebar, the HUD and the status bar.
                let (vw, vh) = self.last_viewport;
                let m = 24.;
                let top = self.fleet.hud_rect.map_or(m, |(p, s)| p.y + s.height + m);
                let a = self.camera.screen_to_world(point(self.sidebar_width() + m, top));
                let b = self.camera.screen_to_world(point(vw - m, vh - STATUS_H - m));
                let (cols, _, cell) = fit_grid(idx.len(), size(b.x - a.x, b.y - a.y), GAP, ASPECT);
                // In reading order.
                let mut order = idx.clone();
                order.sort_by(|&p, &q| self.nodes[p].pos.y.total_cmp(&self.nodes[q].pos.y).then(self.nodes[p].pos.x.total_cmp(&self.nodes[q].pos.x)));
                let mut moves = Vec::new();
                for (k, &i) in order.iter().enumerate() {
                    self.set_box(i, cell, true);
                    let at = point(a.x + (k % cols) as f32 * (cell.width + GAP), a.y + (k / cols) as f32 * (cell.height + GAP));
                    moves.push((self.nodes[i].id, at));
                }
                self.glide_nodes(&moves);
                self.status = format!("{} panes fitted to the view · ⌘L F", ids.len());
            }
            Sizing::Reflow => {
                self.reflow_nodes(&ids);
                self.status = format!("{} panes reflowed · ⌘L O", ids.len());
            }
        }
        self.layout_keys = false;
    }

    /// Glide these nodes into rows: see [`reflow`].
    fn reflow_nodes(&mut self, ids: &[usize]) {
        let idx: Vec<usize> = ids.iter().filter_map(|&id| self.node_index(id)).collect();
        let rects: Vec<(Point<f32>, Size<f32>)> = idx.iter().map(|&i| (self.nodes[i].pos, self.nodes[i].shown_size())).collect();
        let moves: Vec<(usize, Point<f32>)> = idx.iter().zip(reflow(&rects, GAP)).map(|(&i, p)| (self.nodes[i].id, p)).collect();
        self.glide_nodes(&moves);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> (Point<f32>, Size<f32>) {
        (point(x, y), size(w, h))
    }

    #[test]
    fn reflow_keeps_rows_closes_gaps_and_undoes_overlaps() {
        // Two rows: a wide gap in the first, an overlap in the second.
        let rects = [r(0., 0., 100., 50.), r(400., 10., 100., 80.), r(0., 200., 100., 50.), r(60., 210., 100., 50.)];
        let out = reflow(&rects, 10.);
        assert_eq!(out[0], point(0., 0.));
        assert_eq!(out[1], point(110., 0.));
        // The second row starts below the first row's tallest (80) and the gap.
        assert_eq!(out[2], point(0., 90.));
        assert_eq!(out[3], point(110., 90.));
        assert!(reflow(&[], 10.).is_empty());
    }

    #[test]
    fn reflow_starts_a_row_below_the_middle_of_the_row_before() {
        // The second box's top is past the first's middle: a new row.
        let out = reflow(&[r(0., 0., 100., 100.), r(300., 60., 100., 100.)], 10.);
        assert_eq!(out[1], point(0., 110.));
        // Above the middle: the same row.
        let out = reflow(&[r(0., 0., 100., 100.), r(300., 40., 100., 100.)], 10.);
        assert_eq!(out[1], point(110., 0.));
    }

    #[test]
    fn fit_grid_picks_terminal_shaped_cells() {
        // Four panes in a wide view: 2×2 is nearer 3:2 than 4×1 or 1×4.
        let (c, r, s) = fit_grid(4, size(1530., 1010.), 30., 1.5);
        assert_eq!((c, r), (2, 2));
        assert_eq!(s, size(750., 490.));
        // One pane: the whole area.
        assert_eq!(fit_grid(1, size(900., 600.), 30., 1.5), (1, 1, size(900., 600.)));
        // Three in a very wide strip: one row.
        assert_eq!(fit_grid(3, size(3000., 600.), 30., 1.5).0, 3);
    }
}

#[cfg(feature = "screenshot")]
impl CanvasView {
    /// Each terminal's grid, size and spot, for scene logs.
    pub(super) fn sizes_report(&self) -> String {
        self.nodes
            .iter()
            .enumerate()
            .filter_map(|(i, n)| {
                let s = self.session_of(i)?;
                let (c, r) = self.terminals[s].grid_size();
                Some(format!("[{c}x{r} {:.0}x{:.0} at ({:.0},{:.0})]", n.size.width, n.size.height, n.pos.x, n.pos.y))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

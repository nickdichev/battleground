//! Moving keyboard focus between the nodes of a canvas without the mouse.
//!
//! ⌥h/j/k/l (or ⌥ + arrows) focus the nearest node left, down, up or right.
//! Nodes sit anywhere on a canvas, so "right" is chosen in two passes: the
//! nearest node to the right whose rows overlap the focused one's (what a
//! tiling layout would call the neighbor), else the nearest node in the 90°
//! cone to the right.
//!
//! Switching canvas (⌘1–⌘9) brings back the node that was focused there, or
//! the frontmost node on screen.

use gpui::{Context, Keystroke, Point, Size, point};

use super::projects::camera_key;
use super::{CanvasView, STATUS_H};
use crate::camera::CameraFlight;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Down,
    Up,
    Right,
}

impl Dir {
    /// ⌥h/j/k/l and ⌥ + arrows, with no other modifier.
    pub fn from_key(ks: &Keystroke) -> Option<Dir> {
        let m = &ks.modifiers;
        if !m.alt || m.platform || m.control || m.shift {
            return None;
        }
        Some(match ks.key.as_str() {
            "h" | "left" => Dir::Left,
            "j" | "down" => Dir::Down,
            "k" | "up" => Dir::Up,
            "l" | "right" => Dir::Right,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(pos: Point<f32>, size: Size<f32>) -> Self {
        Rect { x: pos.x, y: pos.y, w: size.width, h: size.height }
    }

    fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }

    /// Turn the rect so `dir` points right: (start, end) along the move, and
    /// (start, end) across it.
    fn along(&self, dir: Dir) -> ((f32, f32), (f32, f32)) {
        let (x, y) = ((self.x, self.x + self.w), (self.y, self.y + self.h));
        match dir {
            Dir::Right => (x, y),
            Dir::Left => ((-x.1, -x.0), y),
            Dir::Down => (y, x),
            Dir::Up => ((-y.1, -y.0), x),
        }
    }
}

/// The node to focus from `from` in `dir`, out of `others` (id, rect).
pub fn neighbor(from: Rect, others: &[(usize, Rect)], dir: Dir) -> Option<usize> {
    let ((f0, f1), (c0, c1)) = from.along(dir);
    let f_mid = (f0 + f1) / 2.;
    let c_mid = (c0 + c1) / 2.;
    // (tier, distance, tie-break): lower is better.
    let mut best: Option<((u8, f32, f32), usize)> = None;
    for &(id, r) in others {
        let ((o0, o1), (d0, d1)) = r.along(dir);
        let o_mid = (o0 + o1) / 2.;
        // It has to lie ahead: its middle past ours, and reaching further.
        if o_mid <= f_mid || o1 <= f1 {
            continue;
        }
        let gap = (o0 - f1).max(0.);
        let overlap = d1.min(c1) - d0.max(c0);
        let across = ((d0 + d1) / 2. - c_mid).abs();
        let score = if overlap > 0. {
            (0, gap, across)
        } else {
            let side = (d0 - c1).max(c0 - d1).max(0.);
            // Outside the 90° cone: more off to the side than ahead.
            if side > (o_mid - f_mid) {
                continue;
            }
            (1, gap + 2. * side, across)
        };
        if best.as_ref().is_none_or(|(s, _)| score < *s) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

impl CanvasView {
    /// ⌥h/j/k/l: focus the next node over. Returns true if the key was one.
    pub(super) fn handle_nav_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        let Some(dir) = Dir::from_key(ks) else { return false };
        self.focus_toward(dir, cx);
        cx.notify();
        true
    }

    fn focus_toward(&mut self, dir: Dir, cx: &mut Context<Self>) {
        let rect_of = |v: &Self, i: usize| {
            let n = &v.nodes[i];
            // A maximized node is laid out where it was before.
            let size = match &v.maximized {
                Some(m) if m.node == n.id => m.restore_size(),
                _ => n.shown_size(),
            };
            Rect::new(n.pos, size)
        };
        let others: Vec<(usize, Rect)> = (0..self.nodes.len())
            .filter(|&i| self.shown(&self.nodes[i]) && Some(self.nodes[i].id) != self.focused_node)
            .map(|i| (self.nodes[i].id, rect_of(self, i)))
            .collect();
        let from = self.focused_node.and_then(|id| self.node_index(id)).filter(|&i| self.shown(&self.nodes[i]));
        let target = match from {
            Some(i) => neighbor(rect_of(self, i), &others, dir),
            // Nothing focused yet: start from the frontmost node on screen.
            None => self.frontmost_on_screen(),
        };
        let Some(id) = target else {
            self.status = format!("No node {}", match dir {
                Dir::Left => "to the left",
                Dir::Down => "below",
                Dir::Up => "above",
                Dir::Right => "to the right",
            });
            return;
        };
        if self.maximized.is_some() {
            // Stay maximized, on the neighbor.
            self.toggle_maximize(id);
        } else {
            self.focus_and_reveal(id);
        }
        self.mark_seen(id, cx);
    }

    /// Focus a node, bring it to the front, and pan to it if it is off screen.
    pub(super) fn focus_and_reveal(&mut self, id: usize) {
        let Some(i) = self.node_index(id) else { return };
        let node = self.nodes.remove(i);
        self.nodes.push(node);
        self.set_focused_node(Some(id));
        self.user_focused = true;
        self.target_machine = None;
        let n = self.nodes.last().expect("just pushed");
        let r = Rect::new(n.pos, n.shown_size());
        if let Some(target) = self.reveal(r) {
            self.flight = Some(CameraFlight::new(self.camera, target));
        }
    }

    /// The part of the window the panels leave for the canvas, in screen pixels.
    fn free_screen(&self) -> (f32, f32, f32, f32) {
        let (vw, vh) = self.last_viewport;
        let left = self.sidebar_width();
        (left, 0., vw - left, vh - STATUS_H)
    }

    /// A camera that shows `r`, moving as little as it can: none if `r` is
    /// already on screen, a pan at this zoom if it fits, else a framing.
    fn reveal(&self, r: Rect) -> Option<crate::camera::Camera> {
        let (sx, sy, sw, sh) = self.free_screen();
        let z = self.camera.zoom;
        let p = self.camera.world_to_screen(point(r.x, r.y));
        let (w, h) = (r.w * z, r.h * z);
        let margin = 24.;
        if p.x >= sx && p.y >= sy && p.x + w <= sx + sw && p.y + h <= sy + sh {
            return None;
        }
        if w + 2. * margin > sw || h + 2. * margin > sh {
            return Some(self.framing(point(r.x, r.y), (r.w, r.h)));
        }
        // Slide just far enough to bring each edge in, with a margin.
        let shift = |p: f32, len: f32, s: f32, slen: f32| {
            if p < s + margin {
                s + margin - p
            } else if p + len > s + slen - margin {
                s + slen - margin - (p + len)
            } else {
                0.
            }
        };
        let (dx, dy) = (shift(p.x, w, sx, sw), shift(p.y, h, sy, sh));
        let mut cam = self.camera;
        cam.pan_screen(dx, dy);
        Some(cam)
    }

    /// The frontmost node on this canvas whose middle is on screen, else the
    /// frontmost node on this canvas.
    pub(super) fn frontmost_on_screen(&self) -> Option<usize> {
        let (sx, sy, sw, sh) = self.free_screen();
        let on_screen = |i: usize| {
            let n = &self.nodes[i];
            let (cx, cy) = Rect::new(n.pos, n.shown_size()).center();
            let p = self.camera.world_to_screen(point(cx, cy));
            p.x >= sx && p.y >= sy && p.x <= sx + sw && p.y <= sy + sh
        };
        let shown: Vec<usize> = (0..self.nodes.len()).rev().filter(|&i| self.shown(&self.nodes[i])).collect();
        shown.iter().copied().find(|&i| on_screen(i)).or(shown.first().copied()).map(|i| self.nodes[i].id)
    }

    /// For screenshot scenes: which node has focus, and where.
    #[cfg(feature = "screenshot")]
    pub(super) fn nav_report(&self, step: &str) -> String {
        let at = self.focused_node.and_then(|id| self.node_index(id)).map(|i| {
            let n = &self.nodes[i];
            format!("node {} at ({:.0}, {:.0})", n.id, n.pos.x, n.pos.y)
        });
        format!("{step}: canvas={} focus={}", self.project_name(self.project.as_ref()), at.unwrap_or_else(|| "none".into()))
    }

    /// Before leaving a canvas: remember what was focused on it.
    pub(super) fn remember_canvas_focus(&mut self) {
        let key = camera_key(self.project.as_ref());
        match self.focused_node.and_then(|id| self.node_index(id)).filter(|&i| self.shown(&self.nodes[i])) {
            Some(i) => {
                self.canvas_focus.insert(key, self.nodes[i].id);
            }
            None => {
                self.canvas_focus.remove(&key);
            }
        }
    }

    /// On arriving at a canvas: focus what was focused here last, else the
    /// frontmost node on screen, so the keyboard works right away.
    pub(super) fn restore_canvas_focus(&mut self) {
        let remembered = self
            .canvas_focus
            .get(&camera_key(self.project.as_ref()))
            .copied()
            .filter(|&id| self.node_index(id).is_some_and(|i| self.shown(&self.nodes[i])));
        let id = remembered.or_else(|| self.frontmost_on_screen());
        self.set_focused_node(id);
        // The camera came back from where it was saved: make sure the node
        // with the keyboard is in view.
        if let Some(i) = id.and_then(|id| self.node_index(id)) {
            let n = &self.nodes[i];
            if let Some(target) = self.reveal(Rect::new(n.pos, n.shown_size())) {
                self.flight = Some(CameraFlight::new(self.camera, target));
            }
        }
        // Chosen for the user, not by them (⌘J starts from the top).
        self.user_focused = remembered.is_some();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn a_grid_moves_like_tiles() {
        // 1 2
        // 3 4
        let cells = [(1, r(0., 0., 100., 100.)), (2, r(120., 0., 100., 100.)), (3, r(0., 120., 100., 100.)), (4, r(120., 120., 100., 100.))];
        let from = |id: usize| cells.iter().find(|c| c.0 == id).unwrap().1;
        let others = |id: usize| cells.iter().copied().filter(|c| c.0 != id).collect::<Vec<_>>();
        assert_eq!(neighbor(from(1), &others(1), Dir::Right), Some(2));
        assert_eq!(neighbor(from(1), &others(1), Dir::Down), Some(3));
        assert_eq!(neighbor(from(4), &others(4), Dir::Up), Some(2));
        assert_eq!(neighbor(from(4), &others(4), Dir::Left), Some(3));
        assert_eq!(neighbor(from(1), &others(1), Dir::Left), None);
        assert_eq!(neighbor(from(1), &others(1), Dir::Up), None);
    }

    #[test]
    fn a_row_neighbor_beats_a_nearer_diagonal() {
        let from = r(0., 0., 100., 100.);
        let far_in_row = (1, r(800., 50., 100., 100.));
        let near_diagonal = (2, r(150., 300., 100., 100.));
        assert_eq!(neighbor(from, &[far_in_row, near_diagonal], Dir::Right), Some(1));
    }

    #[test]
    fn without_a_row_neighbor_the_cone_decides() {
        let from = r(0., 0., 100., 100.);
        let slightly_low = (1, r(300., 160., 100., 100.));
        let mostly_below = (2, r(120., 600., 100., 100.));
        assert_eq!(neighbor(from, &[slightly_low, mostly_below], Dir::Right), Some(1));
        assert_eq!(neighbor(from, &[mostly_below], Dir::Right), None);
    }

    #[test]
    fn overlapping_nodes_behind_are_skipped() {
        // A big node and a small one sitting on its left half.
        let big = r(0., 0., 400., 300.);
        let small = (1, r(20., 20., 100., 100.));
        assert_eq!(neighbor(big, &[small], Dir::Right), None);
        assert_eq!(neighbor(small.1, &[(2, big)], Dir::Right), Some(2));
    }

    #[test]
    fn of_two_in_the_row_the_nearer_wins() {
        let from = r(0., 0., 100., 100.);
        let near = (1, r(300., 0., 100., 100.));
        let nearer = (2, r(150., 40., 100., 100.));
        assert_eq!(neighbor(from, &[near, nearer], Dir::Right), Some(2));
    }
}

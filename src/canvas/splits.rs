//! Splits: the window shows two canvases, side by side or stacked, each
//! with its own camera, project (or the Inbox), workspaces, sidebar and
//! minimap. The nodes, terminals and the keyboard are shared: the split
//! last clicked has the keyboard and its fields are the view's own; the
//! other split's are kept in `Split::other` and swapped in to draw it or
//! to take an event aimed at it, so everything else works on "the canvas
//! on screen" as before.
//!
//! The first split's camera, project and panels are `bg-view`'s `camera`,
//! `project`, `sidebar` and `minimap`, as with no split; the second's are
//! in `split`, with the direction and where the divider is.

use std::time::Instant;

use battleground_state::RegionKey;
use gpui::{AnyElement, Context, CursorStyle, MouseButton, MouseDownEvent, Pixels, Point, Size, div, point, prelude::*, px, rgb};
use serde_json::{Value, json};

use super::{CanvasView, Region, arrange, panels, projects, windows, writes};
use crate::camera::{Camera, CameraFlight};
use crate::{remote, theme};

/// Width of the line between the splits.
const DIVIDER: f32 = 1.;
/// Width of the divider's grab area, centered on the line.
const GRAB: f32 = 7.;
/// Neither split gets smaller than this along the split direction.
const MIN_SPLIT: f32 = 240.;

/// How the window is split.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    /// Side by side (a vertical line between them).
    Row,
    /// One above the other.
    Column,
}

impl Dir {
    fn name(self) -> &'static str {
        match self {
            Dir::Row => "row",
            Dir::Column => "column",
        }
    }

    fn parse(s: &str) -> Option<Dir> {
        match s {
            "row" => Some(Dir::Row),
            "column" => Some(Dir::Column),
            _ => None,
        }
    }
}

/// What each split has of its own.
pub struct PaneState {
    pub camera: Camera,
    pub flight: Option<CameraFlight>,
    pub project: Option<RegionKey>,
    pub project_set_at: Instant,
    pub show_sidebar: bool,
    pub show_minimap: bool,
    pub maximized: Option<windows::Maximized>,
    pub minimap_xf: Option<panels::MinimapXf>,
    pub last_viewport: (f32, f32),
    pub regions: Vec<Region>,
    pub selected: Vec<usize>,
    pub selected_regions: Vec<usize>,
    pub glides: Vec<arrange::Glide>,
    pub view_saved: (Camera, Instant),
    pub camera_pending: bool,
    pub pane_origin: Point<f32>,
    pub hud_rect: Option<(Point<f32>, Size<f32>)>,
    /// The machine canvas over this split, if one is open.
    pub board_open: Option<battleground_hcclient::Machine>,
}

impl PaneState {
    /// A new split onto `project`, seen through `camera`.
    fn new(project: Option<RegionKey>, camera: Camera, show_sidebar: bool, show_minimap: bool) -> Self {
        Self {
            camera,
            flight: None,
            project,
            project_set_at: Instant::now(),
            show_sidebar,
            show_minimap,
            maximized: None,
            minimap_xf: None,
            last_viewport: (0., 0.),
            regions: Vec::new(),
            selected: Vec::new(),
            selected_regions: Vec::new(),
            glides: Vec::new(),
            view_saved: (camera, Instant::now()),
            camera_pending: false,
            pane_origin: point(0., 0.),
            hud_rect: None,
            board_open: None,
        }
    }
}

pub struct Split {
    pub dir: Dir,
    /// The first split's share of the window, along `dir`.
    pub ratio: f32,
    /// The split that isn't the view's own right now.
    pub other: PaneState,
    /// The view's own fields are the second split's.
    pub second_active: bool,
    /// The keyboard is in the second split. Changed only by opening,
    /// closing and moving between splits (`second_active` also flips while
    /// the other split is drawn or handles an event).
    pub keyboard_second: bool,
}

/// A split's rectangle in the window, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub origin: Point<f32>,
    pub size: (f32, f32),
}

impl Rect {
    fn contains(&self, p: Point<f32>) -> bool {
        p.x >= self.origin.x && p.y >= self.origin.y && p.x < self.origin.x + self.size.0 && p.y < self.origin.y + self.size.1
    }
}

/// The first and second split's rectangles, and the divider's grab area,
/// in a window this big.
pub fn layout(dir: Dir, ratio: f32, (w, h): (f32, f32)) -> (Rect, Rect, Rect) {
    let along = if dir == Dir::Row { w } else { h };
    let first = clamp_ratio(ratio, along) * along - DIVIDER / 2.;
    let first = first.round().max(0.);
    let second_at = first + DIVIDER;
    let second = (along - second_at).max(0.);
    let line = first + DIVIDER / 2.;
    match dir {
        Dir::Row => (
            Rect { origin: point(0., 0.), size: (first, h) },
            Rect { origin: point(second_at, 0.), size: (second, h) },
            Rect { origin: point(line - GRAB / 2., 0.), size: (GRAB, h) },
        ),
        Dir::Column => (
            Rect { origin: point(0., 0.), size: (w, first) },
            Rect { origin: point(0., second_at), size: (w, second) },
            Rect { origin: point(0., line - GRAB / 2.), size: (w, GRAB) },
        ),
    }
}

/// Keep both splits at least `MIN_SPLIT` long (when the window allows).
fn clamp_ratio(ratio: f32, along: f32) -> f32 {
    let r = if ratio.is_finite() { ratio } else { 0.5 };
    if along <= 2. * MIN_SPLIT {
        return 0.5;
    }
    let lo = MIN_SPLIT / along;
    r.clamp(lo, 1. - lo)
}

impl CanvasView {
    /// The view's own split is the second one.
    pub(super) fn second_active(&self) -> bool {
        self.split.as_ref().is_some_and(|s| s.second_active)
    }

    /// The view's own fields are the split with the keyboard's (always so
    /// with no split; not while the other split is drawn or handles an event).
    pub(super) fn has_keyboard(&self) -> bool {
        self.split.as_ref().is_none_or(|s| s.second_active == s.keyboard_second)
    }

    /// The view's own split takes the keyboard.
    fn mark_keyboard(&mut self) {
        if let Some(s) = &mut self.split {
            s.keyboard_second = s.second_active;
        }
    }

    /// Exchange the view's own fields with the other split's.
    ///
    /// `PaneState` is taken apart below with every field named and no `..`,
    /// so adding a field to it is a compile error here until it is swapped.
    /// (The test `swap_pane_exchanges_every_pane_field` checks the swaps
    /// pair the right fields.)
    pub(super) fn swap_pane(&mut self) {
        let Some(mut s) = self.split.take() else { return };
        let PaneState {
            camera,
            flight,
            project,
            project_set_at,
            show_sidebar,
            show_minimap,
            maximized,
            minimap_xf,
            last_viewport,
            regions,
            selected,
            selected_regions,
            glides,
            view_saved,
            camera_pending,
            pane_origin,
            hud_rect,
            board_open,
        } = &mut s.other;
        std::mem::swap(&mut self.camera, camera);
        std::mem::swap(&mut self.flight, flight);
        std::mem::swap(&mut self.project, project);
        std::mem::swap(&mut self.project_set_at, project_set_at);
        std::mem::swap(&mut self.show_sidebar, show_sidebar);
        std::mem::swap(&mut self.show_minimap, show_minimap);
        std::mem::swap(&mut self.maximized, maximized);
        std::mem::swap(&mut self.minimap_xf, minimap_xf);
        std::mem::swap(&mut self.last_viewport, last_viewport);
        std::mem::swap(&mut self.regions, regions);
        std::mem::swap(&mut self.selected, selected);
        std::mem::swap(&mut self.selected_regions, selected_regions);
        std::mem::swap(&mut self.glides, glides);
        std::mem::swap(&mut self.view_saved, view_saved);
        std::mem::swap(&mut self.camera_pending, camera_pending);
        std::mem::swap(&mut self.pane_origin, pane_origin);
        std::mem::swap(&mut self.fleet.hud_rect, hud_rect);
        std::mem::swap(&mut self.board.open, board_open);
        s.second_active = !s.second_active;
        self.split = Some(s);
    }

    /// Run `f` with the first (`second` false) or second split's fields as
    /// the view's own; nothing when that split isn't there.
    pub(super) fn on_pane<R>(&mut self, second: bool, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        if second && self.split.is_none() {
            return None;
        }
        let swap = self.split.is_some() && self.second_active() != second;
        if swap {
            self.swap_pane();
        }
        let r = f(self);
        if swap {
            self.swap_pane();
        }
        Some(r)
    }

    /// Where the view's own split and the other one are, in the window.
    pub(super) fn split_rects(&self, window: (f32, f32)) -> (Rect, Option<Rect>) {
        match &self.split {
            None => (Rect { origin: point(0., 0.), size: window }, None),
            Some(s) => {
                let (a, b, _) = layout(s.dir, s.ratio, window);
                if s.second_active { (b, Some(a)) } else { (a, Some(b)) }
            }
        }
    }

    /// The divider's grab area, in the window.
    fn divider_rect(&self) -> Option<Rect> {
        self.split.as_ref().map(|s| layout(s.dir, s.ratio, self.window_px).2)
    }

    /// A window point in the view's own split (its sidebar and camera
    /// measure from the split's corner).
    pub(super) fn local(&self, p: Point<Pixels>) -> Point<f32> {
        point(f32::from(p.x) - self.pane_origin.x, f32::from(p.y) - self.pane_origin.y)
    }

    /// The window point is over the other split (not the divider).
    pub(super) fn over_other_split(&self, p: Point<Pixels>) -> bool {
        let p = point(f32::from(p.x), f32::from(p.y));
        if self.divider_rect().is_some_and(|d| d.contains(p)) {
            return false;
        }
        self.split_rects(self.window_px).1.is_some_and(|r| r.contains(p))
    }

    /// The other split takes the keyboard (a click in it, ⌘[ / ⌘]).
    pub(super) fn activate_other_split(&mut self, cx: &mut Context<Self>) {
        if self.split.is_none() {
            return;
        }
        self.remember_canvas_focus();
        // Picks, menus and a ⌘L waiting for its second key stay where they were made.
        self.drag = None;
        self.node_menu = None;
        self.side_menu = None;
        self.naming_project = None;
        self.layout_keys = false;
        self.swap_pane();
        self.mark_keyboard();
        self.status = format!("→ {}", self.project_name(self.project.as_ref()));
        self.restore_canvas_focus_if_hidden();
        self.save_split(cx);
    }

    /// ⌘[ (first) / ⌘] (second): that split takes the keyboard.
    pub(super) fn focus_split(&mut self, second: bool, cx: &mut Context<Self>) {
        match &self.split {
            None => self.status = "No split (⌘D side by side · ⌘⇧D stacked)".into(),
            Some(s) if s.second_active == second => {}
            Some(_) => self.activate_other_split(cx),
        }
    }

    /// ⌘D / ⌘⇧D: split the window (the new split shows the same canvas and
    /// takes the keyboard), or turn the split to `dir`.
    pub(super) fn open_split(&mut self, dir: Dir, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.split {
            if s.dir == dir {
                self.status = "Already split this way (⌘[ ⌘] to move between splits · ⌘⇧W closes one)".into();
                return;
            }
            s.dir = dir;
            self.save_split(cx);
            return;
        }
        self.restore_maximized();
        self.remember_canvas_focus();
        let mut other = PaneState::new(self.project.clone(), self.camera, self.show_sidebar, self.show_minimap);
        other.regions = self.regions.clone();
        self.split = Some(Split { dir, ratio: 0.5, other, second_active: false, keyboard_second: false });
        // The new one has the keyboard; its camera stays where it was.
        self.drag = None;
        self.swap_pane();
        self.mark_keyboard();
        self.status = format!("Split {} · ⌘[ ⌘] move between splits · ⌘⇧W closes this one", if dir == Dir::Row { "side by side" } else { "stacked" });
        self.save_split(cx);
    }

    /// ⌘⇧W: close the split with the keyboard; the other fills the window.
    pub(super) fn close_split(&mut self, cx: &mut Context<Self>) {
        let Some(s) = &self.split else {
            self.status = "No split to close".into();
            return;
        };
        let closing_first = !s.second_active;
        self.restore_maximized();
        self.remember_canvas_focus();
        self.swap_pane();
        self.split = None;
        self.pane_origin = point(0., 0.);
        self.drag = None;
        self.restore_canvas_focus_if_hidden();
        self.status = format!("Split closed · {}", self.project_name(self.project.as_ref()));
        // A camera save the closed split's timer would have made for this one.
        self.camera_pending = false;
        // The one left is now the first: its project, camera and panels are
        // the window's.
        if closing_first {
            self.save_prefs(cx);
            self.save_project_view(cx);
            if self.maximized.is_none() {
                self.write_camera(cx);
            }
        }
        self.save_split(cx);
    }

    fn restore_canvas_focus_if_hidden(&mut self) {
        let shown = self.focused_node.and_then(|id| self.node_index(id)).is_some_and(|i| self.shown(&self.nodes[i]));
        if !shown {
            self.restore_canvas_focus();
        }
    }

    /// Dragging the divider to a window point.
    pub(super) fn drag_divider(&mut self, p: Point<Pixels>) {
        let (w, h) = self.window_px;
        let Some(s) = &mut self.split else { return };
        let (at, along) = match s.dir {
            Dir::Row => (f32::from(p.x), w),
            Dir::Column => (f32::from(p.y), h),
        };
        if along > 0. {
            s.ratio = clamp_ratio(at / along, along);
        }
    }

    /// `split` for `bg-view`: null, or the second split and the layout.
    pub(super) fn split_json(&mut self) -> Value {
        let Some(s) = &self.split else { return Value::Null };
        // Where the keyboard is, not which split's fields are swapped in now.
        let (dir, ratio, second) = (s.dir, s.ratio, s.keyboard_second);
        let (project, camera, sidebar, minimap) = self.on_pane(true, |v| (v.project.as_ref().map(projects::key_str), v.camera, v.show_sidebar, v.show_minimap)).unwrap_or_default();
        json!({
            "dir": dir.name(),
            "ratio": ratio,
            "second": second,
            "project": project,
            "camera": super::hosts::camera_json(camera),
            "sidebar": sidebar,
            "minimap": minimap,
        })
    }

    pub(super) fn save_split(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            {
                let v = self.split_json();
                self.unsent.push(writes::Unsent::View { key: "split", value: v });
            }
            return;
        };
        let v = self.split_json();
        if self.second_active() {
            self.view_saved = (self.camera, Instant::now());
        }
        self.run_write(cx, "the view", &[writes::VIEW_LANE.to_string()], async move { s.set_view("split", v).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("View not saved: {}", remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    /// The split from `bg-view` (after the first split's fields are read).
    pub(super) fn apply_split_view(&mut self, view: &Value) {
        if self.split.is_some() {
            return;
        }
        let Some(sv) = view.get("split").filter(|v| v.is_object()) else { return };
        let Some(dir) = sv["dir"].as_str().and_then(Dir::parse) else { return };
        let ratio = sv["ratio"].as_f64().map(|r| r as f32).filter(|r| r.is_finite()).unwrap_or(0.5);
        let project = sv["project"].as_str().and_then(projects::parse_key);
        let camera = projects::parse_camera(&sv["camera"]).unwrap_or(self.camera);
        let sidebar = sv["sidebar"].as_bool().unwrap_or(true);
        let minimap = sv["minimap"].as_bool().unwrap_or(self.show_minimap);
        self.split = Some(Split { dir, ratio, other: PaneState::new(project, camera, sidebar, minimap), second_active: false, keyboard_second: false });
        if sv["second"].as_bool() == Some(true) {
            self.swap_pane();
            self.mark_keyboard();
        }
        self.canvas_dirty = true;
    }

    /// The line between the splits, and its grab area (drag to resize).
    pub(super) fn render_divider(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let s = self.split.as_ref()?;
        let (_, _, grab) = layout(s.dir, s.ratio, self.window_px);
        let row = s.dir == Dir::Row;
        let line = div().absolute().bg(rgb(theme::t().border));
        let line = if row { line.top_0().bottom_0().left(px((GRAB - DIVIDER) / 2.)).w(px(DIVIDER)) } else { line.left_0().right_0().top(px((GRAB - DIVIDER) / 2.)).h(px(DIVIDER)) };
        Some(
            div()
                .id("split-divider")
                .absolute()
                .left(px(grab.origin.x))
                .top(px(grab.origin.y))
                .w(px(grab.size.0))
                .h(px(grab.size.1))
                .cursor(if row { CursorStyle::ResizeLeftRight } else { CursorStyle::ResizeUpDown })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _: &MouseDownEvent, _, cx| {
                        v.drag = Some(super::Drag::Divider);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(line)
                .into_any_element(),
        )
    }

    /// The other split's status bar line: which canvas it shows.
    pub(super) fn inactive_status(&self) -> String {
        format!("{} · click to type here", self.project_name(self.project.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_splits_the_window_with_a_line_between() {
        let (a, b, g) = layout(Dir::Row, 0.5, (1200., 800.));
        assert_eq!(a.origin, point(0., 0.));
        assert_eq!(a.size.1, 800.);
        assert_eq!(b.origin.x, a.size.0 + DIVIDER);
        assert_eq!(a.size.0 + DIVIDER + b.size.0, 1200.);
        assert!(g.contains(point(a.size.0, 400.)), "the grab area is on the line");
        let (a, b, _) = layout(Dir::Column, 0.4, (1200., 800.));
        assert_eq!(a.size, (1200., 320.));
        assert_eq!(b.origin.y, a.size.1 + DIVIDER);
    }

    #[test]
    fn neither_split_gets_too_small() {
        let (a, b, _) = layout(Dir::Row, 0.01, (1200., 800.));
        assert!(a.size.0 >= MIN_SPLIT - 1.);
        let (_, b2, _) = layout(Dir::Row, 0.99, (1200., 800.));
        assert!(b2.size.0 >= MIN_SPLIT - 1.);
        assert!(b.size.0 > 0.);
        // A window too small for two: halves.
        let (a, _, _) = layout(Dir::Row, 0.9, (400., 800.));
        assert_eq!(a.size.0, 200.);
    }
}

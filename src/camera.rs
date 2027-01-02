//! Canvas camera: maps world coordinates to screen coordinates.
//!
//! `screen = (world - pos) * zoom`, so `pos` is the world point at the
//! top-left corner of the window.

use std::time::{Duration, Instant};

use gpui::{Point, point};

pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub pos: Point<f32>,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self { pos: point(0., 0.), zoom: 1.0 }
    }
}

impl Camera {
    pub fn world_to_screen(&self, p: Point<f32>) -> Point<f32> {
        point((p.x - self.pos.x) * self.zoom, (p.y - self.pos.y) * self.zoom)
    }

    pub fn screen_to_world(&self, p: Point<f32>) -> Point<f32> {
        point(p.x / self.zoom + self.pos.x, p.y / self.zoom + self.pos.y)
    }

    /// Pan by a screen-space delta (e.g. a trackpad scroll).
    pub fn pan_screen(&mut self, dx: f32, dy: f32) {
        self.pos.x -= dx / self.zoom;
        self.pos.y -= dy / self.zoom;
    }

    /// Multiply zoom by `factor`, keeping the world point under `anchor` fixed.
    pub fn zoom_at(&mut self, anchor: Point<f32>, factor: f32) {
        let before = self.screen_to_world(anchor);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        let after = self.screen_to_world(anchor);
        self.pos.x += before.x - after.x;
        self.pos.y += before.y - after.y;
    }

    /// A camera that shows the world rect (`origin`, `size`) centered, with a
    /// margin, zoomed no further in than `max_zoom`.
    pub fn framing(origin: Point<f32>, size: (f32, f32), viewport: (f32, f32), max_zoom: f32) -> Camera {
        let zoom = (viewport.0 * 0.85 / size.0).min(viewport.1 * 0.8 / size.1).min(max_zoom).clamp(MIN_ZOOM, MAX_ZOOM);
        let center = point(origin.x + size.0 / 2., origin.y + size.1 / 2.);
        Camera { pos: point(center.x - viewport.0 / 2. / zoom, center.y - viewport.1 / 2. / zoom), zoom }
    }

    fn lerp(a: Camera, b: Camera, t: f32) -> Camera {
        // Interpolate zoom geometrically so zoom changes feel even.
        let zoom = a.zoom * (b.zoom / a.zoom).powf(t);
        Camera { pos: point(a.pos.x + (b.pos.x - a.pos.x) * t, a.pos.y + (b.pos.y - a.pos.y) * t), zoom }
    }
}

/// A quick animated jump between two camera positions.
pub struct CameraFlight {
    from: Camera,
    to: Camera,
    start: Instant,
    duration: Duration,
}

impl CameraFlight {
    pub fn new(from: Camera, to: Camera) -> Self {
        Self { from, to, start: Instant::now(), duration: Duration::from_millis(220) }
    }

    /// Camera at the current time, and whether the flight is finished.
    pub fn sample(&self) -> (Camera, bool) {
        let t = (self.start.elapsed().as_secs_f32() / self.duration.as_secs_f32()).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3); // ease-out cubic
        (Camera::lerp(self.from, self.to, eased), t >= 1.0)
    }

    /// Where it starts (what a switch restored, before the flight to the focus).
    #[cfg(test)]
    pub fn from(&self) -> Camera {
        self.from
    }

    /// Where it ends (the headless tests land flights at once).
    #[cfg(test)]
    pub fn to(&self) -> Camera {
        self.to
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let cam = Camera { pos: point(100., -50.), zoom: 2.5 };
        let w = point(12.0, 34.0);
        let back = cam.screen_to_world(cam.world_to_screen(w));
        assert!((back.x - w.x).abs() < 1e-4 && (back.y - w.y).abs() < 1e-4);
    }

    #[test]
    fn framing_centers_the_rect() {
        let c = Camera::framing(point(1000., 500.), (800., 600.), (1200., 800.), 1.0);
        assert!(c.zoom <= 1.0);
        let mid = c.world_to_screen(point(1400., 800.));
        assert!((mid.x - 600.).abs() < 0.01 && (mid.y - 400.).abs() < 0.01);
        // The whole rect is on screen.
        let br = c.world_to_screen(point(1800., 1100.));
        assert!(br.x <= 1200. && br.y <= 800.);
    }

    #[test]
    fn zoom_keeps_anchor_fixed() {
        let mut cam = Camera { pos: point(10., 20.), zoom: 1.0 };
        let anchor = point(300., 200.);
        let before = cam.screen_to_world(anchor);
        cam.zoom_at(anchor, 1.7);
        let after = cam.screen_to_world(anchor);
        assert!((before.x - after.x).abs() < 1e-3 && (before.y - after.y).abs() < 1e-3);
    }
}

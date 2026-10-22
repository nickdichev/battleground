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

    fn lerp(a: Camera, b: Camera, t: f32) -> Camera {
        // Interpolate zoom geometrically so zoom changes feel even.
        let zoom = a.zoom * (b.zoom / a.zoom).powf(t);
        Camera {
            pos: point(a.pos.x + (b.pos.x - a.pos.x) * t, a.pos.y + (b.pos.y - a.pos.y) * t),
            zoom,
        }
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
    fn zoom_keeps_anchor_fixed() {
        let mut cam = Camera { pos: point(10., 20.), zoom: 1.0 };
        let anchor = point(300., 200.);
        let before = cam.screen_to_world(anchor);
        cam.zoom_at(anchor, 1.7);
        let after = cam.screen_to_world(anchor);
        assert!((before.x - after.x).abs() < 1e-3 && (before.y - after.y).abs() < 1e-3);
    }
}

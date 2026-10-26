//! Workspaces: background areas you create, move (taking the nodes inside
//! along) and resize. Also the app's own preferences file, which holds them.
//!
//! Each host's area ("local", remote hosts) comes from the daemon connections
//! and isn't saved here; only user-made workspaces are.

use std::path::PathBuf;

use gpui::{Hsla, Point, point, rgb, size};
use serde::{Deserialize, Serialize};

use super::{CanvasView, Region};
use crate::camera::CameraFlight;

/// World-unit height of a workspace's label strip (drag here to move it).
pub const LABEL_H: f32 = 34.0;
/// World-unit size of a workspace's resize corner.
pub const CORNER: f32 = 22.0;
const NEW_SIZE: (f32, f32) = (1000., 640.);
const COLORS: [u32; 6] = [0xcba6f7, 0xa6e3a1, 0xfab387, 0x94e2d5, 0xf5c2e7, 0xf9e2af];

#[derive(Serialize, Deserialize, Clone)]
pub struct SavedWorkspace {
    pub label: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: u32,
}

/// `$BG_CANVAS_FILE`, else `~/.local/state/battleground/canvas.json`.
#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub workspaces: Vec<SavedWorkspace>,
    pub minimap: bool,
    pub sidebar: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { workspaces: Vec::new(), minimap: true, sidebar: true }
    }
}

fn prefs_path() -> PathBuf {
    std::env::var_os("BG_CANVAS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| battleground_proto::state_dir().join("canvas.json"))
}

pub fn load_prefs() -> Prefs {
    std::fs::read(prefs_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn region_from_saved(w: &SavedWorkspace) -> Region {
    Region { label: w.label.clone(), pos: point(w.x, w.y), size: size(w.w, w.h), color: rgb(w.color).into(), user: Some(w.color) }
}

/// Where a world point falls on a workspace.
#[derive(Clone, Copy, PartialEq)]
pub enum RegionZone {
    Label,
    Corner,
}

impl CanvasView {
    pub(super) fn save_prefs(&self) {
        let prefs = Prefs {
            workspaces: self
                .regions
                .iter()
                .filter_map(|r| {
                    Some(SavedWorkspace {
                        label: r.label.clone(),
                        x: r.pos.x,
                        y: r.pos.y,
                        w: r.size.width,
                        h: r.size.height,
                        color: r.user?,
                    })
                })
                .collect(),
            minimap: self.show_minimap,
            sidebar: self.show_sidebar,
        };
        let path = prefs_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(&prefs) {
            let _ = std::fs::write(path, json);
        }
    }

    /// A new workspace centered in the view.
    pub(super) fn create_workspace(&mut self, label: String) {
        let (vw, vh) = self.last_viewport;
        let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
        let color = COLORS[self.regions.iter().filter(|r| r.user.is_some()).count() % COLORS.len()];
        let label = if label.trim().is_empty() { "workspace".to_string() } else { label.trim().to_string() };
        self.status = format!("Created workspace {label:?} (drag its label to move it, its corner to resize)");
        self.regions.push(Region {
            label,
            pos: point(c.x - NEW_SIZE.0 / 2., c.y - NEW_SIZE.1 / 2.),
            size: size(NEW_SIZE.0, NEW_SIZE.1),
            color: rgb(color).into(),
            user: Some(color),
        });
        self.save_prefs();
    }

    /// Remove the user workspace under the view center (its nodes stay).
    pub(super) fn delete_workspace_at_center(&mut self) {
        let (vw, vh) = self.last_viewport;
        let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
        let hit = self.regions.iter().rposition(|r| r.user.is_some() && contains(r, c));
        match hit {
            Some(k) => {
                let r = self.regions.remove(k);
                self.selected_regions.clear();
                for h in &mut self.hosts {
                    if h.region > k {
                        h.region -= 1;
                    }
                }
                self.status = format!("Deleted workspace {:?}", r.label);
                self.save_prefs();
            }
            None => self.status = "No workspace in the middle of the view".into(),
        }
    }

    /// The topmost user workspace whose label strip or resize corner is at `world`.
    pub(super) fn region_handle_at(&self, world: Point<f32>) -> Option<(usize, RegionZone)> {
        self.regions.iter().enumerate().rev().find_map(|(k, r)| {
            r.user?;
            let (lx, ly) = (world.x - r.pos.x, world.y - r.pos.y);
            if lx < 0. || ly < 0. || lx > r.size.width || ly > r.size.height {
                return None;
            }
            if ly <= LABEL_H {
                Some((k, RegionZone::Label))
            } else if lx >= r.size.width - CORNER && ly >= r.size.height - CORNER {
                Some((k, RegionZone::Corner))
            } else {
                None
            }
        })
    }

    /// Node ids whose center is inside a workspace (they move with it).
    pub(super) fn nodes_in_region(&self, k: usize) -> Vec<usize> {
        let r = &self.regions[k];
        self.nodes
            .iter()
            .filter(|n| n.pin.is_none())
            .filter(|n| {
                let s = n.shown_size();
                contains(r, point(n.pos.x + s.width / 2., n.pos.y + s.height / 2.))
            })
            .map(|n| n.id)
            .collect()
    }

    /// Fly the camera to show a whole workspace.
    pub(super) fn fly_to_region(&mut self, k: usize) {
        let Some(r) = self.regions.get(k) else { return };
        let target = self.framing(r.pos, (r.size.width, r.size.height));
        self.flight = Some(CameraFlight::new(self.camera, target));
        self.status = format!("→ {}", r.label);
    }
}

pub fn contains(r: &Region, p: Point<f32>) -> bool {
    p.x >= r.pos.x && p.x <= r.pos.x + r.size.width && p.y >= r.pos.y && p.y <= r.pos.y + r.size.height
}

/// Faint color for a workspace's resize corner.
pub fn corner_color(r: &Region) -> Hsla {
    r.color.opacity(0.6)
}

//! Workspaces: background areas (regions) you create, move (taking their
//! members along) and resize. Each is a document saved on this computer's
//! core; agents' regions live on their own machine. Membership is explicit:
//! a node belongs to the region whose document lists it, wherever it is
//! drawn.

use battleground_hcclient::Machine;
use battleground_state::{self as st, NewRegion};
use gpui::{Context, Hsla, Point, point};

use super::{CanvasView, Key, Region};
use crate::camera::CameraFlight;
use crate::remote;

/// World-unit height of a workspace's label strip (drag here to move it).
pub const LABEL_H: f32 = 34.0;
/// World-unit size of a workspace's resize corner.
pub const CORNER: f32 = 22.0;
const NEW_SIZE: (f32, f32) = (1000., 640.);

/// Where a world point falls on a workspace.
#[derive(Clone, Copy, PartialEq)]
pub enum RegionZone {
    Label,
    Corner,
}

impl CanvasView {
    /// A new workspace centered in the view, saved on this computer.
    pub(super) fn create_workspace(&mut self, label: String, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            self.status = "Not connected to herdr-core yet".into();
            return;
        };
        let (vw, vh) = self.last_viewport;
        let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
        // The scheme's workspace colors in turn (saved as hex; shown as the
        // same slot of whichever scheme is on screen, `theme::workspace_color`).
        let colors = &crate::theme::t().workspaces;
        let n = self.regions.iter().filter(|r| r.key.machine.is_local()).count();
        let color = colors.get(n % colors.len().max(1)).copied().unwrap_or(crate::theme::t().info);
        let label = if label.trim().is_empty() { "workspace".to_string() } else { label.trim().to_string() };
        let new = NewRegion {
            name: label.clone(),
            color: Some(format!("#{color:06x}")),
            rect: ((c.x - NEW_SIZE.0 / 2.) as f64, (c.y - NEW_SIZE.1 / 2.) as f64, NEW_SIZE.0 as f64, NEW_SIZE.1 as f64),
            // In the project on screen.
            meta: self.project.iter().map(|p| (st::META_PROJECT.to_string(), p.id.clone())).collect(),
            ..Default::default()
        };
        self.status = format!("Created workspace {label:?} (drag its label to move it, its corner to resize)");
        // What lies inside it and is in no workspace yet goes in, where it is.
        let rect = (point(c.x - NEW_SIZE.0 / 2., c.y - NEW_SIZE.1 / 2.), (NEW_SIZE.0, NEW_SIZE.1));
        let inside: Vec<(st::NodeRef, (f64, f64))> = self
            .nodes
            .iter()
            .filter(|n| n.pin.is_none() && self.shown(n) && n.region.as_ref().is_none_or(|r| r.is_home() || Some(r) == self.project.as_ref()))
            .filter(|n| {
                let s = n.shown_size();
                let m = point(n.pos.x + s.width / 2., n.pos.y + s.height / 2.);
                m.x >= rect.0.x && m.x <= rect.0.x + rect.1.0 && m.y >= rect.0.y && m.y <= rect.0.y + rect.1.1
            })
            .filter_map(|n| match &n.key {
                Some(Key::Node(r)) if n.addr.is_some() || n.card.is_some() => Some((r.clone(), (n.pos.x as f64, n.pos.y as f64))),
                _ => None,
            })
            .collect();
        let mut lanes: Vec<String> = inside.iter().map(|(r, _)| super::writes::node_lane(r)).collect();
        if !lanes.is_empty() {
            // Moves: not while a layout flush is out.
            lanes.push(super::writes::FLUSH_LANE.to_string());
        }
        self.run_write(
            cx,
            "a new workspace",
            &lanes,
            async move {
                let key = s.create_region(&Machine::Local, new).await?;
                let mut failed = 0;
                for (r, at) in inside {
                    if s.place(&r, &key, Some(at)).await.is_err() {
                        failed += 1;
                    }
                }
                Ok::<usize, st::Error>(failed)
            },
            |v, r, _| match r {
                Ok(0) => {}
                Ok(n) => {
                    v.status = format!("Workspace made; {n} node(s) inside it couldn't be put in it (drag them in)");
                    v.stop_quitting();
                }
                Err(e) => {
                    v.status = format!("workspace: {}", remote::clean(&e.to_string()));
                    v.stop_quitting();
                }
            },
        );
    }

    /// Delete the workspace under the view center (its members stay where they are).
    pub(super) fn delete_workspace_at_center(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        let (vw, vh) = self.last_viewport;
        let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
        match self.regions.iter().rposition(|r| r.editable() && contains(r, c)) {
            Some(k) => {
                let key = self.regions[k].key.clone();
                let label = self.regions[k].label.clone();
                self.selected_regions.clear();
                self.status = format!("Deleted workspace {label:?}");
                // In a project, its members stay in the project, where they
                // are (a delete alone sends them to their core's home: the Inbox).
                let project = self.project.clone();
                let members: Vec<(st::NodeRef, (f64, f64))> = match &project {
                    Some(_) => self
                        .nodes_in_region(k)
                        .into_iter()
                        .filter_map(|id| self.node_index(id))
                        .filter_map(|i| match &self.nodes[i].key {
                            Some(Key::Node(r)) => Some((r.clone(), (self.nodes[i].pos.x as f64, self.nodes[i].pos.y as f64))),
                            _ => None,
                        })
                        .collect(),
                    None => Vec::new(),
                };
                // Its members move to home: not while a layout flush is out.
                let mut lanes = vec![super::writes::region_lane(&key), super::writes::FLUSH_LANE.to_string()];
                lanes.extend(members.iter().map(|(r, _)| super::writes::node_lane(r)));
                let fut = async move {
                    if let Some(p) = &project {
                        for (r, at) in members {
                            s.place(&r, p, Some(at)).await?;
                        }
                    }
                    s.delete_region(&key).await
                };
                self.run_write(cx, format!("deleting workspace {label}"), &lanes, fut, |v, r, _| {
                    if let Err(e) = r {
                        v.status = format!("delete workspace: {}", remote::clean(&e.to_string()));
                        v.stop_quitting();
                    }
                });
            }
            None => self.status = "No workspace in the middle of the view".into(),
        }
    }

    /// The topmost workspace the user can edit whose label strip or resize corner is at `world`.
    pub(super) fn region_handle_at(&self, world: Point<f32>) -> Option<(usize, RegionZone)> {
        self.regions.iter().enumerate().rev().find_map(|(k, r)| {
            if !r.editable() {
                return None;
            }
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

    /// Node ids that are members of a workspace (they move with it).
    pub(super) fn nodes_in_region(&self, k: usize) -> Vec<usize> {
        let Some(r) = self.regions.get(k) else { return Vec::new() };
        self.nodes.iter().filter(|n| n.pin.is_none() && n.region.as_ref() == Some(&r.key)).map(|n| n.id).collect()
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
    r.color.opacity(0.22)
}

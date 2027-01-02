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
/// Room kept between a workspace's edge and what is in it, in world units.
const FIT_PAD: f32 = 24.0;

/// Where a world point falls on a workspace.
#[derive(Clone, Copy, PartialEq)]
pub enum RegionZone {
    Label,
    Corner,
}

impl CanvasView {
    /// A new workspace centered in the view, saved on this computer. What
    /// lies inside it and is in no workspace yet goes in, where it is.
    pub(super) fn create_workspace(&mut self, label: String, cx: &mut Context<Self>) {
        let (vw, vh) = self.last_viewport;
        let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
        let origin = point(c.x - NEW_SIZE.0 / 2., c.y - NEW_SIZE.1 / 2.);
        let rect = (origin, NEW_SIZE);
        let inside: Vec<usize> = self
            .nodes
            .iter()
            .filter(|n| n.pin.is_none() && self.shown(n) && n.region.as_ref().is_none_or(|r| r.is_home() || Some(r) == self.project.as_ref()))
            .filter(|n| {
                let s = n.shown_size();
                let m = point(n.pos.x + s.width / 2., n.pos.y + s.height / 2.);
                m.x >= rect.0.x && m.x <= rect.0.x + rect.1.0 && m.y >= rect.0.y && m.y <= rect.0.y + rect.1.1
            })
            .map(|n| n.id)
            .collect();
        let label = if label.trim().is_empty() { "workspace".to_string() } else { label.trim().to_string() };
        self.status = format!("Created workspace {label:?} (drag its label to move it, its corner to resize)");
        self.new_workspace(label, origin, NEW_SIZE, &inside, cx);
    }

    /// The selection bar's Group: a new workspace around the selected
    /// nodes, with them in it (out of any workspace they were in).
    pub(super) fn group_selection(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_nodes();
        let (mut a, mut b) = (point(f32::MAX, f32::MAX), point(f32::MIN, f32::MIN));
        for i in ids.iter().filter_map(|&id| self.node_index(id)) {
            let n = &self.nodes[i];
            let s = n.shown_size();
            a = point(a.x.min(n.pos.x), a.y.min(n.pos.y));
            b = point(b.x.max(n.pos.x + s.width), b.y.max(n.pos.y + s.height));
        }
        if ids.is_empty() || a.x > b.x {
            self.status = "Select terminals or cards to group".into();
            return;
        }
        let origin = point(a.x - FIT_PAD, a.y - LABEL_H - FIT_PAD / 2.);
        let sz = (b.x - a.x + 2. * FIT_PAD, b.y - origin.y + FIT_PAD);
        let taken: Vec<&str> = self.regions.iter().map(|r| r.label.as_str()).collect();
        let label = (1..).map(|k| format!("group {k}")).find(|l| !taken.contains(&l.as_str())).unwrap_or_default();
        self.status = format!("Grouped {} in {label:?} (rename it from ⌘K)", ids.len());
        self.new_workspace(label, origin, sz, &ids, cx);
        self.clear_selection();
    }

    /// Make a workspace on this computer at `origin` (world units), in the
    /// project on screen, and put the nodes `members` in it where they are.
    fn new_workspace(&mut self, label: String, origin: Point<f32>, sz: (f32, f32), members: &[usize], cx: &mut Context<Self>) {
        // The scheme's workspace colors in turn (saved as hex; shown as the
        // same slot of whichever scheme is on screen, `theme::workspace_color`).
        let colors = &crate::theme::t().workspaces;
        let n = self.regions.iter().filter(|r| r.key.machine.is_local()).count();
        let color = colors.get(n % colors.len().max(1)).copied().unwrap_or(crate::theme::t().info);
        let new = NewRegion {
            name: label,
            color: Some(format!("#{color:06x}")),
            rect: (origin.x as f64, origin.y as f64, sz.0 as f64, sz.1 as f64),
            // In the project on screen.
            meta: self.project.iter().map(|p| (st::META_PROJECT.to_string(), p.id.clone())).collect(),
            ..Default::default()
        };
        let inside: Vec<(st::NodeRef, (f64, f64))> = members
            .iter()
            .filter_map(|&id| self.node_index(id))
            .map(|i| &self.nodes[i])
            .filter_map(|n| match &n.key {
                Some(Key::Node(r)) if n.addr.is_some() || n.card.is_some() => Some((r.clone(), (n.pos.x as f64, n.pos.y as f64))),
                _ => None,
            })
            .collect();
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(super::writes::Unsent::Workspace { name: new.name.clone(), rect: new.rect, members: inside.iter().map(|(r, _)| r.clone()).collect() });
            self.status = "Not connected to herdr-core yet".into();
            return;
        };
        self.hold_nodes(members);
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

    /// ⌘K "Delete workspace": the workspace under the view center, asked
    /// as the sidebar's × asks (its menu opens with Delete armed, in the
    /// middle of the view).
    pub(super) fn ask_delete_workspace_at_center(&mut self, cx: &mut Context<Self>) {
        let (vw, vh) = self.last_viewport;
        let c = self.camera.screen_to_world(point(vw / 2., vh / 2.));
        match self.regions.iter().rposition(|r| r.editable() && contains(r, c)) {
            Some(k) => {
                let key = self.regions[k].key.clone();
                let at = point((vw / 2. - 116.).max(8.), (vh / 2. - 60.).max(8.));
                self.side_delete_click(super::sidemenu::SideItem::Workspace(key), at, None, cx);
            }
            None => self.status = "No workspace in the middle of the view".into(),
        }
    }

    /// Delete workspace `k` (its members stay where they are).
    pub(super) fn delete_workspace(&mut self, k: usize, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if let Some(r) = self.regions.get(k).filter(|r| r.editable()) {
                self.unsent.push(super::writes::Unsent::DeleteRegion { key: r.key.clone(), kind: "workspace" });
            }
            return;
        };
        if !self.regions.get(k).is_some_and(|r| r.editable()) {
            self.status = "That workspace is another machine's: it can't be deleted from here".into();
            return;
        }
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

    /// Grow workspace `k` (never shrink it) so everything in it fits, with
    /// room for its label strip. `with`: nodes going into it now (just
    /// dropped there, so not members yet). Other members with a change of
    /// theirs on its way are left out (they may be leaving). `save`: write
    /// the new frame; members keep their spots on the canvas. Returns true
    /// when it grew.
    pub(super) fn fit_region(&mut self, k: usize, with: &[usize], save: bool) -> bool {
        let Some(r) = self.regions.get(k) else { return false };
        if !r.editable() {
            return false;
        }
        let now = std::time::Instant::now();
        let mut ids = self.nodes_in_region(k);
        ids.retain(|id| !with.contains(id) && self.node_index(*id).is_some_and(|i| !self.nodes[i].held(now)));
        ids.extend_from_slice(with);
        let (mut a, mut b) = (r.pos, point(r.pos.x + r.size.width, r.pos.y + r.size.height));
        for i in ids.into_iter().filter_map(|id| self.node_index(id)) {
            let n = &self.nodes[i];
            if n.pin.is_some() || !self.shown(n) {
                continue;
            }
            let s = n.shown_size();
            a = point(a.x.min(n.pos.x - FIT_PAD), a.y.min(n.pos.y - LABEL_H - FIT_PAD / 2.));
            b = point(b.x.max(n.pos.x + s.width + FIT_PAD), b.y.max(n.pos.y + s.height + FIT_PAD));
        }
        let (pos, sz) = (a, gpui::size(b.x - a.x, b.y - a.y));
        if (pos.x - r.pos.x).abs() < 0.5 && (pos.y - r.pos.y).abs() < 0.5 && (sz.width - r.size.width).abs() < 0.5 && (sz.height - r.size.height).abs() < 0.5 {
            return false;
        }
        let r = &mut self.regions[k];
        r.pos = pos;
        r.size = sz;
        if save {
            self.save_region_frame(k);
        }
        true
    }

    /// A member being resized: its workspace grows with it as it goes
    /// (saved when it is let go).
    pub(super) fn fit_while_resizing(&mut self, index: usize) {
        let n = &self.nodes[index];
        let id = n.id;
        if let Some(k) = n.region.as_ref().and_then(|key| self.regions.iter().position(|r| &r.key == key)) {
            self.fit_region(k, &[id], false);
        }
    }

    /// A member let go after a resize: save its workspace if it grew.
    pub(super) fn save_grown(&mut self, index: usize) {
        let Some(key) = self.nodes.get(index).and_then(|n| n.region.clone()) else { return };
        let Some(k) = self.regions.iter().position(|r| r.key == key) else { return };
        let r = &self.regions[k];
        let saved = self.last_canvas.as_ref().and_then(|c| c.regions.iter().find(|g| g.key == key)).map(|g| g.rect);
        let same = saved.is_some_and(|s| {
            (s.x as f32 - r.pos.x).abs() < 0.5 && (s.y as f32 - r.pos.y).abs() < 0.5 && (s.w as f32 - r.size.width).abs() < 0.5 && (s.h as f32 - r.size.height).abs() < 0.5
        });
        if !same {
            self.save_region_frame(k);
        }
    }

    /// Nodes just put down (dragged, arranged): the workspace each one
    /// lands in grows to hold it.
    pub(super) fn fit_after_drop(&mut self, ids: &[usize]) {
        for &id in ids {
            let Some(i) = self.node_index(id) else { continue };
            let n = &self.nodes[i];
            if n.pin.is_some() {
                continue;
            }
            let s = n.shown_size();
            // Where its drop is decided: its centre; a source widget's
            // corner, as `fleet_save` places it. The workspace grows to its
            // whole frame.
            let c = if self.is_widget_node(n) { n.pos } else { point(n.pos.x + s.width / 2., n.pos.y + s.height / 2.) };
            if let Some(k) = self.regions.iter().rposition(|r| contains(r, c)) {
                self.fit_region(k, &[id], true);
            }
        }
    }

    /// Every workspace on screen holds what is in it (after the documents
    /// changed: a spawn into it, a terminal that grew). Not while something
    /// is being moved: that is settled when it is put down.
    pub(super) fn fit_regions(&mut self) {
        if self.drag.is_some() || !self.glides.is_empty() {
            return;
        }
        for k in 0..self.regions.len() {
            self.fit_region(k, &[], true);
        }
    }

    /// Move a workspace, with what is in it, onto another project's canvas
    /// (`None`: the Inbox), where it is: its `meta.project` names the new one.
    pub(super) fn move_workspace_to_project(&mut self, key: st::RegionKey, project: Option<st::RegionKey>, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if self.regions.iter().any(|r| r.key == key && r.editable()) && project != self.project {
                self.unsent.push(super::writes::Unsent::MoveWorkspace { key: key.clone(), project: project.clone() });
            }
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let Some(k) = self.regions.iter().position(|r| r.key == key) else {
            self.status = "That workspace is gone already".into();
            return;
        };
        let (label, to) = (self.regions[k].label.clone(), self.project_name(project.as_ref()));
        if !self.regions[k].editable() {
            self.status = format!("{label} is read-only here");
            return;
        }
        if project == self.project {
            self.status = format!("{label} is in {to} already");
            return;
        }
        // Off this canvas now, with its members and the cards pinned to
        // them: nothing of it stays focused, selected or maximized here.
        let until = std::time::Instant::now() + super::sync::HOLD;
        let members = self.nodes_in_region(k);
        let moved: Vec<usize> = self.nodes.iter().filter(|n| members.contains(&n.id) || n.pin.is_some_and(|p| members.contains(&p.anchor))).map(|n| n.id).collect();
        for n in self.nodes.iter_mut().filter(|n| moved.contains(&n.id)) {
            n.project = project.clone();
            n.hold_until = Some(until);
        }
        self.selected.retain(|id| !moved.contains(id));
        self.selected_regions.retain(|&r| r != k);
        if self.focused_node.is_some_and(|f| moved.contains(&f)) {
            self.set_focused_node(None);
        }
        if self.maximized.as_ref().is_some_and(|m| moved.contains(&m.node)) {
            self.restore_maximized();
        }
        self.status = format!("Moved workspace {label} to {to}");
        let lanes = [super::writes::region_lane(&key), super::writes::FLUSH_LANE.to_string()];
        let id = project.map(|p| p.id);
        self.run_write(
            cx,
            format!("moving workspace {label}"),
            &lanes,
            async move { s.update_region(&key, st::RegionChange::Meta(st::META_PROJECT.into(), id)).await },
            |v, r, _| {
                if let Err(e) = r {
                    v.status = format!("Workspace not moved: {}", remote::clean(&e.to_string()));
                    v.release_holds();
                    v.stop_quitting();
                }
                v.canvas_dirty = true;
            },
        );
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

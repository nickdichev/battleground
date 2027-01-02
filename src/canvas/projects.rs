//! Projects: one canvas each. A project is a frameless region on this
//! computer's core (`meta.kind = project`) whose members are its loose
//! nodes; its workspaces carry `meta.project`. Everything else (each
//! machine's `home`, workspaces in no project, the fleet) is the Inbox.
//! The project on screen and each canvas's camera are `bg-view` prefs.

use std::time::{Duration, Instant};

use battleground_hcclient::Machine;
use battleground_state::{self as st, Canvas, NewRegion, RegionChange, RegionKey};
use gpui::{AnyElement, ClickEvent, Context, Keystroke, MouseButton, MouseDownEvent, div, prelude::*, px, rgb};
use serde_json::Value;

use super::sideorder::SideDrag;
use super::{CanvasView, Key, Node, hosts, writes};
use crate::camera::Camera;
use crate::{remote, theme};

/// The canvas of nodes in no project.
pub const INBOX: &str = "Inbox";
/// `bg-view` `cameras` key of the Inbox (region ids are 8 characters).
const INBOX_CAMERA: &str = "inbox";
/// A project picked but not read yet (just made) isn't dropped for this long.
const NEW_GRACE: Duration = Duration::from_secs(10);

/// A project as `bg-view` names it: its id, or `machine/id`.
pub fn key_str(k: &RegionKey) -> String {
    k.to_string()
}

pub fn parse_key(s: &str) -> Option<RegionKey> {
    match s.rsplit_once('/') {
        Some((m, id)) if !m.is_empty() && !id.is_empty() => Some(RegionKey::new(Machine::named(m), id)),
        None if !s.is_empty() => Some(RegionKey::new(Machine::Local, s)),
        _ => None,
    }
}

pub fn camera_key(p: Option<&RegionKey>) -> String {
    p.map(key_str).unwrap_or_else(|| INBOX_CAMERA.into())
}

pub(super) fn parse_camera(c: &Value) -> Option<Camera> {
    let (x, y, z) = (c["x"].as_f64()?, c["y"].as_f64()?, c["zoom"].as_f64()?);
    (x.is_finite() && y.is_finite() && z.is_finite() && z > 0.)
        .then(|| Camera { pos: gpui::point(x as f32, y as f32), zoom: (z as f32).clamp(crate::camera::MIN_ZOOM, crate::camera::MAX_ZOOM) })
}

/// The project a typed name means: exact (any case), else the first whose
/// name contains it; empty or "inbox": the Inbox.
pub fn find<'a>(projects: &'a [(RegionKey, String)], text: &str) -> Result<Option<&'a RegionKey>, String> {
    let t = text.trim().to_lowercase();
    if t.is_empty() || t == INBOX.to_lowercase() {
        return Ok(None);
    }
    projects
        .iter()
        .find(|(_, n)| n.to_lowercase() == t)
        .or_else(|| projects.iter().find(|(_, n)| n.to_lowercase().contains(&t)))
        .map(|(k, _)| Some(k))
        .ok_or_else(|| format!("No project called {:?}", remote::clean(text.trim())))
}

impl CanvasView {
    /// On the canvas on screen.
    pub(super) fn shown(&self, n: &Node) -> bool {
        n.project == self.project
    }

    pub(super) fn project_name(&self, p: Option<&RegionKey>) -> String {
        match p {
            None => INBOX.into(),
            Some(k) => self.projects.iter().find(|(q, _)| q == k).map(|(_, n)| n.clone()).unwrap_or_else(|| "(a project)".into()),
        }
    }

    pub(super) fn find_project(&self, text: &str) -> Result<Option<RegionKey>, String> {
        find(&self.projects, text).map(|p| p.cloned())
    }

    /// The projects from the documents; a project on screen that is gone
    /// (deleted elsewhere) gives way to the Inbox.
    pub(super) fn sync_projects(&mut self, canvas: &Canvas) {
        self.projects = canvas
            .projects()
            .map(|p| {
                let n = remote::clean(&p.name);
                (p.key.clone(), if n.is_empty() { "(no name)".into() } else { n })
            })
            .collect();
        self.side_order.sort("projects", &mut self.projects, |(k, _)| key_str(k));
        // In either split.
        let drop_gone = |v: &mut Self| {
            if let Some(p) = &v.project
                && v.state.is_some()
                && v.project_set_at.elapsed() > NEW_GRACE
                && !v.projects.iter().any(|(k, _)| k == p)
            {
                v.project = None;
                v.camera = v.cameras.get(INBOX_CAMERA).copied().unwrap_or_default();
                v.status = format!("That project is gone: showing the {INBOX}");
            }
        };
        self.on_pane(false, drop_gone);
        self.on_pane(true, drop_gone);
    }

    /// Nodes in no region take their parent's project (an agent's worker
    /// found later), a pinned card its terminal's, and a terminal made here
    /// the project it was made in, until its entry is read.
    pub(super) fn inherit_projects(&mut self) {
        let now = Instant::now();
        for _ in 0..3 {
            let fix: Vec<(usize, Option<RegionKey>)> = (0..self.nodes.len())
                .filter_map(|i| {
                    let n = &self.nodes[i];
                    if n.held(now) {
                        return None;
                    }
                    if let Some(p) = n.pin {
                        return Some((i, self.node_index(p.anchor).and_then(|a| self.nodes[a].project.clone())));
                    }
                    if n.region.is_some() || matches!(n.kind, super::NodeKind::Source { .. }) {
                        return None;
                    }
                    let a = n.addr.as_ref()?;
                    if let Some(p) = self.pending_project.get(a) {
                        return Some((i, p.clone()));
                    }
                    let pi = self.parent_of(n).and_then(|p| self.terminal_node(&p)).and_then(|id| self.node_index(id))?;
                    Some((i, self.nodes[pi].project.clone()))
                })
                .filter(|(i, p)| self.nodes[*i].project != *p)
                .collect();
            if fix.is_empty() {
                break;
            }
            for (i, p) in fix {
                self.nodes[i].project = p;
            }
        }
        // Placed now: its entry says.
        let placed: Vec<_> = self.nodes.iter().filter(|n| n.region.is_some()).filter_map(|n| n.addr.clone()).collect();
        for a in placed {
            self.pending_project.remove(&a);
        }
    }

    /// Keep each live terminal's `bg.project` label ([`st::labels::Project`])
    /// the project its node is shown in, so an agent finds its project with
    /// `bgr whoami`, also on a machine that can't read this computer's core.
    /// Only for projects stored on this computer's core: a label naming
    /// another core belongs to the app there, and is neither rewritten nor
    /// cleared here. Only from the state as read (the canvas shown before
    /// it, or while reconnecting, may not say where nodes are).
    pub(super) fn label_projects(&mut self, cx: &mut Context<Self>) {
        let (Some(c), Some(_)) = (self.hc.clone(), self.state.as_ref()) else { return };
        let Some(core) = c.core().map(|i| i.id) else { return };
        let now = Instant::now();
        // (terminal, wanted label, already so)
        let mut all: Vec<(battleground_hcclient::Addr, String, bool)> = Vec::new();
        for n in self.nodes.iter().filter(|n| !n.held(now)) {
            let Some(t) = n.addr.as_ref().and_then(|a| self.records.get(a)).filter(|t| t.is_live()) else { continue };
            let have = t.labels.get(st::labels::PROJECT).map(String::as_str).unwrap_or("");
            let want = match &n.project {
                Some(p) if p.machine.is_local() => st::labels::Project { id: p.id.clone(), core: core.clone(), name: self.project_name(Some(p)) }.to_label(),
                // A project on another core: its own app's to label.
                Some(_) => continue,
                // The Inbox: clear only a label this computer wrote.
                None if st::labels::Project::parse(have).is_some_and(|h| h.core == core) => String::new(),
                None => continue,
            };
            let ok = st::labels::Project::parse(have) == st::labels::Project::parse(&want) && have.is_empty() == want.is_empty();
            all.push((t.addr.clone(), want, ok));
        }
        // Settled or gone: forgotten.
        let records = &self.records;
        self.project_labels.retain(|a, _| records.contains_key(a) && !all.iter().any(|(b, _, ok)| b == a && *ok));
        let want: Vec<_> = all.into_iter().filter(|(a, w, ok)| !ok && self.project_labels.get(a) != Some(w)).map(|(a, w, _)| (a, w)).collect();
        for (a, want) in want {
            self.project_labels.insert(a.clone(), want.clone());
            let labels = std::collections::BTreeMap::from([(st::labels::PROJECT.to_string(), want)]);
            let (c, a2) = (c.clone(), a.clone());
            let lanes = [writes::terminal_lane(&a)];
            self.run_write(cx, format!("labelling {a}'s project"), &lanes, async move { c.label(&a2, &labels).await }, move |v, r, _| {
                if let Ok(labels) = r
                    && let Some(t) = v.records.get_mut(&a)
                {
                    t.labels = labels;
                }
                // On an error the entry stays: not retried until the wanted label changes.
            });
        }
    }

    /// `project` and `cameras` from `bg-view` (the camera there is the
    /// project's on screen).
    pub(super) fn apply_project_view(&mut self, view: &Value) {
        if let Some(m) = view.get("cameras").and_then(Value::as_object) {
            for (k, c) in m {
                if let Some(c) = parse_camera(c) {
                    self.cameras.entry(k.clone()).or_insert(c);
                }
            }
        }
        if let Some(p) = view.get("project") {
            self.project = p.as_str().and_then(parse_key);
            self.project_set_at = Instant::now();
            self.canvas_dirty = true;
        }
    }

    /// Show another project's canvas (`None`: the Inbox), with the camera it
    /// had there.
    pub(super) fn switch_project(&mut self, p: Option<RegionKey>, cx: &mut Context<Self>) {
        // A project row (even the one under it) closes the machine canvas.
        if self.close_machine() {
            cx.notify();
        }
        if p == self.project {
            return;
        }
        self.restore_maximized();
        // The keyboard, its focus and a drag are the split with the keyboard's
        // (a project made in the other split lands there without them).
        let keyboard = self.has_keyboard();
        if keyboard {
            self.remember_canvas_focus();
        }
        self.cameras.insert(camera_key(self.project.as_ref()), self.camera);
        self.project = p;
        self.project_set_at = Instant::now();
        self.flight = None;
        self.camera = self.cameras.get(&camera_key(self.project.as_ref())).copied().unwrap_or_default();
        // What was picked on the old canvas stays there.
        if keyboard {
            self.drag = None;
        }
        self.selected.clear();
        self.selected_regions.clear();
        self.naming_project = None;
        // Its workspaces now, so what follows (fit all, a jump) sees them.
        self.sync_from_state(cx);
        // Something on this canvas takes the keyboard right away.
        if keyboard {
            self.restore_canvas_focus();
        }
        self.status = format!("→ {}", self.project_name(self.project.as_ref()));
        self.save_project_view(cx);
        cx.notify();
    }

    /// ⌘1–⌘9: the sidebar's rows (the Inbox, then the projects).
    pub(super) fn switch_to_row(&mut self, k: usize, cx: &mut Context<Self>) {
        match k {
            0 => self.switch_project(None, cx),
            k => match self.projects.get(k - 1) {
                Some((p, _)) => self.switch_project(Some(p.clone()), cx),
                None => self.status = format!("No project ⌘{} (⌘K → New project)", k + 1),
            },
        }
    }

    pub(super) fn save_project_view(&mut self, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            {
                let cams: serde_json::Map<String, Value> = self.cameras.iter().map(|(k, c)| (k.clone(), hosts::camera_json(*c))).collect();
                // As the real write below: the second split's project and camera are in `split`.
                if self.second_active() {
                    self.unsent.push(writes::Unsent::View { key: "cameras", value: Value::Object(cams) });
                    self.save_split(cx);
                } else {
                    let project = self.project.as_ref().map(|k| Value::from(key_str(k))).unwrap_or(Value::Null);
                    self.unsent.push(writes::Unsent::View { key: "project", value: project });
                    self.unsent.push(writes::Unsent::View { key: "cameras", value: Value::Object(cams) });
                    self.unsent.push(writes::Unsent::View { key: "camera", value: hosts::camera_json(self.camera) });
                }
            }
            return;
        };
        let cams: serde_json::Map<String, Value> = self.cameras.iter().map(|(k, c)| (k.clone(), hosts::camera_json(*c))).collect();
        // The second split's project and camera are in `split`.
        if self.second_active() {
            self.run_write(cx, "the view", &[writes::VIEW_LANE.to_string()], async move { s.set_view("cameras", Value::Object(cams)).await }, |v, r, _| {
                if let Err(e) = r {
                    v.status = format!("View not saved: {}", remote::clean(&e.to_string()));
                    v.stop_quitting();
                }
            });
            self.save_split(cx);
            return;
        }
        let project = self.project.as_ref().map(|k| Value::from(key_str(k))).unwrap_or(Value::Null);
        let cam = self.camera;
        self.view_saved = (cam, Instant::now());
        self.run_write(
            cx,
            "the view",
            &[writes::VIEW_LANE.to_string()],
            async move {
                s.set_view("project", project).await?;
                s.set_view("cameras", Value::Object(cams)).await?;
                s.set_view("camera", hosts::camera_json(cam)).await
            },
            |v, r, _| {
                if let Err(e) = r {
                    v.status = format!("View not saved: {}", remote::clean(&e.to_string()));
                    v.stop_quitting();
                }
            },
        );
    }

    /// A new project, saved on this computer, and onto its (empty) canvas.
    pub(super) fn create_project(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            if !name.trim().is_empty() {
                self.unsent.push(writes::Unsent::Project { name: name.trim().to_string() });
            }
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            self.status = "A project needs a name".into();
            return;
        }
        let new = NewRegion { name: name.clone(), rect: (0., 0., 1., 1.), meta: st::project_meta(), ..Default::default() };
        // Shown in the split it was made in (the keyboard may move meanwhile).
        let second = self.second_active();
        self.run_write(cx, "a new project", &[], async move { s.create_region(&Machine::Local, new).await }, move |v, r, cx| match r {
            Ok(k) => {
                if !v.projects.iter().any(|(p, _)| *p == k) {
                    v.projects.push((k.clone(), remote::clean(&name)));
                }
                // That split closed meanwhile: the one left.
                if v.on_pane(second, |v| v.switch_project(Some(k.clone()), cx)).is_none() {
                    v.switch_project(Some(k), cx);
                }
            }
            Err(st::Error::NameTaken) => v.status = format!("A workspace or project here is already called {:?}", remote::clean(&name)),
            Err(e) => {
                v.status = format!("project: {}", remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    /// Rename the project on screen.
    pub(super) fn rename_project(&mut self, name: String, cx: &mut Context<Self>) {
        let (Some(s), Some(p)) = (self.state.clone(), self.project.clone()) else {
            self.status = format!("The {INBOX} can't be renamed: switch to a project first");
            return;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let lanes = [writes::region_lane(&p)];
        self.status = format!("Renamed to {:?}", remote::clean(&name));
        self.run_write(cx, "a project's name", &lanes, async move { s.update_region(&p, RegionChange::Name(name)).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("rename: {}", remote::clean(&e.to_string()));
                v.stop_quitting();
            }
        });
    }

    /// Move a node onto another project's canvas (`None`: the Inbox), where
    /// it is: into the project (its loose nodes), or its machine's `home`
    /// for the Inbox. Workers locked to it go along; pinned cards follow.
    pub(super) fn move_node_to_project(&mut self, node_id: usize, project: Option<RegionKey>, cx: &mut Context<Self>) {
        let Some(ni) = self.node_index(node_id) else { return };
        let Some(s) = self.state.clone() else {
            // Counted once it is known to go somewhere (below), as with a state.
            #[cfg(test)]
            if self.nodes[ni].project != project
                && let Some(Key::Node(r)) = &self.nodes[ni].key
            {
                self.unsent.push(writes::Unsent::MoveToProject { node: r.clone(), project: project.clone() });
            }
            self.status = super::sync::STILL_READING.into();
            return;
        };
        let name = self.project_name(project.as_ref());
        if self.nodes[ni].project == project {
            self.status = format!("Already in {name}");
            return;
        }
        if !matches!(self.nodes[ni].key, Some(Key::Node(_))) {
            self.status = if self.nodes[ni].pin.is_some() { "A pinned card goes with its terminal".into() } else { "Only terminals and cards move between projects".into() };
            return;
        }
        let mut ids = vec![node_id];
        if self.nodes[ni].lock_workers
            && let Some(a) = self.nodes[ni].addr.clone()
        {
            ids.extend(self.nodes.iter().filter(|n| n.pin.is_none() && self.parent_of(n).as_ref() == Some(&a)).map(|n| n.id));
        }
        // Where they are, unless that covers something on the other canvas:
        // then to the right of everything there, keeping their arrangement.
        let rect = |n: &Node| (n.pos.x, n.pos.y, n.pos.x + n.shown_size().width, n.pos.y + n.shown_size().height);
        let there: Vec<(f32, f32, f32, f32)> = self.nodes.iter().filter(|n| n.project == project && n.pin.is_none()).map(rect).collect();
        let movers: Vec<(f32, f32, f32, f32)> = self.nodes.iter().filter(|n| ids.contains(&n.id)).map(rect).collect();
        let overlaps = movers.iter().any(|a| there.iter().any(|b| a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3));
        let shift = match (overlaps, movers.iter().map(|m| m.0).reduce(f32::min), movers.iter().map(|m| m.1).reduce(f32::min)) {
            (true, Some(mx), Some(my)) => {
                let right = there.iter().map(|b| b.2).fold(f32::MIN, f32::max);
                let top = there.iter().map(|b| b.1).fold(f32::MAX, f32::min);
                (right + 80. - mx, top - my)
            }
            _ => (0., 0.),
        };
        let mut moves: Vec<(st::NodeRef, RegionKey, (f64, f64))> = Vec::new();
        for &id in &ids {
            let Some(i) = self.node_index(id) else { continue };
            self.nodes[i].pos.x += shift.0;
            self.nodes[i].pos.y += shift.1;
            let n = &self.nodes[i];
            let Some(Key::Node(r)) = &n.key else { continue };
            let machine = n.addr.as_ref().map(|a| a.machine.clone()).or_else(|| n.card.as_ref().map(|c| c.machine.clone())).unwrap_or_default();
            let target = project.clone().unwrap_or_else(|| RegionKey::home(machine));
            moves.push((r.clone(), target, self.entry_at(i)));
        }
        // Off this canvas now; the documents say the rest.
        let until = Instant::now() + super::sync::HOLD;
        let moved: Vec<usize> = self.nodes.iter().filter(|n| ids.contains(&n.id) || n.pin.is_some_and(|p| ids.contains(&p.anchor))).map(|n| n.id).collect();
        for n in self.nodes.iter_mut().filter(|n| moved.contains(&n.id)) {
            n.project = project.clone();
            n.hold_until = Some(until);
        }
        self.selected.retain(|id| !moved.contains(id));
        if self.focused_node.is_some_and(|f| moved.contains(&f)) && project != self.project {
            self.set_focused_node(None);
        }
        let mut lanes: Vec<String> = moves.iter().map(|(r, _, _)| writes::node_lane(r)).collect();
        lanes.extend(moves.iter().map(|(_, t, _)| writes::region_lane(t)));
        lanes.push(writes::FLUSH_LANE.to_string());
        lanes.sort();
        lanes.dedup();
        let count = moves.len();
        self.status = format!("Moving to {name}…");
        self.run_write(
            cx,
            format!("a move to {name}"),
            &lanes,
            async move {
                for (r, t, at) in moves {
                    super::sync::move_to(&s, &r, &t, at).await?;
                }
                Ok::<(), st::Error>(())
            },
            move |v, r, _| match r {
                Ok(()) => v.status = format!("Moved {} to {name}", if count == 1 { "it".to_string() } else { format!("{count} nodes") }),
                Err(e) => {
                    v.status = format!("Not moved: {}", remote::clean(&e.to_string()));
                    v.release_holds();
                    v.stop_quitting();
                }
            },
        );
    }

    /// Keys while a new project's name is typed in the sidebar.
    pub(super) fn handle_naming_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) {
        let Some(text) = &mut self.naming_project else { return };
        let m = &ks.modifiers;
        match ks.key.as_str() {
            "escape" => self.naming_project = None,
            "backspace" => {
                text.pop();
            }
            "enter" => {
                let name = std::mem::take(text);
                self.naming_project = None;
                self.create_project(name, cx);
            }
            _ if m.platform || m.control => {}
            _ => {
                if let Some(ch) = ks.key_char.as_deref().filter(|c| !c.chars().any(char::is_control)) {
                    text.push_str(ch);
                }
            }
        }
    }

    /// The top of the sidebar: the Inbox and the projects, the one on
    /// screen marked, and "+ New project".
    pub(super) fn render_projects(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let dim = theme::c(theme::t().text_faint);
        let soft = theme::c(theme::t().text_dim);
        let bright = theme::c(theme::t().text);
        let mut out: Vec<AnyElement> = Vec::new();
        let shown: super::sideorder::Shown = std::rc::Rc::new(self.projects.iter().map(|(k, _)| key_str(k)).collect());
        let rows: Vec<(Option<RegionKey>, String)> = std::iter::once((None, INBOX.to_string())).chain(self.projects.iter().map(|(k, n)| (Some(k.clone()), n.clone()))).collect();
        for (k, (p, name)) in rows.into_iter().enumerate() {
            let here = p == self.project && self.board.open.is_none();
            let terms = self.nodes.iter().filter(|n| n.addr.is_some() && n.project == p).count();
            let needs = self.nodes.iter().filter(|n| n.project == p && self.attention_of(n).is_some_and(|a| a.needs_user)).count();
            let go = p.clone();
            // A project (not the Inbox) can be renamed and deleted from its row.
            let item = p.clone().map(super::sidemenu::SideItem::Project);
            let group: gpui::SharedString = format!("side-project-{k}").into();
            let field = item.as_ref().and_then(|i| self.side_rename_field(i));
            let renaming = field.is_some();
            // Terminals and workspaces dropped on it move there.
            let mut drag = SideDrag::new("projects", if p.is_some() { "projects" } else { "inbox" }, p.as_ref().map_or_else(|| "inbox".into(), key_str), &name)
                .carry(super::sideorder::Carry::Project(p.clone()));
            drag.shown = shown.clone();
            let place = drag.clone();
            let row = div()
                .group(group.clone())
                .flex()
                .items_center()
                .gap_2()
                .mx_2()
                .pl(px(2.))
                .pr_2()
                .py_1()
                .rounded(px(4.))
                .cursor_pointer()
                .when(here, |d| d.bg(rgb(theme::t().surface_hi)))
                .hover(|d| d.bg(rgb(theme::t().surface_hi)))
                // On the sidebar's grid: nothing to fold, no glyph, the name in the text column.
                .child(super::panels::side_fold_gap())
                .child(super::panels::side_glyph(div()))
                .children(field)
                .when(!renaming, |d| {
                    d.child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(if here { bright } else { soft }).child(name.clone()))
                        .when(needs > 0, |d| d.child(div().text_color(rgb(theme::t().err)).child(format!("● {needs}"))))
                        .when(terms > 0, |d| d.child(div().text_color(dim).child(format!("{terms}"))))
                        .child(match item.clone() {
                            Some(i) => self.side_row_actions(i, group.clone(), Some(place.clone()), cx),
                            None => Self::side_row_actions_gap(),
                        })
                        .when(k < 9, |d| d.child(div().w(px(22.)).flex_none().text_size(px(10.)).text_color(dim).child(format!("⌘{}", k + 1))))
                })
                .when_some(item.clone(), |d, i| {
                    let place = place.clone();
                    d.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |v, ev: &MouseDownEvent, _, cx| {
                            v.toggle_side_menu(i.clone(), v.side_menu_at(ev), Some(place.clone()));
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                });
            // The Inbox stays first (⌘1); the projects move.
            let row = match &p {
                Some(_) => self.sortable(row, drag, &shown, cx),
                None => self.side_drop_target(row.id("side:inbox"), drag, cx),
            };
            out.push(
                row.on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                    v.switch_project(go.clone(), cx);
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        let new_row = div().flex().items_center().gap_2().mx_2().pl(px(2.)).pr_2().py_1().rounded(px(4.)).text_color(dim).child(super::panels::side_fold_gap());
        out.push(match &self.naming_project {
            Some(text) => new_row
                .child(super::panels::side_glyph(div()))
                .bg(rgb(theme::t().surface_hi))
                .child(div().flex_1().overflow_hidden().whitespace_nowrap().text_color(bright).child(format!("{text}▏")))
                .child(div().text_size(px(10.)).child("↩ · esc"))
                .into_any_element(),
            None => new_row
                .cursor_pointer()
                .hover(|d| d.bg(rgb(theme::t().surface_hi)).text_color(soft))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|v, _: &MouseDownEvent, _, cx| {
                        v.naming_project = Some(String::new());
                        v.palette = None;
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .child(super::panels::side_glyph("+"))
                .child("New project")
                .into_any_element(),
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_zoom_is_clamped_to_the_cameras_range() {
        let z = |z: f64| parse_camera(&serde_json::json!({"x": 0.0, "y": 0.0, "zoom": z})).map(|c| c.zoom);
        assert_eq!(z(0.07), Some(crate::camera::MIN_ZOOM));
        assert_eq!(z(6.0), Some(crate::camera::MAX_ZOOM));
        assert_eq!(z(1.5), Some(1.5));
    }

    #[test]
    fn keys_round_trip_and_names_find_projects() {
        let local = RegionKey::new(Machine::Local, "k3f9x2qa");
        let far = RegionKey::new(Machine::named("box"), "w4k2c8sa");
        assert_eq!(parse_key(&key_str(&local)), Some(local.clone()));
        assert_eq!(parse_key(&key_str(&far)), Some(far.clone()));
        assert_eq!(parse_key(""), None);
        assert_eq!(camera_key(None), "inbox");
        let ps = vec![(local.clone(), "Battleground".to_string()), (far.clone(), "battle".to_string())];
        assert_eq!(find(&ps, " "), Ok(None));
        assert_eq!(find(&ps, "inbox"), Ok(None));
        assert_eq!(find(&ps, "BATTLE"), Ok(Some(&far)), "exact first");
        assert_eq!(find(&ps, "ground"), Ok(Some(&local)));
        assert!(find(&ps, "nope").is_err());
    }
}

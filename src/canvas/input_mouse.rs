//! Mouse, scroll and pinch input: clicks, drags and releases on the canvas and its nodes.

use super::*;

impl CanvasView {
    /// Before anything under the pointer handles a click: a click in the
    /// other split gives it the keyboard, so the click (and the rows,
    /// buttons and nodes it lands on) act on that split. With an overlay
    /// open the click only closes it.
    pub(super) fn on_mouse_down_capture(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.over_other_split(ev.position) {
            return;
        }
        if self.overlay_open() {
            self.on_mouse_down(ev, window, cx);
            cx.stop_propagation();
            return;
        }
        self.commit_card_edit(cx);
        self.commit_side_rename(cx);
        self.activate_other_split(cx);
        cx.notify();
    }

    /// An overlay is open (keys and clicks go to it; a click outside
    /// closes it). A new overlay goes here and in the closing list in
    /// `on_mouse_down`.
    fn overlay_open(&self) -> bool {
        self.show_help || self.palette.is_some() || self.node_menu.is_some() || self.side_menu.is_some() || self.chooser.is_some() || self.fleet.settings_open
    }

    pub(super) fn on_mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // A click before a new terminal is attached: it no longer takes the focus.
        self.focus_new = None;
        // A click anywhere but an archived card's armed × cancels it.
        self.archived_confirm.clear();
        // A click away from a card being typed into saves it.
        self.commit_card_edit(cx);
        // And a row being renamed.
        self.commit_side_rename(cx);
        if self.overlay_open() {
            // A click outside an overlay closes it.
            self.show_help = false;
            self.palette = None;
            self.node_menu = None;
            self.side_menu = None;
            self.chooser = None;
            self.fleet.settings_open = false;
            cx.notify();
            return;
        }
        self.flight = None;
        let screen = self.local(ev.position);
        if panels::is_over(self, screen) {
            return;
        }
        let world = self.camera.screen_to_world(screen);
        let Some(i) = self.node_at(world) else {
            let handle = if self.maximized.is_none() && ev.button == MouseButton::Left { self.region_handle_at(world) } else { None };
            if let Some((index, zone)) = handle {
                let selected = self.selected_regions.contains(&index);
                self.drag = match zone {
                    // ⇧-click a label: add the workspace to (or drop it from) the selection.
                    workspaces::RegionZone::Label if ev.modifiers.shift => {
                        self.toggle_selected_region(index);
                        None
                    }
                    workspaces::RegionZone::Label if selected && self.selection_count() > 1 => Some(Drag::Group { last: world, nodes: self.selection_movers() }),
                    workspaces::RegionZone::Label => {
                        if !selected {
                            self.clear_selection();
                        }
                        Some(Drag::Region { index, last: world, nodes: self.nodes_in_region(index) })
                    }
                    workspaces::RegionZone::Corner => Some(Drag::RegionResize { index }),
                };
            } else if ev.button == MouseButton::Left && ev.modifiers.alt && self.maximized.is_none() {
                self.drag = Some(Drag::Lasso { points: vec![world] });
            } else if ev.button == wand_button(crate::settings::get().drag) && self.maximized.is_none() {
                // The magic wand: select what it is dragged over (⇧: add to the selection).
                // Left-drag, or right-drag with `canvas drag="pan"`.
                self.set_focused_node(None);
                if !ev.modifiers.shift {
                    self.clear_selection();
                }
                self.wand_touch(world, world);
                self.drag = Some(Drag::Wand { trail: vec![world] });
            } else if self.maximized.is_none() {
                // The other buttons pan (as do two fingers on a trackpad).
                self.drag = Some(Drag::Pan { last: screen });
            }
            cx.notify();
            return;
        };
        let in_header = self.zone(i, world) == Zone::Header;
        // ⌥-drag a lasso from a header or a card too (big panes leave little
        // empty canvas); inside a terminal's text ⌥-click is the terminal's.
        if ev.button == MouseButton::Left && ev.modifiers.alt && self.maximized.is_none() && (in_header || self.nodes[i].card.is_some()) {
            self.commit_card_edit(cx);
            self.drag = Some(Drag::Lasso { points: vec![world] });
            cx.notify();
            return;
        }
        // ⇧-click a header: add it to (or drop it from) the selection.
        if ev.button == MouseButton::Left && ev.modifiers.shift && in_header && self.maximized.is_none() {
            let id = self.nodes[i].id;
            self.toggle_selected(id);
            cx.notify();
            return;
        }
        if !self.is_selected(self.nodes[i].id) {
            self.clear_selection();
        }

        // Bring to front (a widget with its items, above it).
        let node = self.nodes.remove(i);
        let id = node.id;
        let widget = self.is_widget_node(&node);
        self.nodes.push(node);
        if widget {
            self.raise_widget_items(id);
        }
        let Some(i) = self.node_index(id) else { return };
        let n = &self.nodes[i];
        let grab = point(world.x - n.pos.x, world.y - n.pos.y);
        // A terminal you are not in is a handle: a drag anywhere on it moves
        // it and a click only focuses it. Inside the focused one, a drag
        // selects text (or goes to its program).
        let handle = self.focused_node != Some(id) && self.session_of(i).is_some();
        self.set_focused_node(Some(id));
        self.user_focused = true;
        self.target_machine = None;
        self.mark_seen(id, cx);

        let maximized = self.maximized.is_some();
        match (self.zone(i, world), ev.button) {
            (Zone::Header, MouseButton::Left) if ev.click_count == 2 && self.is_fleet_agent(&self.nodes[i]) => {
                // An agent: open its live run (else the one that needs you, else its latest).
                if let Some(run) = self.agent_run_to_open(&self.nodes[i]) {
                    self.open_run_and_fly(&run, cx);
                }
            }
            (Zone::Header, MouseButton::Left) if ev.click_count == 2 => {
                self.toggle_maximize(id);
            }
            (Zone::Header, MouseButton::Left) if !maximized => self.start_move(i, world, grab),
            (Zone::Grip, MouseButton::Left) if !maximized => self.drag = Some(Drag::Resize { index: i, asked: None }),
            (Zone::Header, MouseButton::Right) => self.toggle_node_menu(id),
            (Zone::Body, MouseButton::Left) if handle => {
                // ⌘-click still opens a link: ⌘ says which you meant.
                let local = self.grid_local(i, world);
                if self.click_link(i, local, &ev.modifiers, cx) {
                    cx.notify();
                    return;
                }
                if !maximized {
                    self.start_move(i, world, grab);
                }
            }
            // The click that focuses a terminal never reaches its program.
            (Zone::Body, _) if handle => {}
            (Zone::Body, button) => {
                if let Some(s) = self.session_of(i) {
                    let local = self.grid_local(i, world);
                    if button == MouseButton::Left && self.click_link(i, local, &ev.modifiers, cx) {
                        cx.notify();
                        return;
                    }
                    self.terminals[s].mouse_down(local, button, &ev.modifiers);
                    self.drag = Some(Drag::Terminal { index: i, button });
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Start moving node `i`, grabbed at `grab` (world units from its
    /// corner): with the rest of the selection, or with its followers.
    fn start_move(&mut self, i: usize, world: Point<f32>, grab: Point<f32>) {
        if self.selection_count() > 1 {
            self.drag = Some(Drag::Group { last: world, nodes: self.selection_movers() });
            return;
        }
        // A locked orchestrator carries its workers: remember where they sit relative to it.
        let origin = self.nodes[i].pos;
        let followers = self
            .followers(i)
            .into_iter()
            .filter_map(|fid| self.node_index(fid).map(|k| (fid, self.nodes[k].pos)))
            .map(|(fid, p)| (fid, point(p.x - origin.x, p.y - origin.y)))
            .collect();
        self.drag = Some(Drag::Node { index: i, grab, followers });
    }

    pub(super) fn on_mouse_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.drag, Some(Drag::Divider)) {
            self.drag_divider(ev.position);
            cx.notify();
            return;
        }
        self.hover_link(ev.position, &ev.modifiers, cx);
        let screen = self.local(ev.position);
        let world = self.camera.screen_to_world(screen);
        match self.drag {
            Some(Drag::Node { index, grab, ref followers }) => {
                let p = point(world.x - grab.x, world.y - grab.y);
                self.nodes[index].pos = p;
                for &(fid, off) in followers {
                    if let Some(n) = self.nodes.iter_mut().find(|n| n.id == fid) {
                        n.pos = point(p.x + off.x, p.y + off.y);
                    }
                }
                cx.notify();
            }
            Some(Drag::Lasso { ref mut points }) => {
                points.push(world);
                let points = points.clone();
                self.select_in_lasso(&points);
                cx.notify();
            }
            Some(Drag::Wand { ref mut trail }) => {
                let from = trail.last().copied().unwrap_or(world);
                trail.push(world);
                self.wand_touch(from, world);
                cx.notify();
            }
            Some(Drag::Region { index, ref mut last, ref nodes }) => {
                let (dx, dy) = (world.x - last.x, world.y - last.y);
                *last = world;
                let r = &mut self.regions[index];
                r.pos = point(r.pos.x + dx, r.pos.y + dy);
                for n in self.nodes.iter_mut().filter(|n| nodes.contains(&n.id)) {
                    n.pos = point(n.pos.x + dx, n.pos.y + dy);
                }
                cx.notify();
            }
            Some(Drag::RegionResize { index }) => {
                let r = &mut self.regions[index];
                r.size = size((world.x - r.pos.x).max(240.), (world.y - r.pos.y).max(160.));
                // Never smaller than what is in it.
                self.fit_region(index, &[], false);
                cx.notify();
            }
            Some(Drag::Minimap) => {
                self.minimap_drag(screen);
                cx.notify();
            }
            Some(Drag::Divider) => {}
            Some(Drag::Pan { ref mut last }) => {
                let (dx, dy) = (screen.x - last.x, screen.y - last.y);
                *last = screen;
                self.camera.pan_screen(dx, dy);
                cx.notify();
            }
            Some(Drag::Terminal { index, .. }) => {
                if let Some(s) = self.session_of(index) {
                    let local = self.grid_local(index, world);
                    self.terminals[s].mouse_move(local, &ev.modifiers);
                    cx.notify();
                }
            }
            Some(Drag::Group { ref mut last, ref nodes }) => {
                let (dx, dy) = (world.x - last.x, world.y - last.y);
                *last = world;
                for n in self.nodes.iter_mut().filter(|n| nodes.contains(&n.id)) {
                    n.pos = point(n.pos.x + dx, n.pos.y + dy);
                }
                for &k in &self.selected_regions {
                    if let Some(r) = self.regions.get_mut(k) {
                        r.pos = point(r.pos.x + dx, r.pos.y + dy);
                    }
                }
                cx.notify();
            }
            Some(Drag::Resize { index, .. }) => {
                if self.is_widget_node(&self.nodes[index]) {
                    // A source widget: its contents reflow to the new frame now.
                    let n = &self.nodes[index];
                    let asked = Some(widgets::asked_size(point(world.x - n.pos.x, world.y - n.pos.y)));
                    self.drag = Some(Drag::Resize { index, asked });
                    if let Some(i) = self.resize_widget_to(index) {
                        self.drag = Some(Drag::Resize { index: i, asked });
                        self.fit_while_resizing(i);
                    }
                    cx.notify();
                    return;
                }
                let Some(s) = self.session_of(index) else {
                    // A card: any size, down to something still readable.
                    let n = &mut self.nodes[index];
                    n.size = size((world.x - n.pos.x).max(140.), (world.y - n.pos.y).max(HEADER_H + 50.));
                    n.user_sized = true;
                    self.fit_while_resizing(index);
                    cx.notify();
                    return;
                };
                let n = &self.nodes[index];
                let (w, h) = (world.x - n.pos.x, world.y - n.pos.y - HEADER_H);
                let (cols, rows) = self.grid_fitting(index, w, h);
                self.terminals[s].resize(cols, rows);
                let (cols, rows) = self.terminals[s].grid_size();
                self.nodes[index].size = self.grid_node_size(index, cols, rows);
                self.fit_while_resizing(index);
                self.status = format!("{cols}×{rows}");
                cx.notify();
            }
            None => {
                // Hover motion for apps that track all mouse movement.
                if let Some(id) = self.focused_node
                    && let Some(i) = self.node_index(id)
                    && self.node_at(world) == Some(i)
                    && self.zone(i, world) == Zone::Body
                    && let Some(s) = self.session_of(i)
                {
                    let local = self.grid_local(i, world);
                    self.terminals[s].mouse_move(local, &ev.modifiers);
                }
            }
        }
    }

    pub(super) fn on_mouse_up(&mut self, ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let world = self.camera.screen_to_world(self.local(ev.position));
        match self.drag {
            Some(Drag::Terminal { index, button }) if button == ev.button => {
                if let Some(s) = self.session_of(index) {
                    let local = self.grid_local(index, world);
                    self.terminals[s].mouse_up(local, button, &ev.modifiers);
                }
                self.drag = None;
            }
            Some(Drag::Terminal { .. }) => return,
            Some(Drag::Node { index, ref followers, .. }) => {
                let mut dropped: Vec<usize> = followers.iter().map(|f| f.0).collect();
                dropped.push(self.nodes[index].id);
                let moved: Vec<usize> = followers.iter().filter_map(|&(id, _)| self.node_index(id)).collect();
                self.drag = None;
                self.save_layout(index);
                for k in moved {
                    self.save_layout(k);
                }
                // The workspace it lands in grows to hold it.
                self.fit_after_drop(&dropped);
            }
            Some(Drag::Resize { index, asked }) => {
                self.drag = None;
                let id = self.nodes[index].id;
                // A widget writes the size its corner asked for, and only if
                // the corner moved: a click on it writes nothing. Its frame
                // never drops below what its contents need.
                let changed = match (self.is_widget_node(&self.nodes[index]), asked) {
                    (false, _) => {
                        self.save_layout(index);
                        true
                    }
                    (true, Some(want)) => {
                        self.save_widget_size(index, want);
                        true
                    }
                    (true, None) => false,
                };
                if changed {
                    // Saving a widget lays it out again, which may remove nodes.
                    if let Some(i) = self.node_index(id) {
                        self.save_grown(i);
                    }
                    self.fit_after_drop(&[id]);
                }
            }
            Some(Drag::Region { index, ref nodes, .. }) => {
                // Its members' positions are relative to it: one write moves them all.
                let riders = nodes.clone();
                self.drag = None;
                self.save_region(index);
                self.hold_nodes(&riders);
            }
            Some(Drag::RegionResize { index }) => {
                self.drag = None;
                self.save_region_frame(index);
            }
            Some(Drag::Divider) => {
                self.drag = None;
                self.save_split(cx);
            }
            Some(Drag::Group { ref nodes, .. }) => {
                let nodes = nodes.clone();
                self.drag = None;
                let regions = self.selected_regions.clone();
                let carried: Vec<usize> = regions.iter().flat_map(|&k| self.nodes_in_region(k)).collect();
                for k in regions {
                    self.save_region(k);
                }
                self.hold_nodes(&carried);
                let loose: Vec<usize> = nodes.into_iter().filter(|id| !carried.contains(id)).collect();
                self.save_layouts(&loose);
                self.fit_after_drop(&loose);
            }
            Some(_) => self.drag = None,
            None => return,
        }
        cx.notify();
    }

    /// Scroll over the focused terminal goes to the terminal (scrollback, or the app).
    fn scroll_terminal(&mut self, ev: &ScrollEvent) -> bool {
        if ev.modifiers.platform || ev.modifiers.control {
            return false;
        }
        let world = self.camera.screen_to_world(self.local(ev.position));
        let Some(id) = self.focused_node else { return false };
        let Some(i) = self.node_index(id) else { return false };
        let Some(s) = self.session_of(i) else { return false };
        // Zoomed out to its preview there is no scrollback to read: pan.
        if self.node_at(world) != Some(i) || terminal::is_preview(self.camera.zoom * self.text_scale(i)) {
            return false;
        }
        let line_h = self.cell_of(i).1 * self.camera.zoom;
        let lines = match ev.delta {
            ScrollDelta::Pixels(d) => f32::from(d.y) / line_h,
            ScrollDelta::Lines(d) => d.y * 3.,
        };
        self.scroll_accum += lines;
        let whole = self.scroll_accum.trunc();
        self.scroll_accum -= whole;
        let local = self.grid_local(i, world);
        self.terminals[s].wheel(whole as isize, local, &ev.modifiers);
        true
    }

    /// Scrolling over the other split moves its camera (it doesn't take
    /// the keyboard).
    pub(super) fn on_scroll(&mut self, ev: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.over_other_split(ev.position) {
            let other = !self.second_active();
            self.on_pane(other, |v| v.scroll_canvas(ev, cx));
            return;
        }
        if self.over_board(self.local(ev.position).x) {
            return;
        }
        if self.scroll_terminal(ev) || self.scroll_answer(ev) {
            cx.notify();
            return;
        }
        self.scroll_canvas(ev, cx);
    }

    fn scroll_canvas(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        if self.maximized.is_some() || self.over_board(self.local(ev.position).x) {
            return;
        }
        self.flight = None;
        let anchor = self.local(ev.position);
        match ev.delta {
            ScrollDelta::Pixels(d) => {
                let (dx, dy): (f32, f32) = (d.x.into(), d.y.into());
                if ev.modifiers.platform || ev.modifiers.control {
                    self.camera.zoom_at(anchor, (dy * 0.01).exp());
                } else {
                    self.camera.pan_screen(dx, dy);
                }
            }
            // Mouse wheel: zoom.
            ScrollDelta::Lines(d) => self.camera.zoom_at(anchor, (d.y * 0.1).exp()),
        }
        cx.notify();
    }

    pub(super) fn on_pinch(&mut self, ev: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.over_other_split(ev.position) {
            let other = !self.second_active();
            self.on_pane(other, |v| v.pinch_canvas(ev, cx));
            return;
        }
        self.pinch_canvas(ev, cx);
    }

    fn pinch_canvas(&mut self, ev: &PinchEvent, cx: &mut Context<Self>) {
        if self.maximized.is_some() || self.over_board(self.local(ev.position).x) {
            return;
        }
        self.flight = None;
        self.camera.zoom_at(self.local(ev.position), 1.0 + ev.delta);
        cx.notify();
    }
}

/// The button that drags the magic wand over the empty canvas; the others pan.
fn wand_button(drag: battleground_config::PointerDrag) -> MouseButton {
    match drag {
        battleground_config::PointerDrag::Select => MouseButton::Left,
        battleground_config::PointerDrag::Pan => MouseButton::Right,
    }
}

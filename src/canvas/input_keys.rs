//! Keyboard and IME input: camera and clipboard hotkeys, key presses into terminals,
//! and the text input handler gpui gives the focused terminal.

use super::*;

impl CanvasView {
    /// Camera hotkeys. Returns true if the key was handled.
    fn handle_camera_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        let slot = match ks.key.as_str() {
            "f1" => 0,
            "f2" => 1,
            "f3" => 2,
            "f4" => 3,
            _ => return false,
        };
        // Camera spots are on the canvas: leave the full-window view first.
        self.restore_maximized();
        if ks.modifiers.control {
            self.slots[slot] = Some(self.camera);
            self.status = format!("Saved camera F{} at ({:.0}, {:.0}) zoom {:.2}", slot + 1, self.camera.pos.x, self.camera.pos.y, self.camera.zoom);
        } else if let Some(target) = self.slots[slot] {
            self.flight = Some(CameraFlight::new(self.camera, target));
            self.status = format!("Jumped to camera F{}", slot + 1);
        } else {
            self.status = format!("Camera F{} is empty (Ctrl+F{} to save)", slot + 1, slot + 1);
        }
        cx.notify();
        true
    }

    /// ⌘C / ⌘V / ⌘A on the focused terminal.
    fn handle_clipboard_key(&mut self, ks: &Keystroke, s: usize, cx: &mut Context<Self>) -> bool {
        let m = &ks.modifiers;
        if !m.platform || m.control || m.alt {
            return false;
        }
        match ks.key.as_str() {
            "c" => {
                if let Some(text) = self.terminals[s].selection_text() {
                    self.status = format!("Copied {} chars", text.chars().count());
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            "v" => self.paste_clipboard(s, cx),
            "a" => self.terminals[s].select_all(),
            _ => return false,
        }
        true
    }

    pub(super) fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.pending_keystroke = None;
        let ks = &ev.keystroke;
        let plain = !ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt;
        if self.chooser.is_some() {
            self.handle_chooser_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.palette.is_some() {
            self.handle_palette_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.naming_project.is_some() {
            self.handle_naming_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.side_rename.is_some() {
            self.handle_side_rename_key(ks, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.side_menu.is_some() {
            self.handle_side_menu_key(ks, ev.is_held, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.card_edit.is_some() && self.handle_card_edit_key(ks, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.node_menu.is_some() {
            self.handle_menu_key(ks, ev.is_held, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // An archived card's armed ×: Esc cancels it.
        if plain && ks.key == "escape" && self.archived_confirm.is_armed() {
            self.archived_confirm.clear();
            self.status.clear();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // The machine canvas hides the focused node and the selection, so only
        // keys that go somewhere else get through: ⌘T (a terminal on this
        // machine, shown at once), ⌘K, ⌘J, ⌘1–⌘9, ⌘\, ⌘/, ⌘, and ⌘Q. ⌘W, ⌘V,
        // ⌘M, ⌘↩, ⌘=, ⌘L and typing would act on what can't be seen. Esc goes back.
        let closes_overlay = plain && ks.key == "escape" && (self.fleet.settings_open || self.show_help);
        if self.board.open.is_some() && !closes_overlay {
            if !machines::passes_board(ks) {
                if plain && ks.key == "escape" {
                    self.close_machine();
                }
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if ks.key == "t" {
                self.close_machine();
            }
        }
        if self.layout_keys {
            self.handle_layout_key(ks.key.as_str());
            self.layout_keys = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.fleet.settings_open && plain && ks.key == "escape" {
            self.fleet.settings_open = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.show_help && plain && (ks.key == "escape" || ks.key_char.as_deref() == Some("?")) {
            self.show_help = false;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.handle_camera_key(ev, cx) || self.handle_node_key(ks, ev.is_held, cx) || self.handle_nav_key(ks, cx) {
            cx.stop_propagation();
            return;
        }
        // Only a terminal that can be seen here takes typing (not minimized,
        // not on the other split's canvas, not behind a maximized node).
        let typing_target = self.typing_terminal();
        if typing_target.is_none() && ks.key == "escape" && self.selection_count() > 0 {
            self.clear_selection();
            cx.notify();
            return;
        }
        if typing_target.is_none() && plain && (ks.key_char.as_deref() == Some("?") || ks.key == "?") {
            self.show_help = !self.show_help;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // A focused decision card takes its keys (a, 1–9, w, r, s, d, u).
        if typing_target.is_none() && plain && self.handle_desk_key(ks.key.as_str(), cx) {
            cx.stop_propagation();
            return;
        }
        // Typing into a node means you've seen it.
        if let Some(id) = self.focused_node {
            self.mark_seen(id, cx);
        }
        let Some(s) = typing_target else { return };
        if self.handle_clipboard_key(&ev.keystroke, s, cx) {
            self.after_input();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.terminals[s].key_down(&ev.keystroke) {
            self.terminals[s].clear_selection();
            self.after_input();
            cx.stop_propagation();
            cx.notify();
        } else {
            // Plain text: the platform's text input will deliver it to `commit_text`.
            self.pending_keystroke = Some(ev.keystroke.clone());
        }
    }

    // ----- IME / text input -----

    fn commit_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked_text = None;
        let ks = self.pending_keystroke.take();
        // Not into a terminal that can't be seen here (`typing_terminal`).
        if let Some(s) = self.typing_terminal() {
            self.terminals[s].clear_selection();
            self.terminals[s].commit_text(text, ks.as_ref());
            self.after_input();
        }
        cx.notify();
    }

    fn set_marked_text(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        self.marked_text = text.filter(|t| !t.is_empty());
        cx.notify();
    }
}

/// gpui text input handler for the focused terminal: receives typed text,
/// IME composition, and dead-key results from the platform.
pub(super) struct TerminalInput {
    pub(super) view: Entity<CanvasView>,
    pub(super) cursor_bounds: Option<Bounds<Pixels>>,
    pub(super) cell_w: Pixels,
}

impl InputHandler for TerminalInput {
    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut App) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&mut self, _: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        let len = self.view.read(cx).marked_text.as_ref()?.encode_utf16().count();
        Some(0..len)
    }

    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut App) -> Option<String> {
        None
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut App) {
        self.view.update(cx, |v, cx| v.commit_text(text, cx));
        window.invalidate_character_coordinates();
    }

    fn replace_and_mark_text_in_range(&mut self, _: Option<Range<usize>>, new_text: &str, _: Option<Range<usize>>, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |v, cx| v.set_marked_text(Some(new_text.to_string()), cx));
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut App) {
        self.view.update(cx, |v, cx| v.set_marked_text(None, cx));
    }

    fn bounds_for_range(&mut self, range: Range<usize>, _: &mut Window, _: &mut App) -> Option<Bounds<Pixels>> {
        let mut b = self.cursor_bounds?;
        b.origin.x += self.cell_w * range.start as f32;
        Some(b)
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut App) -> Option<usize> {
        None
    }

    /// Holding a key repeats it (terminal behavior) instead of opening the accent picker.
    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }

    /// With a CJK input source active, printable keys go to the IME first.
    fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
        true
    }
}

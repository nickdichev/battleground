//! The infinite canvas: camera, nodes, dragging, camera hotkeys, and routing
//! mouse/keyboard/IME input into terminal nodes.

use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Entity, FocusHandle, Focusable, Hsla, InputHandler, KeyDownEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels, Point, ScrollDelta, ScrollEvent, Size, UTF16Selection, Window, canvas, div, fill, point, prelude::*, px, rgb,
    size,
};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use battleground_hcclient::{Addr, Client, TerminalInfo};
use battleground_state::{Access, Attention, CardRef, CardView, NodeRef, RegionKey, State};

use crate::camera::{Camera, CameraFlight};
use crate::terminal::{self, TerminalSession};
use crate::theme;
use crate::ui::chip::{Chip, Look};
use crate::ui::icon_button::IconButton;
use crate::ui::text::{TextSize, TextStyle as _};

pub use model::*;

mod appearance;
mod arrange;
mod ask;
mod attention;
mod cardedit;
mod cards;
mod choose;
mod deploys;
mod deploys_act;
mod desk;
mod fleet;
mod fleetviz;
#[cfg(test)]
mod harness;
mod hosts;
mod input_mouse;
mod links;
mod machines;
mod model;
mod nav;
mod nodemenu;
mod palette;
mod panels;
mod panics;
mod prefs;
mod projects;
#[cfg(feature = "screenshot")]
mod scenes;
mod sessions;
mod settings;
mod sidefold;
mod sidemenu;
mod sideorder;
mod sizes;
mod splits;
mod sync;
#[cfg(test)]
mod tests;
mod transfer;
mod wfilter;
mod widgets;
mod windows;
mod workspaces;
mod writes;

/// The three-dot resize grip in a bottom-right corner.
pub(super) fn grip(z: f32) -> gpui::Div {
    div().absolute().right_0().bottom_0().size(px(GRIP * z)).cursor(CursorStyle::ResizeUpLeftDownRight).child(
        canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let c = theme::c(theme::t().text_faint);
                let s = px((2. * z).max(1.));
                for k in 1..=3 {
                    let d = px(4. * k as f32 * z);
                    window.paint_quad(fill(Bounds::new(point(b.right() - d, b.bottom() - s * 2.), size(s, s)), c));
                    window.paint_quad(fill(Bounds::new(point(b.right() - s * 2., b.bottom() - d), size(s, s)), c));
                }
            },
        )
        .size_full(),
    )
}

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

    fn on_key_down(&mut self, ev: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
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

    // ----- rendering -----

    fn render_region(&self, k: usize, r: &Region) -> impl IntoElement {
        let selected = self.selected_regions.contains(&k);
        let z = self.camera.zoom;
        let p = self.camera.world_to_screen(r.pos);
        let editable = r.editable();
        // Another machine may have named it: drawn as text, nothing more.
        let label = match &r.access {
            Access::Write => r.label.clone(),
            Access::Dimmed(why) | Access::ReadOnly(why) => format!("{} · {}", r.label, sync::why_words(why, &r.key.machine)),
        };
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(r.size.width * z))
            .h(px(r.size.height * z))
            .rounded(px(10. * z))
            .bg(r.color.opacity(if editable { 0.035 } else { 0.02 }))
            .border_1()
            .border_color(if selected { theme::c(theme::t().accent) } else { r.color.opacity(if editable { 0.22 } else { 0.1 }) })
            .text_scaled(TextSize::Head, z)
            .text_color(r.color.opacity(if editable { 0.75 } else { 0.45 }))
            .child(
                // The label strip: drag it to move a workspace and what's in it.
                div()
                    .h(px(workspaces::LABEL_H * z))
                    .px(px(12. * z))
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .when(editable, |d| d.cursor(CursorStyle::OpenHand))
                    .child(label),
            )
            .when(editable, |d| {
                d.child(
                    div()
                        .absolute()
                        .right_0()
                        .bottom_0()
                        .size(px(workspaces::CORNER * z))
                        .rounded_br(px(10. * z))
                        .bg(workspaces::corner_color(r))
                        .cursor(CursorStyle::ResizeUpLeftDownRight)
                        .child(grip(z)),
                )
            })
    }

    fn render_node(&mut self, i: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let z = self.camera.zoom;
        // The keyboard is in the split with the keyboard, even when both show this node.
        let focused = !self.pane_inactive && self.focused_node == Some(self.nodes[i].id);
        let mut title = self.nodes[i].title.clone();
        let body = match self.nodes[i].kind {
            NodeKind::Card { ref body, todo } => {
                let lines = if todo { self.todo_rows(self.nodes[i].id, body, cx) } else { self.card_text(self.nodes[i].id, body, self.nodes[i].title == "Blocked", cx) };
                // Its own text size: the body scales, the header stays.
                let s = self.card_scale(self.nodes[i].id);
                div()
                    .flex_1()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .child(div().p(px(10. * z * s)).flex().flex_col().gap(px(4. * z * s)).text_size(px(cardedit::CARD_TEXT * z * s)).children(lines))
                    .child(grip(z))
                    .into_any_element()
            }
            NodeKind::Source { .. } => self.source_body(i, cx),
            NodeKind::Placeholder { ref text } => div().flex_1().w_full().p(px(10. * z)).text_color(rgb(theme::t().text_faint)).child(text.clone()).into_any_element(),
            NodeKind::Terminal { session } => {
                // Its own text size: drawn at camera zoom × its scale.
                let z = z * self.text_scale(i);
                let link = self.link_hover.as_ref().filter(|h| h.node == self.nodes[i].id).map(|h| h.link.clone());
                // Not the focused one: a drag on it moves it (`on_mouse_down`).
                let handle = self.focused_node != Some(self.nodes[i].id);
                let t = &mut self.terminals[session];
                if let Some(t) = t.title() {
                    title = t;
                }
                let frame = t.frame();
                let paint_acc = self.frame_stats.paint_acc.clone();
                let preedit = if focused { self.marked_text.clone() } else { None };
                // Text goes to the palette, not the terminal, while an overlay is open.
                let input = (focused
                    && self.palette.is_none()
                    && self.chooser.is_none()
                    && self.node_menu.is_none()
                    && self.card_edit.is_none()
                    && self.side_rename.is_none()
                    && !self.show_help)
                    .then(|| (cx.entity(), self.focus.clone()));
                let app_mouse = t.wants_mouse(&Modifiers::default());
                div()
                    .debug_selector(|| "terminal-body".into())
                    .flex_1()
                    .w_full()
                    .relative()
                    .cursor(if link.is_some() {
                        CursorStyle::PointingHand
                    } else if handle {
                        CursorStyle::OpenHand
                    } else if app_mouse {
                        CursorStyle::Arrow
                    } else {
                        CursorStyle::IBeam
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, cx| {
                                let t0 = std::time::Instant::now();
                                terminal::paint_frame(&frame, bounds, z, focused, preedit.as_deref(), window, cx);
                                if let Some(l) = &link {
                                    terminal::paint_link_underline(&frame, l, bounds, z, window);
                                }
                                if let Some((view, focus)) = input {
                                    // Register for text input (typing, IME, dead keys) while focused.
                                    let m = terminal::cell_metrics(z, window);
                                    let cursor_bounds = frame.cursor.map(|(cx_, cy)| {
                                        let o = bounds.origin + point(px(terminal::padding() * z) + m.cell_w * cx_ as f32, px(terminal::padding() * z) + m.line_h * cy as f32);
                                        Bounds::new(o, size(m.cell_w, m.line_h))
                                    });
                                    window.handle_input(&focus, TerminalInput { view, cursor_bounds, cell_w: m.cell_w }, cx);
                                }
                                paint_acc.set(paint_acc.get() + t0.elapsed().as_secs_f32() * 1000.);
                            },
                        )
                        .size_full(),
                    )
                    .child(grip(z))
                    .into_any_element()
            }
        };
        let controls = self.header_controls(i, cx);
        let n = &self.nodes[i];
        let name = self.term_name(n);
        if let Some(name) = &name {
            title = format!("{name} · {title}");
        }
        title = crate::remote::clean(&title);
        let role = self.role_of(n);
        let tags = self.tags_of(n);
        let unread = n.addr.as_ref().and_then(|a| self.unread.get(a)).copied().unwrap_or(0);
        // Flat chips (`ui::chip`): a state chip is its color's text on a faint
        // wash of it; the rest are plain text.
        let minimized = n.minimized;
        let p = self.camera.world_to_screen(n.pos);
        let attn = self.attention_of(n).filter(|_| !self.parked.contains(&n.id)).cloned();
        // A source's failed run: needs the user until looked at.
        let src_attn = self.source_attention(n);
        let attn_color = attn.as_ref().and_then(attention::state_color).or(src_attn.as_ref().map(|_| theme::c(theme::t().err)));
        let needs_user = attn.as_ref().is_some_and(|a| a.needs_user) || src_attn.is_some();
        let selected = self.selected.contains(&n.id);
        // Its machine is down or not answering: dimmed, and it takes no input.
        let down = n.addr.as_ref().and_then(|a| self.down_word(a));
        // Flat: a hairline edge, a step brighter when focused; needs-you
        // tints it (no glow); the status dot in the header carries the rest.
        let border = match attn_color {
            _ if selected => theme::c(theme::t().accent),
            Some(c) if needs_user => c.opacity(0.7),
            _ if focused => theme::c(theme::t().border_hi),
            _ => theme::c(theme::t().border),
        };
        // The header's status dot: the attention state's color; a card's or
        // a source node's own color; else faint.
        let dot = match attn_color {
            _ if down.is_some() => theme::c(theme::t().err),
            Some(c) => c,
            None if n.card.is_some() || matches!(n.kind, NodeKind::Source { .. }) => n.accent.hsla(),
            None => theme::c(theme::t().text_faint).opacity(0.6),
        };
        let attn_chip = attn
            .as_ref()
            .and_then(|a| Some((attention::state_label(a, |t| self.addr_name(t))?, attention::state_color(a)?, a.needs_user)))
            .or(src_attn.as_ref().map(|_| ("needs you".to_string(), theme::c(theme::t().err), true)));
        // An agent's `bgr need-user`: the user can dismiss it.
        let dismiss = attn.as_ref().is_some_and(|a| a.needs_user && a.kind.as_deref() == Some("user")).then(|| n.addr.clone()).flatten();
        let resume = n.addr.clone().filter(|a| self.offered.contains(a));
        let file_offer = n.addr.as_ref().and_then(|a| Some((a.clone(), self.file_offer(a)?, self.fetching.contains(a))));
        let lost = n.addr.as_ref().and_then(|a| self.lost_keys.get(a)).map(|l| l.0).filter(|&b| b > 0);
        let bg: Hsla = if n.card.is_some() {
            // Cards read as sticky notes: tinted by their color.
            theme::c(theme::t().surface).blend(n.accent.hsla().opacity(0.08))
        } else {
            theme::c(theme::t().surface)
        };
        let badge = match (&n.badge, down) {
            (Some(b), Some(w)) => Some(format!("{b} · {w}")),
            (b, _) => b.clone(),
        };
        let node_addr = n.addr.clone();
        div()
            .absolute()
            .left(px(p.x))
            .top(px(p.y))
            .w(px(n.shown_size().width * z))
            .h(px(n.shown_size().height * z))
            .rounded(px(6. * z))
            .bg(bg)
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .text_scaled(TextSize::Title, z)
            .text_color(rgb(theme::t().text))
            .flex()
            .flex_col()
            .child(
                div()
                    .group(NODE_HEADER)
                    .h(px(HEADER_H * z))
                    .flex_none()
                    .px(px(10. * z))
                    .flex()
                    .items_center()
                    .when(!minimized, |d| d.border_b_1().border_color(rgb(theme::t().border)))
                    .cursor(CursorStyle::OpenHand)
                    .overflow_hidden()
                    .gap(px(8. * z))
                    .child(div().flex_none().size(px((6. * z).max(3.))).rounded_full().bg(dot))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(if focused || needs_user { theme::c(theme::t().text) } else { theme::c(theme::t().text_dim) })
                            .child(title),
                    )
                    .when(unread > 0, |d| d.child(Chip::new(format!("✉ {unread}"), theme::c(theme::t().warn), Look::Wash).zoom(z).build()))
                    .children(attn_chip.map(|(t, c, solid)| Chip::new(t, c, if solid { Look::Wash } else { Look::Plain }).zoom(z).build()))
                    .children(dismiss.map(|a| {
                        Chip::new("dismiss", theme::c(theme::t().text_dim), Look::Plain)
                            .zoom(z)
                            .build()
                            .cursor_pointer()
                            .hover(|d| d.text_color(rgb(theme::t().text)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.dismiss_need_user(&a, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                    }))
                    .children(resume.map(|a| {
                        let b = a.clone();
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4. * z))
                            .child(Chip::new("⟲ resume", theme::c(theme::t().ok), Look::Wash).zoom(z).build().cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.resume(&a, true, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                            .child(IconButton::new("×").scale(z).build().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.resume(&b, false, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                    }))
                    .children(file_offer.map(|(a, offer, fetching)| {
                        // Files its program offers (`bgr offer`): a click saves them to Downloads.
                        let b = a.clone();
                        let words = if fetching { "fetching…".to_string() } else { transfer::offer_words(&offer) };
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4. * z))
                            .child(Chip::new(format!("↓ {words}"), theme::c(theme::t().ok), Look::Wash).zoom(z).build().cursor_pointer().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.fetch_offer(&a, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                            .child(IconButton::new("×").scale(z).build().on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                    v.clear_offer(&b, cx);
                                    v.status = "Offer dismissed".into();
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            ))
                    }))
                    .children(role.map(|r| Chip::new(r.clone(), hosts::role_color(&r), Look::Plain).zoom(z).build()))
                    .children(tags.into_iter().map(|t| Chip::new(format!("#{t}"), theme::c(theme::t().text_faint), Look::Plain).zoom(z).build()))
                    .children(badge.map(|b| Chip::new(b, if down.is_some() { theme::c(theme::t().err) } else { theme::c(theme::t().text_faint) }, Look::Plain).zoom(z).build()))
                    .children(controls),
            )
            // The warning strips lie over the top of the body, not above it:
            // taking height from a terminal's box would push its last rows (an
            // agent's prompt) out of sight, since its grid doesn't shrink.
            .when(!minimized, |d| {
                let lost = lost.map(|bytes| {
                    div()
                        .px(px(10. * z))
                        .py(px(2. * z))
                        .bg(theme::c(theme::t().surface).blend(theme::c(theme::t().warn).opacity(0.14)))
                        .text_color(rgb(theme::t().warn))
                        .text_scaled(TextSize::Small, z)
                        .cursor_pointer()
                        .child(format!("⚠ the last {bytes} typed bytes may not have arrived · check before going on · click to dismiss"))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |v, _: &MouseDownEvent, _, cx| {
                                if let Some(a) = &node_addr {
                                    v.lost_keys.remove(a);
                                }
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                });
                let down_strip = down.map(|w| {
                    div()
                        .px(px(10. * z))
                        .py(px(2. * z))
                        .bg(theme::c(theme::t().surface).blend(theme::c(theme::t().err).opacity(0.1)))
                        .text_color(rgb(theme::t().err))
                        .text_scaled(TextSize::Small, z)
                        .child(match w {
                            "not answering" => "Not answering: typing is off until it answers again".to_string(),
                            w => format!("{}: typing is off", capitalized(w)),
                        })
                });
                let strips = (lost.is_some() || down_strip.is_some()).then(|| div().absolute().top_0().left_0().right_0().flex().flex_col().children(lost).children(down_strip));
                d.child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .flex_col()
                        .relative()
                        .child(if down.is_some() { div().flex_1().w_full().flex().flex_col().opacity(0.4).child(body).into_any_element() } else { body })
                        .children(strips),
                )
            })
            .into_any_element()
    }
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// gpui text input handler for the focused terminal: receives typed text,
/// IME composition, and dead-key results from the platform.
struct TerminalInput {
    view: Entity<CanvasView>,
    cursor_bounds: Option<Bounds<Pixels>>,
    cell_w: Pixels,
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

fn paint_links(links: &[(Point<f32>, Point<f32>, Hsla)], cam: Camera, origin: Point<f32>, window: &mut Window) {
    let at = |p: Point<f32>| {
        let s = cam.world_to_screen(p);
        point(s.x + origin.x, s.y + origin.y)
    };
    for &(a, b, color) in links {
        let (sa, sb) = (at(a), at(b));
        let dx = ((sb.x - sa.x).abs() / 2.).max(40. * cam.zoom);
        let mut path = gpui::PathBuilder::stroke(px((2. * cam.zoom).max(1.)));
        path.move_to(point(px(sa.x), px(sa.y)));
        path.cubic_bezier_to(point(px(sb.x), px(sb.y)), point(px(sa.x + dx), px(sa.y)), point(px(sb.x - dx), px(sb.y)));
        if let Ok(path) = path.build() {
            window.paint_path(path, color.opacity(0.3));
        }
    }
}

/// Paint a dot grid that thins out as you zoom out.
fn paint_grid(bounds: Bounds<Pixels>, cam: Camera, window: &mut Window) {
    let mut step = 40.0;
    while step * cam.zoom < 18.0 {
        step *= 2.0;
    }
    let w: f32 = bounds.size.width.into();
    let h: f32 = bounds.size.height.into();
    let tl = cam.screen_to_world(point(0., 0.));
    let start_x = (tl.x / step).floor() * step;
    let start_y = (tl.y / step).floor() * step;
    let dot = (1.5 * cam.zoom.sqrt()).max(1.0);
    let color = theme::c(theme::t().grid);
    let o = bounds.origin;
    let mut y = start_y;
    while (y - cam.pos.y) * cam.zoom < h {
        let mut x = start_x;
        while (x - cam.pos.x) * cam.zoom < w {
            let s = cam.world_to_screen(point(x, y));
            window.paint_quad(fill(Bounds::new(point(o.x + px(s.x), o.y + px(s.y)), size(px(dot), px(dot))), color));
            x += step;
        }
        y += step;
    }
}

impl Render for CanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render_start = std::time::Instant::now();
        if let Some(last) = self.frame_stats.last {
            self.frame_stats.intervals_ms.push(last.elapsed().as_secs_f32() * 1000.);
            let painted = self.frame_stats.paint_acc.replace(0.);
            self.frame_stats.paint_ms.push(painted);
        }
        self.frame_stats.last = Some(render_start);
        if self.canvas_dirty {
            self.sync_from_state(cx);
        }
        self.fit_cards();
        self.follow_pins();
        self.refresh_fleet_viz();
        self.parked = self.parked_nodes();
        let vp = window.viewport_size();
        let (vw, vh): (f32, f32) = (vp.width.into(), vp.height.into());
        self.window_px = (vw, vh);
        let (mine, other) = self.split_rects((vw, vh));
        // The other split first, so what drawing leaves behind (agents'
        // sizes at its zoom, the HUD's place) is this one's, for the
        // events that follow.
        let other = other.map(|r| {
            self.swap_pane();
            self.pane_inactive = true;
            let e = self.render_pane(r, window, cx);
            self.pane_inactive = false;
            self.swap_pane();
            e
        });
        let mine = self.render_pane(mine, window, cx);
        self.frame_stats.render_ms.push(render_start.elapsed().as_secs_f32() * 1000.);
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(theme::t().bg))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .capture_any_mouse_down(cx.listener(Self::on_mouse_down_capture))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| this.hover_link(this.pointer, &ev.modifiers, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_drop(cx.listener(Self::on_file_drop))
            .on_pinch(cx.listener(Self::on_pinch))
            .children(other)
            .child(mine)
            .children(self.render_divider(cx))
    }
}

impl CanvasView {
    /// One split's canvas and panels, in its rectangle of the window (the
    /// whole window when it isn't split). Overlays (menus, the palette,
    /// settings, toasts) go in the split with the keyboard.
    fn render_pane(&mut self, rect: splits::Rect, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let active = !self.pane_inactive;
        self.pane_origin = rect.origin;
        let (vw, vh) = rect.size;
        self.last_viewport = (vw, vh);
        if let Some(flight) = &self.flight {
            let (cam, done) = flight.sample();
            self.camera = cam;
            if done {
                self.flight = None;
            } else {
                window.request_animation_frame();
            }
        }
        if self.step_glides() {
            window.request_animation_frame();
        }
        self.save_camera_soon(cx);
        self.size_fleet_nodes();
        if self.maximized_viewport_changed() {
            self.fit_maximized();
        }
        let maximized = self.maximized.as_ref().map(|m| m.node);
        let cam = self.camera;
        let origin = self.pane_origin;
        let mut node_elements = Vec::with_capacity(self.nodes.len());
        let links = if maximized.is_some() { Vec::new() } else { self.parent_links() };
        let waiting = self.attention_queue().len();
        let minimap = self.render_minimap(cx);
        // Pinned cards draw above everything, so they stay visible on their node.
        let order: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.nodes[i].pin.is_none()).chain((0..self.nodes.len()).filter(|&i| self.nodes[i].pin.is_some())).collect();
        for i in order {
            // Cull nodes that are entirely off screen.
            let n = &self.nodes[i];
            if maximized.is_some_and(|m| m != n.id) || !self.shown(n) {
                continue;
            }
            if !hosts::on_screen(&cam, n.pos, n.shown_size(), (vw, vh)) {
                continue;
            }
            if self.is_fleet_agent(n) {
                node_elements.push(self.render_agent_node(i, cx));
                continue;
            }
            node_elements.push(self.render_node(i, cx));
        }
        // Every source widget on this canvas: its frame, header and grip.
        let mut fleet_regions = if maximized.is_some() { Vec::new() } else { self.render_fleet_regions() };
        if maximized.is_none() {
            fleet_regions.extend(self.render_release_links());
        }
        let hud = self.render_hud(cx);
        let toasts = if active { self.render_toasts(cx) } else { None };
        let status = if active {
            format!(
                "{}    [cam ({:.0}, {:.0}) zoom {:.2}]{}",
                self.status,
                cam.pos.x,
                cam.pos.y,
                cam.zoom,
                match (&self.target_machine, &self.locked_machine) {
                    (Some(m), _) => format!(" · new terminals → {}", self.machine_label(m)),
                    (None, Some(m)) => format!(" · new terminals → {} (locked)", self.machine_label(m)),
                    (None, None) => String::new(),
                }
            )
        } else {
            self.inactive_status()
        };
        // Its own id, so the two splits' rows and scroll areas keep their
        // state apart.
        div()
            .id(if self.second_active() { "split-2" } else { "split-1" })
            .absolute()
            .left(px(rect.origin.x))
            .top(px(rect.origin.y))
            .w(px(vw))
            .h(px(vh))
            .overflow_hidden()
            .bg(rgb(theme::t().bg))
            .child(canvas(|_, _, _| {}, move |bounds, _, window, _| paint_grid(bounds, cam, window)).absolute().size_full())
            .children(self.regions.iter().enumerate().filter(|_| maximized.is_none()).map(|(k, r)| self.render_region(k, r)))
            .children(fleet_regions)
            .child(canvas(|_, _, _| {}, move |_, _, window, _| paint_links(&links, cam, origin, window)).absolute().size_full())
            .children(node_elements)
            .children(if maximized.is_some() { Vec::new() } else { self.render_envelopes(window) })
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(STATUS_H))
                    .flex()
                    .items_center()
                    .px_3()
                    .bg(rgb(theme::t().panel))
                    .border_t_1()
                    .border_color(rgb(theme::t().border))
                    .text_xs()
                    .text_color(rgb(theme::t().text_faint))
                    .when(!active, |d| d.opacity(0.7))
                    .when(waiting > 0, |d| {
                        d.child(div().flex_none().mr(px(24.)).text_color(rgb(theme::t().err)).child(format!("● {waiting} need{} you (⌘J)", if waiting == 1 { "s" } else { "" })))
                    })
                    .child(div().overflow_hidden().whitespace_nowrap().child(status)),
            )
            .children(match &self.drag {
                Some(Drag::Lasso { points }) if active => Some(self.render_lasso(points)),
                Some(Drag::Wand { trail }) if active => Some(self.render_wand(trail)),
                _ => None,
            })
            .children(if active && self.drag.is_none() && maximized.is_none() { self.render_selection_bar(cx) } else { None })
            .children(hud)
            .children(self.render_board(cx))
            .children(self.render_sidebar(cx))
            .children(minimap)
            .children(toasts)
            .children(if active { self.render_note(cx) } else { None })
            .when(active && self.show_help, |d| d.child(self.render_help()))
            .children(if active { self.render_node_menu(cx) } else { None })
            .children(if active { self.render_side_menu(cx) } else { None })
            .children(if active { self.render_palette(cx) } else { None })
            .children(if active { self.render_chooser(cx) } else { None })
            .children(if active { self.render_settings(cx) } else { None })
            .into_any_element()
    }
}

impl CanvasView {
    /// Envelopes flying from sender to recipient along a gentle arc.
    fn render_envelopes(&mut self, window: &mut Window) -> Vec<gpui::AnyElement> {
        self.envelopes.retain(|e| e.start.elapsed() < ENVELOPE_FLIGHT);
        if self.envelopes.is_empty() {
            return Vec::new();
        }
        window.request_animation_frame();
        let z = self.camera.zoom;
        let out_port = |n: &Node| point(n.pos.x + n.size.width, n.pos.y + HEADER_H / 2.);
        let in_port = |n: &Node| point(n.pos.x, n.pos.y + HEADER_H / 2.);
        let mut out = Vec::new();
        for e in &self.envelopes {
            let Some(to) = self.node_index(e.to).filter(|&i| self.shown(&self.nodes[i])).map(|i| in_port(&self.nodes[i])) else { continue };
            let from = e.from.and_then(|f| self.node_index(f)).map(|i| out_port(&self.nodes[i])).unwrap_or(point(to.x - 400., to.y + 300.));
            let t = (e.start.elapsed().as_secs_f32() / ENVELOPE_FLIGHT.as_secs_f32()).min(1.);
            let t = t * t * (3. - 2. * t);
            // Same curve as the parent → child links, so mail rides along them.
            let dx = ((to.x - from.x).abs() / 2.).max(40.);
            let (c1, c2) = (point(from.x + dx, from.y), point(to.x - dx, to.y));
            let u = 1. - t;
            let bez = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3. * u * u * t * b + 3. * u * t * t * c + t * t * t * d;
            let w = point(bez(from.x, c1.x, c2.x, to.x), bez(from.y, c1.y, c2.y, to.y));
            let s = self.camera.world_to_screen(w);
            let size = (22. * z).max(12.);
            out.push(
                div()
                    .absolute()
                    .left(px(s.x - size / 2.))
                    .top(px(s.y - size / 2.))
                    .size(px(size))
                    .rounded(px(size / 4.))
                    .bg(rgb(theme::t().warn))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(size * 0.7))
                    .text_color(rgb(theme::t().on_color))
                    .child("✉")
                    .into_any_element(),
            );
        }
        out
    }
}

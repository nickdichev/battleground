//! Keys and what they do to a terminal: the ⌘ hotkeys, and the actions on one terminal they
//! and the menus share (seen, dismiss, resume, close).

use battleground_hcclient::{self as hc, Addr, Machine};
use battleground_state::Shown;
use gpui::{Context, Keystroke, point};

use super::hosts::BLOCKED_STAND_IN;
use super::{CanvasView, writes};
use crate::remote;

impl CanvasView {
    /// The user saw this node: a counted `done` becomes idle.
    pub(super) fn mark_seen(&mut self, node_id: usize, cx: &mut Context<Self>) {
        self.source_seen(node_id);
        let Some(a) = self.node_index(node_id).and_then(|i| self.nodes[i].addr.clone()) else { return };
        let counted = self.attn.get(&a).is_some_and(|x| x.needs_user && x.state == Shown::Done);
        if !counted {
            return;
        }
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::Seen(a));
            return;
        };
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "what you have seen", &lanes, async move { s.mark_seen(&a).await }, |_, _, _| {});
    }

    /// Dismiss an agent's `bgr need-user`.
    pub(super) fn dismiss_need_user(&mut self, a: &Addr, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        let a = a.clone();
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "a dismissed request", &lanes, async move { s.declare(&a, None).await }, |v, r, _| {
            v.status = match r {
                Ok(()) => "Dismissed".into(),
                Err(e) => format!("dismiss: {}", remote::clean(&e.to_string())),
            }
        });
    }

    /// A click on a resume button: type the saved command (`go`), or dismiss it.
    pub(super) fn resume(&mut self, a: &Addr, go: bool, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else {
            #[cfg(test)]
            self.unsent.push(writes::Unsent::Resume { addr: a.clone(), go });
            return;
        };
        let a = a.clone();
        self.status = if go { format!("Resuming in {a}…") } else { "Resume dismissed".into() };
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(cx, "a resume", &lanes, async move { s.resume(&a, go).await }, |v, r, _| {
            if let Err(e) = r {
                v.status = format!("resume: {}", remote::clean(&e.to_string()));
            }
        });
    }

    /// "Resume all" on one machine.
    pub(super) fn resume_all(&mut self, m: Machine, cx: &mut Context<Self>) {
        let Some(s) = self.state.clone() else { return };
        self.status = format!("Resuming every offered terminal on {}…", self.machine_label(&m));
        self.run_write(cx, "a resume", &[], async move { s.resume_all(&m).await }, |v, r, _| {
            v.status = match r {
                Ok(done) => {
                    let failed = done.iter().filter(|(_, r)| r.is_err()).count();
                    format!("Resumed {} terminal(s){}", done.len() - failed, if failed > 0 { format!(", {failed} failed") } else { String::new() })
                }
                Err(e) => format!("resume all: {}", remote::clean(&e.to_string())),
            }
        });
    }

    /// ⌘T: new terminal on the focused node's machine (or this one).
    /// ⌘W: close the focused node as its × does: a running program asks
    /// first (its menu opens with Close armed; ⌘W again closes), a plain
    /// shell or an exited terminal goes at once, a card is archived.
    /// ⌘B: drop a red "blocked" card on the focused terminal.
    /// ⌘J: jump to the next node that needs you.
    /// ⌘M / ⌘↩ / ⌘⇧M: minimize, maximize, minimize the focused node's workers.
    /// ⌘= / ⌘− / ⌘0: the focused terminal's or card's text size.
    /// ⌘D / ⌘⇧D / ⌘⇧W / ⌘[ ⌘]: split side by side, stacked, close a split,
    /// move between them.
    /// ⌘/: keybindings.
    pub(super) fn handle_node_key(&mut self, ks: &Keystroke, held: bool, cx: &mut Context<Self>) -> bool {
        let m = &ks.modifiers;
        if !m.platform || m.control || m.alt {
            return false;
        }
        let fid = self.focused_node;
        match (ks.key.as_str(), m.shift) {
            ("/", false) => self.show_help = !self.show_help,
            ("k", false) => self.toggle_palette(),
            ("\\", false) => {
                self.show_sidebar = !self.show_sidebar;
                self.save_prefs(cx);
            }
            ("l", false) => {
                self.layout_keys = true;
                self.status = "Layout: V column · H row · G grid · 1–9 columns · S same size · = − larger, smaller · F fit to view · O reflow · Esc cancel".into();
            }
            ("m", false) => {
                if let Some(id) = fid {
                    self.toggle_minimize(id);
                }
            }
            ("m", true) => {
                if let Some(id) = fid {
                    self.toggle_minimize_workers(id);
                }
            }
            ("enter", false) => {
                if let Some(id) = fid {
                    self.toggle_maximize(id);
                }
            }
            (d, false) if d.len() == 1 && ("1"..="9").contains(&d) => {
                let k = d.parse::<usize>().unwrap_or(1) - 1;
                self.switch_to_row(k, cx);
            }
            ("f", true) => {
                let on = !self.hud_here();
                self.set_hud_here(on, cx);
            }
            ("d", false) => self.open_split(super::splits::Dir::Row, cx),
            ("d", true) => self.open_split(super::splits::Dir::Column, cx),
            ("w", true) => self.close_split(cx),
            ("[", false) => self.focus_split(false, cx),
            ("]", false) => self.focus_split(true, cx),
            (",", false) => self.toggle_settings(),
            ("=" | "+", _) | ("-", false) | ("0", false) => {
                let step = match ks.key.as_str() {
                    "-" => super::windows::TextStep::Smaller,
                    "0" => super::windows::TextStep::Reset,
                    _ => super::windows::TextStep::Bigger,
                };
                match fid.filter(|&id| self.node_index(id).is_some_and(|i| self.session_of(i).is_some() || self.nodes[i].card.is_some())) {
                    Some(id) => self.step_text_size(id, step),
                    None => self.status = "Focus a terminal or card to change its text size".into(),
                }
            }
            // Asking keeps a maximized node as it is: only closing it leaves
            // the full-window view (`close_node`). A run needs no core.
            ("w", false) if self.hc.is_some() || fid.and_then(|id| self.node_index(id)).is_some_and(|i| self.source_node_of(&self.nodes[i]).is_some_and(|a| a.kind() == "run")) => {
                self.close_key(held, cx);
            }
            (_, true) => return false,
            _ if self.hc.is_none() => return false,
            _ => return self.handle_host_key(ks, cx),
        }
        cx.notify();
        true
    }

    /// ⌘T, ⌘J, ⌘B: keys that need herdr-core.
    fn handle_host_key(&mut self, ks: &Keystroke, cx: &mut Context<Self>) -> bool {
        if self.maximized.is_some() {
            // Leave the full-window view before acting on the canvas.
            self.restore_maximized();
        }
        let focused = self.focused_node.and_then(|id| self.node_index(id));
        match ks.key.as_str() {
            "t" => {
                let (w, h) = self.last_viewport;
                let c = self.camera.screen_to_world(point(w / 2., h / 2.));
                let m = self.current_machine();
                self.create_session(m, Some(point(c.x - 300., c.y - 200.)), cx);
            }
            "j" => self.jump_to_next_attention(cx),
            "b" => {
                let pin = focused.is_some_and(|ni| self.nodes[ni].addr.is_some());
                // Typed into at once: the reason.
                self.add_card_then("red", BLOCKED_STAND_IN.into(), pin, Some(super::cardedit::Editing::Body), cx);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// End a terminal's program and remove it from hc.
    pub(super) fn close_terminal(&mut self, a: Addr, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else {
            #[cfg(test)]
            self.unsent.push(super::writes::Unsent::Close(a));
            return;
        };
        let a2 = a.clone();
        let lanes = [writes::terminal_lane(&a)];
        self.run_write(
            cx,
            format!("closing {a}"),
            &lanes,
            async move {
                match c.kill(&a2).await {
                    Ok(_) | Err(hc::Error::NotFound { .. }) => {}
                    Err(e) => return Err(e),
                }
                match c.remove(&a2).await {
                    Ok(()) | Err(hc::Error::NotFound { .. }) => Ok(()),
                    Err(e) => Err(e),
                }
            },
            move |v, r, _| match r {
                Ok(()) => {
                    v.killed.insert(a.clone());
                    if let Some(id) = v.terminal_node(&a) {
                        v.remove_node(id);
                    }
                }
                Err(e) => v.status = format!("close {a}: {}", remote::clean(&e.to_string())),
            },
        );
    }

    /// Every terminal whose program has ended: closed like ⌘W.
    pub(super) fn remove_exited(&mut self, cx: &mut Context<Self>) {
        let ended: Vec<Addr> = self.nodes.iter().filter_map(|n| n.addr.clone()).filter(|a| self.records.get(a).is_some_and(|t| !t.is_live())).collect();
        self.status = match ended.len() {
            0 => "No exited terminals".into(),
            n => format!("Removing {n} exited terminal(s)…"),
        };
        for a in ended {
            self.close_terminal(a, cx);
        }
    }
}

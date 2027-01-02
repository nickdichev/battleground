//! Attaching terminals and their output: the attach, the first paint, each batch of output
//! and whether it needs a frame, and the grid a terminal is asked for.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use battleground_hcclient::{self as hc, Addr, Output};
use gpui::{ClipboardItem, Context};

use super::hosts::{DEFAULT_GRID, TermLink, on_screen};
use super::{CanvasView, NodeKind};
use crate::remote::{self, HcPty};
use crate::terminal::{CopyRequest, TerminalSession};

impl CanvasView {
    // ----- attached terminals -----

    /// Attach a terminal (its first paint is the screen as it is).
    pub(super) fn attach(&mut self, addr: Addr, cx: &mut Context<Self>) {
        let Some(c) = self.hc.clone() else { return };
        if !self.attaching.insert(addr.clone()) {
            return;
        }
        let (cols, rows) = self.wanted_grid(&addr);
        let a = addr.clone();
        self.run(cx, async move { c.attach(&a, cols, rows).await }, move |v, r, cx| v.attached(addr, (cols, rows), r, cx));
    }

    fn attached(&mut self, addr: Addr, (cols, rows): (u16, u16), r: Result<hc::Terminal, hc::Error>, cx: &mut Context<Self>) {
        self.attaching.remove(&addr);
        let term = match r {
            Ok(t) => Arc::new(t),
            Err(e) => {
                self.attach_failed.insert(addr.clone(), Instant::now());
                // A retry seconds later doesn't take the focus.
                if self.focus_new.as_ref().is_some_and(|f| f.0 == addr) {
                    self.focus_new = None;
                }
                if !matches!(e, hc::Error::NotFound { .. }) && !e.is_unreachable() {
                    self.status = format!("attach {addr}: {}", remote::clean(&e.to_string()));
                }
                self.canvas_dirty = true;
                // Tried again after the pause, even if nothing else happens.
                self.later(cx, Duration::from_secs(5) + Duration::from_millis(100), |v, _| v.canvas_dirty = true);
                return;
            }
        };
        // It is attached: an earlier failure's line is stale.
        if self.status.starts_with(&format!("attach {addr}:")) {
            self.status.clear();
        }
        let Some(ni) = self.terminal_node(&addr).and_then(|id| self.node_index(id)) else { return };
        if self.killed.contains(&addr) {
            return;
        }
        let pty = Rc::new(HcPty::new(term.clone()));
        let (cw, ch) = self.cell_of(ni);
        let session = match TerminalSession::new(pty.clone(), cols, rows, cw, ch, false) {
            Ok(s) => s,
            Err(e) => {
                self.status = format!("terminal: {e:#}");
                return;
            }
        };
        self.show_session(&addr, ni, session, (cols, rows));
        self.link_gen += 1;
        let epoch = self.link_gen;
        let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
        self.links.insert(addr.clone(), TermLink { pty, epoch, _stop: stop_tx });
        self.try_focus_new();
        self.down_terms.remove(&addr);
        // Output on the main thread, batching what has queued up so a
        // burst becomes one redraw.
        cx.spawn(async move |this, cx| {
            loop {
                let first = futures_lite::future::or(async { term.recv().await }, async {
                    let _ = stop_rx.recv().await;
                    None
                })
                .await;
                let Some(first) = first else { break };
                let mut batch = vec![first];
                while batch.len() < 256
                    && let Some(o) = term.try_recv()
                {
                    batch.push(o);
                }
                let ended = batch.iter().any(|o| matches!(o, Output::Ended(_)));
                if this.update(cx, |v, cx| v.on_output(&addr, epoch, batch, cx)).is_err() || ended {
                    break;
                }
            }
        })
        .detach();
    }

    /// A terminal's session is ready: it becomes node `ni`'s body, the node
    /// takes its grid's size, and it takes the focus if nothing has it.
    /// The headless tests attach their offline terminals through it too.
    pub(super) fn show_session(&mut self, addr: &Addr, ni: usize, session: TerminalSession, (cols, rows): (u16, u16)) {
        // Keyed by the node's id: this replaces (and frees) any session it had.
        let id = self.nodes[ni].id;
        self.terminals.insert(id, session);
        self.nodes[ni].kind = NodeKind::Terminal { session: id };
        if self.maximized.as_ref().is_none_or(|m| m.node != self.nodes[ni].id) {
            self.nodes[ni].size = self.grid_node_size(ni, cols, rows);
        }
        // Nothing has the focus: this terminal takes it, if it can be seen
        // where the keys are typed (not one shown only in the other split).
        let seen = IdleFocusSeen {
            focus_empty: self.focused_node.is_none(),
            pending_here: self.focus_new.as_ref().is_some_and(|f| &f.0 == addr),
            placed: !self.pending_pos.contains_key(addr) && !self.pending_project.contains_key(addr),
            can_take_keys: self.can_take_keys(ni),
        };
        if takes_idle_focus(&seen) {
            let id = self.nodes[ni].id;
            self.set_focused_node(Some(id));
        }
    }

    fn on_output(&mut self, addr: &Addr, epoch: u64, batch: Vec<Output>, cx: &mut Context<Self>) {
        let Some(link) = self.links.get(addr).filter(|l| l.epoch == epoch) else { return };
        let pty = link.pty.clone();
        let Some(ni) = self.terminal_node(addr).and_then(|id| self.node_index(id)) else { return };
        let NodeKind::Terminal { session: s } = self.nodes[ni].kind else { return };
        // Plain output for a body nobody sees asks for no frame.
        let mut quiet = batch.iter().all(|o| matches!(o, Output::Data(_)));
        let title_before = quiet.then(|| self.terminals[s].title());
        let mut data: Vec<u8> = Vec::new();
        for o in batch {
            if let Output::Data(b) = o {
                data.extend_from_slice(&b);
                continue;
            }
            if !data.is_empty() {
                self.terminals[s].feed(&std::mem::take(&mut data));
            }
            match o {
                Output::Data(_) => {}
                // Attached again after a reconnect: a fresh first paint follows.
                Output::Restored => {
                    let (cols, rows) = self.terminals[s].grid_size();
                    let (cw, ch) = self.cell_of(ni);
                    if let Ok(mut t) = TerminalSession::new(pty.clone(), cols, rows, cw, ch, false) {
                        // Still the focused one: its program may go on copying.
                        t.set_focus(self.focused_terminal() == Some(s));
                        self.terminals[s] = t;
                    }
                }
                Output::LinkLost { maybe_lost } => {
                    self.down_terms.insert(addr.clone());
                    if maybe_lost > 0 {
                        let had = self.lost_keys.get(addr).map_or(0, |l| l.0);
                        self.lost_keys.insert(addr.clone(), (had.max(maybe_lost), None));
                        self.status = format!("{}: line lost; the last {maybe_lost} typed bytes may not have arrived", self.machine_label(&addr.machine));
                    }
                }
                Output::LinkBack => {
                    self.down_terms.remove(addr);
                    if let Some(l) = self.lost_keys.get_mut(addr) {
                        l.1 = Some(Instant::now());
                    }
                }
                // Another viewer resized it: follow, without resizing it back.
                Output::Resize { cols, rows } => {
                    let t = &mut self.terminals[s];
                    pty.quietly(|| t.resize(cols, rows));
                    let (c, r) = self.terminals[s].grid_size();
                    if self.maximized.as_ref().is_none_or(|m| m.node != self.nodes[ni].id) {
                        self.nodes[ni].size = self.grid_node_size(ni, c, r);
                    }
                }
                Output::Ended(x) => {
                    self.terminals[s].feed(&[]);
                    self.links.remove(addr);
                    if let Some(t) = self.records.get_mut(addr) {
                        t.state = "finished".into();
                        // A late or missed `Finished`: keep what it said, fill the gaps.
                        (t.exit_code, t.signal, t.reason, t.finished_ms) =
                            (t.exit_code.or(x.exit_code), t.signal.or(x.signal), t.reason.take().or(x.reason), t.finished_ms.or(x.finished_ms));
                    }
                }
            }
        }
        if !data.is_empty() {
            self.terminals[s].feed(&data);
        }
        match self.terminals[s].take_copy() {
            Some(CopyRequest::Text(text)) => {
                quiet = false;
                self.status = format!("Copied {} chars from {addr}", text.chars().count());
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Some(CopyRequest::Refused) => {
                quiet = false;
                self.status = format!("{addr} tried to copy: only the focused terminal can");
            }
            None => {}
        }
        // A minimized node still shows its title: a new one needs a frame.
        if quiet && title_before.is_some_and(|t| t != self.terminals[s].title()) {
            quiet = false;
        }
        if !quiet || self.body_seen_anywhere(ni) {
            cx.notify();
        }
    }

    /// Node `ni`'s terminal body is drawn in a split: the view's own or the other one.
    pub(super) fn body_seen_anywhere(&mut self, ni: usize) -> bool {
        let mut seen = vec![self.body_seen(ni)];
        if self.split.is_some() {
            let other = !self.second_active();
            seen.extend(self.on_pane(other, |v| v.body_seen(ni)));
        }
        output_needs_frame(&seen)
    }

    /// What the view's own split shows of node `ni`.
    fn body_seen(&self, ni: usize) -> BodySeen {
        let n = &self.nodes[ni];
        BodySeen {
            shown: self.shown(n),
            minimized: n.minimized,
            behind_maximized: self.maximized.as_ref().is_some_and(|m| m.node != n.id),
            board: self.board.open.is_some(),
            on_screen: on_screen(&self.camera, n.pos, n.shown_size(), self.last_viewport),
        }
    }

    /// After typing into the focused terminal: say why keys weren't sent,
    /// or clear a lost-keys note once typing goes through again.
    pub(super) fn after_input(&mut self) {
        let Some(a) = self.focused_node.and_then(|id| self.node_index(id)).and_then(|i| self.nodes[i].addr.clone()) else { return };
        let Some(l) = self.links.get(&a) else {
            match self.records.get(&a) {
                Some(t) if !t.is_live() => self.status = "The program has ended (⌘W removes it)".into(),
                _ => {
                    self.status = format!("{} isn't attached yet (reconnecting): keys not sent", self.addr_name(&a));
                    self.refused_shown = true;
                }
            }
            return;
        };
        if let Some(e) = l.pty.take_refused() {
            self.status = remote::refused_line(&e);
            self.refused_shown = true;
        } else if l.pty.take_sent() > 0 && self.down_word(&a).is_none() {
            if self.refused_shown {
                self.refused_shown = false;
                self.status = format!("{} is back: typing goes through again", self.machine_label(&a.machine));
            }
            // The note stays a moment after the line is back, so it is seen;
            // typing after that means the user has moved on.
            if self.lost_keys.get(&a).is_some_and(|l| l.1.is_some_and(|t| t.elapsed() > Duration::from_secs(5))) {
                self.lost_keys.remove(&a);
            }
        }
    }

    /// The grid to attach a terminal at: as it was laid out, else as hc
    /// runs it (unless that is hc's unwatched default), else the default.
    pub(super) fn wanted_grid(&self, a: &Addr) -> (u16, u16) {
        let node = self.terminal_node(a).and_then(|id| self.node_index(id)).map(|i| &self.nodes[i]);
        if let Some(n) = node
            && let NodeKind::Terminal { session } = n.kind
        {
            return self.terminals[session].grid_size();
        }
        if let Some(g) = node.and_then(|n| n.saved.grid) {
            return g;
        }
        match self.records.get(a).map(|t| (t.cols, t.rows)) {
            Some((c, r)) if c >= 10 && r >= 3 && (c, r) != (200, 120) => (c, r),
            _ => DEFAULT_GRID,
        }
    }

    /// Attached: in `links`, or (the headless tests) attached offline.
    pub(super) fn is_attached(&self, a: &Addr) -> bool {
        #[cfg(test)]
        if self.offline.contains(a) {
            return true;
        }
        self.links.contains_key(a)
    }
}

/// What one split shows of a node, for deciding whether its output needs a frame.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct BodySeen {
    /// On the canvas that split shows.
    pub shown: bool,
    pub minimized: bool,
    pub behind_maximized: bool,
    /// A machine canvas covers that split.
    pub board: bool,
    /// Inside that split's viewport (`on_screen`).
    pub on_screen: bool,
}

/// The node's terminal body is drawn in that split.
pub(super) fn body_drawn(s: &BodySeen) -> bool {
    s.shown && !s.minimized && !s.behind_maximized && !s.board && s.on_screen
}

/// Output that changes only a terminal's own screen needs a frame when its
/// body is drawn in at least one split. A body that comes back into view
/// (scrolled, un-minimized, project or split changed) is drawn from the
/// terminal's current state: its `dirty` flag stays set until it is drawn,
/// and whatever brought it back asks for that frame.
pub(super) fn output_needs_frame(splits: &[BodySeen]) -> bool {
    splits.iter().any(body_drawn)
}

/// What an attached terminal sees when it might take an empty focus.
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct IdleFocusSeen {
    /// Nothing has the focus.
    pub focus_empty: bool,
    /// It is the terminal made here last, whose focus `try_focus_new` decides.
    pub pending_here: bool,
    /// Its place and project are applied (`shown` means something).
    pub placed: bool,
    pub can_take_keys: bool,
}

/// An attached terminal takes an empty focus only if it can take the keys there.
pub(super) fn takes_idle_focus(s: &IdleFocusSeen) -> bool {
    s.focus_empty && !s.pending_here && s.placed && s.can_take_keys
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Output asks for a frame only when the terminal's body is drawn in a
    /// split: not off screen, minimized, behind a maximized node, under a
    /// machine canvas or on another project, in both splits.
    #[test]
    fn output_asks_for_a_frame_only_for_a_body_drawn_somewhere() {
        let drawn = BodySeen { shown: true, on_screen: true, ..Default::default() };
        assert!(output_needs_frame(&[drawn]));
        for hidden in [
            BodySeen { shown: false, ..drawn },
            BodySeen { on_screen: false, ..drawn },
            BodySeen { minimized: true, ..drawn },
            BodySeen { behind_maximized: true, ..drawn },
            BodySeen { board: true, ..drawn },
        ] {
            assert!(!output_needs_frame(&[hidden]), "{hidden:?}");
            assert!(!output_needs_frame(&[hidden, hidden]), "{hidden:?} in both splits");
            // Seen in the other split: it still draws.
            assert!(output_needs_frame(&[hidden, drawn]), "{hidden:?}, drawn in the other");
            assert!(output_needs_frame(&[drawn, hidden]), "drawn, {hidden:?} in the other");
        }
        assert!(!output_needs_frame(&[]));
    }

    /// ⌘T in split A, then ⌘] to an empty split B before the attach: the new
    /// terminal (shown only in A) doesn't take B's empty focus.
    #[test]
    fn an_attach_takes_an_empty_focus_only_where_it_can_be_seen() {
        let ok = IdleFocusSeen { focus_empty: true, pending_here: false, placed: true, can_take_keys: true };
        assert!(takes_idle_focus(&ok));
        for s in [
            // Shown only in the split without the keyboard (or minimized, …).
            IdleFocusSeen { can_take_keys: false, ..ok },
            // Its project isn't applied yet.
            IdleFocusSeen { placed: false, ..ok },
            // Something has the focus.
            IdleFocusSeen { focus_empty: false, ..ok },
            // `try_focus_new` decides for the terminal made here last.
            IdleFocusSeen { pending_here: true, ..ok },
        ] {
            assert!(!takes_idle_focus(&s), "{s:?}");
        }
    }
}

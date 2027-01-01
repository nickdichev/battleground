//! "Which nodes need me": the attention queue, its hotkey, and how nodes show it.
//!
//! Only what *needs the user* counts (`Attention::needs_user`): an agent
//! blocked on a prompt or a question, an agent's `bgr need-user`, and a
//! `done` nobody else will pick up. A worker's `done` that its orchestrator
//! has ("done · orch has it") and an agent waiting on its workers or a
//! declared wait are shown, but not counted. Queue order: blocked first
//! (oldest first), then done (oldest first). Nodes the user parked (a red
//! card pinned on them) are skipped.

use battleground_hcclient::Addr;
use battleground_state::{Attention, Shown, WaitingOn};
use gpui::{Context, Hsla, rgb};

use super::{CanvasView, NodeKind};
use crate::camera::CameraFlight;
use crate::theme;

pub struct Entry {
    pub node: usize,
    pub needs_user: bool,
    pub blocked: bool,
    pub since_ms: u64,
    pub user_blocked: bool,
}

/// Node ids in the order the user should visit them.
pub fn queue(mut entries: Vec<Entry>) -> Vec<usize> {
    entries.retain(|e| e.needs_user && !e.user_blocked);
    entries.sort_by_key(|e| (!e.blocked, e.since_ms));
    entries.into_iter().map(|e| e.node).collect()
}

/// The entry after `current` (wrapping), or the first.
pub fn next_after(queue: &[usize], current: Option<usize>) -> Option<usize> {
    let i = current.and_then(|c| queue.iter().position(|&n| n == c));
    match i {
        Some(i) => queue.get((i + 1) % queue.len()).copied(),
        None => queue.first().copied(),
    }
}

pub fn state_color(a: &Attention) -> Option<Hsla> {
    Some(
        rgb(match a.state {
            Shown::Blocked => theme::t().err,
            // Someone else has it: not the user's.
            Shown::Done if a.reports_to.is_some() => theme::t().text_faint,
            Shown::Done => theme::t().info,
            Shown::Working => theme::t().ok,
            Shown::Waiting => theme::t().warn,
            _ => return None,
        })
        .into(),
    )
}

/// Chip text for a node's header. `name` names another terminal.
pub fn state_label(a: &Attention, name: impl Fn(&Addr) -> String) -> Option<String> {
    let kind = a.kind.as_deref();
    match a.state {
        Shown::Blocked if kind == Some("error") => Some(match &a.reports_to {
            Some(p) => format!("error · {} has it", name(p)),
            None => "error".into(),
        }),
        Shown::Blocked => Some(match kind {
            Some("permission") => "needs you · permission".into(),
            Some("question") => "needs you · question".into(),
            Some("user") => "needs you".into(),
            _ => "needs you".into(),
        }),
        Shown::Done => Some(match &a.reports_to {
            Some(p) => format!("done · {} has it", name(p)),
            None => "done".into(),
        }),
        Shown::Waiting => Some(match &a.waiting_on {
            Some(WaitingOn::Children(c)) if c.len() == 1 => format!("waiting on {}", name(&c[0])),
            Some(WaitingOn::Children(c)) => format!("waiting on {} workers", c.len()),
            Some(WaitingOn::Declared { what, .. }) => format!("waiting · {}", crate::remote::clean(what)),
            None => "waiting".into(),
        }),
        Shown::Working => Some("working".into()),
        _ => None,
    }
}

impl CanvasView {
    /// Nodes the user parked with a red card: not in the queue, no glow.
    pub(super) fn parked_nodes(&self) -> Vec<usize> {
        let red = crate::theme::Tone::CardRed;
        self.nodes.iter().filter(|n| matches!(n.kind, NodeKind::Card { .. }) && n.accent == red).filter_map(|n| n.pin.map(|p| p.anchor)).collect()
    }

    pub(super) fn attention_queue(&self) -> Vec<usize> {
        let user_blocked = self.parked_nodes();
        // A source's thing shown in several widgets is queued once.
        let primaries = self.source_primaries();
        queue(
            self.nodes
                .iter()
                .filter(|n| self.source_node_of(n).is_none() || primaries.contains(&n.id))
                .filter_map(|n| {
                    // A source's failed run: after blocked terminals, by when it ended.
                    // A decision waiting on you: urgent ones (or with a deadline, or
                    // blocking an orchestrator) with the blocked terminals.
                    if let Some((_, since_ms)) = self.source_attention(n) {
                        return Some(Entry {
                            node: n.id,
                            needs_user: true,
                            blocked: self.item_pressing(n) || self.deploy_pressing(n),
                            since_ms,
                            user_blocked: user_blocked.contains(&n.id),
                        });
                    }
                    let a = self.attention_of(n)?;
                    Some(Entry { node: n.id, needs_user: a.needs_user, blocked: a.state == Shown::Blocked, since_ms: a.since_ms, user_blocked: user_blocked.contains(&n.id) })
                })
                .collect(),
        )
    }

    /// ⌘J, then redraw.
    pub(super) fn jump_to_next_attention(&mut self, cx: &mut Context<Self>) {
        self.jump_to_next_attention_now(cx);
        cx.notify();
    }

    /// ⌘J: fly to the next node that needs the user, and focus it.
    pub(super) fn jump_to_next_attention_now(&mut self, cx: &mut Context<Self>) {
        let q = self.attention_queue();
        let current = if self.user_focused { self.focused_node } else { None };
        let Some(nid) = next_after(&q, current) else {
            self.status = "Nothing needs you".into();
            return;
        };
        let (label, msg) = match self.node_index(nid).map(|i| &self.nodes[i]) {
            Some(n) => (
                self.term_name(n).or_else(|| n.addr.as_ref().map(|a| a.to_string())).or_else(|| self.source_node_of(n).map(|a| a.to_string())).unwrap_or_default(),
                self.attention_of(n).and_then(|a| a.message.clone()).map(|m| crate::remote::clean(&m)).or_else(|| self.source_attention(n).map(|(why, _)| why)),
            ),
            None => return,
        };
        // A fleet agent whose run needs you: open that run's node and go there.
        let run = self.node_index(nid).and_then(|i| self.agent_attention_run(&self.nodes[i]));
        match run.and_then(|r| self.open_run(&r, cx)) {
            Some(rid) => self.fly_to_node(rid, cx),
            None => self.fly_to_node(nid, cx),
        }
        self.status = format!(
            "→ {label} ({} of {}){}",
            q.iter().position(|&x| x == nid).unwrap_or(0) + 1,
            q.len(),
            msg.filter(|m| !m.is_empty()).map(|m| format!(": {m}")).unwrap_or_default()
        );
    }

    /// Fly to a node, open it if minimized, bring it to front and focus it
    /// (which marks it seen).
    pub(super) fn fly_to_node(&mut self, nid: usize, cx: &mut Context<Self>) {
        self.close_machine();
        self.restore_maximized();
        let Some(ni) = self.node_index(nid) else { return };
        // On another project's canvas: go there first.
        let project = self.nodes[ni].project.clone();
        if project != self.project {
            self.switch_project(project, cx);
        }
        let Some(ni) = self.node_index(nid) else { return };
        if self.nodes[ni].minimized {
            self.nodes[ni].minimized = false;
            self.save_layout(ni);
        }
        let n = &self.nodes[ni];
        let target = self.framing(n.pos, (n.size.width, n.size.height));
        self.flight = Some(CameraFlight::new(self.camera, target));
        let node = self.nodes.remove(ni);
        self.nodes.push(node);
        self.set_focused_node(Some(nid));
        self.user_focused = true;
        self.target_machine = None;
        self.mark_seen(nid, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(node: usize, needs_user: bool, blocked: bool, since_ms: u64) -> Entry {
        Entry { node, needs_user, blocked, since_ms, user_blocked: false }
    }

    #[test]
    fn only_what_needs_the_user_blocked_first_then_done_oldest_first() {
        let mut parked = e(5, true, true, 1);
        parked.user_blocked = true;
        let q = queue(vec![
            e(1, true, false, 10),
            e(2, true, true, 30),
            // working, waiting, and a done its orchestrator has: not counted
            e(3, false, false, 5),
            e(7, false, false, 1),
            e(4, true, true, 20),
            parked,
            e(6, true, false, 5),
        ]);
        assert_eq!(q, [4, 2, 6, 1]);
        assert_eq!(next_after(&q, None), Some(4));
        assert_eq!(next_after(&q, Some(2)), Some(6));
        assert_eq!(next_after(&q, Some(1)), Some(4));
        assert_eq!(next_after(&q, Some(99)), Some(4));
        assert_eq!(next_after(&[], Some(1)), None);
    }

    #[test]
    fn waiting_and_reported_done_look_different_from_done() {
        let name = |a: &Addr| a.id.clone();
        let done = Attention { state: Shown::Done, needs_user: true, ..Default::default() };
        let reported = Attention { state: Shown::Done, reports_to: Some(Addr::local("t3")), ..Default::default() };
        let waiting = Attention { state: Shown::Waiting, waiting_on: Some(WaitingOn::Children(vec![Addr::local("t4"), Addr::local("t5")])), ..Default::default() };
        let declared = Attention { state: Shown::Waiting, waiting_on: Some(WaitingOn::Declared { what: "CI\x1b[2J run".into(), until_ms: 9 }), ..Default::default() };
        assert_eq!(state_label(&done, name).as_deref(), Some("done"));
        assert_eq!(state_label(&reported, name).as_deref(), Some("done · t3 has it"));
        assert_eq!(state_label(&waiting, name).as_deref(), Some("waiting on 2 workers"));
        assert_eq!(state_label(&declared, name).as_deref(), Some("waiting · CI[2J run"));
        assert_ne!(state_color(&done), state_color(&reported));
        assert_ne!(state_color(&done), state_color(&waiting));
    }
}

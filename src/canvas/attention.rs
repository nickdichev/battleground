//! "Which nodes need me": the attention queue, its hotkey, and how nodes show it.
//!
//! Queue order: agents blocked on the user (oldest first), then agents that
//! finished a turn the user hasn't looked at (oldest first). Nodes the user
//! marked blocked themselves (a red card pinned on them) are skipped.

use battleground_proto::{AgentState, CardColor, ClientMsg};
use gpui::{Context, Hsla, rgb};

use super::{CanvasView, NodeKind};
use crate::camera::CameraFlight;

pub struct Entry {
    pub node: usize,
    pub state: AgentState,
    pub since_ms: u64,
    pub user_blocked: bool,
}

/// Node ids in the order the user should visit them.
pub fn queue(mut entries: Vec<Entry>) -> Vec<usize> {
    entries.retain(|e| e.state.needs_user() && !e.user_blocked);
    entries.sort_by_key(|e| (e.state != AgentState::Blocked, e.since_ms));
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

pub fn state_color(s: AgentState) -> Option<Hsla> {
    Some(
        rgb(match s {
            AgentState::Blocked => 0xf38ba8,
            AgentState::Done => 0x89b4fa,
            AgentState::Working => 0xa6e3a1,
            _ => return None,
        })
        .into(),
    )
}

/// Chip text for a node's header.
pub fn state_label(s: AgentState, kind: Option<&str>) -> Option<String> {
    match s {
        AgentState::Blocked => Some(match kind {
            Some("permission") => "needs you · permission".into(),
            Some("question") => "needs you · question".into(),
            _ => "needs you".into(),
        }),
        AgentState::Done => Some("done".into()),
        AgentState::Working => Some("working".into()),
        _ => None,
    }
}

impl CanvasView {
    /// Nodes the user parked with a red card: not in the queue, no glow.
    pub(super) fn parked_nodes(&self) -> Vec<usize> {
        self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Card { .. }) && n.accent == super::hosts::card_color(CardColor::Red))
            .filter_map(|n| n.pin.map(|p| p.anchor))
            .collect()
    }

    pub(super) fn attention_queue(&self) -> Vec<usize> {
        let user_blocked = self.parked_nodes();
        queue(
            self.nodes
                .iter()
                .filter_map(|n| {
                    let a = &n.info.as_ref()?.attention;
                    Some(Entry { node: n.id, state: a.state, since_ms: a.since_ms, user_blocked: user_blocked.contains(&n.id) })
                })
                .collect(),
        )
    }

    /// ⌘J, then redraw.
    pub(super) fn jump_to_next_attention(&mut self, cx: &mut Context<Self>) {
        self.jump_to_next_attention_now();
        cx.notify();
    }

    /// ⌘J: fly to the next node that needs the user, and focus it.
    pub(super) fn jump_to_next_attention_now(&mut self) {
        let q = self.attention_queue();
        let current = if self.user_focused { self.focused_node } else { None };
        let Some(nid) = next_after(&q, current) else {
            self.status = "Nothing needs you".into();
            return;
        };
        self.fly_to_node(nid);
        let Some(n) = self.node_index(nid).map(|i| &self.nodes[i]) else { return };
        let label = n.info.as_ref().map(|s| if s.name.is_empty() { format!("session {}", s.id) } else { s.name.clone() });
        let msg = n.info.as_ref().and_then(|s| s.attention.message.clone());
        self.status = format!(
            "→ {} ({} of {}){}",
            label.unwrap_or_default(),
            q.iter().position(|&x| x == nid).unwrap_or(0) + 1,
            q.len(),
            msg.map(|m| format!(": {m}")).unwrap_or_default()
        );
    }

    /// Fly to a node, open it if minimized, bring it to front and focus it
    /// (which marks it seen).
    pub(super) fn fly_to_node(&mut self, nid: usize) {
        self.restore_maximized();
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
        self.mark_seen(nid);
    }


    /// Tell the daemon the user has looked at this node (done → idle).
    pub(super) fn mark_seen(&self, node_id: usize) {
        let Some(n) = self.node_index(node_id).map(|i| &self.nodes[i]) else { return };
        if let (Some((host, id)), Some(info)) = (n.remote, &n.info)
            && info.attention.state == AgentState::Done
        {
            self.send(host, ClientMsg::MarkSeen { id });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(node: usize, state: AgentState, since_ms: u64) -> Entry {
        Entry { node, state, since_ms, user_blocked: false }
    }

    #[test]
    fn blocked_first_then_done_oldest_first_skipping_user_blocked() {
        let mut parked = e(5, AgentState::Blocked, 1);
        parked.user_blocked = true;
        let q = queue(vec![
            e(1, AgentState::Done, 10),
            e(2, AgentState::Blocked, 30),
            e(3, AgentState::Working, 5),
            e(4, AgentState::Blocked, 20),
            parked,
            e(6, AgentState::Done, 5),
        ]);
        assert_eq!(q, [4, 2, 6, 1]);
        assert_eq!(next_after(&q, None), Some(4));
        assert_eq!(next_after(&q, Some(2)), Some(6));
        assert_eq!(next_after(&q, Some(1)), Some(4));
        assert_eq!(next_after(&q, Some(99)), Some(4));
        assert_eq!(next_after(&[], Some(1)), None);
    }
}

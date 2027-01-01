//! The canvas's terminal sessions (the libghostty emulators), keyed by the
//! id of the node that shows them.
//!
//! Node ids come from a counter and are never reused, so a key can never
//! point at another node's terminal, and removing a node frees its session
//! (`CanvasView::remove_node`). Before, sessions were a `Vec` indexed by
//! position that only grew: every closed terminal kept its emulator,
//! scrollback and image storage until the app quit.
//!
//! Main thread only, like everything that holds a `TerminalSession`.

use std::collections::HashMap;
use std::ops::{Index, IndexMut};

use crate::terminal::TerminalSession;

/// Generic so the tests can use plain values; the app uses `TerminalSession`.
pub struct Sessions<T = TerminalSession> {
    by_node: HashMap<usize, T>,
}

impl<T> Default for Sessions<T> {
    fn default() -> Self {
        Self { by_node: HashMap::new() }
    }
}

impl<T> Sessions<T> {
    /// Node `node`'s session, replacing (and dropping) any it had.
    pub fn insert(&mut self, node: usize, session: T) {
        self.by_node.insert(node, session);
    }

    /// Drop node `node`'s session, if it has one.
    pub fn remove(&mut self, node: usize) -> Option<T> {
        self.by_node.remove(&node)
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "only the headless tests read one this way"))]
    pub fn get(&self, node: usize) -> Option<&T> {
        self.by_node.get(&node)
    }

    pub fn get_mut(&mut self, node: usize) -> Option<&mut T> {
        self.by_node.get_mut(&node)
    }

    #[cfg_attr(not(test), allow(dead_code, reason = "only tests count them"))]
    pub fn len(&self) -> usize {
        self.by_node.len()
    }
}

/// `sessions[node]`, as the `Vec` this replaced was indexed. A node's kind is
/// `NodeKind::Terminal { session }` only after its session was inserted under
/// that key, and both go in `remove_node`, so a missing key is a bug in this
/// file's callers, never outside data.
impl<T> Index<usize> for Sessions<T> {
    type Output = T;
    fn index(&self, node: usize) -> &T {
        self.by_node.get(&node).expect("a terminal node's session")
    }
}

impl<T> IndexMut<usize> for Sessions<T> {
    fn index_mut(&mut self, node: usize) -> &mut T {
        self.by_node.get_mut(&node).expect("a terminal node's session")
    }
}

/// Take node `ni` off the canvas, freeing its session. By its id rather than
/// its kind: a terminal node shown as a placeholder for a while (its machine
/// down) keeps its session under its id until it is attached again.
pub(super) fn take_node<T>(nodes: &mut Vec<super::Node>, sessions: &mut Sessions<T>, ni: usize) -> super::Node {
    let n = nodes.remove(ni);
    sessions.remove(n.id);
    n
}

#[cfg(test)]
mod tests {
    use gpui::{point, size};

    use super::super::{Node, NodeKind};
    use super::*;

    /// A terminal node with an offline session `cols` wide, as the app adds one.
    fn add(nodes: &mut Vec<Node>, sessions: &mut Sessions, id: usize, cols: u16) {
        sessions.insert(id, TerminalSession::offline(cols, 5, 8., 17.).unwrap());
        nodes.push(Node::new(id, format!("t{id}"), NodeKind::Terminal { session: id }, point(0., 0.), size(100., 100.), crate::theme::Tone::Ok));
    }

    fn cols_of(nodes: &[Node], sessions: &mut Sessions, id: usize) -> Option<u16> {
        let n = nodes.iter().find(|n| n.id == id)?;
        let NodeKind::Terminal { session } = n.kind else { return None };
        Some(sessions.get_mut(session)?.grid_size().0)
    }

    /// Finding 3 of the 2026-12-31 scan: removing a terminal node kept its
    /// session (emulator, scrollback, up to 128 MB of images) until quit.
    #[test]
    fn removing_a_node_frees_its_session_and_keeps_the_others() {
        let (mut nodes, mut sessions) = (Vec::new(), Sessions::default());
        add(&mut nodes, &mut sessions, 1, 40);
        add(&mut nodes, &mut sessions, 2, 50);
        add(&mut nodes, &mut sessions, 3, 60);
        let gone = take_node(&mut nodes, &mut sessions, 1);
        assert_eq!(gone.id, 2);
        assert_eq!(sessions.len(), 2);
        assert!(sessions.get_mut(2).is_none());
        // The others still reach their own terminals.
        assert_eq!(cols_of(&nodes, &mut sessions, 1), Some(40));
        assert_eq!(cols_of(&nodes, &mut sessions, 3), Some(60));
        // A new node after it gets a new id, never the freed one's session.
        add(&mut nodes, &mut sessions, 4, 70);
        assert_eq!(cols_of(&nodes, &mut sessions, 4), Some(70));
        assert_eq!(cols_of(&nodes, &mut sessions, 3), Some(60));
        assert_eq!(sessions.len(), 3);
    }

    /// Opening and closing terminals all day does not pile up sessions.
    #[test]
    fn closing_terminals_does_not_grow_the_sessions() {
        let (mut nodes, mut sessions) = (Vec::new(), Sessions::default());
        add(&mut nodes, &mut sessions, 0, 40);
        for id in 1..50 {
            add(&mut nodes, &mut sessions, id, 40);
            let ni = nodes.iter().position(|n| n.id == id).unwrap();
            take_node(&mut nodes, &mut sessions, ni);
        }
        assert_eq!((nodes.len(), sessions.len()), (1, 1));
    }

    /// A terminal attached again gets a new session under the same key:
    /// the old one is dropped, not kept beside it.
    #[test]
    fn attaching_again_replaces_the_session() {
        let (mut nodes, mut sessions) = (Vec::new(), Sessions::default());
        add(&mut nodes, &mut sessions, 7, 40);
        sessions.insert(7, TerminalSession::offline(90, 5, 8., 17.).unwrap());
        assert_eq!(sessions.len(), 1);
        assert_eq!(cols_of(&nodes, &mut sessions, 7), Some(90));
    }
}

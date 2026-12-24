//! Which entry shows a node, and which hidden entries repair drops. Pure.
//!
//! For a client on core L, an entry in a document on core C for a node on
//! core N is **near** if C = L or C = N, else **far**. Each node is shown by
//! the first of its usable entries, by:
//! 1. real (`placed > 0`) before automatic (`placed = 0`);
//! 2. near before far;
//! 3. higher `placed`;
//! 4. a region other than `home`, then the lower (core id, document name).

use std::cmp::{Ordering, Reverse};

/// One usable entry for a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cand<'a> {
    /// The core holding the document.
    pub core: &'a str,
    /// The document's name (`bg-r-<id>`).
    pub doc: &'a str,
    pub home: bool,
    pub placed: u64,
}

pub fn is_near(local: &str, node_core: &str, doc_core: &str) -> bool {
    doc_core == local || doc_core == node_core
}

/// `Less` when `a` ranks before `b`.
pub fn compare(local: &str, node_core: &str, a: &Cand, b: &Cand) -> Ordering {
    let key = |c: &Cand| (c.placed == 0, !is_near(local, node_core, c.core), Reverse(c.placed), c.home, c.core.to_string(), c.doc.to_string());
    key(a).cmp(&key(b))
}

/// The entry that shows the node.
pub fn winner(local: &str, node_core: &str, cands: &[Cand]) -> Option<usize> {
    (0..cands.len()).min_by(|&a, &b| compare(local, node_core, &cands[a], &cands[b]))
}

/// The hidden entries a `watch` client drops (with `node.drop` at their
/// stamp), given which documents it can write: those **older than the
/// shown entry, unless far and on another core than the shown entry**
/// (another viewer may be showing it).
pub fn repairs(local: &str, node_core: &str, cands: &[Cand], writable: impl Fn(usize) -> bool) -> Vec<usize> {
    let Some(w) = winner(local, node_core, cands) else { return Vec::new() };
    let shown = cands[w];
    (0..cands.len())
        .filter(|&i| i != w && writable(i))
        .filter(|&i| {
            let c = &cands[i];
            let far_elsewhere = !is_near(local, node_core, c.core) && c.core != shown.core;
            c.placed < shown.placed && !far_elsewhere
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::MAX_STAMP;

    const L: &str = "laptop";
    const B: &str = "box";
    const C: &str = "third";

    fn c<'a>(core: &'a str, doc: &'a str, placed: u64) -> Cand<'a> {
        Cand { core, doc, home: doc == "bg-r-home", placed }
    }

    #[test]
    fn the_order() {
        // Real before automatic, even a far real over a near automatic.
        assert_eq!(winner(L, L, &[c(L, "bg-r-aaaaaaaa", 0), c(C, "bg-r-cccccccc", 5)]), Some(1));
        // Near before far, whatever the stamp.
        assert_eq!(winner(L, L, &[c(C, "bg-r-cccccccc", 900), c(L, "bg-r-aaaaaaaa", 5)]), Some(1));
        // The node's own machine is near too.
        assert_eq!(winner(L, B, &[c(C, "bg-r-cccccccc", 900), c(B, "bg-r-bbbbbbbb", 5)]), Some(1));
        // Among near ones, the newer.
        assert_eq!(winner(L, B, &[c(L, "bg-r-aaaaaaaa", 5), c(B, "bg-r-bbbbbbbb", 6)]), Some(1));
        // Ties: not home, then lower (core, doc).
        assert_eq!(winner(L, L, &[c(L, "bg-r-home", 5), c(L, "bg-r-zzzzzzzz", 5)]), Some(1));
        assert_eq!(winner(L, L, &[c(L, "bg-r-zzzzzzzz", 5), c(L, "bg-r-aaaaaaaa", 5)]), Some(1));
        assert_eq!(winner(L, L, &[]), None);
    }

    /// A far entry stamped 2^53 can't take a node from a near one.
    #[test]
    fn a_far_entry_at_the_cap_loses_to_a_near_one() {
        let cands = [c(C, "bg-r-cccccccc", MAX_STAMP), c(L, "bg-r-aaaaaaaa", 1)];
        assert_eq!(winner(L, L, &cands), Some(1));
        // Far is kept by repair (on another core than the shown entry).
        assert!(repairs(L, L, &cands, |_| true).is_empty());
        // Two far entries at the cap tie; the lower core wins.
        assert_eq!(winner(L, L, &[c("zz", "bg-r-cccccccc", MAX_STAMP), c(C, "bg-r-cccccccc", MAX_STAMP)]), Some(1));
    }

    #[test]
    fn repair_drops_older_hidden_entries_it_may() {
        // A finished move: the source is older and near: dropped.
        let cands = [c(L, "bg-r-aaaaaaaa", 10), c(L, "bg-r-bbbbbbbb", 20)];
        assert_eq!(repairs(L, L, &cands, |_| true), vec![0]);
        assert!(repairs(L, L, &cands, |_| false).is_empty());
        // An automatic near entry hidden by a far real one: dropped (only an
        // automatic placement is lost).
        let cands = [c(L, "bg-r-aaaaaaaa", 0), c(C, "bg-r-cccccccc", 7)];
        assert_eq!(repairs(L, L, &cands, |_| true), vec![0]);
        // An interrupted near-to-far move: the newer far entry is hidden and
        // kept, the node stays where it was.
        let cands = [c(L, "bg-r-aaaaaaaa", 10), c(C, "bg-r-cccccccc", 20)];
        assert_eq!(winner(L, L, &cands), Some(0));
        assert!(repairs(L, L, &cands, |_| true).is_empty());
        // Two far entries on one core: the older goes.
        let cands = [c(C, "bg-r-cccccccc", 10), c(C, "bg-r-dddddddd", 20)];
        assert_eq!(repairs(L, L, &cands, |_| true), vec![0]);
    }

    /// Two viewers: A (laptop) shows the node in its own region; B, which
    /// can't read A's documents, shows it in a third host's region. A's
    /// repair must keep that far entry.
    #[test]
    fn two_viewers_one_showing_what_the_other_hides() {
        let node = B; // a box terminal
        let a_view = [c("laptop-a", "bg-r-aaaaaaaa", 30), c(C, "bg-r-cccccccc", 20)];
        assert_eq!(winner("laptop-a", node, &a_view), Some(0));
        assert!(repairs("laptop-a", node, &a_view, |_| true).is_empty(), "A keeps the entry B shows");
        let b_view = [c(C, "bg-r-cccccccc", 20)];
        assert_eq!(winner("laptop-b", node, &b_view), Some(0));
    }
}

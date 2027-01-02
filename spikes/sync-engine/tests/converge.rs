//! Point 1: random interleavings of the model's operations on three copies, with messages
//! delivered late, out of order, more than once, or never, always converge once every copy
//! has caught up.

use proptest::prelude::*;
use sync_engine_spike::loro_impl::Loro;
use sync_engine_spike::workload::Gen;
use sync_engine_spike::yrs_impl::{YrsV1, YrsV2};
use sync_engine_spike::{Op, Replica};

#[derive(Clone, Debug)]
enum Action {
    /// Copy `p` makes its next edit.
    Edit(usize),
    /// `from` sends `to` what it has since one of its own past versions (`back` steps ago),
    /// so the message may depend on things `to` has not seen yet.
    Delta { from: usize, to: usize, back: usize },
    /// `from` sends its whole snapshot (what the relay does).
    Snapshot { from: usize, to: usize },
    /// Deliver a queued message, chosen by index; `keep` leaves it queued (a duplicate later).
    Deliver { pick: usize, keep: bool },
}

fn action() -> impl Strategy<Value = Action> {
    prop_oneof![
        5 => (0..3usize).prop_map(Action::Edit),
        2 => (0..3usize, 0..3usize, 0..6usize).prop_map(|(from, to, back)| Action::Delta { from, to, back }),
        1 => (0..3usize, 0..3usize).prop_map(|(from, to)| Action::Snapshot { from, to }),
        4 => (any::<usize>(), any::<bool>()).prop_map(|(pick, keep)| Action::Deliver { pick, keep }),
    ]
}

struct Net<R: Replica> {
    copies: Vec<R>,
    gens: Vec<Gen>,
    history: Vec<Vec<Vec<u8>>>,
    queue: Vec<(usize, Vec<u8>)>,
    delivered: Vec<(usize, Vec<u8>)>,
}

impl<R: Replica> Net<R> {
    fn new(seed: u64) -> Self {
        let mut g = Gen::new(seed);
        let setup = g.setup(2, 4, 6);
        let mut first = R::new(101);
        for op in &setup {
            first.apply(op);
        }
        let base = first.save();
        let copies = vec![first, R::load(202, &base).unwrap(), R::load(303, &base).unwrap()];
        let gens = vec![g.fork(seed + 1), g.fork(seed + 2), g.fork(seed + 3)];
        let history = copies.iter().map(|c| vec![c.version()]).collect();
        Net { copies, gens, history, queue: vec![], delivered: vec![] }
    }

    fn run(&mut self, a: &Action) {
        match *a {
            Action::Edit(p) => {
                let op: Op = self.gens[p].next_op();
                self.copies[p].apply(&op);
                let v = self.copies[p].version();
                self.history[p].push(v);
            }
            Action::Delta { from, to, back } => {
                let h = &self.history[from];
                let since = h[h.len().saturating_sub(back + 1)].clone();
                let d = self.copies[from].delta_since(&since).unwrap();
                self.queue.push((to, d));
            }
            Action::Snapshot { from, to } => {
                let s = self.copies[from].save();
                self.queue.push((to, s));
            }
            Action::Deliver { pick, keep } => {
                if self.queue.is_empty() {
                    return;
                }
                let i = pick % self.queue.len();
                let (to, bytes) = if keep { self.queue[i].clone() } else { self.queue.swap_remove(i) };
                self.copies[to].import(&bytes).unwrap();
                self.delivered.push((to, bytes));
            }
        }
    }

    /// Deliver what is left, then let every pair catch up the way the relay does (each sends
    /// the other what it lacks) until nothing changes.
    fn settle(&mut self) {
        while let Some((to, bytes)) = self.queue.pop() {
            self.copies[to].import(&bytes).unwrap();
        }
        for _round in 0..3 {
            for a in 0..3 {
                for b in 0..3 {
                    if a != b {
                        let d = self.copies[a].delta_since(&self.copies[b].version()).unwrap();
                        self.copies[b].import(&d).unwrap();
                    }
                }
            }
        }
    }
}

fn converges<R: Replica>(seed: u64, actions: &[Action]) -> Result<(), TestCaseError> {
    let mut net = Net::<R>::new(seed);
    for a in actions {
        net.run(a);
    }
    net.settle();
    let v0 = net.copies[0].view();
    for c in &net.copies {
        prop_assert!(!c.has_pending(), "{}: a copy still waits for missing changes", R::LIB);
        prop_assert_eq!(&c.view(), &v0, "{}: copies differ", R::LIB);
        prop_assert_eq!(c.clocks(), net.copies[0].clocks());
    }
    // Every message again, in reverse: nothing changes (import is idempotent).
    for (to, bytes) in net.delivered.iter().rev() {
        net.copies[*to].import(bytes).unwrap();
    }
    for c in &net.copies {
        prop_assert_eq!(&c.view(), &v0, "{}: a duplicate changed a copy", R::LIB);
    }
    // A reload of the saved snapshot is the same document.
    let reloaded = R::load(999, &net.copies[1].save()).unwrap();
    prop_assert_eq!(&reloaded.view(), &v0);
    Ok(())
}

fn config() -> ProptestConfig {
    let cases = std::env::var("CONVERGE_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(512);
    ProptestConfig { cases, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn yrs_v1_converges(seed in 0u64..1_000_000, actions in prop::collection::vec(action(), 1..300)) {
        converges::<YrsV1>(seed, &actions)?;
    }

    #[test]
    fn yrs_v2_converges(seed in 0u64..1_000_000, actions in prop::collection::vec(action(), 1..300)) {
        converges::<YrsV2>(seed, &actions)?;
    }

    #[test]
    fn loro_converges(seed in 0u64..1_000_000, actions in prop::collection::vec(action(), 1..300)) {
        converges::<Loro>(seed, &actions)?;
    }
}

/// The same node moved by two copies at once ends in exactly one place on all three, and a
/// rename on one copy and a resize on another both survive.
fn concurrent_edits<R: Replica>() {
    let mut g = Gen::new(1);
    let setup = g.setup(1, 2, 1);
    let mut a = R::new(1);
    for op in &setup {
        a.apply(op);
    }
    let base = a.save();
    let mut b = R::load(2, &base).unwrap();
    let node = g.nodes[0].clone();
    let (r0, r1) = (g.regions[0].clone(), g.regions[1].clone());
    a.apply(&Op::Place { node: node.clone(), r: Some(r0), x: 1, y: 1 });
    b.apply(&Op::Place { node: node.clone(), r: Some(r1), x: 2, y: 2 });
    a.apply(&Op::SetRegion { id: g.regions[0].clone(), field: sync_engine_spike::RegionField::Name, value: sync_engine_spike::Val::Str("renamed".into()) });
    b.apply(&Op::SetRegion { id: g.regions[0].clone(), field: sync_engine_spike::RegionField::Color, value: sync_engine_spike::Val::Str("#ff0000".into()) });
    let (sa, sb) = (a.save(), b.save());
    a.import(&sb).unwrap();
    b.import(&sa).unwrap();
    assert_eq!(a.view(), b.view());
    let v = a.view();
    let place = &v["place"][&node];
    assert!(place["x"] == 1 || place["x"] == 2, "{place}");
    let rid = &g.regions[0];
    assert_eq!(v["regions"][format!("{rid}/name")], "renamed");
    assert_eq!(v["regions"][format!("{rid}/color")], "#ff0000");
}

#[test]
fn concurrent_edits_merge_yrs() {
    concurrent_edits::<YrsV2>();
}

#[test]
fn concurrent_edits_merge_loro() {
    concurrent_edits::<Loro>();
}

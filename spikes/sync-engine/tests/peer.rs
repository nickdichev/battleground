//! Point 5: one fixed peer id per core (the core's id), made safe by compare-and-swap on the
//! core's `bg-sync`. A writer that loses the race leaks nothing; a real collision (two cores
//! with one id, or a lost write's bytes escaping) is caught as an error, not merged.

use sync_engine_spike::loro_impl::Loro;
use sync_engine_spike::store::{Conflict, Core, merge_checked, prepare, relay, write};
use sync_engine_spike::workload::{Gen, Rng};
use sync_engine_spike::yrs_impl::YrsV2;
use sync_engine_spike::{Op, Replica};

const P: u64 = 0x1234_5678;

fn seeded<R: Replica>(peer: u64, g: &mut Gen) -> Core {
    let mut core = Core::new::<R>(peer);
    for op in g.setup(2, 4, 10) {
        write::<R>(&mut core, &op).unwrap();
    }
    core
}

/// Two writers on one core read the same version; the second loses the compare-and-swap,
/// starts again from a fresh read, and the result is exactly the two edits in commit order.
fn lost_race_leaks_nothing<R: Replica>() {
    let mut g = Gen::new(1);
    let mut core = seeded::<R>(P, &mut g);
    let mut reference = core.clone();
    // Two placements: each takes a new id (a Yrs delete takes none, so it could not collide).
    let (n1, n2) = (g.nodes[0].clone(), g.nodes[1].clone());
    let e1 = Op::Place { node: n1, r: None, x: 10, y: 10 };
    let e2 = Op::Place { node: n2, r: None, x: 20, y: 20 };

    let (at1, s1) = prepare::<R>(&core, &e1).unwrap();
    let (at2, lost) = prepare::<R>(&core, &e2).unwrap();
    assert_eq!(at1, at2);
    core.cas(at1, s1).unwrap();
    assert_eq!(core.cas(at2, lost.clone()), Err(Conflict));
    write::<R>(&mut core, &e2).unwrap();

    write::<R>(&mut reference, &e1).unwrap();
    write::<R>(&mut reference, &e2).unwrap();
    let (got, want) = (R::load(1, &core.snap).unwrap(), R::load(1, &reference.snap).unwrap());
    assert_eq!(got.view(), want.view(), "{}", R::LIB);
    assert_eq!(got.clocks(), want.clocks(), "{}: the lost attempt left a trace in the ids", R::LIB);

    // Another core that relays with this one converges, with no collision.
    let mut other = Core::new::<R>(P + 1);
    relay::<R>(&mut core, &mut other).unwrap();
    assert_eq!(R::load(1, &core.snap).unwrap().view(), R::load(1, &other.snap).unwrap().view());

    // If the lost attempt's bytes had escaped (a bug: published before the swap), they hold
    // different content under the ids the winner used. What each library does by itself:
    let mut a = R::load(9, &core.snap).unwrap();
    let a_then_lost = a.import(&lost).map(|_| a.view());
    let mut l = R::load(9, &lost).unwrap();
    let lost_then_a = l.import(&core.snap).map(|_| l.view());
    let native = match (&a_then_lost, &lost_then_a) {
        (Ok(x), Ok(y)) if x == y => "merged, same both ways",
        (Ok(_), Ok(_)) => "merged without an error, and the two orders disagree (silent divergence)",
        _ => "an error",
    };
    println!("{:8} a lost write's bytes merged anyway, library alone: {native}", R::LIB);
    // The relay's check catches it.
    let caught = merge_checked::<R>(9, &core.snap, &lost);
    println!("{:8} ... merge_checked: {:?}", R::LIB, caught.as_ref().map(|_| "merged"));
    assert!(caught.is_err(), "{}: a collision must be an error", R::LIB);
}

#[test]
fn lost_race_yrs() {
    lost_race_leaks_nothing::<YrsV2>();
}

#[test]
fn lost_race_loro() {
    lost_race_leaks_nothing::<Loro>();
}

/// Five writers on one core interleave at random; every lost swap retries from a fresh read.
/// The stored document equals the committed edits applied one after another.
fn many_racing_writers<R: Replica>() {
    let mut g = Gen::new(2);
    let mut core = seeded::<R>(P, &mut g);
    let mut reference = core.clone();
    let mut rng = Rng::new(3);
    let mut pending: Vec<Option<(Op, u64, Vec<u8>)>> = vec![None; 5];
    let mut committed = 0;
    let (mut lost, mut steps) = (0, 0);
    while committed < 300 {
        steps += 1;
        let w = rng.below(5);
        match pending[w].take() {
            None => {
                let op = g.next_op();
                let (at, snap) = prepare::<R>(&core, &op).unwrap();
                pending[w] = Some((op, at, snap));
            }
            Some((op, at, snap)) => match core.cas(at, snap) {
                Ok(_) => {
                    write::<R>(&mut reference, &op).unwrap();
                    committed += 1;
                }
                Err(Conflict) => {
                    lost += 1;
                    let (at, snap) = prepare::<R>(&core, &op).unwrap();
                    pending[w] = Some((op, at, snap));
                }
            },
        }
    }
    let (got, want) = (R::load(1, &core.snap).unwrap(), R::load(1, &reference.snap).unwrap());
    assert_eq!(got.view(), want.view());
    assert_eq!(got.clocks(), want.clocks());
    println!("{:8} 5 writers, 300 commits, {lost} lost swaps in {steps} steps: ids and content equal the serial order", R::LIB);
}

#[test]
fn racing_writers_yrs() {
    many_racing_writers::<YrsV2>();
}

#[test]
fn racing_writers_loro() {
    many_racing_writers::<Loro>();
}

/// Two cores that (wrongly) share one peer id edit apart, then meet.
fn deliberate_collision<R: Replica>() {
    let mut g = Gen::new(4);
    let a0 = seeded::<R>(P, &mut g);
    let mut a = a0.clone();
    let mut b = a0.clone();
    let mut gb = g.fork(5);
    for _ in 0..20 {
        write::<R>(&mut a, &g.next_op()).unwrap();
        write::<R>(&mut b, &gb.next_op()).unwrap();
    }
    // The relay refuses two cores with one id before it loads anything.
    assert!(relay::<R>(&mut a, &mut b).is_err());
    assert_eq!((a.version, b.version), (a0.version + 20, a0.version + 20), "nothing written");

    // The library alone:
    let mut x = R::load(P, &a.snap).unwrap();
    let xr = x.import(&b.snap);
    let mut y = R::load(P, &b.snap).unwrap();
    let yr = y.import(&a.snap);
    let same = xr.is_ok() && yr.is_ok() && x.view() == y.view();
    println!(
        "{:8} collision, library alone: a<-b {:?}, b<-a {:?}, {}",
        R::LIB,
        xr.as_ref().map(|_| "ok"),
        yr.as_ref().map(|_| "ok"),
        if same { "converged" } else { "did not converge" }
    );
    // Editing again after the bad merge, as the colliding peer:
    let before = x.clocks();
    let t = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        x.apply(&Op::RenameProject { id: "p".into(), name: "after".into() });
    }));
    println!(
        "{:8} ... an edit afterwards: {}",
        R::LIB,
        if t.is_err() {
            "panicked"
        } else if x.clocks() == before {
            "silently dropped"
        } else {
            "applied"
        }
    );
    // The check every relay runs catches it, with a different id on each side or not.
    assert!(merge_checked::<R>(P, &a.snap, &b.snap).is_err(), "{}: a collision must be an error", R::LIB);
    assert!(merge_checked::<R>(P + 7, &a.snap, &b.snap).is_err());
}

#[test]
fn collision_yrs() {
    deliberate_collision::<YrsV2>();
}

#[test]
fn collision_loro() {
    deliberate_collision::<Loro>();
}

/// After an unknown outcome (exit 75), "is my edit's id in the stored version?" cannot tell
/// my edit from a racing writer's on the same core: both used the same id. Content can.
fn unknown_outcome<R: Replica>() {
    let mut g = Gen::new(6);
    let mut core = seeded::<R>(P, &mut g);
    let node = g.nodes[0].clone();
    let mine = Op::Place { node: node.clone(), r: None, x: 1, y: 1 };
    let theirs = Op::Place { node: node.clone(), r: None, x: 2, y: 2 };
    let before = R::load(1, &core.snap).unwrap().clocks();
    let (at, my_snap) = prepare::<R>(&core, &mine).unwrap();
    let my_clocks = R::load(1, &my_snap).unwrap().clocks();
    // My swap's outcome is unknown; in fact a racing writer on this core won it.
    write::<R>(&mut core, &theirs).unwrap();
    let _ = at;
    let stored = R::load(1, &core.snap).unwrap();
    let covered = stored.clocks().get(&P) >= my_clocks.get(&P);
    assert!(covered && stored.clocks()[&P] > before[&P], "{}: the id check says my edit went in", R::LIB);
    assert_eq!(stored.view()["place"][&node]["x"], 2, "but it did not");
    println!("{:8} unknown outcome: the stored version covers my edit's id, yet my edit is not there", R::LIB);
}

#[test]
fn unknown_outcome_yrs() {
    unknown_outcome::<YrsV2>();
}

#[test]
fn unknown_outcome_loro() {
    unknown_outcome::<Loro>();
}

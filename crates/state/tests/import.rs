//! The import and the read switch (docs/plans/sync-engine.md, S4) against
//! isolated herdr-cores: the app (a watch client with the relay) imports
//! the region documents into its core's `bg-sync`, keeps it up as they
//! change, and `canvas()` reads the same from it. Skipped when
//! `herdr-core` isn't on PATH.

mod common;

use std::time::Duration;

use battleground_hcclient::Machine;
use battleground_state::*;
use common::*;

const L: Machine = Machine::Local;

fn relay() -> Options {
    Options { relay: true, ..Options::default() }
}

fn once(c: &std::sync::Arc<battleground_hcclient::Client>) -> State {
    within(T, State::once(c.clone(), Options::default())).unwrap()
}

/// The canvas reads the same from `bg-sync` as from the region documents,
/// and does read it from there.
fn same(s: &State) -> Option<Canvas> {
    let (old, new) = s.canvas_both();
    new.filter(|n| *n == old)
}

fn ws(name: &str, project: Option<&RegionKey>, x: f64) -> NewRegion {
    let meta = project.map(|p| [(META_PROJECT.to_string(), p.id.clone())].into()).unwrap_or_default();
    NewRegion { name: name.into(), rect: (x, 0.0, 800.0, 500.0), meta, ..NewRegion::default() }
}

/// Projects, workspaces, moves, layout, a rename and a delete through
/// `bgr`'s client (writing the region documents): the app imports each,
/// and both clients read the same canvas from `bg-sync` as from them.
#[test]
fn the_app_imports_and_the_canvas_reads_the_same() {
    let hc = need_hc!();
    let root = Root::new("import");
    let a = Core::new(&root, &hc, "a");
    let c = a.client();
    let bgr = once(&c);
    let alpha = within(T, bgr.create_region(&L, NewRegion { name: "alpha".into(), rect: (0.0, 0.0, 1.0, 1.0), meta: project_meta(), ..NewRegion::default() })).unwrap();
    let w = within(T, bgr.create_region(&L, ws("build", Some(&alpha), 100.0))).unwrap();
    let t1 = cat(&c, L, "w1");
    let t2 = cat(&c, L, "w2");
    let (n1, n2) = (bgr.node_of(&t1).unwrap(), bgr.node_of(&t2).unwrap());
    within(T, bgr.place(&n1, &w, Some((150.0, 40.0)))).unwrap();
    within(T, bgr.place(&n2, &RegionKey::home(L), Some((10.0, 20.0)))).unwrap();
    bgr.set_layout(&n1, LayoutChange::Size { cols: 120, rows: 40 });
    within(T, bgr.flush()).unwrap();

    let (app, _e) = within(T, State::watch(c.clone(), relay())).unwrap();
    until(T, "the app reads it from bg-sync", || same(&app).is_some());
    let v = same(&app).unwrap();
    assert_eq!(v.node(&n1).map(|n| (n.region.clone(), n.pos, n.layout.cols)), Some((Some(w.clone()), Some((150.0, 40.0)), Some(120))));
    assert_eq!(v.project_of(&w), Some(alpha.clone()));
    let bgr = once(&c);
    within(T, bgr.load_all());
    assert!(same(&bgr).is_some(), "bgr reads it too");

    // Changes to the region documents: imported again.
    within(T, bgr.update_region(&w, RegionChange::Name("built".into()))).unwrap();
    within(T, bgr.place(&n2, &w, None)).unwrap();
    until(T, "rename and move imported", || {
        same(&app).is_some_and(|v| v.region(&w).is_some_and(|r| r.name == "built") && v.node(&n2).is_some_and(|n| n.region.as_ref() == Some(&w)))
    });
    // A delete: its members in home, where they were.
    within(T, bgr.delete_region(&w)).unwrap();
    until(T, "delete imported", || {
        same(&app).is_some_and(|v| v.region(&w).is_none() && v.node(&n1).is_some_and(|n| n.region == Some(RegionKey::home(L)) && n.pos == Some((150.0, 40.0))))
    });
    let bgr = once(&c);
    within(T, bgr.load_all());
    assert!(same(&bgr).is_some());
    assert!(app.relay_problems().is_empty(), "{:?}", app.relay_problems());
}

/// b is away when the app starts: a's documents are imported and read
/// from bg-sync; b's are imported once it is back. On b (which didn't add
/// a), `bgr` reads the relayed copy the same as b's own documents: a's
/// regions aren't shown there, as today.
#[test]
fn a_machine_away_at_first_is_imported_when_back() {
    let hc = need_hc!();
    let p = pair("importback", &hc);
    let (ca, cb) = (p.a.client(), p.b.client());
    p.add_b(&ca);
    let on_b = once(&cb);
    let wb = within(T, on_b.create_region(&L, ws("on b", None, 0.0))).unwrap();
    let tb = cat(&cb, L, "wb");
    let nb = on_b.node_of(&tb).unwrap();
    within(T, on_b.place(&nb, &wb, Some((5.0, 6.0)))).unwrap();
    let on_a = once(&ca);
    let wa = within(T, on_a.create_region(&L, ws("on a", None, 0.0))).unwrap();

    p.b.cut();
    until(T, "b down", || ca.machine("b").is_none_or(|m| !m.usable()));
    let (app, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    until(T, "a's imported", || same(&app).is_some_and(|v| v.region(&wa).is_some()));
    assert!(same(&app).unwrap().regions.iter().all(|r| r.key.machine.is_local()), "b wasn't read: not shown, as today");

    p.b.up();
    let b_ws = RegionKey::new(Machine::named("b"), wb.id.clone());
    until(Duration::from_secs(40), "b's imported once back", || {
        same(&app).is_some_and(|v| v.region(&b_ws).is_some() && v.node(&nb).is_some_and(|n| n.region.as_ref() == Some(&b_ws)))
    });
    // The relay carries it to b; b's bgr reads it there.
    until(Duration::from_secs(40), "b reads the relayed copy", || {
        let s = once(&cb);
        within(T, s.load_all());
        same(&s).is_some_and(|v| v.region(&wb).is_some() && v.regions.iter().all(|r| r.key.id != wa.id))
    });
}

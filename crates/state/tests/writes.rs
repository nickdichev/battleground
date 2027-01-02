//! The write switch (docs/plans/sync-engine.md, S5) against isolated
//! herdr-cores: every canvas write goes to this core's `bg-sync`, and the
//! remote case works end to end. Skipped when `herdr-core` isn't on PATH.

mod common;

use std::time::Duration;

use battleground_hcclient::{Client, Machine};
use battleground_state::*;
use common::*;

const L: Machine = Machine::Local;

fn relay() -> Options {
    Options { relay: true, ..Options::default() }
}

fn once(c: &std::sync::Arc<Client>) -> State {
    within(T, State::once(c.clone(), Options::default())).unwrap()
}

fn project(name: &str) -> NewRegion {
    NewRegion { name: name.into(), rect: (0.0, 0.0, 1.0, 1.0), meta: project_meta(), ..NewRegion::default() }
}

fn ws(name: &str, project: &str, x: f64) -> NewRegion {
    NewRegion { name: name.into(), rect: (x, 0.0, 800.0, 500.0), meta: [(META_PROJECT.to_string(), project.to_string())].into(), ..NewRegion::default() }
}

fn shown_in(s: &State, n: &NodeRef) -> Option<RegionKey> {
    s.canvas().node(n)?.region.clone()
}

/// The test that matters (S5): a project and a workspace made on `a` (the
/// app's machine, which added `b`), a terminal on `b`; `a` goes away. On
/// `b`, `bgr` finds its place, lists the regions, makes a workspace in the
/// project and moves its terminal into the workspace made on `a`; when `a`
/// is back, the app shows all of it.
#[test]
fn the_remote_case_end_to_end() {
    let hc = need_hc!();
    let p = pair("remote", &hc);
    let (ca, cb) = (p.a.client(), p.b.client());
    p.add_b(&ca);
    let (app, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    let alpha = within(T, app.create_region(&L, project("alpha"))).unwrap();
    let build = within(T, app.create_region(&L, ws("build", &alpha.id, 100.0))).unwrap();
    let tb = cat(&cb, L, "orch");
    let on_b = once(&cb);
    let nb = on_b.node_of(&tb).unwrap();
    // The relay carries a's copy to b.
    until(Duration::from_secs(30), "b's copy has them", || {
        let s = once(&cb);
        within(T, s.load_all());
        s.canvas().region(&build).is_some()
    });

    // a goes away: no relay, and b's line from a is cut.
    drop(app);
    p.b.cut();
    until(T, "b down from a", || ca.machine("b").is_none_or(|m| !m.usable()));
    // And a's core is stopped (a computer that is off), then restarted.
    let sock = p.a.dir.join("hc.sock");
    assert!(p.a.hc(&["server", "stop"]).status.success());
    until(T, "a's core stopped", || std::os::unix::net::UnixStream::connect(&sock).is_err());

    // On b: where it is (the Inbox), what there is, a new workspace in
    // alpha by name, and a move into the workspace made on a.
    let s = once(&cb);
    within(T, s.load_all());
    assert_eq!(shown_in(&s, &nb), None, "unplaced");
    let list = within(T, s.regions(&L)).unwrap();
    let names: Vec<&str> = list.iter().filter(|r| !r.home).map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["alpha", "build"]);
    assert!(list.iter().all(|r| r.key.machine.is_local() && r.access == Access::Write), "in b's own copy: b's, writable");
    let found = within(T, s.find_region(&L, "alpha")).unwrap();
    assert_eq!(found, alpha);
    let run = within(T, s.create_region(&L, ws("run 42", &alpha.id, 1000.0))).unwrap();
    within(T, s.place(&nb, &within(T, s.find_region(&L, "build")).unwrap(), Some((150.0, 50.0)))).unwrap();
    let s = once(&cb);
    within(T, s.load_all());
    let c = s.canvas();
    assert_eq!(c.node(&nb).and_then(|n| n.region.clone()), Some(build.clone()));
    assert_eq!(c.project_of_node(&nb), Some(alpha.clone()));
    assert_eq!(c.project_of(&run), Some(alpha.clone()));

    // a's core starts again (by the first call) holding its own copy.
    let ca = p.a.client();
    let again = within(T, State::once(ca.clone(), Options::default())).unwrap();
    within(T, again.load_all());
    assert!(again.canvas().region(&build).is_some(), "a's copy survived the restart");
    // a is back: the app merges b's copy and shows it all.
    p.b.up();
    let (app, _e) = within(T, State::watch(ca.clone(), relay())).unwrap();
    until(Duration::from_secs(40), "a shows b's work", || {
        let c = app.canvas();
        c.region(&run).is_some_and(|r| r.name == "run 42")
            && c.project_of(&run) == Some(alpha.clone())
            && c.node(&nb).is_some_and(|n| n.region.as_ref() == Some(&build) && n.pos == Some((150.0, 50.0)))
    });
    // On a, b's terminal is b's.
    let shown = app.canvas().node(&nb).cloned().unwrap();
    assert_eq!(shown.what, NodeWhat::Terminal(battleground_hcclient::Addr::on(Machine::named("b"), tb.id.clone())));
    assert!(app.relay_problems().is_empty(), "{:?}", app.relay_problems());
}

/// Every canvas write lands in this core's `bg-sync` and nowhere else:
/// create, rename, frame, move, layout, a child by its parent, remove,
/// delete (its members in the Inbox where they were). The old documents
/// are never written.
#[test]
fn every_canvas_write_goes_to_bg_sync() {
    let hc = need_hc!();
    let root = Root::new("writes");
    let a = Core::new(&root, &hc, "a");
    let c = a.client();
    let s = once(&c);
    let alpha = within(T, s.create_region(&L, project("alpha"))).unwrap();
    let w = within(T, s.create_region(&L, ws("build", &alpha.id, 100.0))).unwrap();
    assert!(matches!(within(T, s.create_region(&L, ws("build", &alpha.id, 0.0))), Err(Error::NameTaken)));
    let t1 = cat(&c, L, "w1");
    let s = once(&c);
    let n1 = s.node_of(&t1).unwrap();
    within(T, s.place(&n1, &w, Some((150.0, 40.0)))).unwrap();
    s.set_layout(&n1, LayoutChange::Size { cols: 120, rows: 40 });
    within(T, s.flush()).unwrap();
    within(T, s.update_region(&w, RegionChange::Name("built".into()))).unwrap();
    // Grown to the left around its member: it stays where it is.
    within(T, s.update_region(&w, RegionChange::Frame { x: 50.0, y: 0.0, w: 900.0, h: 500.0 })).unwrap();
    let s = once(&c);
    within(T, s.load_all());
    let v = s.canvas().node(&n1).cloned().unwrap();
    assert_eq!((v.region.as_ref(), v.pos, v.layout.cols), (Some(&w), Some((150.0, 40.0)), Some(120)));
    assert_eq!(s.canvas().region(&w).map(|r| (r.name.clone(), r.rect.x)), Some(("built".into(), 50.0)));
    // New refusals: the Inbox has no fields, a project no frame to change,
    // a region's kind can't change. Nothing is sent: exit 1 for `bgr`.
    for (r, ch) in [
        (RegionKey::home(L), RegionChange::Color("#000000".into())),
        (RegionKey::home(L), RegionChange::Meta("note".into(), Some("x".into()))),
        (alpha.clone(), RegionChange::Rect { x: 0.0, y: 0.0, w: 5.0, h: 5.0 }),
        (w.clone(), RegionChange::Meta(META_KIND.into(), Some("x".into()))),
    ] {
        let e = within(T, s.update_region(&r, ch.clone())).unwrap_err();
        assert!(matches!(e, Error::Invalid(_)), "{ch:?}: {e:?}");
    }

    // A child by its parent: the app (a watch client) places it.
    let (app, _e) = within(T, State::watch(c.clone(), Options::default())).unwrap();
    let mut spec = battleground_hcclient::Spec {
        machine: L,
        argv: vec!["sh".into(), "-c".into(), "exec cat".into()],
        size: Some((80, 24)),
        parent: battleground_hcclient::Parent::Of(t1.clone()),
        outlive_parent: true,
        ..Default::default()
    };
    spec.labels.insert("bg".into(), "1".into());
    let child = within(T, c.create(&spec)).unwrap().addr;
    let nc = app.node_of(&child).unwrap();
    until(T, "the child by its parent", || shown_in(&app, &nc) == Some(w.clone()));

    // Removed, then the workspace deleted: its members in the Inbox where they were.
    within(T, s.remove_entry(&nc, &w)).unwrap();
    until(T, "removed", || shown_in(&app, &nc).is_none());
    within(T, s.delete_region(&w)).unwrap();
    until(T, "deleted", || app.canvas().region(&w).is_none() && app.canvas().node(&n1).is_some_and(|n| n.region == Some(RegionKey::home(L)) && n.pos == Some((150.0, 40.0))));
    // Its member moved again: a spot of its own in the Inbox.
    app.set_layout(&n1, LayoutChange::Pos { x: 7.0, y: 8.0 });
    within(T, app.flush()).unwrap();
    until(T, "moved in the Inbox", || app.canvas().node(&n1).is_some_and(|n| n.region == Some(RegionKey::home(L)) && n.pos == Some((7.0, 8.0))));
    for d in ["bg-regions".to_string(), "bg-r-home".to_string(), format!("bg-r-{}", w.id)] {
        assert_eq!(raw(&c, &L, &d), (0, serde_json::Value::Null), "{d}: never written");
    }
}

/// A failed read of this core's `bg-sync` is an error, as a read of an
/// unreadable core is: `regions` and `find_region` never fall back to the
/// frozen old documents (S5 review, non-blocking 2).
#[test]
fn an_unreadable_bg_sync_is_an_error_not_a_stale_listing() {
    let hc = need_hc!();
    let root = Root::new("unreadable");
    let a = Core::new(&root, &hc, "a");
    let c = a.logged_client(&root, false);
    let o = Options { call_timeout: Duration::from_millis(700), ..Options::default() };
    let s = within(T, State::once(c.clone(), o)).unwrap();
    let alpha = within(T, s.create_region(&L, project("alpha"))).unwrap();
    assert_eq!(within(T, s.regions(&L)).unwrap().iter().filter(|r| !r.home).count(), 1);

    // The connection stops answering.
    let pids = std::fs::read_to_string(a.dir.join("local.pids")).unwrap();
    let pids: Vec<&str> = pids.lines().map(str::trim).filter(|p| !p.is_empty()).collect();
    let signal = |sig: &str| {
        for p in &pids {
            let _ = std::process::Command::new("kill").args([sig, p]).status();
        }
    };
    signal("-STOP");
    let got = within(T, s.regions(&L));
    let found = within(T, s.find_region(&L, &alpha.id));
    let placed = within(T, s.load_all_checked());
    signal("-CONT");
    assert!(got.is_err(), "regions served a stale view: {got:?}");
    assert!(found.is_err(), "find_region served a stale view: {found:?}");
    assert!(placed.is_err(), "{placed:?}");
    // Back: it lists again.
    until(T, "lists again", || within(T, s.regions(&L)).is_ok_and(|r| r.iter().any(|r| r.key == alpha)));
}

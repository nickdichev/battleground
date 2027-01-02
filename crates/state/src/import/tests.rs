//! The import's tests: a real-sized scene of today's documents reads the
//! same from the canvas document as from them (parity, with what S5
//! changes), importing twice changes nothing, a core read later is
//! imported then, after a core's first import the copy leads, what can't
//! be imported is recorded, which machines are still to be imported, and
//! what freezes a document.

use super::*;
use crate::canvas::{Access, Canvas, build};
use crate::keys::{Cores, RegionKey, test_machine};
use battleground_hcclient::{Addr, Compat, Link, TerminalInfo};
use serde_json::json;

const L: &str = "11111111111111111111111111111111";
const B: &str = "22222222222222222222222222222222";

fn cores() -> Cores {
    Cores::new(L, [test_machine("box", B)])
}

fn boxm() -> Machine {
    Machine::named("box")
}

fn term(addr: Addr) -> TerminalInfo {
    TerminalInfo {
        addr,
        name: None,
        labels: BTreeMap::from([("bg".to_string(), "1".to_string())]),
        argv: vec![],
        cwd: String::new(),
        state: "live".into(),
        cols: 80,
        rows: 24,
        pid: Some(1),
        title: String::new(),
        status: None,
        status_ms: None,
        foreground: None,
        exit_code: None,
        signal: None,
        reason: None,
        keep: false,
        created_ms: 0,
        finished_ms: None,
        parent: None,
        die_with_parent: false,
        turn: 0,
        reported: false,
        raw: Value::Null,
    }
}

fn src(m: Machine, id: &str, version: u64, ms: u64, value: Value) -> RegionSrc {
    RegionSrc { key: RegionKey::new(m, id), version, value, ms }
}

fn region(name: &str, meta: Value, rect: Option<(f64, f64, f64, f64)>, nodes: Value) -> Value {
    let mut v = json!({"bg": "region", "v": 1, "name": name, "meta": meta, "nodes": nodes, "created": {"ms": 5, "by": "t9", "op": "op1"}});
    if let Some((x, y, w, h)) = rect {
        v["rect"] = json!({"x": x, "y": y, "w": w, "h": h});
    }
    v
}

fn lt(id: &str) -> String {
    format!("t/{L}/{id}")
}

fn bt(id: &str) -> String {
    format!("t/{B}/{id}")
}

/// Today's documents on this computer and on box: projects (one of them a
/// name box has too), workspaces in a project by id and by name, one in a
/// project that isn't there, one of another kind; terminals, cards (one
/// gone), a source's widget with its pins, a source's node on box, an
/// unknown kind; layout fields; a node with entries on both cores (near
/// beats a newer far one; among near ones the newer); box's terminal in
/// this computer's `home`; a `home` with a color; box's empty `home`.
fn scene() -> Vec<RegionSrc> {
    let home = json!({"bg": "region", "v": 1, "color": "#112233", "meta": {"note": "x"}, "nodes": {
        lt("t2"): {"x": 1, "y": 2, "placed": 3},
        bt("t9"): {"x": 5, "y": 5, "placed": 6},
        lt("t4"): {"x": 3, "y": 3, "placed": 4},
        "unit/1": {"x": 7, "y": 8, "label": "u"},
    }});
    let alpha = region(
        "alpha",
        json!({"kind": "project"}),
        Some((0.0, 0.0, 1.0, 1.0)),
        json!({
            lt("t1"): {"x": 5, "y": 6, "placed": 10, "cols": 90, "rows": 30, "font": 13.5, "label": "one"},
            "s/portal/widget/w1": {"x": 40, "y": 60, "placed": 5, "w": 900, "h": 400, "filter": "red", "label": "widget · portal",
                "items": {"agent/x": {"x": 1, "y": 2, "at": 3}, "agent/y": {"x": 4.5, "y": -2, "at": 9}}},
        }),
    );
    let mut alpha = alpha;
    alpha["color"] = json!("#aabbcc");
    let in_alpha = region(
        "in alpha",
        json!({"project": "pppppppp"}),
        Some((100.0, 100.0, 500.0, 400.0)),
        json!({
            lt("t3"): {"x": 5, "y": 6, "placed": 7, "min": true, "min_workers": false, "lock_workers": true},
            format!("c/{L}/1"): {"x": 1, "y": 1, "placed": 2},
            format!("c/{L}/9"): {"x": 1, "y": 1, "placed": 2},
            bt("t3"): {"x": 9, "y": 9, "placed": 50},
        }),
    );
    let notes = region("notes", json!({"kind": "notes"}), None, json!({}));
    let by_name = region(
        "by name",
        json!({"project": "alpha"}),
        Some((0.0, 0.0, 300.0, 300.0)),
        json!({
            bt("t3"): {"x": 1, "y": 1, "placed": 60},
            lt("t4"): {"x": 2, "y": 2, "placed": 99},
        }),
    );
    let dangling = region("dangling", json!({"project": "gone1234"}), Some((2000.0, 0.0, 300.0, 300.0)), json!({"s/beads/issue/7": {"x": 2, "y": 3, "placed": 4}}));
    let alpha2 = region("alpha", json!({"kind": "project"}), Some((0.0, 0.0, 1.0, 1.0)), json!({}));
    vec![
        src(Machine::Local, "home", 3, 0, home),
        src(Machine::Local, "pppppppp", 1, 1, alpha),
        src(Machine::Local, "aaaaaaaa", 4, 2, in_alpha),
        src(Machine::Local, "bbbbbbbb", 1, 3, notes),
        src(boxm(), "home", 2, 0, json!({"bg": "region", "v": 1, "nodes": {}})),
        src(boxm(), "cccccccc", 7, 4, by_name),
        src(boxm(), "dddddddd", 1, 5, dangling),
        src(boxm(), "eeeeeeee", 1, 6, alpha2),
    ]
}

fn terms() -> Vec<TerminalInfo> {
    let mut ts: Vec<TerminalInfo> = ["t1", "t2", "t3", "t4", "t5"].iter().map(|t| term(Addr::local(*t))).collect();
    ts.extend(["t3", "t9"].iter().map(|t| term(Addr::on(boxm(), *t))));
    ts
}

fn cards() -> BTreeMap<Machine, Vec<CardData>> {
    BTreeMap::from([(Machine::Local, doc::cards(&json!({"cards": {"1": {"text": "a"}, "2": {"text": "b", "pin": {"t": "t7", "dx": 1, "dy": 1}}}})))])
}

/// What `old` says was read: each machine's index (version 1, listing
/// what was read) and regions.
fn docs_of(srcs: &[RegionSrc]) -> BTreeMap<Machine, Docs> {
    let mut out: BTreeMap<Machine, Docs> = BTreeMap::new();
    for s in srcs {
        let d = out.entry(s.key.machine.clone()).or_insert_with(|| Docs { versions: BTreeMap::from([(keys::INDEX.to_string(), 1)]), listed: Some(BTreeSet::new()) });
        d.versions.insert(s.key.doc(), s.version);
        if !s.key.is_home()
            && let Some(l) = d.listed.as_mut()
        {
            l.insert(s.key.id.clone());
        }
    }
    out
}

fn copy(core: &str) -> LoroDoc {
    let d = LoroDoc::new();
    d.set_peer_id(syncstore::peer_of(core).unwrap()).unwrap();
    d
}

fn import(d: &LoroDoc, c: &Cores, srcs: &[RegionSrc]) {
    let snap = Snapshot { cores: c.clone(), regions: srcs.iter().collect(), terminals: vec![], cards: BTreeMap::new() };
    apply(d, &snap, &docs_of(srcs)).expect("imports");
}

/// Today's canvas as S5 reads it: every project and workspace is in every
/// copy, so this computer's and writable; another machine's Inbox is shown
/// only with a node in it.
fn as_s5(mut c: Canvas) -> Canvas {
    for r in &mut c.regions {
        if !r.home {
            r.key.machine = Machine::Local;
            r.access = Access::Write;
        }
        let k = r.key.clone();
        for n in &mut r.nodes {
            n.region = Some(k.clone());
        }
    }
    c.regions.retain(|r| !r.home || r.key.machine.is_local() || !r.nodes.is_empty());
    // This computer's Inbox is always shown.
    if !c.regions.iter().any(|r| r.home && r.key.machine.is_local()) {
        let key = RegionKey::home(Machine::Local);
        c.regions.push(crate::canvas::RegionView {
            key,
            home: true,
            name: String::new(),
            color: None,
            rect: Rect::HOME,
            meta: BTreeMap::new(),
            access: Access::Write,
            ms: 0,
            created_by: None,
            nodes: vec![],
        });
    }
    c.regions.sort_by(|x, y| (!x.home, x.ms, &x.key).cmp(&(!y.home, y.ms, &y.key)));
    c
}

/// The canvas from the documents (as S5 reads it) and from the canvas
/// document `d`.
fn both(d: &LoroDoc, c: &Cores, srcs: &[RegionSrc]) -> (Canvas, Canvas) {
    let (ts, cs) = (terms(), cards());
    let snap = Snapshot { cores: c.clone(), regions: srcs.iter().collect(), terminals: ts.iter().collect(), cards: cs };
    (as_s5(build(&snap)), sm::canvas(&sm::read(d), &snap))
}

fn same(d: &LoroDoc, c: &Cores, srcs: &[RegionSrc]) -> Canvas {
    let (old, new) = both(d, c, srcs);
    assert_eq!(new, old);
    new
}

fn key(id: &str) -> RegionKey {
    RegionKey::new(Machine::Local, id)
}

#[test]
fn a_real_scene_reads_the_same_from_the_canvas_document() {
    let srcs = scene();
    let d = copy(L);
    import(&d, &cores(), &srcs);
    let c = same(&d, &cores(), &srcs);
    // What the scene is there for, so a mistake in both isn't missed.
    assert_eq!(c.regions.len(), 7);
    let node = |k: &str| c.node(&NodeRef::parse(k)).unwrap_or_else(|| panic!("{k} shown"));
    assert_eq!(node(&lt("t4")).region, Some(RegionKey::home(Machine::Local)), "near beats a newer far entry");
    assert_eq!(node(&bt("t3")).region, Some(key("cccccccc")), "among near ones the newer");
    assert_eq!(node(&bt("t9")).region, Some(RegionKey::home(Machine::Local)), "in this computer's home");
    assert_eq!(node("s/portal/widget/w1").layout.items.len(), 2);
    assert_eq!(c.region(&RegionKey::home(Machine::Local)).unwrap().color.as_deref(), Some("#112233"));
    assert!(c.region(&RegionKey::home(boxm())).is_none(), "(e) box's empty home isn't shown");
    assert_eq!(c.region(&key("bbbbbbbb")).unwrap().meta.get("kind").map(String::as_str), Some("notes"));
    // (c) Two projects named alpha: a workspace naming it is in the oldest, on every machine.
    assert_eq!(c.project_of(&key("cccccccc")), Some(key("pppppppp")));
    assert_eq!(c.project_of(&key("aaaaaaaa")), Some(key("pppppppp")));

    // Box unreachable, or too old: its projects and workspaces stay writable.
    for link in [Link::Unreachable { since_ms: None, why: None }, Link::Silent { for_ms: 6000 }] {
        let mut b = test_machine("box", B);
        b.link = link;
        let c = same(&d, &Cores::new(L, [b]), &srcs);
        assert_eq!(c.region(&key("cccccccc")).unwrap().access, Access::Write);
    }
    let mut b = test_machine("box", B);
    b.compat = Compat::Unknown;
    same(&d, &Cores::new(L, [b]), &srcs);
}

#[test]
fn importing_twice_changes_nothing() {
    let srcs = scene();
    let d = copy(L);
    import(&d, &cores(), &srcs);
    let (vv, value) = (d.oplog_vv(), d.get_deep_value());
    import(&d, &cores(), &srcs);
    assert_eq!(d.oplog_vv(), vv, "nothing recorded");
    assert_eq!(d.get_deep_value(), value);
    // From a reload too.
    let again = copy(L);
    again.import(&d.export(loro::ExportMode::Snapshot).unwrap()).unwrap();
    import(&again, &cores(), &srcs);
    assert_eq!(again.oplog_vv(), vv);
}

/// Box offline when the app started (not read): this computer's documents
/// are imported; box is imported once read, and then box's regions show,
/// and its newer entry moves a node it shares with this computer.
#[test]
fn a_core_read_later_is_imported_then() {
    let all = scene();
    let mine: Vec<RegionSrc> = all.iter().filter(|s| s.key.machine.is_local()).cloned().collect();
    let mut down = test_machine("box", B);
    down.link = Link::Unreachable { since_ms: None, why: None };
    let offline = Cores::new(L, [down]);
    let d = copy(L);
    import(&d, &offline, &mine);
    let c = same(&d, &offline, &mine);
    assert!(c.region(&key("cccccccc")).is_none());
    assert!(!sm::read(&d).imported.contains_key(B));
    assert_eq!(c.node(&NodeRef::parse(&bt("t3"))).unwrap().region, Some(key("aaaaaaaa")));

    let frozen = |_: &Machine| Some(json!({"bg": "regions", "v": 2}));
    assert_eq!(pending(Some(&sm::read(&d)), &cores(), &docs_of(&all), frozen).into_keys().collect::<Vec<_>>(), vec![boxm()], "box read: to import");
    import(&d, &cores(), &all);
    assert!(pending(Some(&sm::read(&d)), &cores(), &docs_of(&all), frozen).is_empty());
    let c = same(&d, &cores(), &all);
    assert_eq!(c.node(&NodeRef::parse(&bt("t3"))).unwrap().region, Some(key("cccccccc")), "box's newer entry now wins");
}

/// After a core's first import the copy leads: a node moved or taken out
/// there stays so; a later import of the same core only adds the regions
/// it lacks and deletes those the core deleted (its document read `null`;
/// never because a listing left it out). A first import of another core doesn't undo a newer move.
#[test]
fn after_the_first_import_the_copy_leads() {
    let mut srcs = scene();
    let d = copy(L);
    import(&d, &cores(), &srcs);
    let t1 = NodeRef::parse(&lt("t1"));
    let t3 = NodeRef::parse(&lt("t3"));
    // In the copy (S5's writes): t1 into "notes", t3 taken out.
    sm::place(&d, &t1, Some("bbbbbbbb"), Some((10.0, 10.0)), None, 1_000).unwrap();
    sm::unplace(&d, &t3).unwrap();
    // On the old documents (an older client): t1 elsewhere, "notes"
    // unlisted, box's "by name" deleted, a new workspace.
    srcs[1].value["nodes"][lt("t1")]["placed"] = json!(5_000);
    srcs[1].version += 1;
    srcs.remove(3);
    let by_name = srcs.iter_mut().find(|s| s.key.id == "cccccccc").unwrap();
    by_name.value = Value::Null;
    by_name.version += 1;
    srcs.push(src(Machine::Local, "ffffffff", 1, 7, region("later", json!({}), Some((0.0, 0.0, 50.0, 50.0)), json!({lt("t5"): {"x": 1, "y": 1, "placed": 9}}))));
    import(&d, &cores(), &srcs);
    let m = sm::read(&d);
    assert_eq!(m.place[&t1.key()].as_ref().and_then(|p| p.r.as_deref()), Some("bbbbbbbb"), "the copy's move stays");
    assert!(!m.place.contains_key(&t3.key()), "taken out stays out");
    assert!(m.regions["bbbbbbbb"].live(), "no longer read (or listed): never deleted for that");
    assert!(m.regions["cccccccc"].deleted, "its document read null: deleted");
    assert!(m.regions["ffffffff"].live(), "a region the copy lacks is added");
    assert!(!m.place.contains_key(&lt("t5")), "not its nodes: moves are the copy's now");

    // Box's first import, with an older entry for a node the copy moved since.
    let t9 = NodeRef::parse(&bt("t9"));
    let fresh = copy(L);
    let mine: Vec<RegionSrc> = scene().into_iter().filter(|s| s.key.machine.is_local()).collect();
    import(&fresh, &cores(), &mine);
    sm::place(&fresh, &t9, Some("aaaaaaaa"), None, None, 7).unwrap();
    let theirs: Vec<RegionSrc> = scene()
        .into_iter()
        .map(|mut s| {
            if s.key.machine == boxm() && s.key.is_home() {
                s.value["nodes"] = json!({bt("t9"): {"x": 1, "y": 1, "placed": 6}});
            }
            s
        })
        .collect();
    import(&fresh, &cores(), &theirs);
    assert_eq!(sm::read(&fresh).place[&t9.key()].as_ref().and_then(|p| p.r.as_deref()), Some("aaaaaaaa"), "the newer move stays");
}

/// Which machines are still to be imported: those with no record in the
/// copy, or whose index isn't frozen yet; one whose index isn't ours is
/// never waited for, nor one whose core id isn't unique.
#[test]
fn what_is_still_to_be_imported() {
    let srcs = scene();
    let d = copy(L);
    let docs = docs_of(&srcs);
    let ix = |v: Value| move |_: &Machine| Some(v.clone());
    let frozen = json!({"bg": "regions", "v": 2});
    assert_eq!(pending(Some(&sm::read(&d)), &cores(), &docs, ix(frozen.clone())).len(), 2, "no record");
    import(&d, &cores(), &srcs);
    let m = sm::read(&d);
    assert!(pending(Some(&m), &cores(), &docs, ix(frozen)).is_empty(), "recorded and frozen");
    assert_eq!(pending(Some(&m), &cores(), &docs, ix(json!({"bg": "regions", "v": 1}))).len(), 2, "not frozen yet");
    assert_eq!(pending(Some(&m), &cores(), &docs, |_| None).len(), 2, "its index not read");
    assert!(pending(Some(&m), &cores(), &docs, ix(json!({"bg": "cards", "v": 1}))).is_empty(), "not ours: nothing to wait for");
    let dup = Cores::new(L, [test_machine("box", B), test_machine("box2", B)]);
    assert_eq!(pending(None, &dup, &docs, |_| None).into_keys().collect::<Vec<_>>(), vec![Machine::Local]);
}

/// A region id two cores both have, or a region whose kind changed, can't
/// be imported: the record says so, and the first core's stays.
#[test]
fn what_cant_be_imported_is_recorded() {
    let mut srcs = scene();
    srcs.push(src(boxm(), "aaaaaaaa", 1, 9, region("clash", json!({}), Some((0.0, 0.0, 10.0, 10.0)), json!({}))));
    let d = copy(L);
    import(&d, &cores(), &srcs);
    let m = sm::read(&d);
    assert!(m.imported[B].partial && !m.imported[L].partial);
    assert_eq!(m.regions["aaaaaaaa"].name, "in alpha", "the first core's stays");

    let mut srcs = scene();
    let d = copy(L);
    import(&d, &cores(), &srcs);
    srcs[3].value["meta"] = json!({"kind": "project"});
    srcs[3].version += 1;
    import(&d, &cores(), &srcs);
    assert!(sm::read(&d).imported[L].partial);
}

/// (d) A project whose frame isn't at the origin: its nodes are made
/// absolute, and show where they did; the project's own frame is still
/// listed as it was (`region list`), and not used to place.
#[test]
fn a_projects_frame_is_made_absolute() {
    let p = region("alpha", json!({"kind": "project"}), Some((100.0, 50.0, 10.0, 10.0)), json!({lt("t1"): {"x": 5, "y": 6, "placed": 1}}));
    let srcs = vec![src(Machine::Local, "pppppppp", 1, 1, p)];
    let d = copy(L);
    import(&d, &cores(), &srcs);
    assert_eq!(sm::read(&d).place[&lt("t1")].as_ref().and_then(|p| p.pos), Some((105.0, 56.0)));
    let new = same(&d, &cores(), &srcs);
    assert_eq!(new.node(&NodeRef::parse(&lt("t1"))).unwrap().pos, Some((105.0, 56.0)));
}

/// What freezes an old document: ours gets `"v": 2` and keeps the rest;
/// an absent index or `home` gets an empty frozen one; a deleted region,
/// one frozen or newer, one not ours, and any other document are left.
#[test]
fn what_freezes_a_document() {
    let r = json!({"bg": "region", "v": 1, "name": "x", "nodes": {"a": 1}});
    assert_eq!(frozen_value("bg-r-aaaaaaaa", &r), Some(json!({"bg": "region", "v": 2, "name": "x", "nodes": {"a": 1}})));
    assert_eq!(frozen_value("bg-regions", &json!({"bg": "regions", "v": 0, "regions": {}})), Some(json!({"bg": "regions", "v": 2, "regions": {}})));
    assert_eq!(frozen_value("bg-regions", &Value::Null), Some(json!({"bg": "regions", "v": 2})));
    assert_eq!(frozen_value("bg-r-home", &Value::Null), Some(json!({"bg": "region", "v": 2})));
    assert_eq!(frozen_value("bg-r-aaaaaaaa", &Value::Null), None, "deleted");
    assert_eq!(frozen_value("bg-r-aaaaaaaa", &json!({"bg": "region", "v": 2})), None, "frozen");
    assert_eq!(frozen_value("bg-r-aaaaaaaa", &json!({"bg": "region", "v": 7})), None, "newer");
    assert_eq!(frozen_value("bg-r-aaaaaaaa", &json!({"bg": "cards", "v": 1})), None, "not ours");
    assert_eq!(frozen_value("bg-cards", &json!({"bg": "cards", "v": 1})), None, "not a region document");
    assert!(settled(&json!({"bg": "regions", "v": 2})) && settled(&json!([1])) && !settled(&json!({"bg": "regions", "v": 1})) && !settled(&Value::Null));
}

/// (f) What a relay round costs with a real-sized imported canvas: 20
/// projects, 100 workspaces and 1,000 nodes (terminals with layout fields,
/// widgets with pins) on two cores. `cargo test -p battleground-state
/// --release --lib relay_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, run by hand in release"]
fn relay_cost_of_an_imported_canvas() {
    use std::time::Instant;
    // Core ids whose halves differ, so the two peer ids do.
    const LA: &str = "0123456789abcdef0000000000000001";
    const LB: &str = "fedcba98765432100000000000000002";
    let cores2 = Cores::new(LA, [test_machine("box", LB)]);
    let mut srcs = Vec::new();
    let mut n = 0;
    for (m, core) in [(Machine::Local, LA), (boxm(), LB)] {
        for p in 0..10 {
            let pid = format!("p{core:.1}{p:06}");
            let mut nodes = serde_json::Map::new();
            for i in 0..20 {
                n += 1;
                nodes.insert(
                    format!("t/{core}/t{n}"),
                    json!({"x": i * 10, "y": p * 7, "placed": 1_700_000_000_000u64 + n, "cols": 120, "rows": 40, "font": 13.0, "label": format!("worker {n} · box")}),
                );
            }
            srcs.push(src(m.clone(), &pid, 3, p, region(&format!("project {p}"), json!({"kind": "project"}), Some((0.0, 0.0, 1.0, 1.0)), Value::Object(nodes))));
            for w in 0..5 {
                let mut nodes = serde_json::Map::new();
                for i in 0..((1000 - 400) / 100) {
                    n += 1;
                    nodes.insert(
                        format!("t/{core}/t{n}"),
                        json!({"x": i * 10, "y": w * 7, "placed": 1_700_000_000_000u64 + n, "cols": 100, "rows": 30, "min": false, "label": format!("agent {n} · box")}),
                    );
                }
                let items: serde_json::Map<String, Value> = (0..20).map(|k| (format!("agent/a{k}"), json!({"x": k, "y": k, "at": k}))).collect();
                nodes.insert(format!("s/portal/widget/{core:.1}{p}{w}"), json!({"x": 0, "y": 0, "placed": 5, "w": 900, "h": 400, "filter": "red", "items": items}));
                n += 1;
                let id = format!("w{core:.1}{p:05}{w}");
                srcs.push(src(
                    m.clone(),
                    &id,
                    5,
                    100 + p * 5 + w,
                    region(&format!("ws {p}.{w}"), json!({"project": pid}), Some((w as f64 * 600.0, 0.0, 500.0, 400.0)), Value::Object(nodes)),
                ));
            }
        }
    }
    let t = Instant::now();
    let a = copy(LA);
    import(&a, &cores2, &srcs);
    let import_ms = t.elapsed().as_secs_f64() * 1e3;
    let snap = a.export(loro::ExportMode::Snapshot).unwrap();
    let env = |d: &LoroDoc, peer: u64| syncstore::envelope("bg-sync", &Value::Null, peer, &d.export(loro::ExportMode::Snapshot).unwrap()).unwrap();
    let (pa, pb) = (syncstore::peer_of(LA).unwrap(), syncstore::peer_of(LB).unwrap());
    let va = env(&a, pa);
    // Box's copy: behind by one import (a layout change on every node of one workspace).
    let b = copy(LB);
    b.import(&snap).unwrap();
    let mut moved = srcs.clone();
    for (_, e) in moved[1].value["nodes"].as_object_mut().unwrap().iter_mut() {
        e["cols"] = json!(80);
    }
    moved[1].version += 1;
    import(&a, &cores2, &moved);
    let va2 = env(&a, pa);
    let vb = env(&b, pb);
    let round = |inputs: &[(&str, u64, &Value)]| {
        let ins: Vec<crate::relay::Input> = inputs.iter().map(|(w, p, v)| crate::relay::Input { what: (*w).into(), peer: *p, value: v }).collect();
        let t = Instant::now();
        let m = crate::relay::merge(&ins, &crate::relay::Rule::NEVER);
        (t.elapsed().as_secs_f64() * 1e3, m)
    };
    let (same_ms, m) = round(&[("a", pa, &va), ("b", pb, &env(&b, pb))]);
    assert!(m.copies.iter().all(|c| matches!(c, Ok(crate::relay::Fate::Has))), "{:?}", m.copies);
    let (lacks_ms, m) = round(&[("a", pa, &va2), ("b", pb, &vb)]);
    assert!(matches!(m.copies[1], Ok(crate::relay::Fate::Lacks)));
    let (canvas_ms, nodes) = {
        let t = Instant::now();
        let d = syncstore::load("bg-sync", &va2, pa).unwrap();
        let mm = sm::read(&d);
        let c = sm::canvas(&mm, &Snapshot { cores: cores2.clone(), ..Snapshot::default() });
        (t.elapsed().as_secs_f64() * 1e3, c.regions.iter().map(|r| r.nodes.len()).sum::<usize>())
    };
    let stored = serde_json::to_string(&va2).unwrap().len();
    println!(
        "S4 relay cost: {} regions, {} nodes; stored bg-sync {} KiB (snapshot {} KiB); import {:.1} ms; round, copies the same {:.1} ms; round, one copy lacking one import {:.1} ms (updates {} KiB); load+read+canvas {:.1} ms ({nodes} nodes drawn)",
        srcs.len(),
        n,
        stored.div_ceil(1024),
        snap.len().div_ceil(1024),
        import_ms,
        same_ms,
        lacks_ms,
        m.updates.len().div_ceil(1024),
        canvas_ms,
    );
}

/// What an apply over `srcs` and `docs` (as `old` read them) does to a
/// copy that already imported `scene()`, for the region ids it leaves live.
fn live_after(srcs: &[RegionSrc], docs: &BTreeMap<Machine, Docs>) -> Vec<String> {
    let d = copy(L);
    import(&d, &cores(), &scene());
    let snap = Snapshot { cores: cores(), regions: srcs.iter().collect(), terminals: vec![], cards: BTreeMap::new() };
    apply(&d, &snap, docs).expect("imports");
    let m = sm::read(&d);
    m.projects.iter().chain(m.regions.iter()).filter(|(_, a)| a.live()).map(|(id, _)| id.clone()).collect()
}

/// B1 (the review of S5): a listing never deletes. A stale (older) index
/// that doesn't list a region, its document read live, leaves it live.
#[test]
fn a_stale_listing_does_not_delete_a_live_region() {
    let srcs = scene();
    let all = live_after(&srcs, &docs_of(&srcs));
    let mut docs = docs_of(&srcs);
    for d in docs.values_mut() {
        d.listed.as_mut().unwrap().remove("bbbbbbbb");
    }
    let kept: Vec<RegionSrc> = srcs.iter().filter(|s| s.key.id != "bbbbbbbb").cloned().collect();
    assert_eq!(live_after(&kept, &docs), all, "the stale listing deleted a live region");
}

/// B1: an index that reads `null` (listed: `None`) deletes nothing.
#[test]
fn an_index_read_as_null_deletes_nothing() {
    let srcs = scene();
    let all = live_after(&srcs, &docs_of(&srcs));
    let mut docs = docs_of(&srcs);
    for d in docs.values_mut() {
        d.listed = None;
    }
    let kept: Vec<RegionSrc> = srcs.iter().filter(|s| s.key.is_home()).cloned().collect();
    assert_eq!(live_after(&kept, &docs), all, "a null index deleted regions");
}

/// B1, the positive case: the region's own document reads `null` (version
/// above 0: deleted by an older client), though the index no longer lists
/// it either: deleted.
#[test]
fn a_region_whose_own_document_reads_null_is_deleted_though_unlisted() {
    let mut srcs = scene();
    let mut docs = docs_of(&srcs);
    for d in docs.values_mut() {
        d.listed.as_mut().unwrap().remove("bbbbbbbb");
    }
    let s = srcs.iter_mut().find(|s| s.key.id == "bbbbbbbb").unwrap();
    s.value = Value::Null;
    s.version += 1;
    let live = live_after(&srcs, &docs);
    assert!(!live.contains(&"bbbbbbbb".to_string()), "{live:?}");
    assert!(live.contains(&"aaaaaaaa".to_string()), "{live:?}");
}

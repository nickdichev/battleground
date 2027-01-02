//! The sidebar (`sidemenu.rs`, `sidefold.rs`, `sideorder.rs`,
//! `projects.rs`, `machines.rs`): projects and workspaces made, renamed and
//! deleted, folded and ordered; switching canvases; a machine's canvas and
//! its rings.
//!
//! These are the `sidebar` family of screenshot scenes (`sidemenu`,
//! `sidefold`, `sidefold2`, `sideorder`, `sideorder2`, `projects`,
//! `projects2`, `rings`, `machine`), ported (item 5.7 of docs/plan.md).
//! The view has no `State` here, so a write the user makes is not sent: it is
//! kept (`Harness::take_unsent`) and asserted as data, and the core's answer is
//! a change to the documents (`add_project`, `rename_region`, ...). The
//! `…2` scenes (the next start against the same core) start a `Scene` from
//! the `bg-view` fields the first one wrote (`written_view`). Each test
//! says, at its steps, which scene step it is.
//!
//! What a write does to the view *before it is sent* (a project deleted
//! while on it leaves for the Inbox; a node moved off the canvas) sits
//! behind the `State` in the code and is not reached here: those steps
//! stay screenshot scenes (docs/testing.md, "The scenes").

use battleground_hcclient::Machine;
use gpui::TestAppContext;
use serde_json::json;

use crate::canvas::harness::{Harness, Scene, node_ref, region_key, term};
use crate::canvas::sidemenu::SideItem;
use crate::canvas::writes::Unsent;
use crate::canvas::{sidefold, sideorder};

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// The projects' names in the sidebar, in order.
fn projects(h: &mut Harness) -> Vec<String> {
    h.read(|v| v.projects.iter().map(|p| p.1.clone()).collect())
}

/// The workspaces' names on the canvas on screen.
fn workspaces(h: &mut Harness) -> Vec<String> {
    h.read(|v| v.regions.iter().map(|r| r.label.clone()).collect())
}

fn menu_rows(h: &mut Harness) -> Option<Vec<String>> {
    h.read(|v| v.side_menu_rows())
}

/// The `bg-view` fields written, last write of each name.
fn view_of(h: &mut Harness, key: &str) -> Option<serde_json::Value> {
    h.written_view().get(key).cloned()
}

/// `sidemenu`: a project made; a workspace made, renamed and deleted from
/// the sidebar; a project renamed and its delete armed.
#[gpui::test]
fn the_sidemenu_scene(cx: &mut TestAppContext) {
    // Step 0: a new project is a write; the core's answer is the project in
    // the documents, and the view goes onto its canvas.
    let mut h = Harness::new(cx, Scene::new());
    h.update(|v, cx| v.create_project("   ".into(), cx));
    assert!(h.take_unsent().is_empty(), "a blank name makes no project");
    h.update(|v, cx| v.create_project("alpha".into(), cx));
    assert_eq!(h.take_unsent(), [Unsent::Project { name: "alpha".into() }]);
    h.add_project("alpha");
    h.update(|v, cx| v.switch_to_row(1, cx));
    assert_eq!((h.canvas_name().as_str(), projects(&mut h)), ("alpha", names(&["alpha"])));

    // Step 1: a workspace "api" in the middle of the view; the answer is the box.
    h.update(|v, cx| v.create_workspace("api".into(), cx));
    let made = h.take_unsent();
    assert!(matches!(made.as_slice(), [Unsent::Workspace { name, members, .. }] if name == "api" && members.is_empty()), "{made:?}");
    h.add_workspace("api", (0., 0., 600., 400.), Some("alpha"));
    assert_eq!(workspaces(&mut h), ["api"]);
    let api = region_key("api");

    // Step 2: its menu: rename, show what is in it, delete.
    h.update(|v, _| v.toggle_side_menu(SideItem::Workspace(api.clone()), gpui::point(204., 300.), None));
    assert_eq!(menu_rows(&mut h), Some(names(&["Rename…", "Show what is in it", "Delete workspace"])));

    // Step 3: renaming it in its row: the name is cleared key by key and
    // "billing" typed; nothing is written before Enter.
    h.update(|v, _| v.start_side_rename(SideItem::Workspace(api.clone())));
    assert_eq!(h.read(|v| v.side_rename.as_ref().map(|r| r.text.clone())), Some("api".into()));
    assert_eq!(menu_rows(&mut h), None, "renaming closes the menu");
    h.keys("backspace backspace backspace");
    assert_eq!(h.read(|v| v.side_rename.as_ref().map(|r| r.text.clone())), Some(String::new()));
    h.keys("b i l l i n g");
    assert_eq!(h.read(|v| v.side_rename.as_ref().map(|r| r.text.clone())), Some("billing".into()));
    assert!(h.take_unsent().is_empty());

    // Step 4: Enter writes the new name; the answer is the document with it.
    h.keys("enter");
    assert_eq!(h.take_unsent(), [Unsent::Rename { key: api.clone(), kind: "workspace", name: "billing".into() }]);
    assert!(h.read(|v| v.side_rename.is_none()));
    h.rename_region("api", "billing");
    assert_eq!(workspaces(&mut h), ["billing"]);

    // Step 5: the first × only arms the delete: a warning, the menu open on
    // "Click again to delete", nothing written.
    let at = gpui::point(204., 300.);
    h.update(|v, cx| v.side_delete_click(SideItem::Workspace(api.clone()), at, None, cx));
    assert!(h.take_unsent().is_empty(), "armed, not deleted");
    assert_eq!(h.status(), "Delete workspace \"billing\"? What is in it stays where it is · click again, or Esc");
    assert_eq!(menu_rows(&mut h), Some(names(&["Rename…", "Show what is in it", "Click again to delete"])));

    // Step 6: the second deletes it (a write); the answer removes the box.
    h.update(|v, cx| v.side_delete_click(SideItem::Workspace(api.clone()), at, None, cx));
    assert_eq!(h.take_unsent(), [Unsent::DeleteRegion { key: api.clone(), kind: "workspace" }]);
    assert_eq!(menu_rows(&mut h), None);
    h.remove_region("api");
    assert!(workspaces(&mut h).is_empty());

    // Steps 7–8: the project renamed in its row, " 2" appended, and saved.
    let alpha = region_key("alpha");
    h.update(|v, _| v.start_side_rename(SideItem::Project(alpha.clone())));
    h.keys("space 2");
    assert_eq!(h.read(|v| v.side_rename.as_ref().map(|r| r.text.clone())), Some("alpha 2".into()));
    h.keys("enter");
    assert_eq!(h.take_unsent(), [Unsent::Rename { key: alpha.clone(), kind: "project", name: "alpha 2".into() }]);
    h.rename_region("alpha", "alpha 2");
    assert_eq!(projects(&mut h), ["alpha 2"]);

    // Step 9: two clicks delete the project: one write. (What the view does
    // at once — leaves for the Inbox — is after the `State` check: not
    // reached here; `sidemenu` stays as a scene for it.)
    let at = gpui::point(204., 140.);
    h.update(|v, cx| v.side_delete_click(SideItem::Project(alpha.clone()), at, None, cx));
    assert!(h.take_unsent().is_empty());
    assert!(h.status().starts_with("Delete project \"alpha 2\"? Its terminals and workspaces go to the Inbox"), "{}", h.status());
    h.update(|v, cx| v.side_delete_click(SideItem::Project(alpha.clone()), at, None, cx));
    assert_eq!(h.take_unsent(), [Unsent::DeleteRegion { key: alpha, kind: "project" }]);
}

/// `machine`'s ports: the machine canvas opens over a project's canvas and
/// closes with a project row; a configured machine that cannot be reached
/// says why it is not sampled. (The sampling itself, through the core,
/// stays a scene step.)
#[gpui::test]
fn the_machine_scene(cx: &mut TestAppContext) {
    let scene = Scene::new().project("alpha").terminal(term("in-alpha").inside("alpha")).terminal(term("in-inbox")).show("alpha");
    let mut h = Harness::new(cx, scene);

    // Step 3: the machine canvas over alpha.
    assert_eq!(h.read(|v| v.board.open.clone()), None);
    h.update(|v, _| v.open_machine(Machine::Local));
    assert_eq!(h.read(|v| v.board.open.clone()), Some(Machine::Local));
    // A project row (the Inbox's too) closes it.
    h.update(|v, cx| v.switch_project(None, cx));
    assert_eq!(h.read(|v| v.board.open.clone()), None);
    assert_eq!(h.shown(), ["in-inbox"]);

    // Step 4: opened again, closed by the call the scene made.
    h.update(|v, _| v.open_machine(Machine::Local));
    assert!(h.update(|v, _| v.close_machine()));
    assert!(!h.update(|v, _| v.close_machine()), "closed already");

    // Steps 5–6: a machine hc can't reach (configured, not listed): its board
    // says why it isn't sampled, not "sampling…". Sampled machines say nothing.
    let gone = Machine::named("gone");
    h.update(|v, _| {
        v.machines.insert("gone".into(), crate::canvas::hosts::MachineRow { configured: true, ..Default::default() });
        v.open_machine(Machine::named("gone"));
    });
    assert_eq!(h.read(|v| v.board.open.clone()), Some(gone.clone()));
    assert!(!h.read(|v| v.board.stats.contains_key(&gone)));
    assert_eq!(h.read(|v| v.unsampled_reason_when(&gone, true)), Some("not sampled: not added here".into()));
    assert_eq!(h.read(|v| v.unsampled_reason_when(&Machine::Local, true)), None);
    assert_eq!(h.read(|v| v.unsampled_reason_when(&Machine::Local, false)), Some("not connected to herdr-core".into()));
}

/// `rings`: the sidebar's machine rings are there for a machine with a
/// sample (calm, busy, full, no disk) and not for one without. How they
/// line up is a picture; this is the data behind them.
#[gpui::test]
fn the_rings_scene(cx: &mut TestAppContext) {
    use battleground_hcclient::{Compat, Link, MachineInfo};
    let mut h = Harness::new(cx, Scene::new().project("alpha").terminal(term("a").inside("alpha")).show("alpha"));
    let fake = [("local", 0.12, 0.45, Some(0.3)), ("devbox", 0.55, 0.78, Some(0.62)), ("a-much-longer-name", 0.97, 0.93, Some(0.95)), ("nas", 0.02, 0.2, None)];
    // Nothing sampled yet: no rings for any row.
    assert!(!h.read(|v| v.machine_meter(&Machine::Local).is_some()));
    h.update(|v, _| {
        for (name, cpu, mem, disk) in fake {
            let m = if name == "local" {
                Machine::Local
            } else {
                let info = MachineInfo {
                    name: name.into(),
                    host: name.into(),
                    id: String::new(),
                    version: String::new(),
                    compat: Compat::Ok,
                    link: Link::Connected,
                    target: name.into(),
                    via: false,
                    session: None,
                    temporary: false,
                };
                v.machines.insert(name.into(), crate::canvas::hosts::MachineRow { info: Some(info), ..Default::default() });
                Machine::named(name)
            };
            let gb = 1u64 << 30;
            let frac = |f: f64| ((f * 100.) as u64 * gb / 100, gb);
            let st = v.board.stats.entry(m).or_default();
            st.cpu = [cpu * 0.6, cpu].into_iter().collect();
            st.mem = Some(frac(mem));
            st.disk = disk.map(frac);
            st.ncpu = 8;
            st.os = "Linux".into();
        }
    });
    for (name, cpu, mem, disk) in fake {
        let m = if name == "local" { Machine::Local } else { Machine::named(name) };
        assert!(h.read(|v| v.machine_meter(&m).is_some()), "{name} has rings");
        // What the rings are drawn from, as the app works it out: the newest CPU
        // sample, memory and disk as fractions of their totals, a disk ring only with a disk.
        let [c, mm, d] = h.read(|v| v.meter_fractions(&m)).expect("rings");
        assert!((c.unwrap_or_default() as f64 - cpu as f64).abs() < 0.01, "{name}: cpu {c:?}");
        assert!((mm.unwrap_or_default() as f64 - mem).abs() < 0.01, "{name}: memory {mm:?}");
        assert_eq!(d.is_some(), disk.is_some(), "{name}: a disk ring only with a disk");
        if let (Some(d), Some(want)) = (d, disk) {
            assert!((d as f64 - want).abs() < 0.01, "{name}: disk {d}");
        }
    }
    // Only a CPU sample (memory not read yet) is enough for the rings; an entry
    // with nothing in it is not.
    h.update(|v, _| {
        v.board.stats.entry(Machine::named("cpu-only")).or_default().cpu = [0.3].into_iter().collect();
        v.board.stats.entry(Machine::named("empty")).or_default();
    });
    assert!(h.read(|v| v.machine_meter(&Machine::named("cpu-only")).is_some()));
    assert!(!h.read(|v| v.machine_meter(&Machine::named("empty")).is_some()));
    // A machine with no sample still has none.
    assert!(!h.read(|v| v.machine_meter(&Machine::named("unseen")).is_some()));
    h.draw();
}

/// `sideorder` and `sideorder2`: three projects, the last dragged (real
/// mouse events on the sidebar's rows) onto the first; the order is
/// written, and the next start keeps it.
#[gpui::test]
fn the_sideorder_scenes(cx: &mut TestAppContext) {
    let scene = || Scene::new().project("alpha").project("beta").project("gamma");
    let mut h = Harness::new(cx, scene());
    assert_eq!(projects(&mut h), ["alpha", "beta", "gamma"]);

    // Step 3: rows are the Inbox, alpha, beta, gamma: gamma onto alpha.
    let row = |k: f32| (80., sideorder::INBOX_ROW_Y + k * sideorder::PROJECT_ROW_H);
    h.drag_window(row(3.), row(1.));

    // Step 4: gamma took alpha's place; the order is written as keys.
    assert_eq!(projects(&mut h), ["gamma", "alpha", "beta"]);
    assert_eq!(view_of(&mut h, "sidebar_order"), Some(json!({ "projects": ["r-gamma", "r-alpha", "r-beta"] })));

    // sideorder2: the next start, against the same documents.
    let view = h.written_view();
    let mut h = Harness::new(cx, scene().view(view));
    assert_eq!(projects(&mut h), ["gamma", "alpha", "beta"]);
}

/// `sidefold` and `sidefold2`: a workspace opened to what is in it, a
/// terminal moved into it; sections folded and one moved; a section's menu;
/// a terminal dropped on the Inbox and a workspace on another project; and
/// the next start keeps the folds and the order.
#[gpui::test]
fn the_sidefold_scenes(cx: &mut TestAppContext) {
    let scene = || {
        Scene::new()
            .project("beta")
            .project("alpha")
            .workspace("api", (400., 200., 600., 400.), Some("alpha"))
            .terminal(term("one").at(-200., -100.).inside("alpha"))
            .terminal(term("two").at(500., -100.).inside("alpha"))
            .show("alpha")
    };
    let mut h = Harness::new(cx, scene());
    let api = region_key("api");
    let fold = sidefold::workspace_fold(&api);

    // Step 4: the workspace unfolds (it is folded until toggled: a workspace
    // shows what is in it on request), written; a terminal goes into it.
    assert!(h.read(|v| v.is_folded(&fold)), "a workspace starts folded");
    h.update(|v, cx| v.toggle_fold(&fold, cx));
    assert!(!h.read(|v| v.is_folded(&fold)));
    assert_eq!(view_of(&mut h, "sidebar_fold"), Some(json!({ fold.0.clone(): false })));
    let two = h.id("two");
    h.update(|v, cx| v.move_node_to_region(two, api.clone(), cx));
    assert_eq!(h.take_unsent().last(), Some(&Unsent::MoveToWorkspace { node: node_ref("two"), target: api.clone() }));
    h.move_terminal("two", Some("api"));
    assert_eq!(h.read(|v| v.nodes_in_region(0).len()), 1);

    // Step 5: PROJECTS and MACHINES folded (written), AGENTS moved to the
    // top of the sections (written).
    let folds = [(sidefold::section_fold("machines").0, true), (sidefold::section_fold("projects").0, true)];
    h.update(|v, cx| v.set_folds(&folds, cx));
    assert!(h.read(|v| v.is_folded(&sidefold::section_fold("machines")) && v.is_folded(&sidefold::section_fold("projects"))));
    assert!(!h.read(|v| v.is_folded(&sidefold::section_fold("agents"))));
    let shown: sideorder::Shown = std::rc::Rc::new(sidefold::SECTIONS.iter().map(|s| s.0.to_string()).collect());
    let mut place = sideorder::SideDrag::new("sections", "sections", "agents".into(), "AGENTS");
    place.shown = shown;
    h.update(|v, cx| v.side_nudge(&place, isize::MIN, cx));
    assert_eq!(view_of(&mut h, "sidebar_order"), Some(json!({ "sections": ["agents", "projects", "machines", "workspaces", "widgets", "archived"] })));
    assert_eq!(view_of(&mut h, "sidebar_fold"), Some(json!({ fold.0.clone(): false, "s:machines": true, "s:projects": true })));

    // Step 6: AGENTS' menu, at the top of four sections: it can go down, not up.
    let shown: sideorder::Shown = std::rc::Rc::new(names(&["agents", "projects", "machines", "workspaces"]));
    let mut place = sideorder::SideDrag::new("sections", "sections", "agents".into(), "AGENTS");
    place.shown = shown;
    h.update(|v, _| v.toggle_side_menu(SideItem::Section("agents"), gpui::point(204., 20.), Some(place)));
    assert_eq!(menu_rows(&mut h), Some(names(&["Start agent", "Fold", "Fold the other sections", "Unfold every section", "Move down", "Move to the bottom", "Usual order"])));

    // Step 7: PROJECTS unfolds (written); a terminal dropped on the Inbox row
    // and the workspace on beta are writes.
    h.update(|v, _| v.side_menu = None);
    h.update(|v, cx| v.set_folds(&[(sidefold::section_fold("projects").0, false)], cx));
    let one = h.id("one");
    h.update(|v, cx| v.side_carry(sideorder::Carry::Node(one), sideorder::Carry::Project(None), cx));
    assert_eq!(h.take_unsent().last(), Some(&Unsent::MoveToProject { node: node_ref("one"), project: None }));
    let beta = region_key("beta");
    h.update(|v, cx| v.side_carry(sideorder::Carry::Workspace(api.clone()), sideorder::Carry::Project(Some(beta.clone())), cx));
    assert_eq!(h.take_unsent().last(), Some(&Unsent::MoveWorkspace { key: api.clone(), project: Some(beta) }));

    // Step 8 and sidefold2: the next start reads the folds and the order back.
    let (folds_now, order_now) = h.read(|v| (v.side_fold.to_json(), v.side_order.to_json()));
    assert_eq!(folds_now, json!({ fold.0.clone(): false, "s:machines": true, "s:projects": false }));
    let view = h.written_view();
    let mut h = Harness::new(cx, scene().view(view));
    assert_eq!(h.read(|v| v.side_fold.to_json()), folds_now);
    assert_eq!(h.read(|v| v.side_order.to_json()), order_now);
    assert!(h.read(|v| v.is_folded(&sidefold::section_fold("machines"))));
    assert!(!h.read(|v| v.is_folded(&fold)));
}

/// What `projects_report` printed: the canvas on screen, its camera, what shows.
/// The camera is the one a switch restored: the flight that brings the focus into
/// view (started by the switch, timed by the wall clock) starts from it.
fn report(h: &mut Harness) -> (String, (f32, f32, f32), Vec<String>) {
    let shown = h.shown();
    h.read(|v| {
        (
            v.project_name(v.project.as_ref()),
            {
                let c = v.flight.as_ref().map_or(v.camera, |f| f.from());
                (c.pos.x, c.pos.y, c.zoom)
            },
            shown,
        )
    })
}

/// `projects` and `projects2`: the Inbox and a project with a terminal and
/// a workspace, back and forth (each canvas keeps its camera), a shell moved
/// to the project, its node menu's "Move to project ▸"; and the next start.
#[gpui::test]
fn the_projects_scenes(cx: &mut TestAppContext) {
    let scene = || {
        Scene::new()
            .project("alpha")
            .workspace("api", (400., 200., 600., 400.), Some("alpha"))
            .terminal(term("in-alpha").at(-200., -150.).inside("alpha"))
            .terminal(term("shell").at(0., 0.))
    };
    let mut h = Harness::new(cx, scene());
    h.settle();

    // Step 0: the Inbox and its shell.
    let inbox = report(&mut h);
    assert_eq!((inbox.0.as_str(), inbox.2.as_slice()), ("Inbox", ["shell".to_string()].as_slice()));

    // Steps 1–2: alpha, empty of what the Inbox has; its terminal and workspace.
    h.update(|v, cx| v.switch_to_row(1, cx));
    assert_eq!(report(&mut h).0, "alpha");
    assert_eq!(h.shown(), ["in-alpha"]);
    assert_eq!(workspaces(&mut h), ["api"]);

    // Step 3: a camera to come back to on alpha; the Inbox shows its own.
    h.land();
    h.update(|v, _| v.camera = crate::camera::Camera { pos: gpui::point(-700., -300.), zoom: 0.6 });
    h.update(|v, cx| v.switch_project(None, cx));
    assert_eq!(report(&mut h), inbox, "the Inbox has its own camera");
    assert!(workspaces(&mut h).is_empty(), "alpha's workspace isn't on the Inbox");

    // Step 4: back on alpha, the camera is where it was left.
    let alpha = h.read(|v| v.find_project("alpha")).unwrap();
    h.update(|v, cx| v.switch_project(alpha.clone(), cx));
    assert_eq!(report(&mut h), ("alpha".into(), (-700., -300., 0.6), names(&["in-alpha"])));
    assert_eq!(view_of(&mut h, "project"), Some(json!("r-alpha")));
    let cams = view_of(&mut h, "cameras").unwrap();
    assert_eq!(cams["inbox"]["zoom"], 1.0, "the Inbox's camera is kept too: {cams}");
    assert_eq!(cams["r-alpha"]["x"], -700.0);

    // Step 5: the Inbox's shell moved to alpha: a write; the node menu's
    // "Move to project ▸" is the same call.
    h.update(|v, cx| v.switch_project(None, cx));
    let shell = h.id("shell");
    h.update(|v, cx| v.move_node_to_project(shell, alpha.clone(), cx));
    assert_eq!(h.take_unsent().last(), Some(&Unsent::MoveToProject { node: node_ref("shell"), project: alpha.clone() }));
    // Step 6: the answer is the node in alpha's region: alpha shows both,
    // the Inbox neither.
    h.move_terminal("shell", Some("alpha"));
    assert!(h.shown().is_empty());
    h.update(|v, cx| v.switch_project(alpha.clone(), cx));
    let mut shown = h.shown();
    shown.sort();
    assert_eq!(shown, ["in-alpha", "shell"]);

    // Step 7: the node menu's "Move to project ▸" opens on alpha's newest
    // terminal; Esc goes back to the menu, Esc again closes it.
    let shell = h.id("shell");
    h.update(|v, _| v.open_project_menu(shell));
    assert!(h.read(|v| v.node_menu.is_some()));
    let want: Vec<(String, String)> = vec![("Inbox".into(), String::new()), ("alpha".into(), "✓".into())];
    assert_eq!(h.read(|v| v.menu_titles()), Some((want, 1)), "the projects, the cursor on the one the node is in");
    h.keys("escape");
    // (Without a `State` the menu has no Move rows: they need one.)
    let main = h.read(|v| v.menu_titles()).expect("the menu");
    assert_eq!(
        (main.0.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), main.1),
        (vec!["Rename…", "Text size", "Refit (redraw at its size)", "Close"], 0),
        "the node's own menu again"
    );
    assert!(h.read(|v| v.node_menu.is_some()), "back to the node's menu");
    h.keys("escape");
    assert!(h.read(|v| v.node_menu.is_none()));

    // projects2: the next start reads the project and the cameras back;
    // the Inbox has the camera it had.
    let saved_inbox = view_of(&mut h, "cameras").unwrap()["inbox"].clone();
    let view = h.written_view();
    let mut h = Harness::new(cx, scene().view(view));
    assert_eq!(report(&mut h).0, "alpha");
    assert_eq!(h.read(|v| (v.camera.pos.x, v.camera.pos.y, v.camera.zoom)), (-700., -300., 0.6));
    h.update(|v, cx| v.switch_project(None, cx));
    assert_eq!(report(&mut h).0, "Inbox");
    // (The camera the switch restored: a flight to the focus starts from it.)
    let c = report(&mut h).1;
    let c = (c.0 as f64, c.1 as f64, c.2 as f64);
    assert!(
        (c.0 - saved_inbox["x"].as_f64().unwrap()).abs() < 0.01
            && (c.1 - saved_inbox["y"].as_f64().unwrap()).abs() < 0.01
            && (c.2 - saved_inbox["zoom"].as_f64().unwrap()).abs() < 0.01,
        "the Inbox has the camera it was left with ({saved_inbox}): {c:?}"
    );
}

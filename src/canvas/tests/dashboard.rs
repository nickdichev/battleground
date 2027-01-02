//! The dashboard: a source's widgets saved per canvas (moved, resized,
//! filtered, added), an agent placed on its own, the HUD, a source turned
//! off and on, the menus that add widgets, and Settings' rows from
//! `config.kdl`.
//!
//! These are the `dashboard` family of screenshot scenes (`widgets`,
//! `widgets2`, `prefs`), ported (item 5.7 of docs/plan.md). The source is
//! a `StaticSource` serving the fake fleet the scenes used (not playing:
//! nothing changes unless a test says so). A write is not sent (no
//! `State`): it is kept (`take_unsent`, `written_view`) and asserted as
//! data, and the core's answer is a change to the documents
//! (`Harness::put_entry`). `widgets2`, the next start, is a `Scene` made of
//! what `widgets` wrote. `prefs` gives "the file" to `settings.rs`
//! (`write_file_for_test`, this test's thread only) and reads it again as
//! the two-second watch would (`reload_config`).

use std::sync::Arc;

use battleground_config::Value as Setting;
use battleground_hcclient::Machine;
use battleground_source::StaticSource;
use battleground_state::{LayoutChange, NodeRef};
use gpui::{TestAppContext, point};
use serde_json::json;

use crate::canvas::harness::{Entry, Harness, Scene, entry, region_key};
use crate::canvas::prefs::{From, source_of};
use crate::canvas::sidemenu::SideItem;
use crate::canvas::writes::Unsent;

/// The fake fleet the scenes show, at a fixed time.
fn portal() -> Arc<StaticSource> {
    Arc::new(StaticSource::new("portal", battleground_source::fake::fleet_model(1_800_000_000, 20261225)))
}

/// A widget as drawn: its path, filter, whether it is saved, its width, how
/// many it shows, and the canvas it is on.
#[derive(Debug, PartialEq)]
struct Shown {
    path: String,
    filter: String,
    saved: bool,
    width: f32,
    count: usize,
    canvas: String,
}

fn widgets(h: &mut Harness) -> Vec<Shown> {
    h.read(|v| {
        v.fleet
            .widgets
            .iter()
            .map(|w| Shown {
                path: w.addr.path.clone(),
                filter: w.filter.clone(),
                saved: w.saved,
                width: v.widget_rect(w).map(|r| r.1.width).unwrap_or_default(),
                count: w.count,
                canvas: v.widget_rect(w).map(|r| v.project_name(r.2.as_ref())).unwrap_or_default(),
            })
            .collect()
    })
}

/// The widget at `path`: its header node and frame (corner, size).
fn widget(h: &mut Harness, path: &str) -> (usize, gpui::Point<f32>, gpui::Size<f32>) {
    h.read(|v| {
        let w = v.fleet.widgets.iter().find(|w| w.addr.path == path).unwrap_or_else(|| panic!("no widget {path}"));
        let (p, s, _) = v.widget_rect(w).expect("its frame");
        (w.node, p, s)
    })
}

/// The core's answer to a write of a source's entry: the documents say `e`
/// (kept in `saved`, for the next start).
fn answer(h: &mut Harness, saved: &mut Vec<Entry>, e: Entry) {
    saved.retain(|s| s.path() != e.path());
    saved.push(e.clone());
    h.put_entry(e);
}

/// The writes made since the last call, but the `bg-view` fields.
fn writes(h: &mut Harness) -> Vec<Unsent> {
    h.take_unsent()
}

fn view_of(h: &mut Harness, key: &str) -> Option<serde_json::Value> {
    h.written_view().get(key).cloned()
}

/// The widget fills the canvas part of the window, framed.
fn framed(h: &mut Harness, path: &str) -> bool {
    let (_, p, s) = widget(h, path);
    h.read(|v| {
        let (a, b) = (v.camera.world_to_screen(p), v.camera.world_to_screen(point(p.x + s.width, p.y + s.height)));
        let (vw, vh) = v.last_viewport;
        a.x >= v.sidebar_width() - 1. && a.y >= -1. && b.x <= vw + 1. && b.y <= vh + 1.
    })
}

/// An agent's node on the canvas on screen: whether it sits in a widget.
fn agent_in_widget(h: &mut Harness, path: &str) -> Option<bool> {
    h.read(|v| v.nodes.iter().filter(|n| v.shown(n)).find(|n| matches!(&n.kind, crate::canvas::NodeKind::Source { node } if node.path == path)).map(|n| n.in_widget.is_some()))
}

/// The rows of distinct heights the clusters of the widget at `path` are in.
fn cluster_rows(h: &mut Harness, path: &str) -> usize {
    h.read(|v| {
        let w = v.fleet.widgets.iter().find(|w| w.addr.path == path).expect("the widget");
        let mut ys: Vec<i64> = v.fleet.cluster_boxes.get(&w.addr).map(|b| b.iter().map(|c| c.pos.y.round() as i64).collect()).unwrap_or_default();
        ys.sort();
        ys.dedup();
        ys.len()
    })
}

/// `widgets`: the fleet's widget is on the Inbox first; moved to a
/// "Dashboard" project, where it is saved; the Inbox then has neither
/// widget nor HUD; an agent dragged out is placed on its own; the HUD
/// collapsed; the source off and on; ⌘K → Go to widget; a second,
/// filtered widget; the first resized and filtered; its menu; new
/// terminals locked to this computer; the menus that add widgets.
#[gpui::test]
fn the_widgets_scene(cx: &mut TestAppContext) {
    let mut h = Harness::new(cx, Scene::new().project("Dashboard").source(portal()));
    // The source's entries as the core holds them after each answer.
    let mut saved: Vec<Entry> = Vec::new();

    // Step 0: on the Inbox, the source's widget (not saved: it has no
    // entry) with its agents, and the HUD, since a widget is here.
    let first = widgets(&mut h);
    assert_eq!(first.len(), 1);
    assert_eq!((first[0].path.as_str(), first[0].saved, first[0].canvas.as_str()), ("fleet", false, "Inbox"));
    let agents = first[0].count;
    assert!(agents > 2, "the fleet's agents: {agents}");
    assert_eq!(h.source_nodes().len(), agents + 1, "the widget and each agent");
    assert!(h.read(|v| v.hud_here()));

    // Step 1: the "Dashboard" project on screen (making it is the
    // sidebar's test): empty.
    h.update(|v, cx| v.switch_project(Some(region_key("Dashboard")), cx));
    assert_eq!(h.canvas_name(), "Dashboard");
    assert_eq!(h.source_nodes(), Vec::<String>::new());
    assert!(!h.read(|v| v.hud_here()), "no widget here: no HUD");

    // Step 2: the widget moved here, to the top left of the view (as
    // dragging it or ⋯ → Move to project does): a move to the project.
    let (node, ..) = widget(&mut h, "fleet");
    let at = h.update(|v, cx| {
        let at = v.camera.screen_to_world(point(v.sidebar_width() + 60., 90.));
        let i = v.node_index(node).expect("the widget's node");
        v.nodes[i].pos = at;
        v.move_node_to_project(node, v.project.clone(), cx);
        at
    });
    assert_eq!(writes(&mut h), [Unsent::MoveToProject { node: NodeRef::source("portal", "fleet"), project: Some(region_key("Dashboard")) }]);
    // The core's answer: its entry, here. Saved, on this canvas, with its
    // agents and the HUD.
    answer(&mut h, &mut saved, entry("portal", "fleet").on("Dashboard").at(at.x as f64, at.y as f64));
    let w = widgets(&mut h);
    assert_eq!((w[0].saved, w[0].canvas.as_str(), w[0].count), (true, "Dashboard", agents));
    assert_eq!(h.source_nodes().len(), agents + 1);
    assert!(h.read(|v| v.hud_here()));

    // Step 3: the sidebar's row of it: the camera frames it.
    h.update(|v, cx| v.go_to_block("portal", cx));
    assert_eq!(h.status(), "portal · fleet");
    h.land();
    assert!(framed(&mut h, "fleet"));

    // Step 4: the Inbox has neither the widget nor its agents, nor a HUD.
    h.update(|v, cx| v.switch_project(None, cx));
    assert_eq!(h.source_nodes(), Vec::<String>::new());
    assert!(!h.read(|v| v.hud_here()));

    // Step 5: back on the Dashboard, an agent dragged out of the widget and
    // let go beside it: placed on its own, written as its own entry there.
    h.update(|v, cx| v.switch_project(Some(region_key("Dashboard")), cx));
    writes(&mut h);
    assert_eq!(agent_in_widget(&mut h, "agent/o11y-triage"), Some(true));
    let (_, bpos, bsize) = widget(&mut h, "fleet");
    let out = point(bpos.x + bsize.width + 160., bpos.y + 120.);
    h.update(|v, _| {
        let i = v
            .nodes
            .iter()
            .position(|n| n.in_widget.is_some() && matches!(&n.kind, crate::canvas::NodeKind::Source { node } if node.path == "agent/o11y-triage"))
            .expect("the agent");
        v.nodes[i].pos = point(out.x - v.nodes[i].size.width / 2., out.y - v.nodes[i].size.height / 2.);
        v.save_layout(i);
    });
    assert_eq!(h.status(), "o11y-triage placed on its own (drop it on a portal fleet widget to put it back)");
    let placed = writes(&mut h);
    let [Unsent::Place { node: n, target, at: (x, y) }] = &placed[..] else { panic!("one place written: {placed:?}") };
    assert_eq!((n, target), (&NodeRef::source("portal", "agent/o11y-triage"), &region_key("Dashboard")));
    assert!((*x as f32 - out.x).abs() < 1. && (*y as f32 - out.y).abs() < 1., "its middle, where it was let go: {x},{y} {out:?}");
    assert_eq!(agent_in_widget(&mut h, "agent/o11y-triage"), Some(false));
    assert_eq!(widgets(&mut h)[0].count, agents - 1, "the widget shows the others");
    answer(&mut h, &mut saved, entry("portal", "agent/o11y-triage").on("Dashboard").at(*x, *y));
    assert_eq!(agent_in_widget(&mut h, "agent/o11y-triage"), Some(false), "its entry read back: still on its own");

    // Step 7: the HUD collapsed: saved in `bg-view`.
    h.update(|v, cx| v.set_hud_collapsed(true, cx));
    assert_eq!(view_of(&mut h, "fleet_hud"), Some(json!({"collapsed": true, "on": {}})));

    // Step 8: Settings open.
    h.update(|v, _| v.toggle_settings());
    assert!(h.read(|v| v.fleet.settings_open));

    // Step 9: the source off: not connected, its widgets and agents gone
    // from the canvas (their entries kept), saved in `bg-view`.
    h.update(|v, cx| v.set_source_enabled("portal", false, cx));
    assert_eq!(view_of(&mut h, "sources_off"), Some(json!(["portal"])));
    assert_eq!(widgets(&mut h), []);
    assert_eq!(h.source_nodes(), Vec::<String>::new());
    assert!(h.read(|v| v.fleet.sources.is_empty()));

    // Step 10: on again: the widget where it was, the agent on its own.
    h.update(|v, cx| v.set_source_enabled("portal", true, cx));
    assert_eq!(view_of(&mut h, "sources_off"), Some(json!([])));
    let w = widgets(&mut h);
    assert_eq!((w.len(), w[0].canvas.as_str(), w[0].count), (1, "Dashboard", agents - 1));
    assert_eq!(agent_in_widget(&mut h, "agent/o11y-triage"), Some(false));

    // Steps 11-12: ⌘K → Go to widget, "triage": to the agent on its own.
    h.update(|v, _| v.fleet.settings_open = false);
    h.keys("cmd-k");
    h.type_text("go to widget");
    h.keys("enter");
    h.type_text("triage");
    h.keys("enter");
    assert!(h.read(|v| v.flight.is_some()), "it flies: {}", h.status());
    h.land();
    let on_it = h.read(|v| {
        let n = v.nodes.iter().find(|n| v.shown(n) && matches!(&n.kind, crate::canvas::NodeKind::Source { node } if node.path == "agent/o11y-triage")).expect("the agent");
        let c = v.camera.world_to_screen(point(n.pos.x + n.size.width / 2., n.pos.y + n.size.height / 2.));
        let (vw, vh) = v.last_viewport;
        c.x > v.sidebar_width() && c.x < vw && c.y > 0. && c.y < vh
    });
    assert!(on_it, "the agent is on screen");

    // Step 13: from the Inbox, the sidebar's row of the widget: to its canvas.
    h.update(|v, cx| v.switch_project(None, cx));
    h.update(|v, cx| v.go_to_block("portal", cx));
    assert_eq!(h.canvas_name(), "Dashboard");
    h.land();
    assert!(framed(&mut h, "fleet"));

    // Step 14: a second portal widget here, showing one host's agents.
    writes(&mut h);
    let host = h.read(|v| v.fleet.viz.get("portal").and_then(|z| z.agents.first()).map(|a| a.host.clone()).expect("a host"));
    h.update(|v, cx| v.add_widget("portal", &format!("host:{host}"), cx));
    let added = writes(&mut h);
    let [Unsent::AddWidget { source, project, at: spot, filter }] = &added[..] else { panic!("one widget added: {added:?}") };
    assert_eq!((source.as_str(), project, filter.clone()), ("portal", &Some(region_key("Dashboard")), format!("host:{host}")));
    let (_, fpos, fsize) = widget(&mut h, "fleet");
    let clear = spot.x >= fpos.x + fsize.width || spot.y >= fpos.y + fsize.height;
    assert!(clear, "not on the first widget: {spot:?} {fpos:?} {fsize:?}");
    answer(&mut h, &mut saved, entry("portal", "widget/w2").on("Dashboard").at(spot.x as f64, spot.y as f64).filter(filter));
    let second = widgets(&mut h).into_iter().find(|w| w.path == "widget/w2").expect("the second widget");
    assert_eq!((second.filter.as_str(), second.canvas.as_str()), (filter.as_str(), "Dashboard"));
    let on_host = h.read(|v| v.fleet.viz.get("portal").map(|z| z.agents.iter().filter(|a| a.host == host).count()).unwrap_or(0));
    assert!(second.count >= 1 && second.count <= on_host, "that host's agents: {} of {on_host}", second.count);

    // Step 15: to it.
    let (w2, ..) = widget(&mut h, "widget/w2");
    h.update(|v, cx| v.go_to_widget_node(w2, cx));
    assert_eq!(h.status(), format!("portal · host:{host}"));
    h.land();
    assert!(framed(&mut h, "widget/w2"));

    // Step 16: the first made narrow by its corner: its clusters wrap, and
    // its frame is written.
    let (wnode, pos, size) = widget(&mut h, "fleet");
    h.update(|v, cx| v.go_to_widget_node(wnode, cx));
    h.land();
    let rows_before = cluster_rows(&mut h, "fleet");
    // The corner in the middle of the view (framed, it is under the minimap).
    h.update(|v, _| {
        let (w, hh) = v.last_viewport;
        let c = v.camera.screen_to_world(point(w / 2., hh / 2.));
        v.camera.pos = point(v.camera.pos.x + pos.x + size.width - c.x, v.camera.pos.y + pos.y + size.height - c.y);
    });
    h.drag_world(&[(pos.x + size.width - 5., pos.y + size.height - 5.), (pos.x + 700., pos.y + 500.), (pos.x + 900., pos.y + 400.)], Default::default());
    let framed_write = writes(&mut h);
    let [Unsent::Layout { node: n, saved: true, changes }] = &framed_write[..] else { panic!("one frame written: {framed_write:?}") };
    assert_eq!(n, &NodeRef::source("portal", "fleet"));
    let [LayoutChange::Extent { w: ew, h: eh }, LayoutChange::Filter(None)] = changes[..] else { panic!("its frame, no filter: {changes:?}") };
    assert_eq!(ew, 900.);
    assert!(eh >= 1.);
    // The frame comes from the entry once the core answers (with a
    // `State`, from the write held in `cfg_pending` at once: here the write
    // is not sent, so nothing holds it).
    answer(&mut h, &mut saved, entry("portal", "fleet").on("Dashboard").at(pos.x as f64, pos.y as f64).size(ew, eh));
    assert_eq!(widget(&mut h, "fleet").2.width, 900.);
    assert!(cluster_rows(&mut h, "fleet") > rows_before, "narrower: more rows of clusters");

    // Step 17: ⋯ → Filter… on it: only failures, needing you, or live.
    let all = widgets(&mut h).into_iter().find(|w| w.path == "fleet").expect("fleet").count;
    let addr = h.read(|v| v.fleet.widgets.iter().find(|w| w.addr.path == "fleet").map(|w| w.addr.clone()).expect("fleet"));
    h.update(|v, _| v.set_widget_filter(&addr, "state:failed|needs|live"));
    let filtered = writes(&mut h);
    let [Unsent::Layout { changes, .. }] = &filtered[..] else { panic!("{filtered:?}") };
    assert_eq!(changes, &[LayoutChange::Extent { w: 900., h: eh }, LayoutChange::Filter(Some("state:failed|needs|live".into()))], "the frame kept, the filter");
    answer(&mut h, &mut saved, entry("portal", "fleet").on("Dashboard").at(pos.x as f64, pos.y as f64).size(ew, eh).filter("state:failed|needs|live"));
    let f = widgets(&mut h).into_iter().find(|w| w.path == "fleet").expect("fleet");
    assert_eq!(f.filter, "state:failed|needs|live");
    assert!(f.count < all, "fewer shown: {} of {all}", f.count);

    // Step 18: its ⋯ menu.
    h.update(|v, _| v.toggle_node_menu(wnode));
    let rows = h.read(|v| v.menu_titles()).expect("the menu").0;
    let rows: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(rows, ["Edit filter…", "Add another here", "Remove widget"]);

    // Step 19: new terminals locked to this computer (a MACHINES row's ⌘T).
    h.update(|v, cx| {
        v.node_menu = None;
        v.lock_machine(Some(Machine::Local), cx)
    });
    assert_eq!(h.status(), "New terminals and agents: always on local (click its ⌘T again to follow the focused node)");
    assert_eq!(view_of(&mut h, "new_terminals"), Some(json!("local")));
    assert_eq!(h.read(|v| v.current_machine()), Machine::Local);

    // Step 20: ⌘K → Add widget…: one source, so its filters straight away.
    h.update(|v, _| v.open_add_widget(None));
    let (title, rows) = h.read(|v| v.chooser_rows()).expect("the chooser");
    assert_eq!(title, "Add portal widget showing");
    assert_eq!(rows, ["Everything".to_string(), "state:failed|needs|live".into(), format!("host:{host}"), "Type a filter…".into()], "everything, the filters in use, or one typed");

    // Step 21: the WIDGETS section's menu.
    h.update(|v, _| {
        v.chooser = None;
        v.toggle_side_menu(SideItem::Section("widgets"), point(crate::canvas::panels::SIDEBAR_W + 4., 200.), None)
    });
    let rows = h.read(|v| v.side_menu_rows()).expect("the menu");
    assert_eq!(rows.first().map(String::as_str), Some("Add widget"), "Add widget first: {rows:?}");

    // Step 22: a machine's menu.
    h.update(|v, _| {
        v.side_menu = None;
        v.toggle_side_menu(SideItem::Machine(Machine::Local), point(crate::canvas::panels::SIDEBAR_W + 4., 120.), None)
    });
    // Not connected to herdr-core here, so it offers nothing to start
    // (`machine_problem`); its rows when connected stay the cut-down
    // `widgets` scene's picture.
    assert_eq!(h.read(|v| v.side_menu_rows()), Some(Vec::new()));

    // `widgets2`: the next start, against the same core: the documents as
    // the core now holds them and the `bg-view` fields written.
    let view = h.written_view();
    let mut scene = Scene::new().project("Dashboard").source(portal()).view(view);
    for e in saved {
        scene = scene.entry(e);
    }
    let mut h = Harness::new(h.cx, scene);
    h.update(|v, _| v.size_fleet_nodes());
    // Step 0: it opens on the Dashboard: both widgets there, as sized and
    // filtered; the agent on its own; the HUD collapsed; new terminals
    // still locked to this computer; the source on.
    assert_eq!(h.canvas_name(), "Dashboard");
    let mut w = widgets(&mut h);
    w.sort_by(|a, b| a.path.cmp(&b.path));
    let got: Vec<(&str, &str, bool, &str)> = w.iter().map(|w| (w.path.as_str(), w.filter.as_str(), w.saved, w.canvas.as_str())).collect();
    assert_eq!(got, [("fleet", "state:failed|needs|live", true, "Dashboard"), ("widget/w2", filter.as_str(), true, "Dashboard")]);
    assert_eq!(w[0].width, 900.);
    assert_eq!(agent_in_widget(&mut h, "agent/o11y-triage"), Some(false));
    assert!(h.read(|v| v.fleet.hud_collapsed && v.hud_here()));
    assert_eq!(h.read(|v| v.locked_machine.clone()), Some(Machine::Local));
    assert!(h.read(|v| v.fleet.disabled.is_empty() && v.fleet.sources.len() == 1));
    // Step 1: the sidebar's row of the portal widgets: the first here, framed.
    h.update(|v, cx| v.go_to_block("portal", cx));
    let labels = h.read(|v| v.fleet.widgets.iter().map(|w| w.label.clone()).collect::<Vec<_>>());
    assert!(labels.contains(&h.status()), "{:?} among {labels:?}", h.status());
    h.land();
    let first_here = h.read(|v| v.fleet.widgets.iter().find(|w| w.label == v.status).map(|w| w.addr.path.clone())).expect("the widget flown to");
    assert!(framed(&mut h, &first_here));
    // Step 2: the Inbox: nothing of the source, no HUD.
    h.update(|v, cx| v.switch_project(None, cx));
    assert_eq!(h.source_nodes(), Vec::<String>::new());
    assert!(!h.read(|v| v.hud_here()));
}

/// `prefs`: Settings' rows say where each value comes from (the default,
/// `config.kdl`, or changed here); two changed here and saved for this
/// computer; then the file rewritten (as a Nix switch would) to say one of
/// them too: the watch reads it, and the change made here is dropped.
#[gpui::test]
fn the_prefs_scene(cx: &mut TestAppContext) {
    use battleground_config::settings::find;
    // A reload refreshes the colour scheme, which is the process's; with the default pinned on this
    // thread, `theme::refresh` leaves it alone, so no `switching_lock` is needed.
    crate::theme::pin_default_for_test();
    let file = "managed-by dir=\"~/src/nix-config\"\nterminal focus-new=#false\n";
    crate::settings::write_file_for_test(file);
    let mut h = Harness::new(cx, Scene::new());
    let text = |s: &str| Setting::Text(s.into());
    let from = |key: &str| source_of(find(key).expect("a setting"));

    // Step 0: Settings open; each row's value and where it is from.
    h.update(|v, _| v.toggle_settings());
    assert!(h.read(|v| v.fleet.settings_open));
    assert!(crate::settings::loaded().problems.is_empty(), "{:?}", crate::settings::loaded().problems);
    assert!(crate::settings::file().config.managed_by.is_some(), "managed by Nix: it can be updated from here");
    assert_eq!(from("terminal.focus-new"), (Setting::Bool(false), From::File));
    assert_eq!(from("terminal.on-exit").1, From::Default);
    assert_eq!(from("shell.cwd"), (text("home"), From::Default));

    // Step 1: two changed here: used now, saved in `bg-view` for this
    // computer. A value the file already says is no change.
    h.update(|v, cx| {
        v.set_setting("terminal.on-exit", Some(text("keep")), cx);
        v.set_setting("shell.cwd", Some(text("focused")), cx);
        v.set_setting("terminal.focus-new", Some(Setting::Bool(false)), cx);
    });
    assert_eq!(crate::settings::changes(), [("terminal.on-exit".to_string(), text("keep")), ("shell.cwd".to_string(), text("focused"))]);
    assert_eq!(from("terminal.on-exit"), (text("keep"), From::Here));
    assert_eq!(from("shell.cwd"), (text("focused"), From::Here));
    assert_eq!(from("terminal.focus-new"), (Setting::Bool(false), From::File));
    assert_eq!(crate::settings::get().on_exit, battleground_config::OnExit::Keep);
    assert_eq!(h.written_view().get("settings"), Some(&json!({"terminal.on-exit": "keep", "shell.cwd": "focused"})));

    // Step 2: the file rewritten to say `on-exit="keep"` too; the watch
    // looks every 2 s (the test's clock, moved).
    h.update(|v, cx| v.watch_config(cx));
    crate::settings::write_file_for_test("managed-by dir=\"~/src/nix-config\"\nterminal focus-new=#false on-exit=\"keep\"\n");
    h.cx.executor().advance_clock(std::time::Duration::from_secs(2));
    h.draw();
    // Step 3: the change made here for it is dropped (saved so); the value
    // is the file's now, and the other change stays.
    assert_eq!(crate::settings::changes(), [("shell.cwd".to_string(), text("focused"))]);
    assert_eq!(from("terminal.on-exit"), (text("keep"), From::File));
    assert_eq!(crate::settings::get().on_exit, battleground_config::OnExit::Keep);
    assert_eq!(h.written_view().get("settings"), Some(&json!({"shell.cwd": "focused"})));
}

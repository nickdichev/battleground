//! Pins in a source widget (`docs/design/sources.md`, Widgets): an item
//! dropped inside its widget's frame keeps that place, as an offset from
//! the widget's corner. What is written (`Unsent::Layout` with `ItemAt` or
//! `ItemsCleared`), what a rebuild from the documents draws, the group
//! rule, arranging, several drops saved together, a refused pin write,
//! and the two menu rows. And what a drop outside the frame does: an
//! agent, a decision or a deploy target is placed on its own
//! (`Unsent::Place`; its widgets leave it out, also after a rebuild) and
//! dropped back on its widget rejoins it (`Unsent::Unplace`), as ⋯ → Back
//! in its widgets (and ⌘K) does; a deployment goes back beside its
//! target.

use std::sync::Arc;

use battleground_hcclient::Machine;
use battleground_source::fake::demo_model;
use battleground_source::fakedeploys::deploys_model;
use battleground_source::fakedesk::{DeskActor, desk_items, desk_model};
use battleground_source::{NodeAddr, StaticSource, Update};
use battleground_state::{Change, Error, LayoutChange, NodeRef};
use gpui::{Modifiers, TestAppContext};

use crate::canvas::arrange::Arrangement;
use crate::canvas::harness::{Harness, Scene, entry};
use crate::canvas::writes::Unsent;

type Rect = (f32, f32, f32, f32);

/// The demo queue's four decisions (not its FYI, reminder or snoozed one):
/// the geometry below is worked out for two rows of cards.
fn four_decisions() -> Vec<battleground_source::Item> {
    desk_items().into_iter().filter(|i| i.is_decision() && i.deferred_until.is_none()).collect()
}

/// One widget per source, side by side (`fleet` entries at y = 0),
/// with these pins: (source, item path, x, y).
fn scene(sources: &[&str], pins: &[(&str, &str, f64, f64)]) -> Scene {
    let mut s = Scene::new();
    for &name in sources {
        let src = match name {
            "portal" => StaticSource::new("portal", demo_model()),
            "desk" => StaticSource::new("desk", desk_model(four_decisions(), DeskActor::Person)).with_topic("queue"),
            "deploy" => StaticSource::new("deploy", deploys_model(1_800_000_000.)).with_topic("deploys"),
            _ => panic!("no source {name}"),
        };
        let x = match name {
            "portal" => 0.,
            "desk" => 700.,
            _ => 2500.,
        };
        let mut e = entry(name, "fleet").at(x, 0.);
        for (_, p, x, y) in pins.iter().filter(|p| p.0 == name) {
            e = e.pin(p, *x, *y);
        }
        s = s.source(Arc::new(src)).entry(e);
    }
    s
}

fn open<'a>(cx: &'a mut TestAppContext, sources: &[&str], pins: &[(&str, &str, f64, f64)]) -> Harness<'a> {
    let mut h = Harness::new(cx, scene(sources, pins));
    h.fit_all();
    h.take_unsent();
    h
}

/// `source`'s widget: its node id and frame.
fn frame(h: &mut Harness, source: &str) -> (usize, Rect) {
    h.read(|v| {
        let w = v.fleet.widgets.iter().find(|w| w.addr.source == source).unwrap_or_else(|| panic!("no {source} widget"));
        let (p, s, _) = v.widget_rect(w).expect("its frame");
        (w.node, (p.x, p.y, s.width, s.height))
    })
}

/// The items in `source`'s widget whose path starts with `kind`, in the
/// order they are drawn (top to bottom, left to right): path, node id, rect.
fn items(h: &mut Harness, source: &str, kind: &str) -> Vec<(String, usize, Rect)> {
    h.read(|v| {
        let mut out: Vec<(String, usize, Rect)> = v
            .nodes
            .iter()
            .filter(|n| n.in_widget.as_ref().is_some_and(|w| w.source == source))
            .filter_map(|n| v.source_node_of(n).filter(|a| a.path.starts_with(kind)).map(|a| (a.path.clone(), n.id, (n.pos.x, n.pos.y, n.size.width, n.size.height))))
            .collect();
        out.sort_by(|a, b| a.2.1.total_cmp(&b.2.1).then(a.2.0.total_cmp(&b.2.0)));
        out
    })
}

fn rect_of(h: &mut Harness, id: usize) -> Rect {
    h.read(|v| v.node_index(id).map(|i| (v.nodes[i].pos.x, v.nodes[i].pos.y, v.nodes[i].size.width, v.nodes[i].size.height))).expect("the node")
}

fn middle(r: Rect) -> (f32, f32) {
    (r.0 + r.2 / 2., r.1 + r.3 / 2.)
}

fn near(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.0).abs() < 0.5 && (a.1 - b.1).abs() < 0.5
}

/// The widget writes kept since the last call: (entry, changes).
fn layout_writes(h: &mut Harness) -> Vec<(NodeRef, Vec<LayoutChange>)> {
    let sent = h.take_unsent();
    assert!(
        !sent.iter().any(|u| matches!(u, Unsent::Place { node: NodeRef::Source { path, .. }, .. } if !crate::canvas::widgets::is_widget_path(path))),
        "no item placed on its own: {sent:?}"
    );
    sent.into_iter().filter_map(|u| if let Unsent::Layout { node, changes, .. } = u { Some((node, changes)) } else { None }).collect()
}

/// Drag a node by a point of its header (an agent: its middle) by (dx, dy).
fn drag_by(h: &mut Harness, id: usize, agent: bool, dx: f32, dy: f32) {
    let r = rect_of(h, id);
    let from = if agent { middle(r) } else { (r.0 + 20., r.1 + 6.) };
    h.drag_world(&[from, (from.0 + dx / 2., from.1 + dy / 2.), (from.0 + dx, from.1 + dy)], Modifiers::default());
}

/// Open node `id`'s ⋯ menu and pick the row called `label`.
fn pick(h: &mut Harness, id: usize, label: &str) {
    h.update(|v, _| v.toggle_node_menu(id));
    let rows = h.read(|v| v.menu_titles()).expect("the menu").0;
    let k = rows.iter().position(|r| r.0 == label).unwrap_or_else(|| panic!("no {label:?} in {rows:?}"));
    for _ in 0..k {
        h.keys("down");
    }
    h.keys("enter");
}

fn menu_rows(h: &mut Harness, id: usize) -> Vec<String> {
    h.update(|v, _| v.toggle_node_menu(id));
    let rows = h.read(|v| v.menu_titles()).expect("the menu").0.into_iter().map(|r| r.0).collect();
    h.update(|v, _| v.node_menu = None);
    rows
}

/// The one pin written to `source`'s widget by the last drop.
fn one_pin(h: &mut Harness, source: &str, path: &str) -> (f32, f32) {
    let w = layout_writes(h);
    let [(node, changes)] = &w[..] else { panic!("one write: {w:?}") };
    assert_eq!(node, &NodeRef::source(source, "fleet"));
    let [LayoutChange::ItemAt { path: p, at: Some((x, y)) }] = &changes[..] else { panic!("one pin: {changes:?}") };
    assert_eq!(p, path);
    (*x as f32, *y as f32)
}

#[gpui::test]
fn an_agent_a_decision_and_a_deploy_card_keep_their_pins_across_a_rebuild(cx: &mut TestAppContext) {
    let all = ["portal", "desk", "deploy"];
    let mut pins: Vec<(&str, String, f64, f64)> = Vec::new();
    let mut seen: Vec<(String, (f32, f32))> = Vec::new();
    let (slot0, second) = {
        let mut h = open(cx, &all, &[]);

        // An agent, moved down and right inside its frame: pinned by its middle.
        let (_, fa) = frame(&mut h, "portal");
        let (agent, a_id, ar) = items(&mut h, "portal", "agent/").into_iter().next().expect("an agent");
        let to = (fa.0 + fa.2 - 160., fa.1 + fa.3 - 90.);
        drag_by(&mut h, a_id, true, to.0 - middle(ar).0, to.1 - middle(ar).1);
        let at = one_pin(&mut h, "portal", &agent);
        let now = middle(rect_of(&mut h, a_id));
        assert!(near(now, to), "it stays where it was dropped: {now:?}, dropped at {to:?}");
        assert!(near(now, (fa.0 + at.0, fa.1 + at.1)), "its pin is its middle from the corner: {at:?}");
        assert!(
            h.read(|v| v
                .fleet
                .widgets
                .iter()
                .filter(|w| w.addr.source == "portal")
                .all(|w| !w.clusters.iter().any(|c| c.agents.contains(&NodeAddr::new("portal", agent.as_str()))))),
            "left out of its cluster's box"
        );
        assert!(menu_rows(&mut h, a_id).contains(&"Back to its slot".to_string()));
        pins.push(("portal", agent.clone(), at.0 as f64, at.1 as f64));
        seen.push((agent, now));

        // A decision: pinned, and the next one closes the gap.
        let (_, fd) = frame(&mut h, "desk");
        let desk = items(&mut h, "desk", "item/");
        let (item, d_id, dr) = desk[0].clone();
        let (next, n_id, _) = desk[1].clone();
        let to = (fd.0 + fd.2 - dr.2 - 40., fd.1 + fd.3 - dr.3 - 40.);
        drag_by(&mut h, d_id, false, to.0 - dr.0, to.1 - dr.1);
        let at = one_pin(&mut h, "desk", &item);
        let now = rect_of(&mut h, d_id);
        assert!(near((now.0, now.1), to) && near((now.0, now.1), (fd.0 + at.0, fd.1 + at.1)), "at its pin: {now:?}, {at:?}");
        let gap = rect_of(&mut h, n_id);
        assert!(near((gap.0, gap.1), (dr.0, dr.1)), "{next} took its slot: {gap:?} vs {dr:?}");
        let fd2 = frame(&mut h, "desk").1;
        assert!(fd2.1 + fd2.3 >= now.1 + now.3, "the frame covers the pin: {fd2:?} {now:?}");
        pins.push(("desk", item.clone(), at.0 as f64, at.1 as f64));
        seen.push((item, middle(now)));

        // A deploy target's card.
        let (_, fp) = frame(&mut h, "deploy");
        let (target, t_id, tr) = items(&mut h, "deploy", "target/").into_iter().next().expect("a target");
        let to = (fp.0 + fp.2 - tr.2 - 30., fp.1 + 60.);
        drag_by(&mut h, t_id, false, to.0 - tr.0, to.1 - tr.1);
        let at = one_pin(&mut h, "deploy", &target);
        let now = rect_of(&mut h, t_id);
        assert!(near((now.0, now.1), (fp.0 + at.0, fp.1 + at.1)), "at its pin: {now:?}, {at:?}");
        pins.push(("deploy", target.clone(), at.0 as f64, at.1 as f64));
        seen.push((target, middle(now)));

        // The widgets' menus offer Reset layout now.
        let (fd_id, _) = frame(&mut h, "desk");
        assert!(menu_rows(&mut h, fd_id).contains(&"Reset layout".to_string()));
        ((dr.0, dr.1), next)
    };

    // Opened again from documents holding those pins (a restart): each is
    // where it was, and the flow still closes the gap.
    let written: Vec<(&str, &str, f64, f64)> = pins.iter().map(|(s, p, x, y)| (*s, p.as_str(), *x, *y)).collect();
    let mut h = open(cx, &all, &written);
    for (path, was) in &seen {
        let source = written.iter().find(|p| p.1 == path).map(|p| p.0).expect("its source");
        let (_, _, r) = items(&mut h, source, path).into_iter().find(|i| &i.0 == path).unwrap_or_else(|| panic!("{path} is drawn"));
        assert!(near(middle(r), *was), "{path}: {:?} after the rebuild, {was:?} before", middle(r));
    }
    let (_, _, r) = items(&mut h, "desk", &second).into_iter().next().expect("the second decision");
    assert!(near((r.0, r.1), slot0), "the second decision is in the first slot: {r:?}");
}

#[gpui::test]
fn a_pin_whose_thing_is_not_listed_is_kept_and_not_drawn(cx: &mut TestAppContext) {
    let mut h = open(cx, &["desk"], &[("desk", "item/gone", 900., 2000.)]);
    let (id, f) = frame(&mut h, "desk");
    assert!(f.3 < 1500., "a pin not drawn doesn't stretch the frame: {f:?}");
    assert!(h.read(|v| v.nodes.iter().all(|n| v.source_node_of(n).is_none_or(|a| a.path != "item/gone"))), "not drawn");
    // Still there to reset.
    assert!(menu_rows(&mut h, id).contains(&"Reset layout".to_string()));
}

#[gpui::test]
fn a_dragged_widget_carries_its_pins_and_a_selected_widget_its_selected_items(cx: &mut TestAppContext) {
    let mut h = open(cx, &["desk"], &[("desk", "item/01JD8N0K2A", 600., 560.)]);
    let (wid, f) = frame(&mut h, "desk");
    let (_, pid, pr) = items(&mut h, "desk", "item/01JD8N0K2A").into_iter().next().expect("the pinned decision");
    assert!(near((pr.0, pr.1), (f.0 + 600., f.1 + 560.)), "drawn at its pin: {pr:?} in {f:?}");

    // By its strip: the widget's place is written, nothing for its items.
    h.drag_world(&[(f.0 + 200., f.1 + 10.), (f.0 + 350., f.1 + 110.), (f.0 + 500., f.1 + 210.)], Modifiers::default());
    let sent = h.take_unsent();
    assert!(sent.iter().any(|u| matches!(u, Unsent::Place { node, .. } if *node == NodeRef::source("desk", "fleet"))), "the widget's place: {sent:?}");
    assert!(!sent.iter().any(|u| matches!(u, Unsent::Layout { .. })), "no pin written: {sent:?}");
    let f2 = frame(&mut h, "desk").1;
    assert!(near((f2.0, f2.1), (f.0 + 300., f.1 + 200.)), "moved: {f2:?}");
    let pr2 = rect_of(&mut h, pid);
    assert!(near((pr2.0, pr2.1), (f2.0 + 600., f2.1 + 560.)), "its pin came along: {pr2:?}");

    // The widget and the pinned item selected, dragged by the item: the
    // widget moves and carries it; the item is not dropped on its own.
    h.click_world(f2.0 + 200., f2.1 + 10., Modifiers::shift());
    h.click_world(pr2.0 + 20., pr2.1 + 6., Modifiers::shift());
    assert!(h.read(|v| v.selected.contains(&wid) && v.selected.contains(&pid)), "both selected");
    assert!(!h.read(|v| v.selection_movers()).contains(&pid), "the item rides with its widget");
    h.drag_world(&[(pr2.0 + 20., pr2.1 + 6.), (pr2.0 - 80., pr2.1 + 56.), (pr2.0 - 180., pr2.1 + 106.)], Modifiers::default());
    let sent = h.take_unsent();
    assert!(sent.iter().any(|u| matches!(u, Unsent::Place { node, .. } if *node == NodeRef::source("desk", "fleet"))), "the widget's place: {sent:?}");
    assert!(!sent.iter().any(|u| matches!(u, Unsent::Layout { .. })), "no pin written: {sent:?}");
    let f3 = frame(&mut h, "desk").1;
    assert!(near((f3.0, f3.1), (f2.0 - 200., f2.1 + 100.)), "the widget moved: {f3:?}");
    let pr3 = rect_of(&mut h, pid);
    assert!(near((pr3.0, pr3.1), (f3.0 + 600., f3.1 + 560.)), "the item kept its pin: {pr3:?}");
}

#[gpui::test]
fn lassoed_items_arranged_in_a_row_are_pinned_in_one_write_and_reset_puts_them_back(cx: &mut TestAppContext) {
    let mut h = open(cx, &["desk"], &[]);
    let zoom = h.read(|v| v.camera.zoom);
    assert!(4. / zoom < 12., "the lasso's slack is narrower than the gaps it threads: zoom {zoom}");
    let (wid, _) = frame(&mut h, "desk");
    let desk = items(&mut h, "desk", "item/");
    assert_eq!(desk.len(), 4, "three in the first row, one in the second: {desk:?}");
    let slots: Vec<(f32, f32)> = desk.iter().map(|d| (d.2.0, d.2.1)).collect();
    let (r0, r1, r2, r3) = (desk[0].2, desk[1].2, desk[2].2, desk[3].2);
    assert!(r3.1 > r0.1 + r0.3, "the fourth is under the first");

    // A loop around the second and third and the fourth, not the first,
    // starting on the widget's body between the first and the second.
    let xl = (r0.0 + r0.2 + r1.0) / 2.;
    let ym = (r0.1 + r0.3 + r3.1) / 2.;
    let lasso = [(xl, r1.1 + 48.), (r2.0 + r2.2 / 2., r1.1 + 48.), (r2.0 + r2.2 / 2., ym), (r3.0 + r3.2 / 2., ym), (r3.0 + r3.2 / 2., r3.1 + 190.), (xl, r3.1 + 190.)];
    h.drag_world(&lasso, Modifiers::alt());
    let mut picked = h.read(|v| v.selected.clone());
    picked.sort_unstable();
    let mut want = vec![desk[1].1, desk[2].1, desk[3].1];
    want.sort_unstable();
    assert_eq!(picked, want, "the lasso took the three, not the first nor the widget");

    h.update(|v, _| v.apply_arrangement(Arrangement::Row));
    h.settle();
    let w = layout_writes(&mut h);
    let [(node, changes)] = &w[..] else { panic!("one write: {w:?}") };
    assert_eq!(node, &NodeRef::source("desk", "fleet"));
    let mut paths: Vec<&str> = changes.iter().map(|c| if let LayoutChange::ItemAt { path, at: Some(_) } = c { path.as_str() } else { panic!("only pins: {changes:?}") }).collect();
    paths.sort_unstable();
    let mut want_paths = vec![desk[1].0.as_str(), desk[2].0.as_str(), desk[3].0.as_str()];
    want_paths.sort_unstable();
    assert_eq!(paths, want_paths, "the three, pinned in one write");
    let rects: Vec<Rect> = [desk[1].1, desk[2].1, desk[3].1].iter().map(|&id| rect_of(&mut h, id)).collect();
    assert!(rects.iter().all(|r| (r.1 - rects[0].1).abs() < 0.5), "in a row: {rects:?}");
    // They stay there: drawn again at their pins.
    h.draw();
    let again: Vec<Rect> = [desk[1].1, desk[2].1, desk[3].1].iter().map(|&id| rect_of(&mut h, id)).collect();
    assert_eq!(rects, again);

    // ⋯ → Reset layout: one write that clears the pins, all back in their slots.
    h.update(|v, _| v.clear_selection());
    pick(&mut h, wid, "Reset layout");
    let w = layout_writes(&mut h);
    assert_eq!(w, vec![(NodeRef::source("desk", "fleet"), vec![LayoutChange::ItemsCleared])]);
    let now: Vec<(f32, f32)> = desk.iter().map(|d| rect_of(&mut h, d.1)).map(|r| (r.0, r.1)).collect();
    assert_eq!(now, slots, "back in their slots");
    assert!(!menu_rows(&mut h, wid).contains(&"Reset layout".to_string()), "nothing left to reset");
}

#[gpui::test]
fn back_to_its_slot_and_drops_outside_the_frame(cx: &mut TestAppContext) {
    let mut h = open(cx, &["portal", "desk"], &[("desk", "item/01JD8M3Q7Z", 700., 600.)]);
    let desk = items(&mut h, "desk", "item/");
    let (_, pid, _) = desk.iter().find(|d| d.0 == "item/01JD8M3Q7Z").cloned().expect("the pinned decision");
    let first_slot = desk.iter().filter(|d| d.0 != "item/01JD8M3Q7Z").map(|d| (d.2.0, d.2.1)).next().expect("one in the flow");

    // ⋯ → Back to its slot: its pin taken out, it takes the first slot again.
    pick(&mut h, pid, "Back to its slot");
    let w = layout_writes(&mut h);
    assert_eq!(w, vec![(NodeRef::source("desk", "fleet"), vec![LayoutChange::ItemAt { path: "item/01JD8M3Q7Z".into(), at: None }])]);
    let r = rect_of(&mut h, pid);
    assert!(near((r.0, r.1), first_slot), "back in the first slot: {r:?} {first_slot:?}");
    assert!(h.status().contains("back in its slot"), "{}", h.status());

    // An agent dragged out: placed on its own, as before.
    let (agent, a_id, ar) = items(&mut h, "portal", "agent/").into_iter().next().expect("an agent");
    let to = (575., middle(ar).1);
    drag_by(&mut h, a_id, true, to.0 - middle(ar).0, 0.);
    let sent = h.take_unsent();
    assert!(sent.iter().any(|u| matches!(u, Unsent::Place { node, .. } if *node == NodeRef::source("portal", agent.as_str()))), "placed on its own: {sent:?}");
    assert!(!sent.iter().any(|u| matches!(u, Unsent::Layout { .. })), "it had no pin to take out: {sent:?}");

    // A pinned agent dragged out: placed on its own, and its pin taken out.
    let (_, fa) = frame(&mut h, "portal");
    let (agent, a_id, ar) = items(&mut h, "portal", "agent/").into_iter().next().expect("another agent");
    let inside = (fa.0 + fa.2 - 160., fa.1 + fa.3 - 90.);
    drag_by(&mut h, a_id, true, inside.0 - middle(ar).0, inside.1 - middle(ar).1);
    one_pin(&mut h, "portal", &agent);
    let ar = rect_of(&mut h, a_id);
    drag_by(&mut h, a_id, true, 575. - middle(ar).0, 0.);
    let sent = h.take_unsent();
    assert!(sent.iter().any(|u| matches!(u, Unsent::Place { node, .. } if *node == NodeRef::source("portal", agent.as_str()))), "placed on its own: {sent:?}");
    let unpinned = sent.iter().any(|u| matches!(u, Unsent::Layout { node, changes, .. } if *node == NodeRef::source("portal", "fleet") && changes == &vec![LayoutChange::ItemAt { path: agent.clone(), at: None }]));
    assert!(unpinned, "its pin taken out: {sent:?}");

    // A click on an item (no drag) pins nothing.
    let (_, _, dr) = items(&mut h, "desk", "item/").into_iter().next().expect("a decision");
    h.click_world(dr.0 + 20., dr.1 + 6., Modifiers::default());
    assert_eq!(layout_writes(&mut h), vec![]);
}

/// Move node `id` as a drag would leave it: its top left at `to` (an
/// agent: its middle).
fn put(v: &mut crate::canvas::CanvasView, id: usize, agent: bool, to: (f32, f32)) {
    let i = v.node_index(id).expect("the node");
    let n = &mut v.nodes[i];
    n.pos = if agent { gpui::point(to.0 - n.size.width / 2., to.1 - n.size.height / 2.) } else { gpui::point(to.0, to.1) };
}

fn placed(sent: &[Unsent], source: &str, path: &str) -> bool {
    sent.iter().any(|u| matches!(u, Unsent::Place { node, .. } if *node == NodeRef::source(source, path)))
}

#[gpui::test]
fn an_agent_placed_on_its_own_does_not_lose_the_drops_saved_after_it(cx: &mut TestAppContext) {
    let mut h = open(cx, &["portal", "desk"], &[]);
    let (agent, a_id, ar) = items(&mut h, "portal", "agent/").into_iter().next().expect("an agent");
    let (_, fd) = frame(&mut h, "desk");
    let (item, d_id, dr) = items(&mut h, "desk", "item/").into_iter().next().expect("a decision");
    let to = (fd.0 + fd.2 - dr.2 - 40., fd.1 + fd.3 - dr.3 - 40.);

    // Dropped together, the agent first: out of every frame, and the
    // decision lower and to the right inside its own.
    h.update(|v, _| {
        put(v, a_id, true, (575., middle(ar).1));
        put(v, d_id, false, to);
        v.save_layouts(&[a_id, d_id]);
    });
    let sent = h.take_unsent();
    assert!(placed(&sent, "portal", &agent), "the agent placed on its own: {sent:?}");
    let pinned = sent.iter().any(|u| {
        matches!(u, Unsent::Layout { node, changes, .. } if *node == NodeRef::source("desk", "fleet")
            && matches!(&changes[..], [LayoutChange::ItemAt { path, at: Some(_) }] if *path == item))
    });
    assert!(pinned, "the decision pinned too: {sent:?}");
    let now = rect_of(&mut h, d_id);
    assert!(near((now.0, now.1), to), "the decision stays where it was dropped: {now:?}, dropped at {to:?}");
}

#[gpui::test]
fn two_agents_dragged_out_together_are_both_placed(cx: &mut TestAppContext) {
    let mut h = open(cx, &["portal", "desk"], &[]);
    let agents = items(&mut h, "portal", "agent/");
    let [(a1, id1, r1), (a2, id2, r2), ..] = &agents[..] else { panic!("two agents: {agents:?}") };
    h.update(|v, _| {
        put(v, *id1, true, (575., middle(*r1).1));
        put(v, *id2, true, (575., middle(*r2).1 + 200.));
        v.save_layouts(&[*id1, *id2]);
    });
    let sent = h.take_unsent();
    assert!(placed(&sent, "portal", a1), "the first placed: {sent:?}");
    assert!(placed(&sent, "portal", a2), "the second placed: {sent:?}");
    assert!(h.read(|v| [*id1, *id2].iter().all(|&id| v.node_index(id).is_some_and(|i| v.nodes[i].in_widget.is_none()))), "both out of the widget");
}

#[gpui::test]
fn a_refused_pin_write_puts_the_item_back_in_its_slot(cx: &mut TestAppContext) {
    let mut h = open(cx, &["desk"], &[]);
    let (_, fd) = frame(&mut h, "desk");
    let (item, d_id, dr) = items(&mut h, "desk", "item/").into_iter().next().expect("a decision");
    let to = (fd.0 + fd.2 - dr.2 - 40., fd.1 + fd.3 - dr.3 - 40.);
    drag_by(&mut h, d_id, false, to.0 - dr.0, to.1 - dr.1);
    one_pin(&mut h, "desk", &item);
    assert!(menu_rows(&mut h, d_id).contains(&"Back to its slot".to_string()));

    // The widget's layout write (its `ItemAt`s flushed) is refused.
    let what = format!("layout of {}", NodeRef::source("desk", "fleet"));
    h.update(|v, cx| v.on_changes(vec![Change::WriteFailed { what, error: Error::DidNotHappen { machine: Machine::Local, silent: false } }], cx));
    assert!(h.status().starts_with("Not saved"), "{}", h.status());
    let now = rect_of(&mut h, d_id);
    assert!(near((now.0, now.1), (dr.0, dr.1)), "back in its slot: {now:?}, slot {dr:?}");
    assert!(!menu_rows(&mut h, d_id).contains(&"Back to its slot".to_string()), "not shown as pinned");
    let (wid, _) = frame(&mut h, "desk");
    assert!(!menu_rows(&mut h, wid).contains(&"Reset layout".to_string()), "nothing to reset");
}

/// The node of `source`'s `path` placed on its own (not in a widget):
/// its id, rect and title.
fn loose(h: &mut Harness, source: &str, path: &str) -> Option<(usize, Rect, String)> {
    h.read(|v| {
        v.nodes
            .iter()
            .filter(|n| n.in_widget.is_none() && v.source_node_of(n).is_some_and(|a| a.source == source && a.path == path))
            .map(|n| (n.id, (n.pos.x, n.pos.y, n.size.width, n.size.height), n.title.clone()))
            .next()
    })
}

/// How many things `source`'s widget shows.
fn count(h: &mut Harness, source: &str) -> usize {
    h.read(|v| v.fleet.widgets.iter().find(|w| w.addr.source == source).map(|w| w.count)).expect("the widget")
}

fn title_of(h: &mut Harness, id: usize) -> String {
    h.read(|v| v.node_index(id).map(|i| v.nodes[i].title.clone())).expect("the node")
}

/// Drag node `id` (by a point of its header) so its middle lands at `to`.
fn drag_middle_to(h: &mut Harness, id: usize, to: (f32, f32)) {
    let r = rect_of(h, id);
    drag_by(h, id, false, to.0 - middle(r).0, to.1 - middle(r).1);
}

/// A point between `left`'s widget and `right`'s, on no widget, level
/// with `y`.
fn gap_between(h: &mut Harness, left: &str, right: &str, y: f32) -> (f32, f32) {
    let (_, l) = frame(h, left);
    let (_, r) = frame(h, right);
    assert!(r.0 - (l.0 + l.2) > 60., "a gap between the widgets: {l:?} {r:?}");
    ((l.0 + l.2 + r.0) / 2., y)
}

/// Step 4 of `docs/plans/widget-containers.md`, for a decision (`item/`)
/// or a deploy target (`target/`) of `source`, whose widget stands right
/// of `left`'s: dragged out of its widget it is placed on its own (its
/// own entry, at its corner), its widget leaves it out, and it stays so
/// when the canvas is opened again from the documents; dropped back on
/// its widget, its entry is removed and it is back in the flow.
fn out_and_back(cx: &mut TestAppContext, left: &str, source: &str, kind: &str) {
    let both = [left, source];
    let (path, at, title, size, shown) = {
        let mut h = open(cx, &both, &[]);
        let shown = count(&mut h, source);
        let (path, id, r) = items(&mut h, source, kind).into_iter().next().unwrap_or_else(|| panic!("a {kind} in {source}"));
        let title = title_of(&mut h, id);
        let to = gap_between(&mut h, left, source, middle(r).1);
        drag_middle_to(&mut h, id, to);
        let sent = h.take_unsent();
        let me = NodeRef::source(source, path.as_str());
        let [Unsent::Place { node, at, .. }] = &sent[..] else { panic!("one write, its place: {sent:?}") };
        assert_eq!(node, &me);
        let now = rect_of(&mut h, id);
        assert!(near((now.0, now.1), to_f32(*at)), "its entry is its corner: {at:?}, drawn at {now:?}");
        assert!(near(middle(now), to), "it stays where it was dropped: {now:?}");
        assert!(h.status().contains("placed on its own"), "{}", h.status());
        let (lid, _, ltitle) = loose(&mut h, source, &path).expect("a node of its own");
        assert_eq!((lid, ltitle.as_str()), (id, title.as_str()), "the same node, with its title");
        assert!(items(&mut h, source, &path).is_empty(), "its widget leaves it out");
        assert_eq!(count(&mut h, source), shown - 1, "and does not count it");

        // The core's answer: the documents hold its entry. Nothing moves.
        h.put_entry(entry(source, &path).at(at.0, at.1));
        assert!(near((rect_of(&mut h, id).0, rect_of(&mut h, id).1), to_f32(*at)), "still where it was dropped");
        assert!(items(&mut h, source, &path).is_empty(), "still out of its widget");
        (path, *at, title, (now.2, now.3), shown)
    };

    // Opened again from documents holding that entry (a restart).
    let mut h = Harness::new(cx, scene(&both, &[]).entry(entry(source, &path).at(at.0, at.1)));
    h.fit_all();
    h.take_unsent();
    let (id, r, t) = loose(&mut h, source, &path).expect("drawn on its own after a rebuild");
    assert!(near((r.0, r.1), to_f32(at)), "where its entry says: {r:?} vs {at:?}");
    assert_eq!(((r.2, r.3), t.as_str()), (size, title.as_str()), "its size and title, as in its widget");
    assert!(items(&mut h, source, &path).is_empty(), "its widget leaves it out");
    assert_eq!(count(&mut h, source), shown - 1);

    // Dropped back on its widget: its entry removed, back in the flow.
    let (_, f) = frame(&mut h, source);
    drag_middle_to(&mut h, id, (f.0 + f.2 / 2., f.1 + f.3 / 2.));
    let sent = h.take_unsent();
    let me = NodeRef::source(source, path.as_str());
    assert!(matches!(&sent[..], [Unsent::Unplace { node, .. }] if *node == me), "one write, its entry removed: {sent:?}");
    assert!(loose(&mut h, source, &path).is_none(), "no node of its own");
    assert_eq!(items(&mut h, source, &path).len(), 1, "back in its widget");
    assert_eq!(count(&mut h, source), shown);
    assert!(h.status().contains("back in the"), "{}", h.status());
    // The core's answer: the entry is gone. It stays in the widget.
    h.documents(|c| c.regions.iter_mut().for_each(|g| g.nodes.retain(|n| n.r != me)));
    assert_eq!(items(&mut h, source, &path).len(), 1, "still in its widget");
    assert!(loose(&mut h, source, &path).is_none());
}

fn to_f32(p: (f64, f64)) -> (f32, f32) {
    (p.0 as f32, p.1 as f32)
}

#[gpui::test]
fn a_decision_dragged_out_is_placed_on_its_own_and_dropped_back_rejoins_its_widget(cx: &mut TestAppContext) {
    out_and_back(cx, "portal", "desk", "item/");
}

#[gpui::test]
fn a_deploy_target_dragged_out_is_placed_on_its_own_and_dropped_back_rejoins_its_widget(cx: &mut TestAppContext) {
    out_and_back(cx, "desk", "deploy", "target/");
}

#[gpui::test]
fn a_decision_placed_on_its_own_leaves_its_slot_to_the_next(cx: &mut TestAppContext) {
    let mut h = open(cx, &["portal", "desk"], &[]);
    let desk = items(&mut h, "desk", "item/");
    let ((_, id, r), (next, next_id, _)) = (desk[0].clone(), desk[1].clone());
    let to = gap_between(&mut h, "portal", "desk", middle(r).1);
    drag_middle_to(&mut h, id, to);
    h.take_unsent();
    let now = rect_of(&mut h, next_id);
    assert!(near((now.0, now.1), (r.0, r.1)), "{next} took its slot: {now:?} vs {r:?}");
}

#[gpui::test]
fn a_pinned_decision_dragged_out_is_placed_and_its_pin_taken_out(cx: &mut TestAppContext) {
    let mut h = open(cx, &["portal", "desk"], &[("desk", "item/01JD8M3Q7Z", 700., 600.)]);
    let (_, id, r) = items(&mut h, "desk", "item/01JD8M3Q7Z").into_iter().next().expect("the pinned decision");
    let to = gap_between(&mut h, "portal", "desk", middle(r).1);
    drag_middle_to(&mut h, id, to);
    let sent = h.take_unsent();
    assert!(placed(&sent, "desk", "item/01JD8M3Q7Z"), "placed on its own: {sent:?}");
    let unpinned = sent.iter().any(|u| {
        matches!(u, Unsent::Layout { node, changes, .. } if *node == NodeRef::source("desk", "fleet")
            && changes == &vec![LayoutChange::ItemAt { path: "item/01JD8M3Q7Z".into(), at: None }])
    });
    assert!(unpinned, "its pin taken out: {sent:?}");
}

#[gpui::test]
fn a_deployment_dragged_out_goes_back_beside_its_target(cx: &mut TestAppContext) {
    let mut h = open(cx, &["desk", "deploy"], &[]);
    let (_, id, r) = items(&mut h, "deploy", "deployment/").into_iter().next().expect("a deployment in the fake deploys");
    let to = gap_between(&mut h, "desk", "deploy", middle(r).1);
    drag_middle_to(&mut h, id, to);
    assert_eq!(h.take_unsent().len(), 0, "nothing written");
    h.draw();
    let now = rect_of(&mut h, id);
    assert!(near((now.0, now.1), (r.0, r.1)), "back in its slot: {now:?} vs {r:?}");
    assert!(h.status().contains("a deployment stays beside its target"), "{}", h.status());
}

/// `left` and `source` side by side, with `source`'s `path` placed on its
/// own far below both (its entry read from the documents, as after a
/// restart): the harness and the loose node's id.
fn with_loose<'a>(cx: &'a mut TestAppContext, left: &str, source: &str, path: &str) -> (Harness<'a>, usize) {
    let mut h = Harness::new(cx, scene(&[left, source], &[]).entry(entry(source, path).at(900., 4000.)));
    h.fit_all();
    h.take_unsent();
    let (id, _, _) = loose(&mut h, source, path).unwrap_or_else(|| panic!("{path} drawn on its own"));
    (h, id)
}

/// ⋯ → Back in its widgets on a thing placed on its own, and the same from
/// ⌘K: its entry removed (`Unsent::Unplace`), as a drop on its widget
/// does, without a widget of its source at hand. Shown only on a thing
/// placed on its own.
fn back_in_its_widgets(cx: &mut TestAppContext, left: &str, source: &str, path: &str) {
    let me = NodeRef::source(source, path);
    for from_palette in [false, true] {
        let (mut h, id) = with_loose(cx, left, source, path);
        let shown = count(&mut h, source);
        assert!(menu_rows(&mut h, id).contains(&"Back in its widgets".to_string()), "the row on a loose {path}");
        let (_, other, _) = items(&mut h, source, "").into_iter().next().expect("something in its widget");
        assert!(!menu_rows(&mut h, other).contains(&"Back in its widgets".to_string()), "not on what is in a widget");
        if from_palette {
            h.update(|v, _| v.focused_node = Some(id));
            h.keys("cmd-k");
            h.type_text("placed on its own back in its widgets");
            h.keys("enter");
        } else {
            pick(&mut h, id, "Back in its widgets");
        }
        let sent = h.take_unsent();
        assert!(matches!(&sent[..], [Unsent::Unplace { node, .. }] if *node == me), "one write, its entry removed: {sent:?}");
        assert!(loose(&mut h, source, path).is_none(), "no node of its own");
        assert_eq!(items(&mut h, source, path).len(), 1, "back in its widget");
        assert_eq!(count(&mut h, source), shown + 1, "and counted");
        assert!(h.status().contains("back in the"), "{}", h.status());
    }
}

#[gpui::test]
fn back_in_its_widgets_on_a_loose_decision(cx: &mut TestAppContext) {
    back_in_its_widgets(cx, "portal", "desk", "item/01JD8M3Q7Z");
}

#[gpui::test]
fn back_in_its_widgets_on_a_loose_deploy_target(cx: &mut TestAppContext) {
    let path = {
        let mut h = open(cx, &["desk", "deploy"], &[]);
        items(&mut h, "deploy", "target/").into_iter().next().expect("a target").0
    };
    back_in_its_widgets(cx, "desk", "deploy", &path);
}

#[gpui::test]
fn back_in_its_widgets_on_a_loose_agent(cx: &mut TestAppContext) {
    back_in_its_widgets(cx, "desk", "portal", "agent/o11y-triage");
}

/// A decision placed on its own and then decided (here answered, as the
/// source pushes it) is still drawn, as the desk keeps decided items, but
/// no longer as an open one: faint, its header saying what became of it,
/// its body that instead of the question, no attention; ⋯ → Back in its
/// widgets clears it, and no widget shows it then.
#[gpui::test]
fn a_decision_decided_while_placed_on_its_own_is_drawn_faint_with_its_state(cx: &mut TestAppContext) {
    use crate::theme::Tone;
    let path = "item/01JD8M3Q7Z";
    let desk = Arc::new(StaticSource::new("desk", desk_model(desk_items(), DeskActor::Person)).with_topic("queue"));
    let s = Scene::new()
        .source(Arc::new(StaticSource::new("portal", demo_model())))
        .entry(entry("portal", "fleet").at(0., 0.))
        .source(desk.clone())
        .entry(entry("desk", "fleet").at(700., 0.))
        .entry(entry("desk", path).at(900., 4000.));
    let mut h = Harness::new(cx, s);
    h.fit_all();
    h.take_unsent();
    let (id, _, title) = loose(&mut h, "desk", path).expect("drawn on its own");
    let look = |h: &mut Harness| {
        h.read(|v| {
            let n = &v.nodes[v.node_index(id).expect("the node")];
            (n.title.clone(), n.accent, v.item_attention(n).is_some(), v.item_of(n).and_then(|(_, it)| crate::canvas::desk::decided_text(&it)))
        })
    };
    assert_eq!(look(&mut h), (title.clone(), Tone::Err, true, None), "open and urgent: red, needs the user");
    let shown = count(&mut h, "desk");

    let mut it = desk_items().into_iter().find(|i| i.id == path).expect("the urgent decision");
    it.state = "answered".into();
    desk.apply(Update::Item(Box::new(it)));
    h.draw();
    let (t, tone, attention, body) = look(&mut h);
    assert_eq!(t, format!("{title} · answered"), "its header says it was answered");
    assert_eq!(tone, Tone::TextFaint, "faint, not its urgency's red");
    assert!(!attention, "it no longer needs the user");
    assert!(body.as_deref().is_some_and(|b| b.starts_with("answered · no longer on the desk")), "its body: {body:?}");
    assert!(items(&mut h, "desk", path).is_empty(), "still not in its widget");
    assert_eq!(count(&mut h, "desk"), shown);

    pick(&mut h, id, "Back in its widgets");
    let sent = h.take_unsent();
    assert!(matches!(&sent[..], [Unsent::Unplace { node, .. }] if *node == NodeRef::source("desk", path)), "its entry removed: {sent:?}");
    assert!(loose(&mut h, "desk", path).is_none(), "gone from the canvas");
    assert!(items(&mut h, "desk", path).is_empty(), "and not in the widget: it is decided");
}

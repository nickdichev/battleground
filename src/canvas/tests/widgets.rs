//! A source widget's frame as a node: its corner resizes it, its strip
//! moves it, and what it writes (`Unsent::Layout`, `Unsent::Place`).

use std::sync::Arc;

use battleground_source::{StaticSource, fake::demo_model};
use battleground_state::LayoutChange;
use gpui::{Modifiers, TestAppContext};

use crate::canvas::harness::{Harness, Scene, entry, term};
use crate::canvas::writes::Unsent;
use crate::canvas::{Drag, NodeKind};

/// The fleet widget's node: its id and frame (x, y, w, h).
fn fleet_widget(h: &mut Harness) -> (usize, (f32, f32, f32, f32)) {
    h.read(|v| {
        let n = v.nodes.iter().find(|n| matches!(&n.kind, NodeKind::Source { node } if node.path == "fleet") && v.is_widget_node(n)).expect("the demo's fleet widget");
        (n.id, (n.pos.x, n.pos.y, n.size.width, n.size.height))
    })
}

/// The widget frames written since the last call (`write_widget`): each
/// `Extent` (`None`: a write with none).
fn widget_writes(h: &mut Harness) -> Vec<Option<(f64, f64)>> {
    h.take_unsent().into_iter().filter_map(|u| if let Unsent::Layout { changes, .. } = u { Some(extent(&changes)) } else { None }).collect()
}

fn extent(changes: &[LayoutChange]) -> Option<(f64, f64)> {
    changes.iter().find_map(|c| if let LayoutChange::Extent { w, h } = c { Some((*w, *h)) } else { None })
}

fn opened(cx: &mut TestAppContext) -> Harness<'_> {
    let src = Arc::new(StaticSource::new("portal", demo_model()));
    let mut h = Harness::new(cx, Scene::new().source(src));
    h.fit_all();
    h.take_unsent();
    h
}

#[gpui::test]
fn a_click_on_a_widget_s_corner_writes_nothing_and_keeps_its_frame(cx: &mut TestAppContext) {
    let mut h = opened(cx);
    let (_, (x, y, w, hh)) = fleet_widget(&mut h);
    // Inside the corner but off its very edge: the point a click asks for
    // is smaller than the frame, which the old code then wrote.
    h.click_world(x + w - 20., y + hh - 20., Modifiers::default());
    assert_eq!(widget_writes(&mut h), Vec::<Option<(f64, f64)>>::new(), "a click with no drag writes no Extent");
    assert_eq!(fleet_widget(&mut h).1, (x, y, w, hh), "its frame is as it was");

    // A real drag still writes the size asked for.
    h.drag_world(&[(x + w - 5., y + hh - 5.), (x + w + 100., y + hh + 80.)], Modifiers::default());
    let writes = widget_writes(&mut h);
    assert_eq!(writes.len(), 1, "one write, on mouse-up: {writes:?}");
    let (ww, wh) = writes[0].expect("an Extent");
    assert!((ww as f32 - (w + 100.)).abs() < 0.5 && (wh as f32 - (hh + 80.)).abs() < 0.5, "the corner's point: {ww}x{wh} from {w}x{hh}");
}

#[gpui::test]
fn a_corner_drag_dropped_midway_leaves_the_next_strip_drag_a_move(cx: &mut TestAppContext) {
    let mut h = opened(cx);
    let (id, (x, y, w, hh)) = fleet_widget(&mut h);
    h.press_world(&[(x + w - 5., y + hh - 5.), (x + w + 60., y + hh + 40.)], Modifiers::default());
    assert!(h.read(|v| matches!(v.drag, Some(Drag::Resize { asked: Some(_), .. }))), "resizing");
    // An item of the widget vanishes (a run ends): `remove_node` drops the
    // drag, as a project or split switch does.
    let item = h.read(|v| {
        let i = v.node_index(id).expect("the widget");
        let addr = v.source_node_of(&v.nodes[i]).cloned();
        v.nodes.iter().find(|n| n.in_widget.is_some() && n.in_widget == addr).map(|n| n.id).expect("an item in the widget")
    });
    h.update(|v, _| v.remove_node(item));
    assert!(h.read(|v| v.drag.is_none()), "the drag is dropped");
    h.release_world(x + w + 60., y + hh + 40., Modifiers::default());
    assert_eq!(widget_writes(&mut h), Vec::<Option<(f64, f64)>>::new(), "a dropped resize writes nothing");

    // Now a drag by its strip: a move, saved as a place, not a size.
    let (_, (x, y, w, _)) = fleet_widget(&mut h);
    h.drag_world(&[(x + w / 2., y + 10.), (x + w / 2. + 120., y + 70.)], Modifiers::default());
    let sent = h.take_unsent();
    assert!(!sent.iter().any(|u| matches!(u, Unsent::Layout { .. })), "no Extent: {sent:?}");
    let place = sent.iter().find_map(|u| if let Unsent::Place { node, at, .. } = u { Some((node.clone(), *at)) } else { None });
    let (node, at) = place.unwrap_or_else(|| panic!("its place is written: {sent:?}"));
    assert_eq!(node, battleground_state::NodeRef::source("portal", "fleet"));
    assert!((at.0 as f32 - (x + 120.)).abs() < 0.5 && (at.1 as f32 - (y + 60.)).abs() < 0.5, "where it was dropped: {at:?} from ({x}, {y})");
}

#[gpui::test]
fn a_terminal_drawn_over_a_widget_s_corner_wins_the_click(cx: &mut TestAppContext) {
    let src = Arc::new(StaticSource::new("portal", demo_model()));
    let mut h = Harness::new(cx, Scene::new().source(src).terminal(term("a").at(-2000., -2000.)));
    let (id, (x, y, w, hh)) = fleet_widget(&mut h);
    // The terminal over the widget's corner (as a drag there would leave
    // it), then the widget clicked by its strip: it is last in the node
    // order, yet its grip is drawn under the terminal.
    h.update(|v, _| {
        let t = v.nodes.iter().position(|n| v.term_name(n).as_deref() == Some("a")).expect("terminal a");
        v.nodes[t].pos = gpui::point(x + w - 100., y + hh - 100.);
    });
    h.fit_all();
    h.click_world(x + w / 2., y + 10., Modifiers::default());
    let last = h.read(|v| v.nodes.iter().rposition(|n| v.is_widget_node(n)).map(|i| v.nodes[i].id));
    let term_at = h.read(|v| v.nodes.iter().position(|n| v.term_name(n).as_deref() == Some("a")).expect("terminal a"));
    assert_eq!(last, Some(id));
    assert!(h.read(|v| v.node_index(id).is_some_and(|i| i > term_at)), "the widget is after the terminal in the node order");

    let corner = (x + w - 10., y + hh - 10.);
    assert_eq!(h.read(|v| v.node_at(gpui::point(corner.0, corner.1))), Some(term_at), "the terminal is hit, not the widget's corner");
    h.drag_world(&[corner, (corner.0 + 80., corner.1 + 80.)], Modifiers::default());
    assert_eq!(widget_writes(&mut h), Vec::<Option<(f64, f64)>>::new(), "the widget isn't resized");
    assert_eq!(fleet_widget(&mut h).1, (x, y, w, hh));
    assert_eq!(h.focused().as_deref(), Some("a"), "the terminal has the click");

    // Where nothing covers it, the corner still resizes.
    h.update(|v, _| {
        let t = v.nodes.iter().position(|n| v.term_name(n).as_deref() == Some("a")).expect("terminal a");
        v.nodes[t].pos = gpui::point(x - 2000., y);
    });
    assert_eq!(h.read(|v| v.node_at(gpui::point(corner.0, corner.1)).map(|i| v.nodes[i].id)), Some(id));
}

// The frame as the node, end to end: what the `widgets` screenshot scene
// printed (its steps 16 and 23 to 27) before it was cut down to one step.

/// Two saved widgets on the Inbox, the first (`fleet`) at the origin, the
/// second (`widget/w2`, filtered) to its right.
fn two_widgets(cx: &mut TestAppContext, scene: impl FnOnce(Scene) -> Scene) -> Harness<'_> {
    let src = Arc::new(StaticSource::new("portal", demo_model()));
    let s = Scene::new().source(src).entry(entry("portal", "fleet").at(0., 0.)).entry(entry("portal", "widget/w2").at(1600., 0.).filter("state:live"));
    let mut h = Harness::new(cx, scene(s));
    h.fit_all();
    h.take_unsent();
    h
}

/// The widget at `path`: its node id and frame (x, y, w, h).
fn frame(h: &mut Harness, path: &str) -> (usize, (f32, f32, f32, f32)) {
    h.read(|v| {
        let w = v.fleet.widgets.iter().find(|w| w.addr.path == path).unwrap_or_else(|| panic!("no widget {path}"));
        let (p, s, _) = v.widget_rect(w).expect("its frame");
        (w.node, (p.x, p.y, s.width, s.height))
    })
}

fn overlap(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
    a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
}

#[gpui::test]
fn a_corner_resize_keeps_the_selection(cx: &mut TestAppContext) {
    let mut h = two_widgets(cx, |s| s);
    let (a, (x, y, w, hh)) = frame(&mut h, "fleet");
    let (b, (bx, by, bw, _)) = frame(&mut h, "widget/w2");
    h.click_world(x + w / 2., y + 10., Modifiers::shift());
    h.click_world(bx + bw / 2., by + 10., Modifiers::shift());
    let picked = |h: &mut Harness| h.read(|v| (v.selected.contains(&a), v.selected.contains(&b)));
    assert_eq!(picked(&mut h), (true, true), "both picked by their strips");
    h.drag_world(&[(x + w - 5., y + hh - 5.), (x + w - 200., y + hh + 100.)], Modifiers::default());
    assert_eq!(widget_writes(&mut h).len(), 1, "the resize is written");
    assert_eq!(picked(&mut h), (true, true), "the selection is kept");
}

#[gpui::test]
fn arranged_widgets_do_not_overlap_by_their_frames(cx: &mut TestAppContext) {
    use crate::canvas::arrange::Arrangement;
    let mut h = two_widgets(cx, |s| s);
    let (a, fa) = frame(&mut h, "fleet");
    let (b, fb) = frame(&mut h, "widget/w2");
    // Taller than their strips, so arranging by strips would overlap.
    assert!(fa.3 > 100. && fb.3 > 100., "frames: {fa:?} {fb:?}");
    h.update(|v, _| v.selected = vec![a, b]);
    for how in [Arrangement::Row, Arrangement::Column] {
        h.update(|v, _| v.apply_arrangement(how));
        h.settle();
        let (fa, fb) = (frame(&mut h, "fleet").1, frame(&mut h, "widget/w2").1);
        assert!(!overlap(fa, fb), "{how:?}: {fa:?} {fb:?}");
        let side = match how {
            Arrangement::Row => (fa.1 - fb.1).abs() < 0.5,
            _ => (fa.0 - fb.0).abs() < 0.5,
        };
        assert!(side, "{how:?}: lined up: {fa:?} {fb:?}");
    }
}

#[gpui::test]
fn a_workspace_a_widget_is_dragged_into_holds_its_whole_frame(cx: &mut TestAppContext) {
    let mut h = two_widgets(cx, |s| s.workspace("tray", (3200., 0., 400., 300.), None));
    let (_, (x, y, w, hh)) = frame(&mut h, "widget/w2");
    assert!(w > 400. || hh > 300., "the frame is bigger than the workspace: {w}x{hh}");
    h.fit_all();
    // By its strip, its corner well inside the workspace, its frame not.
    let (to_x, to_y) = (3200. + 100., 0. + 100.);
    h.drag_world(&[(x + 60., y + 10.), (to_x + 30., to_y + 5.), (to_x + 60., to_y + 10.)], Modifiers::default());
    let (_, f) = frame(&mut h, "widget/w2");
    assert!((f.0 - to_x).abs() < 0.5 && (f.1 - to_y).abs() < 0.5, "dropped where it was let go: {f:?}");
    let r = h.read(|v| v.regions.iter().find(|r| r.label == "tray").map(|r| (r.pos.x, r.pos.y, r.size.width, r.size.height))).expect("the workspace");
    let holds = f.0 >= r.0 && f.1 >= r.1 && f.0 + f.2 <= r.0 + r.2 && f.1 + f.3 <= r.1 + r.3;
    assert!(holds, "the workspace {r:?} holds the whole frame {f:?}");
}

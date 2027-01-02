//! A source widget's frame as a node: its corner resizes it, its strip
//! moves it, and what it writes (`Unsent::Widget`, `Unsent::SourcePlace`).

use std::sync::Arc;

use battleground_source::{StaticSource, fake::demo_model};
use gpui::{Modifiers, TestAppContext};

use crate::canvas::harness::{Harness, Scene, term};
use crate::canvas::writes::Unsent;
use crate::canvas::{Drag, NodeKind};

/// The fleet widget's node: its id and frame (x, y, w, h).
fn fleet_widget(h: &mut Harness) -> (usize, (f32, f32, f32, f32)) {
    h.read(|v| {
        let n = v.nodes.iter().find(|n| matches!(&n.kind, NodeKind::Source { node } if node.path == "fleet") && v.is_widget_node(n)).expect("the demo's fleet widget");
        (n.id, (n.pos.x, n.pos.y, n.size.width, n.size.height))
    })
}

/// The widget frames written since the last call (`write_widget`).
fn widget_writes(h: &mut Harness) -> Vec<Option<(f32, f32)>> {
    h.take_unsent().into_iter().filter_map(|u| if let Unsent::Widget { extent, .. } = u { Some(extent) } else { None }).collect()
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
    assert_eq!(widget_writes(&mut h), Vec::<Option<(f32, f32)>>::new(), "a click with no drag writes no Extent");
    assert_eq!(fleet_widget(&mut h).1, (x, y, w, hh), "its frame is as it was");

    // A real drag still writes the size asked for.
    h.drag_world(&[(x + w - 5., y + hh - 5.), (x + w + 100., y + hh + 80.)], Modifiers::default());
    let writes = widget_writes(&mut h);
    assert_eq!(writes.len(), 1, "one write, on mouse-up: {writes:?}");
    let (ww, wh) = writes[0].expect("an Extent");
    assert!((ww - (w + 100.)).abs() < 0.5 && (wh - (hh + 80.)).abs() < 0.5, "the corner's point: {ww}x{wh} from {w}x{hh}");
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
    assert_eq!(widget_writes(&mut h), Vec::<Option<(f32, f32)>>::new(), "a dropped resize writes nothing");

    // Now a drag by its strip: a move, saved as a place, not a size.
    let (_, (x, y, w, _)) = fleet_widget(&mut h);
    h.drag_world(&[(x + w / 2., y + 10.), (x + w / 2. + 120., y + 70.)], Modifiers::default());
    let sent = h.take_unsent();
    assert!(!sent.iter().any(|u| matches!(u, Unsent::Widget { .. })), "no Extent: {sent:?}");
    let place = sent.iter().find_map(|u| if let Unsent::SourcePlace { node, at } = u { Some((node.clone(), *at)) } else { None });
    let (node, at) = place.unwrap_or_else(|| panic!("its place is written: {sent:?}"));
    assert_eq!(node, battleground_state::NodeRef::source("portal", "fleet"));
    assert!((at.0 - (x + 120.)).abs() < 0.5 && (at.1 - (y + 60.)).abs() < 0.5, "where it was dropped: {at:?} from ({x}, {y})");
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
    assert_eq!(widget_writes(&mut h), Vec::<Option<(f32, f32)>>::new(), "the widget isn't resized");
    assert_eq!(fleet_widget(&mut h).1, (x, y, w, hh));
    assert_eq!(h.focused().as_deref(), Some("a"), "the terminal has the click");

    // Where nothing covers it, the corner still resizes.
    h.update(|v, _| {
        let t = v.nodes.iter().position(|n| v.term_name(n).as_deref() == Some("a")).expect("terminal a");
        v.nodes[t].pos = gpui::point(x - 2000., y);
    });
    assert_eq!(h.read(|v| v.node_at(gpui::point(corner.0, corner.1)).map(|i| v.nodes[i].id)), Some(id));
}

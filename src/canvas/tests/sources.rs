//! A source's nodes on the canvas, from a `StaticSource` (no network).

use std::sync::Arc;

use battleground_source::{StaticSource, Update, fake::demo_model};
use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene};

#[gpui::test]
fn a_source_s_widget_and_agents_are_drawn_and_follow_its_updates(cx: &mut TestAppContext) {
    let src = Arc::new(StaticSource::new("portal", demo_model()));
    let mut h = Harness::new(cx, Scene::new().source(src.clone()));
    let nodes = h.source_nodes();
    assert!(nodes.contains(&"portal:fleet".to_string()), "its fleet widget, where nothing saved one: {nodes:?}");
    assert!(nodes.contains(&"portal:agent/o11y-triage".to_string()), "its agents, in the widget: {nodes:?}");

    // A new agent pushed by the source shows up without anything else.
    let mut a = demo_model().agents.get("agent/o11y-triage").cloned().expect("the demo's agent");
    a.id = "agent/new-agent".into();
    a.name = "new-agent".into();
    src.apply(Update::Agent(a));
    h.draw();
    let nodes = h.source_nodes();
    assert!(nodes.contains(&"portal:agent/new-agent".to_string()), "the pushed agent: {nodes:?}");
}

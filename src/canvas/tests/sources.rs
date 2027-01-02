//! A source's nodes on the canvas, from a `StaticSource` (no network).

use std::sync::{Arc, Mutex};

use std::time::Duration;

use battleground_source::fakedesk::{DeskActor, desk_items, desk_model};
use battleground_source::{ActionReply, NodeAddr, StaticSource, Update, fake::demo_model};
use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene};
use crate::canvas::widgets::WKind;
use crate::canvas::{Camera, desk};
use gpui::point;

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

/// What the source's actions were asked: `(path, action, args)`, in order.
type Asked = Arc<Mutex<Vec<(String, String, serde_json::Value)>>>;

/// The `ask` scene: ⌘K → Ask agent…, the list, the ask line, the question
/// sent, and the run of its job opening once the source shows it.
#[gpui::test]
fn the_ask_scene(cx: &mut TestAppContext) {
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let src = Arc::new(StaticSource::new("portal", demo_model()).with_actions(move |_, path, action, args| {
        log.lock().unwrap().push((path.into(), action.into(), args.clone()));
        Ok(ActionReply { status: "accepted".into(), message: "queued".into(), job_id: Some("job-7".into()), ..ActionReply::default() })
    }));
    let mut h = Harness::new(cx, Scene::new().source(src.clone()));

    // Step 0: the list: the askable agents, by name.
    h.keys("cmd-k");
    h.type_text("ask agent");
    h.keys("enter");
    let rows = h.read(|v| v.palette.as_ref().map(|p| p.agent_matches().into_iter().map(|r| r.title).collect::<Vec<_>>()));
    let host = "netc-man-agents-1";
    assert_eq!(
        rows,
        Some(vec![format!("morning-report · {host}"), format!("o11y-triage · {host}"), format!("portal-review-database · {host}")]),
        "step 0: one row per askable agent"
    );

    // Step 1: pick o11y-triage (down, Enter): the ask line, empty.
    h.keys("down enter");
    assert_eq!(
        h.read(|v| v.palette.as_ref().and_then(|p| p.ask_line().map(|(q, t)| (q.to_string(), t.to_string())))),
        Some(("Ask".to_string(), String::new())),
        "step 1: the ask line"
    );
    h.type_text("why did checkout p99 jump at 14:10?");
    assert_eq!(h.read(|v| v.palette.as_ref().and_then(|p| p.ask_line().map(|(_, t)| t.to_string()))).as_deref(), Some("why did checkout p99 jump at 14:10?"));
    assert!(asked.lock().unwrap().is_empty(), "typing asks nothing");

    // Step 2: Enter sends it to that agent, once, with the typed text.
    h.keys("enter");
    assert_eq!(
        *asked.lock().unwrap(),
        vec![("agent/o11y-triage".to_string(), "enqueue_job".to_string(), serde_json::json!({"message": "why did checkout p99 jump at 14:10?"}))],
        "step 2: the ask"
    );
    assert!(h.read(|v| v.palette.is_none()), "the ask line closes");
    assert!(h.status().starts_with("Asked o11y-triage on netc-man-agents-1: queued"), "status: {}", h.status());
    assert!(h.read(|v| !v.fleet.asks.is_empty()), "the ask waits for its run");
    let before = h.source_nodes();
    assert!(!before.iter().any(|n| n == "portal:run/job-run"), "no run yet: {before:?}");

    // Steps 3–4: the run that carries the job's id appears; it opens, pinned, and the ask is done.
    let mut run = demo_model().runs.values().find(|r| r.agent == "o11y-triage").cloned().expect("a demo run");
    run.id = "run/job-run".into();
    run.run_id = "job-run".into();
    run.job_id = Some("job-7".into());
    src.apply(Update::Run(run));
    h.draw();
    assert!(h.source_nodes().iter().any(|n| n == "portal:run/job-run"), "step 4: the run of the ask opens: {:?}", h.source_nodes());
    assert!(h.status().contains("the run of your ask opened"), "status: {}", h.status());
    assert!(h.read(|v| v.fleet.asks.is_empty()), "the ask is forgotten once its run is open");
    assert!(h.read(|v| v.fleet.open_runs.iter().any(|o| o.pinned)), "it stays open");
    assert!(h.read(|v| v.flight.is_some()), "and the camera flies to it");

    // Step 5: the run ends with an answer: its rows are drawn whole, wrapped to the box.
    let mut done = h.read(|v| v.fleet_model("portal").and_then(|m| m.runs.get("run/job-run").cloned())).expect("the run in the model");
    done.outcome = "succeeded".into();
    let lines: Vec<String> = (1..=30)
        .map(|k| format!("Evidence {k}: the query was a 5 minute window around 14:10, compared with the same window a week ago; nothing else moved."))
        .chain(["Last line: this is the end of the answer.".to_string()])
        .collect();
    done.answer = Some(lines.join("\n\n"));
    src.apply(Update::Run(done));
    h.draw();
    let rows = h.read(|v| v.fleet.answers.get(&NodeAddr::new("portal", "run/job-run"))).expect("the answer was drawn");
    assert!(rows.first().is_some_and(|r| r.starts_with("Evidence 1:")), "its first row: {:?}", rows.first());
    assert!(rows.iter().any(|r| r == "Last line: this is the end of the answer."), "nothing is cut off: {} rows", rows.len());
    assert!(rows.len() > 31, "long lines wrap into more rows than lines: {}", rows.len());
}

/// A desk source (topic `queue`) with the demo queue, answering every
/// `answer` as accepted and keeping what it was asked.
fn desk_source() -> (Arc<StaticSource>, Asked) {
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let src = StaticSource::new("desk", desk_model(desk_items(), DeskActor::Person)).with_topic("queue").with_actions(move |_, path, action, args| {
        log.lock().unwrap().push((path.into(), action.into(), args.clone()));
        Ok(ActionReply { status: "accepted".into(), message: "recorded".into(), ..ActionReply::default() })
    });
    (Arc::new(src), asked)
}

/// The `desk` scene: the queue's cards, ⌘J to the urgent one, an answer
/// held for 5 s and then sent, Undo, and an answer in the user's words.
#[gpui::test]
fn the_desk_scene(cx: &mut TestAppContext) {
    let (src, asked) = desk_source();
    let mut h = Harness::new(cx, Scene::new().source(src.clone()));
    h.fit_all();

    // Step 1: a card for each active item (open or sent back), and the widget.
    let nodes = h.source_nodes();
    for item in ["01JD8M3Q7Z", "01JD8N0K2A", "01JD8P9X4C", "01JD8Q1B7E"] {
        assert!(nodes.contains(&format!("desk:item/{item}")), "a card for {item}: {nodes:?}");
    }
    assert!(nodes.iter().any(|n| n.starts_with("desk:") && !n.contains("item/")), "the desk widget: {nodes:?}");

    // Step 2: the widget's sidebar row flies the camera there from far away.
    h.update(|v, _| v.camera = Camera { pos: point(-9000., -9000.), zoom: 1. });
    let widget = h.read(|v| v.fleet.widgets.iter().find(|w| w.kind == WKind::Desk).map(|w| w.addr.source.clone())).expect("a desk widget");
    h.update(|v, cx| v.go_to_block(&widget, cx));
    assert!(h.read(|v| v.flight.is_some()), "step 2: the camera flies");
    h.land();
    let cam = h.read(|v| v.camera.pos);
    assert!(cam.x > -9000. && cam.y > -9000., "it came near the cards: {cam:?}");

    // Step 4: ⌘J goes to the urgent item first; `a` holds its recommendation.
    h.update(|v, cx| v.jump_to_next_attention(cx)); // ⌘J itself needs a core
    h.land();
    let item = |h: &mut Harness| h.read(|v| v.focused_node.and_then(|id| v.node_index(id)).and_then(|i| v.item_of(&v.nodes[i])).map(|(a, _)| a.path));
    assert_eq!(item(&mut h).as_deref(), Some("item/01JD8M3Q7Z"), "step 4: the urgent item");
    h.keys("a");
    let held = h.read(|v| v.desk.held.clone()).expect("an answer held");
    assert_eq!((held.item.path.as_str(), held.args.clone()), ("item/01JD8M3Q7Z", serde_json::json!({"form": "accept_recommendation"})));
    assert!(held.label.contains("Keep read-only"), "the label names the recommendation: {}", held.label);
    assert!(asked.lock().unwrap().is_empty(), "held, not sent");
    assert_eq!(h.status(), "desk:item/01JD8M3Q7Z: accept \u{201c}Keep read-only\u{201d} in 5 s · u or Undo on the card to take it back");

    // Step 5: after the hold runs out (5 s), the answer is sent, once.
    h.cx.executor().advance_clock(desk::HOLD - Duration::from_millis(500));
    h.draw();
    assert!(asked.lock().unwrap().is_empty(), "not yet, 4.5 s in");
    h.cx.executor().advance_clock(Duration::from_secs(1));
    h.draw();
    assert_eq!(*asked.lock().unwrap(), vec![("item/01JD8M3Q7Z".to_string(), "answer".to_string(), serde_json::json!({"form": "accept_recommendation"}))], "step 5: sent once");
    assert!(h.read(|v| v.desk.held.is_none()), "no longer held");
    assert!(h.status().contains("recorded"), "the reply is on the status line: {}", h.status());

    // Undo: a held answer taken back is never sent.
    h.update(|v, cx| v.jump_to_next_attention(cx)); // ⌘J itself needs a core
    h.land();
    let second = item(&mut h).expect("⌘J lands on another item");
    assert_eq!(second, "item/01JD8P9X4C", "the oldest of the rest, not the sent-back one or the same item");
    h.keys("1");
    assert_eq!(h.read(|v| v.desk.held.as_ref().map(|x| x.args.clone())), Some(serde_json::json!({"form": "choose_option", "option": "Rename"})), "a number holds that option");
    h.keys("u");
    assert!(h.read(|v| v.desk.held.is_none()) && h.status().contains("not sent"), "Undo: {}", h.status());
    h.cx.executor().advance_clock(desk::HOLD + Duration::from_secs(1));
    h.draw();
    assert_eq!(asked.lock().unwrap().len(), 1, "an undone answer is never sent");

    // Step 6: `w` asks for words; typed and entered, they are held as the answer.
    h.keys("w");
    assert_eq!(h.read(|v| v.palette.as_ref().and_then(|p| p.ask_line().map(|(q, _)| q.to_string()))).as_deref(), Some("Your answer, in your words"));
    h.type_text("keep it, revisit in Q3");
    h.keys("enter");
    let held = h.read(|v| v.desk.held.clone()).expect("the words are held");
    assert_eq!(held.args, serde_json::json!({"form": "own_words", "text": "keep it, revisit in Q3"}));
    assert_eq!(held.item.path, second, "for the focused item");
}

/// agent-desk's attention queue on the cards: an FYI and a reminder take no
/// option or Accept (the keys say why and send nothing), a snoozed decision
/// is not "for you" and never needs the user, and `o` opens an item's page.
#[gpui::test]
fn fyis_reminders_and_snoozed_items(cx: &mut TestAppContext) {
    let mut items = desk_items();
    if let Some(fyi) = items.iter_mut().find(|i| i.kind == "fyi") {
        fyi.url = Some("https://agent-desk.example.com/items/01JD8R2F9M".into());
    }
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let src = StaticSource::new("desk", desk_model(items, DeskActor::Person)).with_topic("queue").with_actions(move |_, path, action, args| {
        log.lock().unwrap().push((path.into(), action.into(), args.clone()));
        Ok(ActionReply { status: "accepted".into(), message: "recorded".into(), ..ActionReply::default() })
    });
    let mut h = Harness::new(cx, Scene::new().source(Arc::new(src)));
    h.fit_all();
    let nodes = h.source_nodes();
    for item in ["01JD8R2F9M", "01JD8S4H1K", "01JD8T6J3N"] {
        assert!(nodes.contains(&format!("desk:item/{item}")), "a card for {item}: {nodes:?}");
    }

    // The widget: five for you (three decisions, the FYI, the reminder), one snoozed.
    let summary = h.read(|v| v.fleet.widgets.iter().find(|w| w.kind == WKind::Desk).map(|w| (w.needs, w.summary.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>())));
    let (needs, words) = summary.expect("a desk widget");
    assert_eq!(needs, 5, "{words:?}");
    assert!(words.contains(&"5 for you".to_string()) && words.contains(&"1 snoozed".to_string()), "{words:?}");

    // The snoozed decision: its source still flags it, but it needs nobody.
    let node = |h: &mut Harness, id: &str| h.read(|v| v.source_node_index(&NodeAddr::new("desk", format!("item/{id}"))).map(|i| v.nodes[i].id)).expect("its card");
    let snoozed = node(&mut h, "01JD8T6J3N");
    let (att, pressing, flagged) = h.read(|v| {
        let n = &v.nodes[v.node_index(snoozed).unwrap()];
        (v.item_attention(n), v.item_pressing(n), v.item_of(n).is_some_and(|(_, it)| it.attention.is_some()))
    });
    assert!(flagged && att.is_none() && !pressing, "snoozed: no attention ({att:?})");
    assert!(!h.read(|v| v.attention_queue().contains(&snoozed)), "not in ⌘J");
    // The FYI is in ⌘J, as an FYI.
    let fyi = node(&mut h, "01JD8R2F9M");
    let why = h.read(|v| v.item_attention(&v.nodes[v.node_index(fyi).unwrap()]).map(|(w, _)| w));
    assert!(why.as_deref().is_some_and(|w| w.starts_with("fyi · ")), "{why:?}");

    // On the FYI, `a` and `1` send nothing and say why; `s` is held as close_stale.
    h.update(|v, _| v.focused_node = Some(fyi));
    for k in ["a", "1", "w"] {
        h.keys(k);
        assert!(h.read(|v| v.desk.held.is_none()), "{k}: nothing held");
        assert!(h.status().contains("an FYI has no options to answer"), "{k}: {}", h.status());
    }
    h.keys("s");
    assert_eq!(h.read(|v| v.desk.held.as_ref().map(|x| x.args.clone())), Some(serde_json::json!({"form": "close_stale"})));
    h.keys("u");
    h.cx.executor().advance_clock(desk::HOLD + Duration::from_secs(1));
    h.draw();
    assert!(asked.lock().unwrap().is_empty(), "nothing was sent");

    // `o` opens its page: the source's url.
    h.keys("o");
    assert_eq!(h.cx.opened_url().as_deref(), Some("https://agent-desk.example.com/items/01JD8R2F9M"));
    assert!(h.status().contains("opened https://agent-desk.example.com/items/01JD8R2F9M"), "{}", h.status());
    // The reminder has no url, and an in-memory source no socket URL: nothing to open, said so.
    let reminder = node(&mut h, "01JD8S4H1K");
    h.update(|v, _| v.focused_node = Some(reminder));
    h.keys("o");
    assert!(h.status().contains("no page to open"), "{}", h.status());
    h.keys("2");
    assert!(h.status().contains("a reminder has no options to answer"), "{}", h.status());
}

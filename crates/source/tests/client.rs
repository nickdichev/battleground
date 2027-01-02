//! The client against the fake Fleet Channel: over a websocket in-process,
//! and over stdio with the `bg-fake-source` binary.

use std::time::{Duration, Instant};

use battleground_source::fake::{Control, FakeFleet, FakeState, demo_model, finished_run};
use battleground_source::{Client, Endpoint, Error, Event, HistoryState, Source, Status, Update, read_text};
use serde_json::json;

const T: Duration = Duration::from_secs(5);

fn fake(token: Option<&str>) -> FakeFleet {
    let mut s = FakeState::new(demo_model());
    if let Some(t) = token {
        s = s.with_token(t);
    }
    FakeFleet::serve("127.0.0.1:0", s).unwrap()
}

fn ws(f: &FakeFleet, token: Option<&str>) -> Client {
    Client::start("portal", Endpoint::Url { url: f.url(), token: token.map(String::from), bearer: false })
}

/// The next update matching `pred`, within `T`.
fn next(rx: &async_channel::Receiver<Update>, pred: impl Fn(&Update) -> bool) -> Update {
    let end = Instant::now() + T;
    while Instant::now() < end {
        if let Ok(u) = rx.try_recv() {
            if pred(&u) {
                return u;
            }
            continue;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("no matching update within {T:?}");
}

#[test]
fn join_gives_the_snapshot() {
    let f = fake(Some("s3cret"));
    let c = ws(&f, Some("s3cret"));
    c.wait_connected(T).unwrap();
    let m = c.model();
    assert_eq!(m.source.name, "portal");
    assert_eq!(m.source.protocol, 1);
    assert_eq!(m.agents.len(), 3);
    assert!(m.agents.contains_key("agent/o11y-triage"));
    assert_eq!(m.runs.len(), 4);
    assert_eq!(m.needing_attention().len(), 1);
    assert_eq!(c.status(), Status::Connected);
}

#[test]
fn a_bad_token_is_refused_and_said() {
    let f = fake(Some("s3cret"));
    let c = ws(&f, Some("nope"));
    match c.wait_connected(Duration::from_secs(2)) {
        Err(Error::Down(reason)) => assert!(reason.contains("HTTP 403"), "{reason}"),
        other => panic!("{other:?}"),
    }
    let c = ws(&f, None);
    assert!(c.wait_connected(Duration::from_secs(2)).is_err());
}

#[test]
fn pushes_change_the_model() {
    let f = fake(None);
    let c = ws(&f, None);
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    let mut r = finished_run("o11y-triage", "feedfacefeedface", "running", 1_766_500_000, 0, None);
    r.ended_at = None;
    f.state.push_run(r);
    next(&rx, |u| matches!(u, Update::Run(r) if r.run_id == "feedfacefeedface"));
    assert!(c.model().runs["run/feedfacefeedface"].is_running());
    f.state.push_event("feedfacefeedface", Event { seq: Some(7), kind: "tool".into(), tool: Some("Bash".into()), summary: "Bash".into(), ..Event::default() });
    match next(&rx, |u| matches!(u, Update::Event { .. })) {
        Update::Event { run, event } => assert_eq!((run.as_str(), event.tool.as_deref()), ("run/feedfacefeedface", Some("Bash"))),
        _ => unreachable!(),
    }
    assert_eq!(c.model().events_of("feedfacefeedface").len(), 1);
}

#[test]
fn actions_get_replies() {
    let f = fake(None);
    let c = ws(&f, None);
    c.wait_connected(T).unwrap();
    let refused = c.action("agent/o11y-triage", "enqueue_job", json!({"message": "look at X"})).wait(T).unwrap();
    assert_eq!(refused.status, "refused");
    assert!(refused.message.contains("o11y-triage") && refused.message.contains("control disabled"), "{}", refused.message);
    assert_eq!(f.state.actions()[0], json!({"node": "agent/o11y-triage", "action": "enqueue_job", "args": {"message": "look at X"}}));

    f.state.set_control(Control::Accept);
    let ok = c.action("agent/o11y-triage", "run_now", json!({})).wait(T).unwrap();
    assert!(ok.accepted());

    let step = c.action("run/b2c3d4e5f6071829", "step_in", json!({})).wait(T).unwrap();
    let spawn = step.spawn.unwrap();
    assert_eq!(spawn.host, "netc-man-agents-1");
    assert_eq!(spawn.argv, ["agent-portal-review-database-interactive", "--resume", "5e55b2c3d4e5f6071829"]);

    match c.action("agent/nobody", "run_now", json!({})).wait(T) {
        Err(Error::Reply(r)) => assert!(r.contains("no node"), "{r}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn read_uses_the_source_then_falls_back() {
    let f = fake(None);
    let c = ws(&f, None);
    c.wait_connected(T).unwrap();
    let t = c.read("run/d4e5f60718293a4b").wait(T).unwrap();
    assert!(t.contains("o11y-triage") && t.contains("timeline"), "{t}");
    f.state.set_read(false);
    assert!(matches!(c.read("agent/morning-report").wait(T), Err(Error::Reply(_))));
    let t = read_text(&c, "agent/morning-report", T).unwrap();
    assert!(t.starts_with("portal:agent/morning-report") && t.contains("timer 07:00"), "{t}");
}

#[test]
fn a_run_outside_the_snapshot_is_joined() {
    let f = fake(None);
    let c = ws(&f, None);
    c.wait_connected(T).unwrap();
    let (run, events) = c.run("d4e5f60718293a4b").wait(T).unwrap();
    assert_eq!(run.agent, "o11y-triage");
    assert_eq!(events.len(), 9);
    assert!(matches!(c.run("nope").wait(T), Err(Error::Reply(_))));
    // The connection still works after joining and leaving a run topic.
    assert!(c.action("agent/o11y-triage", "step_in", json!({})).wait(T).unwrap().accepted());
}

#[test]
fn reconnects_after_the_server_drops() {
    let f = fake(None);
    let c = ws(&f, None);
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    assert_eq!(f.state.joins(), 1);
    f.state.drop_all();
    next(&rx, |u| matches!(u, Update::Status(Status::Down { .. })));
    // A change made while it was down arrives with the new snapshot.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    f.state.0.lock().unwrap().model.upsert_run(finished_run("morning-report", "0000000000000001", "succeeded", now - 3600, 60, None));
    next(&rx, |u| matches!(u, Update::Snapshot));
    assert_eq!(c.status(), Status::Connected);
    assert_eq!(f.state.joins(), 2);
    assert!(c.model().runs.contains_key("run/0000000000000001"));
}

#[test]
fn command_source_over_stdio() {
    let c = Client::start("portal", Endpoint::Command { argv: vec![env!("CARGO_BIN_EXE_bg-fake-source").into(), "--stdio".into()] });
    c.wait_connected(T).unwrap();
    assert_eq!(c.model().agents.len(), 3);
    let r = c.action("agent/morning-report", "enqueue_job", json!({"message": "hi"})).wait(T).unwrap();
    assert_eq!(r.status, "refused");
    let t = c.read("agent/morning-report").wait(T).unwrap();
    assert!(t.contains("morning-report"), "{t}");
}

#[test]
fn a_command_that_ends_is_down_with_why() {
    let c = Client::start("broken", Endpoint::Command { argv: vec!["sh".into(), "-c".into(), "exit 3".into()] });
    match c.wait_connected(Duration::from_secs(2)) {
        Err(Error::Down(reason)) => assert!(reason.contains("ended") && reason.contains('3'), "{reason}"),
        other => panic!("{other:?}"),
    }
    let c = Client::start("missing", Endpoint::Command { argv: vec!["/nonexistent/bg-source".into()] });
    assert!(matches!(c.wait_connected(Duration::from_secs(1)), Err(Error::Down(r)) if r.contains("start")));
}

#[test]
fn actions_while_not_joined_fail_fast_and_are_never_sent() {
    let f = fake(None);
    let c = ws(&f, None);
    // Before the join: refused at once, not queued.
    let t0 = Instant::now();
    match c.action("agent/o11y-triage", "run_now", json!({})).wait(T) {
        Err(Error::Down(r)) => assert!(r.contains("not connected"), "{r}"),
        other => panic!("{other:?}"),
    }
    assert!(t0.elapsed() < Duration::from_secs(1));
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    // While down: the same.
    f.state.drop_all();
    next(&rx, |u| matches!(u, Update::Status(Status::Down { .. })));
    match c.action("agent/o11y-triage", "run_now", json!({})).wait(T) {
        Err(Error::Down(r)) => assert!(r.contains("not connected"), "{r}"),
        other => panic!("{other:?}"),
    }
    assert!(matches!(c.read("agent/o11y-triage").wait(T), Err(Error::Down(_))));
    // Back up: neither refused action was sent late.
    next(&rx, |u| matches!(u, Update::Snapshot));
    std::thread::sleep(Duration::from_millis(300));
    assert!(f.state.actions().is_empty(), "{:?}", f.state.actions());
    assert!(c.action("agent/o11y-triage", "step_in", json!({})).wait(T).unwrap().accepted());
}

#[test]
fn a_command_that_closes_stdout_and_lingers_is_killed() {
    let c = Client::start("lingers", Endpoint::Command { argv: vec!["sh".into(), "-c".into(), "exec >&-; sleep 30".into()] });
    let rx = c.subscribe();
    let t0 = Instant::now();
    match next(&rx, |u| matches!(u, Update::Status(Status::Down { .. }))) {
        Update::Status(Status::Down { reason }) => assert!(reason.contains("killed"), "{reason}"),
        _ => unreachable!(),
    }
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
    // Dropping the client returns promptly too.
    let t0 = Instant::now();
    drop(c);
    assert!(t0.elapsed() < Duration::from_secs(3), "{:?}", t0.elapsed());
}

#[test]
fn no_reply_to_the_join_reconnects() {
    // Takes the join and never answers.
    let c = Client::start("mute", Endpoint::Command { argv: vec!["sh".into(), "-c".into(), "exec sleep 60".into()] });
    let end = Instant::now() + battleground_source::client::JOIN_TIMEOUT + T;
    loop {
        if let Status::Down { reason } = c.status() {
            assert!(reason.contains("no reply to the join"), "{reason}");
            break;
        }
        assert!(Instant::now() < end, "still {:?}", c.status());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn run_removed_drops_the_run_and_repeats_are_harmless() {
    let f = fake(None);
    let c = ws(&f, None);
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    let mut r = finished_run("morning-report", "5555555555555555", "running", 1_766_600_000, 0, None);
    r.ended_at = None;
    f.state.push_run(r.clone());
    // A push repeated, and an event twice: one event in the model.
    f.state.push_run(r);
    let e = Event { seq: Some(1), kind: "tool".into(), tool: Some("Bash".into()), summary: "Bash".into(), ..Event::default() };
    f.state.push_event("5555555555555555", e.clone());
    f.state.push_event("5555555555555555", e);
    next(&rx, |u| matches!(u, Update::Event { .. }));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(c.model().events_of("run/5555555555555555").len(), 1);
    // Removed (sent twice): gone, and told once.
    f.state.remove_run("5555555555555555");
    f.state.remove_run("5555555555555555");
    match next(&rx, |u| matches!(u, Update::RunRemoved(_))) {
        Update::RunRemoved(p) => assert_eq!(p, "run/5555555555555555"),
        _ => unreachable!(),
    }
    std::thread::sleep(Duration::from_millis(200));
    while let Ok(u) = rx.try_recv() {
        assert!(!matches!(u, Update::RunRemoved(_)), "told twice");
    }
    assert!(!c.model().runs.contains_key("run/5555555555555555"));
    assert!(c.model().events_of("run/5555555555555555").is_empty());
}

#[test]
fn history_is_asked_after_the_join_and_merged() {
    let f = fake(None);
    let c = ws(&f, None);
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    next(&rx, |u| matches!(u, Update::History));
    let m = c.model();
    assert!(matches!(m.history_state, HistoryState::Loaded { .. }), "{:?}", m.history_state);
    // A week for each of the three agents, plus the snapshot's runs.
    assert!(m.history_of("portal-review-database").len() > 20);
    assert!(m.history.contains_key("run/d4e5f60718293a4b"));
    let ask = &f.state.history_asks()[0];
    let since = ask["since"].as_u64().unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!((now - 7 * 86_400).abs_diff(since) < 60, "{ask}");
    // An older run, known from the history only, opens with a timeline.
    let old = m.history_of("morning-report")[0].run_id.clone();
    let (run, events) = c.run(&old).wait(T).unwrap();
    assert_eq!(run.agent, "morning-report");
    assert!(events.len() > 3);
    assert!(c.model().trace_of(&old).unwrap().turns >= 1);
}

#[test]
fn a_source_without_history_degrades_to_snapshot_and_pushes() {
    let f = fake(None);
    f.state.set_history(false);
    let c = ws(&f, None);
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    next(&rx, |u| matches!(u, Update::History));
    let m = c.model();
    assert!(matches!(&m.history_state, HistoryState::Unsupported(r) if r.contains("unknown event")), "{:?}", m.history_state);
    assert_eq!(m.history.len(), m.runs.len());
    // Pushes still land in the history.
    let mut r = finished_run("o11y-triage", "abcdabcdabcdabcd", "succeeded", 1_766_500_000, 30, None);
    r.subjects = vec![json!("x")];
    f.state.push_run(r);
    next(&rx, |u| matches!(u, Update::Run(_)));
    assert!(c.model().history.contains_key("run/abcdabcdabcdabcd"));
    assert_eq!(c.status(), Status::Connected);
}

#[test]
fn the_fleet_roster_has_a_week_and_plays_live_runs() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let s = FakeState::new(battleground_source::fake::fleet_model(now, 1));
    let f = FakeFleet::serve("127.0.0.1:0", s).unwrap();
    let c = ws(&f, None);
    let rx = c.subscribe();
    c.wait_connected(T).unwrap();
    next(&rx, |u| matches!(u, Update::History));
    let m = c.model();
    assert_eq!(m.agents.len(), 9);
    // The 2-hourly observer: about 84 runs a week.
    let obs = m.history_of("o11y-observer").len();
    assert!((75..=90).contains(&obs), "{obs}");
    let v = battleground_source::viz::compute(&m, now as f64, 0, |_| false);
    assert!(v.kpis.runs24 > 10, "{:?}", v.kpis);
    assert_eq!(v.clusters[0].label, "pr-review-*");
    // A live run streams events, then ends.
    let st = f.state.clone();
    let h = std::thread::spawn(move || {
        battleground_source::fake::play_live_run(
            &st,
            "o11y-triage",
            battleground_source::fake::Play { outcome: "failed", reason: Some("error_max_turns"), secs: 2.5, deadline: 30.0, subject: json!("x") },
            3,
        )
    });
    next(&rx, |u| matches!(u, Update::Event { .. }));
    let id = h.join().unwrap();
    next(&rx, |u| matches!(u, Update::Run(r) if r.run_id == id && !r.is_running()));
    let m = c.model();
    let t = m.trace_of(&id).unwrap();
    assert!(t.result.is_some() && t.events >= 2, "{t:?}");
    assert_eq!(m.history[&format!("run/{id}")].outcome, "failed");
}

#[test]
fn a_close_during_history_retries_on_rejoin_then_gives_up() {
    let f = fake(None);
    // Closes once, then answers.
    f.state.set_history_close(1);
    let c = ws(&f, None);
    let end = Instant::now() + T;
    while !matches!(c.model().history_state, HistoryState::Loaded { .. }) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(c.model().history_state, HistoryState::Loaded { .. }), "{:?} asks {} joins {}", c.model().history_state, f.state.history_asks().len(), f.state.joins());
    assert_eq!(f.state.history_asks().len(), 2);
    // A source that always closes on it: asked three times, then not again.
    let f = fake(None);
    f.state.set_history_close(100);
    let c = ws(&f, None);
    let end = Instant::now() + Duration::from_secs(8);
    while f.state.history_asks().len() < 3 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(50));
    }
    c.wait_connected(T).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(f.state.history_asks().len(), 3);
    assert!(matches!(c.model().history_state, HistoryState::Unsupported(_)));
    assert_eq!(c.status(), Status::Connected);
}

// --- A Desk source (agent-desk's decision queue, topic `queue`) ---

fn desk(actor: battleground_source::fakedesk::DeskActor) -> FakeFleet {
    let s = FakeState::desk(battleground_source::fakedesk::desk_items(), actor);
    FakeFleet::serve("127.0.0.1:0", s).unwrap()
}

fn desk_client(f: &FakeFleet) -> Client {
    Client::start_on("desk", Endpoint::Url { url: f.url(), token: None, bearer: false }, "queue", None)
}

#[test]
fn a_desk_joins_queue_and_holds_its_items() {
    use battleground_source::fakedesk::DeskActor;
    let f = desk(DeskActor::Person);
    assert!(f.url().ends_with("/desk/socket/websocket"), "{}", f.url());
    let c = desk_client(&f);
    c.wait_connected(T).unwrap();
    assert_eq!(c.topic(), "queue");
    let m = c.model();
    assert_eq!((m.source.name.as_str(), m.items.len(), m.agents.len()), ("desk", 7, 0));
    assert_eq!(m.items_to_answer().len(), 3, "the sent-back one waits on its agent; an FYI and a reminder want no answer; a snoozed one waits");
    // The attention queue's fields are typed: an FYI, a reminder, a snoozed decision (last).
    assert_eq!((m.items["item/01JD8R2F9M"].kind.as_str(), m.items["item/01JD8S4H1K"].kind.as_str()), ("fyi", "reminder"));
    assert!(m.items.values().all(|i| i.extra.is_empty()), "no field left untyped");
    assert_eq!(m.active_items().last().map(|i| i.id.as_str()), Some("item/01JD8T6J3N"));
    assert_eq!(m.snoozed_items(), 1);
    assert!(m.items["item/01JD8T6J3N"].attention.is_some() && !m.items_needing_attention().iter().any(|i| i.id == "item/01JD8T6J3N"), "snoozed: never needs attention");
    assert_eq!(m.active_items()[0].urgency, "urgent");
    // No `history` on a queue.
    assert!(f.state.history_asks().is_empty());
    assert_eq!(m.history_state, HistoryState::Unasked);
    let t = read_text(&c, "item/01JD8M3Q7Z", T).unwrap();
    assert!(t.contains("Drop the legacy invoices table?") && t.contains("* Keep read-only"), "{t}");
}

#[test]
fn an_answer_is_pushed_back_and_kept_as_decided() {
    use battleground_source::fakedesk::DeskActor;
    let f = desk(DeskActor::Person);
    let c = desk_client(&f);
    c.wait_connected(T).unwrap();
    let updates = c.subscribe();
    let r = c.action("item/01JD8N0K2A", "answer", json!({"form": "choose_option", "option": "3 × 30 s, then dead-letter"})).wait(T).unwrap();
    assert!(r.accepted(), "{r:?}");
    let Update::Item(i) = next(&updates, |u| matches!(u, Update::Item(_))) else { unreachable!() };
    assert_eq!((i.state.as_str(), i.answer.as_ref().and_then(|a| a.option.as_deref())), ("answered", Some("3 × 30 s, then dead-letter")));
    let m = c.model();
    assert!(!m.items["item/01JD8N0K2A"].is_active());
    assert_eq!(m.active_items().len(), 6);
    // A refusal is a reply; an unknown node an error.
    let r = c.action("item/01JD8Q1B7E", "answer", json!({"form": "accept_recommendation"})).wait(T).unwrap();
    assert_eq!(r.status, "refused");
    let r = c.action("item/01JD8R2F9M", "answer", json!({"form": "accept_recommendation"})).wait(T).unwrap();
    assert!(r.status == "refused" && r.message.contains("mark it done on the page"), "an FYI: {r:?}");
    assert!(matches!(c.action("item/nope", "answer", json!({})).wait(T), Err(Error::Reply(_))));
    // A new item filed elsewhere arrives as a push.
    f.state.push_item(battleground_source::fakedesk::filed_item(1));
    next(&updates, |u| matches!(u, Update::Item(i) if i.id == "item/01JDPLAY0001"));
    assert!(c.model().items["item/01JDPLAY0001"].needs_answer());
}

#[test]
fn an_agent_replies_to_its_sent_back_item() {
    use battleground_source::fakedesk::DeskActor;
    let f = desk(DeskActor::Agent);
    let c = desk_client(&f);
    c.wait_connected(T).unwrap();
    let m = c.model();
    assert!(m.items_to_answer().is_empty(), "an agent answers nothing");
    assert_eq!(m.items["item/01JD8Q1B7E"].actions, ["reply", "enqueue_job", "withdraw"]);
    let updates = c.subscribe();
    let r = c.action("item/01JD8Q1B7E", "enqueue_job", json!({"message": "runs 4411 and 4419"})).wait(T).unwrap();
    assert!(r.accepted(), "{r:?}");
    let Update::Item(i) = next(&updates, |u| matches!(u, Update::Item(_))) else { unreachable!() };
    assert_eq!((i.state.as_str(), i.actions.as_slice()), ("open", &["withdraw".to_string()][..]));
    assert_eq!(c.model().items["item/01JD8Q1B7E"].state, "open");
}

// --- A Deploys source (deploy-control, topic `deploys`) ---

fn deploys(token: Option<&str>) -> FakeFleet {
    use battleground_source::fakedeploys::deploys_model;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let mut s = FakeState::deploys(deploys_model(now));
    if let Some(t) = token {
        s = s.with_token(t);
    }
    FakeFleet::serve("127.0.0.1:0", s).unwrap()
}

fn deploys_client(f: &FakeFleet, token: Option<&str>, bearer: bool) -> Client {
    Client::start_on("deploy", Endpoint::Url { url: f.url(), token: token.map(String::from), bearer }, "deploys", None)
}

// deploy-control refuses a credential in a URL (R25): an agent key must
// travel in the handshake's Authorization header, and Battleground's
// default `?token=` must not be what token-header sends.
#[test]
fn a_deploys_token_goes_in_the_header_never_the_url() {
    let f = deploys(Some("dca_s3cret"));
    let c = deploys_client(&f, Some("dca_s3cret"), true);
    c.wait_connected(T).unwrap();
    assert_eq!(c.topic(), "deploys");

    let in_url = deploys_client(&f, Some("dca_s3cret"), false);
    assert!(in_url.wait_connected(Duration::from_millis(800)).is_err());
    let down = in_url.last_down().unwrap_or_default();
    assert!(down.contains("400") && down.contains("credential_in_url"), "{down}");
}

// The snapshot is what the Deploys region draws: every target, the
// deployments with their steps, the open promotion with its review URL,
// the release train's requests; and a push upserts one record.
#[test]
fn a_deploys_source_holds_its_records_and_takes_pushes() {
    use battleground_source::DeployRecord;
    use battleground_source::fakedeploys::{PROMOTION, STAGING_DEPLOYMENT, staging_deployment};
    let f = deploys(None);
    assert!(f.url().ends_with("/deploy/socket/websocket"), "{}", f.url());
    let c = deploys_client(&f, None, false);
    c.wait_connected(T).unwrap();
    let m = c.model();
    assert_eq!((m.source.name.as_str(), m.targets.len(), m.agents.len()), ("deploy", 4, 0));
    assert!(m.targets["target/cms-production"].is_production());
    let d = &m.deployments[STAGING_DEPLOYMENT];
    assert_eq!((d.state.as_str(), d.progress()), ("running", (2, 6)));
    assert_eq!(d.current_step().map(|s| s.subject.as_deref()), Some(Some("migrate")));
    assert!(m.promotions[PROMOTION].review_link().is_some());
    assert_eq!(m.requests_of("cms-staging").len(), 2);
    let flagged: Vec<String> = m.deploy_attention().into_iter().map(|(_, reason, _)| reason).collect();
    assert_eq!(flagged.len(), 2, "{flagged:?}");
    assert!(!m.fenced);
    assert!(f.state.history_asks().is_empty(), "no history on deploys");

    let updates = c.subscribe();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    f.state.push_deploy(DeployRecord::Deployment(staging_deployment(now, 7)));
    next(&updates, |u| matches!(u, Update::Deploy(r) if r.id() == STAGING_DEPLOYMENT));
    assert!(c.model().deployments[STAGING_DEPLOYMENT].is_final());
    f.state.set_fence(true);
    next(&updates, |u| matches!(u, Update::Fence(true)));
    assert!(c.model().fenced);

    let t = read_text(&c, "target/cms-staging", T).unwrap();
    assert!(t.contains("cms-staging"), "{t}");
    assert!(matches!(c.action("target/cms-staging", "drop_tables", json!({})).wait(T), Err(Error::Reply(r)) if r == "unknown_action"));
}

// The fake answers actions as deploy-control does, so the app's controls
// and `bgr action` are tested against the reply shapes they will get: an
// accepted action names its record, an attempt id sent again joins the
// first request, release_start is the client's to run, and the fence
// refuses.
#[test]
fn deploys_actions_name_their_record_and_join_a_resent_attempt() {
    use battleground_source::fakedeploys::{STAGING_DEPLOYMENT, TRAIN_SHA};
    let f = deploys(None);
    let c = deploys_client(&f, None, false);
    c.wait_connected(T).unwrap();
    let updates = c.subscribe();
    let args = json!({"commit": TRAIN_SHA, "attempt_id": "bg-test-0001"});
    let r = c.action("target/cms-staging", "request_staging", args.clone()).wait(T).unwrap();
    assert!(r.accepted(), "{r:?}");
    let node = r.extra["node"].as_str().unwrap().to_string();
    assert!(node.starts_with("request/staging/"), "{node}");
    next(&updates, |u| matches!(u, Update::Deploy(d) if d.id() == node));
    let again = c.action("target/cms-staging", "request_staging", args).wait(T).unwrap();
    assert_eq!(again.extra["node"].as_str(), Some(node.as_str()));
    assert!(again.message.contains("joined"), "{}", again.message);

    let no_attempt = c.action("target/cms-staging", "request_staging", json!({"commit": TRAIN_SHA})).wait(T).unwrap();
    assert_eq!((no_attempt.status.as_str(), no_attempt.extra["code"].as_str()), ("refused", Some("validation_failed")));
    let start = c.action("target/cms-production", "release_start", json!({})).wait(T).unwrap();
    assert_eq!(start.extra["code"].as_str(), Some("client_runs_it"));

    let cancel = c.action(STAGING_DEPLOYMENT, "cancel", json!({})).wait(T).unwrap();
    assert!(cancel.accepted(), "{cancel:?}");
    next(&updates, |u| matches!(u, Update::Deploy(d) if d.id() == STAGING_DEPLOYMENT));
    assert_eq!(c.model().deployments[STAGING_DEPLOYMENT].state, "cancelling");

    f.state.set_fence(true);
    next(&updates, |u| matches!(u, Update::Fence(true)));
    let fenced = c.action("target/cms-staging", "request_staging", json!({"commit": TRAIN_SHA, "attempt_id": "bg-test-0002"})).wait(T).unwrap();
    assert_eq!(fenced.extra["code"].as_str(), Some("mutations_fenced"));
}

#[test]
fn records_that_dont_parse_are_counted_and_the_rest_arrive() {
    let state = FakeState::new(demo_model());
    // A snapshot record with no `id`, and one with a wrong type.
    state.add_raw_snapshot_record("agents", json!({"name": "no id"}));
    state.add_raw_snapshot_record("runs", json!({"id": 5}));
    let f = FakeFleet::serve("127.0.0.1:0", state).unwrap();
    let c = ws(&f, None);
    c.wait_connected(T).unwrap();
    let m = c.model();
    assert_eq!((m.agents.len(), m.runs.len()), (3, 4), "the good records still arrive");
    assert_eq!(m.parse_failures, 2);
    let last = m.last_parse_error.clone().unwrap();
    assert!(last.starts_with("runs: "), "{last}");
    assert!(m.parse_note().unwrap().starts_with("2 records didn't parse, last: runs: "));

    // A bad push is counted too, and the next good one is applied.
    let rx = c.subscribe();
    f.state.push_raw("agent", json!({"agent": {"name": "no id either"}}));
    f.state.push_raw("agent", json!({"agent": "not an object"}));
    let mut a = demo_model().agents.values().next().unwrap().clone();
    a.name = "after".into();
    f.state.push_agent(a);
    next(&rx, |u| matches!(u, Update::Agent(a) if a.name == "after"));
    let m = c.model();
    assert_eq!(m.parse_failures, 4);
    assert!(m.last_parse_error.as_deref().unwrap().starts_with("agent: "), "{:?}", m.last_parse_error);

    // A rejoin keeps the count.
    f.state.drop_all();
    next(&rx, |u| matches!(u, Update::Snapshot));
    assert_eq!(c.model().parse_failures, 6);
}

#[test]
fn an_ask_is_a_job_whose_run_streams_and_ends_with_an_answer() {
    use battleground_source::fake::play_ask_run;
    let f = fake(None);
    f.state.set_control(Control::Ask);
    let c = ws(&f, None);
    c.wait_connected(T).unwrap();
    let r = c.action("agent/morning-report", "enqueue_job", json!({"message": "why?"})).wait(T).unwrap();
    assert!(r.accepted());
    let job = r.job_id.clone().expect("a job id");
    assert!(job.starts_with("ask-") && !r.extra.contains_key("job_id"));
    assert_eq!(f.state.jobs(), [json!({"job_id": job, "agent": "morning-report", "message": "why?"})]);
    // Only enqueue_job is run under ask control.
    let no = c.action("agent/morning-report", "run_now", json!({})).wait(T).unwrap();
    assert_eq!((no.status.as_str(), no.job_id), ("refused", None));
    // Not askable: the agent does not list it, and the source refuses it.
    f.state.set_askable("morning-report", false);
    let t0 = Instant::now();
    while c.model().agents["agent/morning-report"].actions.iter().any(|a| a == "enqueue_job") {
        assert!(t0.elapsed() < T);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(c.action("agent/morning-report", "enqueue_job", json!({"message": "x"})).wait(T).is_err());
    f.state.set_askable("morning-report", true);
    // Its run carries the job id from the first push (still running) and ends with the answer.
    let (state, j) = (f.state.clone(), job.clone());
    let play = std::thread::spawn(move || play_ask_run(&state, "morning-report", &j, "succeeded", Some("it was the deploy"), Duration::from_millis(30)));
    let t0 = Instant::now();
    let running = loop {
        if let Some(r) = c.model().runs.values().find(|r| r.job_id.as_deref() == Some(job.as_str()) && r.is_running()) {
            break r.clone();
        }
        assert!(t0.elapsed() < T, "no running run with the job id");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!((running.trigger_kind.as_deref(), running.answer.as_deref()), (Some("operator"), None));
    let id = play.join().unwrap();
    let t0 = Instant::now();
    while c.model().runs[&format!("run/{id}")].is_running() {
        assert!(t0.elapsed() < T);
        std::thread::sleep(Duration::from_millis(5));
    }
    let done = c.model().runs[&format!("run/{id}")].clone();
    assert_eq!((done.job_id.as_deref(), done.answer.as_deref()), (Some(job.as_str()), Some("it was the deploy")));
    assert!(c.read(&format!("run/{id}")).wait(T).unwrap().trim_end().ends_with("answer:\nit was the deploy"));
}

// --- The hint when a source refuses the token (HTTP 401 or 403) ---

use battleground_source::client::TokenHint;

/// The down reason after the first refusal.
fn refused(c: &Client) -> String {
    let _ = c.wait_connected(Duration::from_millis(800));
    c.last_down().unwrap_or_default()
}

// 403 (the fleet fake's bad token) and 401 (the deploys fake's bad bearer):
// the reason keeps the source's words, says the token was rejected, names
// the variable, and never holds the token.
#[test]
fn a_refused_token_names_its_variable_and_not_the_token() {
    let hint = Some(TokenHint { env: Some("BG_HINT_TEST_TOKEN".into()), file: None, sent: true });
    let f = fake(Some("s3cret-real"));
    let c = Client::start_hinted("portal", Endpoint::Url { url: f.url(), token: Some("wr0ng-token".into()), bearer: false }, "fleet", None, hint.clone());
    let down = refused(&c);
    assert!(down.contains("HTTP 403") && down.contains("bad token"), "{down}");
    assert!(down.contains("the token was rejected") && down.contains("$BG_HINT_TEST_TOKEN"), "{down}");
    assert!(!down.contains("wr0ng-token") && !down.contains("s3cret-real"), "{down}");
    assert_eq!(c.status(), Status::Down { reason: down.clone() });

    let d = deploys(Some("dca_real"));
    let c = Client::start_hinted("deploy", Endpoint::Url { url: d.url(), token: Some("dca_wrong".into()), bearer: true }, "deploys", None, hint);
    let down = refused(&c);
    assert!(down.contains("HTTP 401") && down.contains("invalid_credential"), "{down}");
    assert!(down.contains("the token was rejected") && down.contains("$BG_HINT_TEST_TOKEN"), "{down}");
    assert!(!down.contains("dca_wrong") && !down.contains("dca_real"), "{down}");
}

// A configured source (`source::start`, as `bgr` and the app start one): a
// variable that is unset, and no `token-env` at all, each say so. Other
// refusals and other failures get no hint.
#[test]
fn a_source_wanting_a_token_says_what_is_missing() {
    let f = fake(Some("s3cret-real"));
    let entry =
        |token_env: Option<&str>| battleground_config::SourceEntry { name: "portal".into(), url: Some(f.url()), token_env: token_env.map(String::from), ..Default::default() };
    let down = refused(&battleground_source::start(&entry(Some("BG_HINT_TEST_SURELY_UNSET"))));
    assert!(down.contains("HTTP 403") && down.contains("$BG_HINT_TEST_SURELY_UNSET is not set or is empty"), "{down}");
    assert!(!down.contains("was rejected"), "{down}");
    let down = refused(&battleground_source::start(&entry(None)));
    assert!(down.contains("HTTP 403") && down.contains("none is configured"), "{down}");

    let hint = TokenHint { env: Some("V".into()), file: None, sent: true };
    assert_eq!(hint.annotate("refused: HTTP 500 (oops)"), "refused: HTTP 500 (oops)");
    assert_eq!(hint.annotate("connect 127.0.0.1:1: refused"), "connect 127.0.0.1:1: refused");
    let d = deploys(None);
    let down = refused(&Client::start_hinted("deploy", Endpoint::Url { url: d.url(), token: Some("x".into()), bearer: false }, "deploys", None, Some(hint)));
    assert!(down.contains("HTTP 400") && !down.contains("token was rejected"), "{down}");
}

// --- `token-file=`: the token read from a file at every connect ---

/// A private temporary directory for token files, removed on drop.
struct TokenDir(std::path::PathBuf);

impl TokenDir {
    fn new(tag: &str) -> TokenDir {
        let d = std::env::temp_dir().join(format!("bg-token-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        TokenDir(d)
    }

    fn file(&self, name: &str, body: &str, mode: u32) -> String {
        use std::os::unix::fs::PermissionsExt;
        let p = self.0.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
        p.display().to_string()
    }
}

impl Drop for TokenDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// An agent's desk source, as on a tagged machine: the token comes from a
// 0400 file, and the fake desk (which wants it in the query, as agent-desk
// does) lets it join and read, with the agent's actions only. A file that
// is missing, open to others or empty keeps the source down, and the
// reason names the file and never the token.
#[test]
fn a_token_file_connects_as_the_agent_and_a_bad_one_never_connects() {
    use battleground_source::fakedesk::{DeskActor, desk_items};
    let f = FakeFleet::serve("127.0.0.1:0", FakeState::desk(desk_items(), DeskActor::Agent).with_token("s3cret-real")).unwrap();
    let dir = TokenDir::new("desk");
    let entry =
        |file: &str| battleground_config::SourceEntry { name: "desk".into(), url: Some(f.url()), token_file: Some(file.into()), topic: Some("queue".into()), ..Default::default() };

    let c = battleground_source::start(&entry(&dir.file("good", "s3cret-real\n", 0o400)));
    c.wait_connected(Duration::from_secs(5)).unwrap();
    let m = c.model();
    assert_eq!(m.active_items().len(), 7);
    assert!(m.items_to_answer().is_empty(), "an agent token never answers");
    assert!(c.describe().ends_with("/desk/socket/websocket") && !c.describe().contains("s3cret"), "{}", c.describe());

    for (name, body, mode, why) in [("loose", "s3cret-real", 0o644, "open to group or others (mode 644)"), ("empty", "\n", 0o600, "empty")] {
        let path = dir.file(name, body, mode);
        let down = refused(&battleground_source::start(&entry(&path)));
        assert!(down.starts_with(&format!("token file {path}: ")) && down.contains(why), "{down}");
        assert!(!down.contains("s3cret"), "{down}");
    }
    let missing = dir.0.join("missing").display().to_string();
    let down = refused(&battleground_source::start(&entry(&missing)));
    assert_eq!(down, format!("token file {missing}: not found"));

    // A wrong token in a good file: the desk's 403, and the hint names the file.
    let path = dir.file("wrong", "wr0ng-token", 0o600);
    let down = refused(&battleground_source::start(&entry(&path)));
    assert!(down.contains("HTTP 403") && down.contains(&format!("the token was rejected: check the token in {path}")), "{down}");
    assert!(!down.contains("wr0ng-token") && !down.contains("s3cret-real"), "{down}");
}

// The file is read at every connect: a token that arrives (or is fixed)
// after the source started is picked up on the next retry.
#[test]
fn a_token_file_is_read_again_on_reconnect() {
    let f = fake(Some("s3cret-real"));
    let dir = TokenDir::new("retry");
    let path = dir.0.join("tok").display().to_string();
    let c = battleground_source::start(&battleground_config::SourceEntry { name: "portal".into(), url: Some(f.url()), token_file: Some(path.clone()), ..Default::default() });
    assert_eq!(refused(&c), format!("token file {path}: not found"));
    dir.file("tok", "s3cret-real", 0o600);
    c.wait_connected(Duration::from_secs(10)).unwrap();
}

fn signoz() -> FakeFleet {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    FakeFleet::serve("127.0.0.1:0", FakeState::signoz(battleground_source::fakesignoz::signoz_alerts(now))).unwrap()
}

fn signoz_client(f: &FakeFleet) -> Client {
    Client::start_on("signoz", Endpoint::Url { url: f.url(), token: None, bearer: false }, "signoz", None)
}

#[test]
fn a_signoz_source_holds_its_alerts_and_takes_pushes() {
    let f = signoz();
    let c = signoz_client(&f);
    c.wait_connected(T).unwrap();
    let m = c.model();
    let order: Vec<(&str, &str)> = m.active_alerts().iter().map(|a| (a.state.as_str(), a.severity.as_str())).collect();
    assert_eq!(order, [("firing", "critical"), ("firing", "warning"), ("pending", "critical")]);
    // No read of its own: Battleground's text view.
    let t = read_text(&c, "alert/0199a1f2-checkout-p99", T).unwrap();
    assert!(t.starts_with("signoz:alert/0199a1f2-checkout-p99 checkout p99 latency\nstate: firing · critical · for 20m"), "{t}");
    assert!(t.contains("label service.name: cms-backend\n"), "{t}");

    // A recovery is pushed, and kept after it is no longer active.
    let rx = c.subscribe();
    let mut a = m.alerts["alert/0199a1f3-email-ingest"].clone();
    a.state = "inactive".into();
    a.ended_at = Some(1.into());
    f.state.push_alert(a);
    let Update::Alert(got) = next(&rx, |u| matches!(u, Update::Alert(_))) else { unreachable!() };
    assert_eq!(got.state, "inactive");
    assert!(!c.model().alerts["alert/0199a1f3-email-ingest"].is_active());
    assert_eq!(c.model().active_alerts().len(), 2);

    // A push that doesn't parse is counted, not applied.
    f.state.push_raw("alert", json!({"alert": {"id": "alert/x", "labels": {"a": 1}}}));
    let mut after = m.alerts["alert/0199a1f4-auth-errors"].clone();
    after.state = "firing".into();
    f.state.push_alert(after);
    next(&rx, |u| matches!(u, Update::Alert(a) if a.state == "firing" && a.rule_id == "0199a1f4-auth-errors"));
    let m = c.model();
    assert_eq!(m.parse_failures, 1);
    assert!(m.last_parse_error.as_deref().unwrap().starts_with("alert: "), "{:?}", m.last_parse_error);
    assert!(!m.alerts.contains_key("alert/x"));

    // Actions are refused, as a reply.
    let r = c.action("alert/0199a1f2-checkout-p99", "silence", json!({})).wait(T);
    assert!(matches!(r, Err(Error::Reply(ref why)) if why.contains("no actions")), "{r:?}");
}

#[test]
fn a_channel_closed_with_a_reason_is_down_with_that_reason() {
    let f = signoz();
    let c = signoz_client(&f);
    c.wait_connected(T).unwrap();
    f.state.close_channel("SigNoz didn't answer 3 polls (HTTP 503)");
    let end = Instant::now() + T;
    while c.last_down().is_none() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(c.last_down().as_deref(), Some("the source closed the channel (phx_error): SigNoz didn't answer 3 polls (HTTP 503)"));
    // It rejoins.
    c.wait_connected(T).unwrap();
}

//! The client against the fake Fleet Channel: over a websocket in-process,
//! and over stdio with the `bg-fake-fleet` binary.

use std::time::{Duration, Instant};

use battleground_source::fake::{Control, FakeFleet, FakeState, demo_model, finished_run};
use battleground_source::{Client, Endpoint, Error, Event, Source, Status, Update, read_text};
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
    Client::start("portal", Endpoint::Url { url: f.url(), token: token.map(String::from) })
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
    f.state.0.lock().unwrap().model.upsert_run(finished_run("morning-report", "0000000000000001", "succeeded", 1_766_600_000, 60, None));
    next(&rx, |u| matches!(u, Update::Snapshot));
    assert_eq!(c.status(), Status::Connected);
    assert_eq!(f.state.joins(), 2);
    assert!(c.model().runs.contains_key("run/0000000000000001"));
}

#[test]
fn command_source_over_stdio() {
    let c = Client::start("portal", Endpoint::Command { argv: vec![env!("CARGO_BIN_EXE_bg-fake-fleet").into(), "--stdio".into()] });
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

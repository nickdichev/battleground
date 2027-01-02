//! Recorded source sessions (`tests/recordings/*.rec`) replayed to the client
//! over the command transport, the way `bgr` and the app reach a
//! `command=` source: a config line, `battleground_source::start`, and
//! `bg-fake-source --replay FILE` as the program. Then the client's model is
//! checked. `docs/testing.md` ("Source recordings") has the format and the
//! how-to, and the part still to do: recordings of the real desk and deploys.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use battleground_source::fake::{FakeFleet, FakeState};
use battleground_source::fakedesk::{DeskActor, desk_items, filed_item};
use battleground_source::recording::{self, Dir, Known, Recording, SCRUB_RULES, TIME_BASE, TextMode};
use battleground_source::{Client, Endpoint, HistoryState, Model, Source};
use serde_json::Value;

const T: Duration = Duration::from_secs(10);

fn recordings() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recordings")
}

fn load(path: &Path) -> Recording {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    Recording::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Replay `path` as the configured command source `name`, and wait until
/// every recorded frame has reached the client: the replay answers a `read`
/// only after it wrote the last one, and the line keeps the order.
fn replay(path: &Path, name: &str) -> (Client, Recording) {
    let rec = load(path);
    let (bin, file) = (env!("CARGO_BIN_EXE_bg-fake-source"), path.display().to_string());
    assert!(!bin.contains(char::is_whitespace) && !file.contains(char::is_whitespace), "command= is split on whitespace: {bin} {file}");
    let (cfg, problems) = battleground_config::parse(&format!("source \"{name}\" command=\"{bin} --replay {file}\" topic=\"{}\"\n", rec.topic()));
    assert!(problems.is_empty(), "{problems:?}");
    let c = battleground_source::start(&cfg.sources[0]);
    c.wait_connected(T).unwrap_or_else(|e| panic!("{file}: {e:?}"));
    let got = rec.lines.iter().filter(|l| l.dir == Dir::Got).count();
    assert_eq!(c.read("replay").wait(T).unwrap(), format!("replayed {got} frames"));
    (c, rec)
}

/// What every replay must show: no record failed to parse, and every record
/// the source sent (in the join's snapshot or a push) is in the model, in
/// the map of its kind, unless a later `run_removed` took it away.
fn check_all_records_arrived(m: &Model, rec: &Recording) {
    assert_eq!(m.parse_failures, 0, "a record did not parse: {:?}", m.last_parse_error);
    let mut want: BTreeSet<(String, String)> = BTreeSet::new();
    for l in rec.lines.iter().filter(|l| l.dir == Dir::Got) {
        let payload = &l.frame[4];
        match l.event() {
            "phx_reply" if l.frame[1] == "1" => {
                for kind in ["agents", "runs", "items", "targets", "deployments", "promotions", "requests"] {
                    for r in payload.pointer(&format!("/response/{kind}")).and_then(Value::as_array).into_iter().flatten() {
                        want.insert((kind.to_string(), r["id"].as_str().unwrap_or_default().to_string()));
                    }
                }
            }
            "run_removed" => {
                let id = payload["id"].as_str().or(payload["run_id"].as_str()).unwrap_or_default();
                want.retain(|(k, i)| !(k == "runs" && i.trim_start_matches("run/") == id.trim_start_matches("run/")));
            }
            // Events have no id of their own (a fleet test counts them).
            "event" => {}
            event => {
                if let Some(r) = payload.get(event) {
                    want.insert((format!("{event}s"), r["id"].as_str().unwrap_or_default().to_string()));
                }
            }
        }
    }
    assert!(!want.is_empty(), "the recording carries no records");
    for (kind, id) in want {
        let there = match kind.as_str() {
            "agents" => m.agents.contains_key(&id),
            "runs" => m.runs.contains_key(&id),
            "items" => m.items.contains_key(&id),
            "targets" => m.targets.contains_key(&id),
            "deployments" => m.deployments.contains_key(&id),
            "promotions" => m.promotions.contains_key(&id),
            "requests" => m.requests.contains_key(&id),
            other => panic!("a record of an unknown kind: {other}"),
        };
        assert!(there, "{kind} {id} is not in the model");
    }
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[test]
fn the_fakes_fleet_recording_replays() {
    let (c, rec) = replay(&recordings().join("fleet-fake.rec"), "portal");
    let m = c.model();
    check_all_records_arrived(&m, &rec);
    assert_eq!(m.agents.len(), 3);
    // The live run of the snapshot ended, and a whole run was played: 8 events, then success.
    assert_eq!(m.runs["run/d4e5f60718293a4b"].outcome, "succeeded");
    let played = rec.lines.iter().find(|l| l.event() == "event").and_then(|l| l.frame[4]["run_id"].as_str()).expect("a played run");
    assert_eq!(m.events_of(played).len(), 8);
    assert_eq!((m.runs[&format!("run/{played}")].agent.as_str(), m.runs[&format!("run/{played}")].outcome.as_str()), ("o11y-triage", "succeeded"));
    assert!(m.runs.values().any(|r| r.agent == "morning-report" && r.is_running()), "the next run had begun");
    // The history request was answered from the recording, and its rows moved to this clock:
    // none is older than the week asked for, so none was pruned away.
    assert!(matches!(m.history_state, HistoryState::Loaded { .. }), "{:?}", m.history_state);
    assert!(!m.history.is_empty());
    assert!(m.history.values().all(|h| h.started() > now() - 8.0 * 86_400.0));
    assert_eq!(m.agents["agent/o11y-triage"].host.as_deref(), Some("host-1"), "the machine's name was scrubbed");
}

#[test]
fn the_fakes_desk_recording_replays() {
    let (c, rec) = replay(&recordings().join("desk-fake.rec"), "desk");
    let m = c.model();
    check_all_records_arrived(&m, &rec);
    // The seven demo items, and one the player filed.
    assert_eq!(m.items.len(), 8);
    // The attention queue's fields: an FYI, a reminder pushed back, a decision snoozed (its
    // deferred_until moved with the other times, so still ahead: snoozed here too).
    assert_eq!((m.items["item/01JD8R2F9M"].kind.as_str(), m.items["item/01JD8S4H1K"].kind.as_str()), ("fyi", "reminder"));
    assert!(m.items["item/01JD8S4H1K"].deferred_at.is_some() && !m.items["item/01JD8S4H1K"].snoozed());
    assert!(m.items["item/01JD8T6J3N"].snoozed() && !m.items["item/01JD8T6J3N"].needs_answer());
    let filed = &m.items["item/01JDPLAY0001"];
    assert_eq!(filed.state, "open");
    assert_eq!(filed.filer, m.items["item/01JD8M3Q7Z"].filer, "one filer, one pseudonym");
    assert!(filed.filer.starts_with("person-") && filed.queue_owner.starts_with("person-"));
    // Its deadline was moved with the rest: still ahead.
    let deadline = filed.deadline.as_ref().and_then(serde_json::Number::as_f64).expect("a deadline");
    assert!(deadline > now(), "{deadline}");
}

#[test]
fn the_fakes_deploys_recording_replays() {
    let (c, rec) = replay(&recordings().join("deploys-fake.rec"), "deploy");
    let m = c.model();
    check_all_records_arrived(&m, &rec);
    assert_eq!(m.targets.len(), 4);
    // The staging deployment moved a step after the snapshot: the push won.
    let pushed = rec.lines.iter().rev().find(|l| l.event() == "deployment").expect("a deployment push");
    let id = pushed.frame[4]["deployment"]["id"].as_str().unwrap();
    let done = |steps: &[battleground_source::Step]| steps.iter().filter(|s| s.state == "succeeded").count();
    assert_eq!(done(&m.deployments[id].steps), 3);
    assert!(!m.promotions.is_empty() && !m.requests.is_empty());
}

/// Words no recording holds, the same on every computer: the rescrub below
/// must fail only for a leak, never because this computer's user or host is
/// called like a word the fake uses (`agent`, `desk`, `fleet`, …).
fn made_up_computer() -> Known {
    let mut k = Known::none();
    k.add("/Users/quillonzed", "/home/user");
    k.add("quillonzed", "user");
    k.add("zephyrbox-mbp.example.org", "host");
    k.add("zephyrbox-mbp", "host");
    k
}

/// Every committed recording is already scrubbed (scrubbing it again, in
/// the mode its header names and with made-up words of a computer to remove
/// too, changes nothing and stops on nothing), says in its header what made
/// it, when and how its text was written, and holds no frame the recorder
/// must never send. Only a recording of the fake keeps its text.
#[test]
fn every_committed_recording_is_scrubbed_and_says_where_it_came_from() {
    let mut n = 0;
    for entry in std::fs::read_dir(recordings()).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rec") {
            continue;
        }
        n += 1;
        let rec = load(&path);
        for key in ["topic", "from", "made-by", "recorded", "scrubbed", "text", "tried-against-real"] {
            assert!(rec.get(key).is_some_and(|v| !v.is_empty()), "{}: no `{key}` in the header", path.display());
        }
        assert_eq!(rec.get("time-base"), Some(TIME_BASE.to_string().as_str()), "{}", path.display());
        assert!(rec.get("scrubbed").is_some_and(|s| s.ends_with(&format!("scrub rules {SCRUB_RULES}"))), "{}: made with older scrub rules", path.display());
        let mode = TextMode::of(&rec);
        if mode == TextMode::Kept {
            assert!(rec.get("from").is_some_and(|f| f.starts_with("the fake")), "{}: text is kept only in a recording of the fake", path.display());
        }
        let (again, _) = recording::scrub(&rec, TIME_BASE as f64, &made_up_computer(), mode).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(again, rec, "{}: scrubbing it again changed it", path.display());
        assert_eq!(again.to_text(), std::fs::read_to_string(&path).unwrap(), "{}: not as the recorder writes it", path.display());
        for l in rec.lines.iter().filter(|l| l.dir == Dir::Sent) {
            assert!(matches!(l.event(), "phx_join" | "history"), "{}: the recorder sent {}", path.display(), l.event());
        }
    }
    assert!(n >= 3, "the fake's three recordings");
}

/// The recorder against a live source that is not the fake's command (the
/// fake agent-desk in-process, over a websocket with a token): it records
/// the join and a push, its text is replaced but the keep-list's fields, the
/// token is nowhere in what it writes, and what it writes replays to as many
/// items, in the same states. Keeping the text is refused.
#[test]
fn the_recorder_records_a_live_source_and_its_recording_replays() {
    let token = "Zq8XwP2mN5vB7cR1tY4uI0oLpK";
    let state = FakeState::desk(desk_items(), DeskActor::Person).with_token(token);
    let f = FakeFleet::serve("127.0.0.1:0", state.clone()).unwrap();
    let endpoint = Endpoint::Url { url: f.url(), token: Some(token.into()), bearer: false };
    let refused = recording::record(&endpoint, "queue", Duration::from_millis(100), None, TextMode::Kept).err().expect("keep-text refused");
    assert!(refused.contains("--keep-text"), "{refused}");
    assert_eq!(state.joins(), 0, "refused before it connected");
    let pusher = std::thread::spawn({
        let state = state.clone();
        move || {
            // After the join (the fake sends pushes only to a joined line).
            let end = std::time::Instant::now() + T;
            while state.joins() == 0 && std::time::Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(200));
            state.push_item(filed_item(7));
        }
    });
    let raw = recording::record(&endpoint, "queue", Duration::from_millis(1500), None, TextMode::Replaced).unwrap();
    pusher.join().unwrap();
    let (rec, n) = recording::finish(&raw, "queue", "the fake, in a test", "the test", &Known::none(), TextMode::Replaced).unwrap();
    assert!(n.replaced > 0, "{n:?}");
    let text = rec.to_text();
    assert!(!text.contains(token), "the token is in the recording");
    assert!(!text.contains("127.0.0.1"), "an address stayed");
    let fake = state.model();
    for i in fake.items.values() {
        assert!(!text.contains(&i.title) && !text.contains(&i.item_id), "an item's title or id stayed: {}", i.item_id);
    }
    assert_eq!(
        rec.lines.iter().map(|l| (l.dir, l.event().to_string())).collect::<Vec<_>>(),
        [(Dir::Sent, "phx_join".into()), (Dir::Got, "phx_reply".into()), (Dir::Got, "item".into())]
    );
    let dir = std::env::temp_dir().join(format!("bg-replay-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("desk.rec");
    std::fs::write(&path, &text).unwrap();
    let (c, rec) = replay(&path, "desk");
    let m = c.model();
    check_all_records_arrived(&m, &rec);
    let states = |m: &Model| m.items.values().map(|i| (i.state.clone(), i.urgency.clone(), i.actions.clone())).collect::<Vec<_>>();
    let (mut got, mut want) = (states(&m), states(&fake));
    got.sort();
    want.sort();
    assert_eq!(got, want, "as many items, in the same states, urgencies and actions");
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The keep-list is enough: each of the fake's recordings, scrubbed again
/// with its text replaced (as a real source's would be), replays to as many
/// records of each kind, in the same states and outcomes.
#[test]
fn a_recording_with_its_text_replaced_replays_to_the_same_shape() {
    let dir = std::env::temp_dir().join(format!("bg-replay-replaced-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (file, name) in [("fleet-fake.rec", "portal"), ("desk-fake.rec", "desk"), ("deploys-fake.rec", "deploy")] {
        let kept = load(&recordings().join(file));
        let (mut replaced, _) = recording::scrub(&kept, TIME_BASE as f64, &Known::none(), TextMode::Replaced).unwrap();
        replaced.set("text", TextMode::Replaced.header());
        let text = replaced.to_text();
        assert!(!text.contains("Drop the legacy invoices") && !text.contains("o11y-triage") && !text.contains("brand-builder"), "{file}: text stayed");
        let path = dir.join(file);
        std::fs::write(&path, &text).unwrap();
        let (a, _) = replay(&recordings().join(file), name);
        let (b, rec) = replay(&path, name);
        let (ma, mb) = (a.model(), b.model());
        check_all_records_arrived(&mb, &rec);
        let shape = |m: &Model| {
            let mut v: Vec<String> = m.runs.values().map(|r| format!("run {} {}", r.outcome, r.is_running())).collect();
            v.extend(m.items.values().map(|i| format!("item {} {} {:?}", i.state, i.urgency, i.actions)));
            v.extend(m.deployments.values().map(|d| format!("deployment {} {} {}", d.state, d.deployment_kind, d.steps.iter().filter(|s| s.state == "succeeded").count())));
            v.extend(m.targets.values().map(|t| format!("target {:?} {}", t.environment, t.is_production())));
            v.push(format!("{} agents, {} promotions, {} requests, {} history", m.agents.len(), m.promotions.len(), m.requests.len(), m.history.len()));
            v.sort();
            v
        };
        assert_eq!(shape(&mb), shape(&ma), "{file}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fake over the command transport is the one source whose text may be
/// kept: its recording holds the fake's own titles.
#[test]
fn the_fake_over_the_command_transport_may_keep_its_text() {
    let bin = env!("CARGO_BIN_EXE_bg-fake-source");
    let endpoint = Endpoint::Command { argv: vec![bin.into(), "--desk".into(), "--stdio".into()] };
    assert!(recording::is_the_fake(&endpoint));
    let raw = recording::record(&endpoint, "queue", Duration::from_millis(1500), None, TextMode::Kept).unwrap();
    let (rec, _) = recording::finish(&raw, "queue", "the fake, in a test", "the test", &Known::none(), TextMode::Kept).unwrap();
    assert_eq!(rec.get("text"), Some(TextMode::Kept.header()));
    let text = rec.to_text();
    assert!(text.contains("Drop the legacy invoices table?"), "{text}");
}

// ---------------------------------------------------------------------------
// Part 2 (plan item 5.8): recordings of the real services. Not made yet; see
// docs/testing.md, "Source recordings", for the one command each needs. When a
// file is committed, remove the `#[ignore]` and add what it must show.

#[test]
#[ignore = "5.8 part 2: no recording of the real agent-desk yet (tried against real: not yet; docs/testing.md)"]
fn the_real_desks_recording_replays() {
    let (c, rec) = replay(&recordings().join("desk-real.rec"), "desk");
    check_all_records_arrived(&c.model(), &rec);
}

#[test]
#[ignore = "5.8 part 2: no recording of the real deploy-control yet (tried against real: not yet; docs/testing.md)"]
fn the_real_deploys_recording_replays() {
    let (c, rec) = replay(&recordings().join("deploys-real.rec"), "deploy");
    check_all_records_arrived(&c.model(), &rec);
}

//! `bgr` on source nodes, against the fake Fleet Channel (in-process, a
//! free port). No herdr-core is involved: these verbs don't need one.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use battleground_source::Agent;
use battleground_source::fake::{Control, FakeFleet, FakeState, demo_model, finished_run};
use battleground_testkit::{self as testkit, Root, hc_required, skip_if as skip};
use serde_json::{Value, json};

/// Points a `bgr` command at the config in `dir` and away from the user's herdr-core: a private (absent) one that can't start.
fn isolated(mut c: Command, dir: &std::path::Path) -> Command {
    testkit::isolate(&mut c, dir, "bgsrc").env("BG_CONFIG", dir.join("config.kdl")).env("BG_HC", "/nonexistent/hc");
    c
}

struct Env {
    fake: FakeFleet,
    dir: PathBuf,
    _root: Root,
}

impl Env {
    fn new(tag: &str, token: Option<&str>) -> Env {
        let mut s = FakeState::new(demo_model());
        if let Some(t) = token {
            s = s.with_token(t);
        }
        let fake = FakeFleet::serve("127.0.0.1:0", s).unwrap();
        let root = Root::new(&format!("src-{tag}"));
        let dir = root.0.clone();
        let token_env = if token.is_some() { " token-env=\"BG_TEST_PORTAL_TOKEN\"" } else { "" };
        std::fs::write(dir.join("config.kdl"), format!("source \"portal\" url=\"{}\"{token_env}\n", fake.url())).unwrap();
        Env { fake, dir, _root: root }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bgr"));
        c.args(args);
        isolated(c, &self.dir)
    }

    fn bgr(&self, args: &[&str]) -> Output {
        testkit::output(&mut self.cmd(args))
    }

    fn with_token(&self, token: &str, args: &[&str]) -> Output {
        testkit::output(self.cmd(args).env("BG_TEST_PORTAL_TOKEN", token))
    }
}

fn ok(o: &Output) -> String {
    assert!(o.status.success(), "exit {:?}\nstdout: {}\nstderr: {}", o.status.code(), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout.clone()).unwrap()
}

fn json_of(o: &Output) -> Value {
    serde_json::from_str(&ok(o)).unwrap()
}

fn err(o: &Output) -> (i32, String) {
    assert!(!o.status.success(), "unexpected success: {}", String::from_utf8_lossy(&o.stdout));
    (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stderr).into_owned())
}

#[test]
fn source_list() {
    let e = Env::new("list", Some("tok"));
    let v = json_of(&e.with_token("tok", &["source", "list", "--json"]));
    assert_eq!(v[0]["name"], "portal");
    assert_eq!(v[0]["status"], "connected");
    assert_eq!(v[0]["agents"], 3);
    assert_eq!(v[0]["live_runs"], 1);
    assert_eq!(v[0]["attention"], json!(["portal:run/b2c3d4e5f6071829"]));
    assert_eq!(v[0]["token"], json!({"env": "BG_TEST_PORTAL_TOKEN", "set": true}));
    // Without the token: unreachable, and why.
    let v = json_of(&e.bgr(&["source", "list", "--json"]));
    assert_eq!(v[0]["status"], "unreachable");
    let reason = v[0]["reason"].as_str().unwrap();
    assert!(reason.contains("403") && reason.contains("$BG_TEST_PORTAL_TOKEN is not set or is empty"), "{v}");
    // A wrong token: rejected, the variable named, the token not printed.
    let v = json_of(&e.with_token("wr0ng-tok", &["source", "list", "--json"]));
    let reason = v[0]["reason"].as_str().unwrap();
    assert!(reason.contains("403") && reason.contains("bad token") && reason.contains("the token was rejected") && reason.contains("$BG_TEST_PORTAL_TOKEN"), "{v}");
    assert!(!v.to_string().contains("wr0ng-tok"), "{v}");
    let shown = ok(&e.with_token("wr0ng-tok", &["source", "list"]));
    assert!(shown.contains("the token was rejected: check $BG_TEST_PORTAL_TOKEN") && !shown.contains("wr0ng-tok"), "{shown}");
    let text = ok(&e.with_token("tok", &["source", "list"]));
    assert!(text.starts_with("portal") && text.contains("3 agents"), "{text}");
    // No token-env in the config: say the source wants one.
    std::fs::write(e.dir.join("config.kdl"), format!("source \"portal\" url=\"{}\"\n", e.fake.url())).unwrap();
    let shown = ok(&e.bgr(&["source", "list"]));
    assert!(shown.contains("none is configured"), "{shown}");
}

#[test]
fn read_agents_and_runs() {
    let e = Env::new("read", None);
    let t = ok(&e.bgr(&["read", "portal:agent/morning-report"]));
    assert!(t.starts_with("portal:agent/morning-report") && t.contains("timer 07:00") && t.contains("succeeded"), "{t}");
    let v = json_of(&e.bgr(&["read", "portal:agent/morning-report", "--json"]));
    assert_eq!((v["node"].as_str(), v["name"].as_str()), (Some("portal:agent/morning-report"), Some("morning-report")));
    let v = json_of(&e.bgr(&["read", "portal:run/d4e5f60718293a4b", "--json"]));
    assert_eq!(v["outcome"], "running");
    assert_eq!(v["events"].as_array().unwrap().len(), 9);
    let t = ok(&e.bgr(&["read", "portal:run/d4e5f60718293a4b", "-n", "2"]));
    assert_eq!(t.lines().count(), 2, "{t}");
    // A source without `read`: bgr's own view.
    e.fake.state.set_read(false);
    let t = ok(&e.bgr(&["read", "portal:run/b2c3d4e5f6071829"]));
    assert!(t.contains("failed: timeout"), "{t}");
    let (code, msg) = err(&e.bgr(&["read", "portal:agent/nobody"]));
    assert_eq!(code, 1);
    assert!(msg.contains("no agent portal:agent/nobody") && msg.contains("o11y-triage"), "{msg}");
    let (_, msg) = err(&e.bgr(&["read", "beads:issue/1"]));
    assert!(msg.contains("no source \"beads\""), "{msg}");
}

#[test]
fn wait_on_runs_and_agents() {
    let e = Env::new("wait", None);
    // AE1: finished already: at once.
    let t0 = Instant::now();
    let t = ok(&e.bgr(&["wait", "portal:run/b2c3d4e5f6071829"]));
    assert!(t.contains("failed") && t.contains("timeout: deadline"), "{t}");
    assert!(t0.elapsed() < Duration::from_secs(5));
    // A running one blocks until the finish row.
    let child = e.cmd(&["wait", "portal:run/d4e5f60718293a4b", "--json", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let mut done = finished_run("o11y-triage", "d4e5f60718293a4b", "succeeded", 1_766_500_000, 42, None);
    done.session_id = Some("5e55d4e5".into());
    e.fake.state.push_run(done);
    // As the console does: the agent's counter follows.
    let a = e.fake.state.0.lock().unwrap().model.agents["agent/o11y-triage"].clone();
    e.fake.state.push_agent(Agent { live_runs: 0, ..a });
    let out = testkit::wait_output(child);
    let v = json_of(&out);
    assert_eq!((v["outcome"].as_str(), v["node"].as_str()), (Some("succeeded"), Some("portal:run/d4e5f60718293a4b")));
    // The agent has no live run now.
    let t = ok(&e.bgr(&["wait", "portal:agent/o11y-triage", "--timeout", "5"]));
    assert!(t.contains("idle") && t.contains("succeeded"), "{t}");
    // Timeout: exit 1 and say so.
    let mut live = finished_run("morning-report", "1111111111111111", "running", 1_766_600_000, 0, None);
    live.ended_at = None;
    e.fake.state.push_run(live);
    let (code, msg) = err(&e.bgr(&["wait", "portal:run/1111111111111111", "--timeout", "1"]));
    assert_eq!(code, 1);
    assert!(msg.contains("timed out") && msg.contains("still running"), "{msg}");
    let (_, msg) = err(&e.bgr(&["wait", "portal:run/nope", "--timeout", "2"]));
    assert!(msg.contains("no run portal:run/nope"), "{msg}");
}

#[test]
fn send_is_enqueue_job() {
    let e = Env::new("send", None);
    // AE3: the default Control refuses, naming the agent.
    let (code, msg) = err(&e.bgr(&["send", "portal:agent/o11y-triage", "look at X"]));
    assert_eq!(code, 1);
    assert!(msg.contains("control disabled") && msg.contains("o11y-triage"), "{msg}");
    e.fake.state.set_control(Control::Accept);
    assert_eq!(ok(&e.bgr(&["send", "portal:agent/o11y-triage", "look at X"])).trim(), "ok");
    let v = json_of(&e.bgr(&["send", "portal:agent/o11y-triage", "and Y", "--json"]));
    assert_eq!(v["status"], "accepted");
    let sent = e.fake.state.actions();
    assert_eq!(sent[1], json!({"node": "agent/o11y-triage", "action": "enqueue_job", "args": {"message": "look at X"}}));
    let (_, msg) = err(&e.bgr(&["send", "portal:run/b2c3d4e5f6071829", "hi"]));
    assert!(msg.contains("send goes to an agent"), "{msg}");
}

#[test]
fn step_in_returns_a_spawn_spec() {
    let e = Env::new("action", None);
    // AE4: with a session id, --resume it.
    let v = json_of(&e.bgr(&["action", "portal:run/b2c3d4e5f6071829", "step_in", "--json"]));
    assert_eq!(v["spawn"]["argv"], json!(["agent-portal-review-database-interactive", "--resume", "5e55b2c3d4e5f6071829"]));
    assert_eq!(v["spawn"]["host"], "netc-man-agents-1");
    // Without one, the same without --resume.
    let mut r = finished_run("morning-report", "2222222222222222", "failed", 1_766_700_000, 5, Some("boom"));
    r.session_id = None;
    e.fake.state.0.lock().unwrap().model.runs.clear();
    e.fake.state.push_run(r);
    let v = json_of(&e.bgr(&["action", "portal:run/2222222222222222", "step_in", "--json"]));
    assert_eq!(v["spawn"]["argv"], json!(["agent-morning-report-interactive"]));
    let (_, msg) = err(&e.bgr(&["action", "portal:agent/o11y-triage", "explode"]));
    assert!(msg.contains("no action \"explode\""), "{msg}");
    let (_, msg) = err(&e.bgr(&["action", "t7", "step_in"]));
    assert!(msg.contains("isn't a source node"), "{msg}");
}

#[test]
#[should_panic(expected = "BG_REQUIRE_HC")]
fn a_skip_under_require_is_a_failure() {
    skip(hc_required(Some("1".as_ref())), "bg-fake-source isn't built");
}

#[test]
fn require_hc_is_off_when_empty_or_zero() {
    assert!(!hc_required(None) && !hc_required(Some("".as_ref())) && !hc_required(Some("0".as_ref())));
    assert!(hc_required(Some("1".as_ref())));
}

#[test]
fn a_command_source() {
    // bg-fake-source sits beside bgr once the workspace's tests are built (it needs the source
    // crate's `fake` feature, which `cargo test --workspace` turns on).
    let fake = PathBuf::from(env!("CARGO_BIN_EXE_bgr")).with_file_name("bg-fake-source");
    if !fake.is_file() {
        skip(hc_required(std::env::var_os("BG_REQUIRE_HC").as_deref()), &format!("{} isn't built", fake.display()));
        return;
    }
    let root = Root::new("srccmd");
    let dir = root.0.clone();
    std::fs::write(dir.join("config.kdl"), format!("source \"fake\" command=\"{} --stdio\"\n", fake.display())).unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_bgr"));
    c.args(["read", "fake:agent/o11y-triage", "--json"]);
    let o = testkit::output(&mut isolated(c, &dir));
    let v = json_of(&o);
    assert_eq!(v["node"], "fake:agent/o11y-triage");

    // A bare name is found beside bgr, with nothing on PATH (the app from
    // Finder, and bg-signoz beside it).
    std::fs::write(dir.join("config.kdl"), "source \"fake\" command=\"bg-fake-source --stdio\"\n").unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_bgr"));
    c.args(["read", "fake:agent/o11y-triage", "--json"]);
    let v = json_of(&testkit::output(isolated(c, &dir).env("PATH", "")));
    assert_eq!(v["node"], "fake:agent/o11y-triage");
}

#[test]
fn an_agent_with_a_live_run_counted_is_not_settled() {
    let e = Env::new("livecount", None);
    // No running run in the model, but the agent counts one (a job's run
    // the snapshot lacks, or a push still to come): not idle.
    let a = e.fake.state.0.lock().unwrap().model.agents["agent/morning-report"].clone();
    assert!(!e.fake.state.0.lock().unwrap().model.runs_of("morning-report").iter().any(|r| r.is_running()));
    e.fake.state.push_agent(Agent { live_runs: 1, ..a });
    let (code, msg) = err(&e.bgr(&["wait", "portal:agent/morning-report", "--timeout", "1"]));
    assert_eq!(code, 1);
    assert!(msg.contains("still has a live run"), "{msg}");
}

#[test]
fn send_wait_waits_for_the_jobs_run() {
    let e = Env::new("sendwait", None);
    e.fake.state.set_control(Control::Accept);
    // morning-report is idle with finished runs: the old ones don't count.
    let child = e.cmd(&["send", "portal:agent/morning-report", "go", "--wait", "--timeout", "30", "--json"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let t0 = Instant::now();
    while e.fake.state.actions().is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(10), "no action came");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(800));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let mut live = finished_run("morning-report", "3333333333333333", "running", now, 0, None);
    live.ended_at = None;
    e.fake.state.push_run(live);
    std::thread::sleep(Duration::from_millis(800));
    let mut child = child;
    assert!(child.try_wait().unwrap().is_none(), "returned while the job's run was running");
    e.fake.state.push_run(finished_run("morning-report", "3333333333333333", "succeeded", now, 3, None));
    let v = json_of(&testkit::wait_output(child));
    assert_eq!(v["reply"]["status"], "accepted");
    assert_eq!((v["run"]["node"].as_str(), v["run"]["outcome"].as_str()), (Some("portal:run/3333333333333333"), Some("succeeded")));
    // No run comes: a timeout that says so.
    let (code, msg) = err(&e.bgr(&["send", "portal:agent/morning-report", "again", "--wait", "--timeout", "1"]));
    assert_eq!(code, 1);
    assert!(msg.contains("no run started for the job"), "{msg}");
    let (_, msg) = err(&e.bgr(&["send", "t7", "hi", "--wait"]));
    assert!(msg.contains("--wait is for source agents"), "{msg}");
}

#[test]
fn open_is_step_in_only_and_never_local_by_default() {
    let e = Env::new("open", None);
    e.fake.state.set_control(Control::Accept);
    let (code, msg) = err(&e.bgr(&["action", "portal:agent/o11y-triage", "run_now", "--open"]));
    assert_eq!(code, 1);
    assert!(msg.contains("--open is for step_in"), "{msg}");
    assert!(e.fake.state.actions().is_empty(), "the action was sent: {:?}", e.fake.state.actions());
    // A spec that names no host would run here: refused, with its argv.
    let a = e.fake.state.0.lock().unwrap().model.agents["agent/o11y-triage"].clone();
    e.fake.state.push_agent(Agent { host: None, ..a });
    let (code, msg) = err(&e.bgr(&["action", "portal:agent/o11y-triage", "step_in", "--open"]));
    assert_eq!(code, 1);
    assert!(msg.contains("not opened") && msg.contains("agent-o11y-triage-interactive") && msg.contains("--allow-local"), "{msg}");
}

#[test]
fn wait_on_a_removed_run_says_so() {
    let e = Env::new("removed", None);
    let mut live = finished_run("morning-report", "4444444444444444", "running", 1_766_600_000, 0, None);
    live.ended_at = None;
    e.fake.state.push_run(live);
    let child = e.cmd(&["wait", "portal:run/4444444444444444", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    e.fake.state.remove_run("4444444444444444");
    let (code, msg) = err(&testkit::wait_output(child));
    assert_eq!(code, 3);
    assert!(msg.contains("portal:run/4444444444444444: run removed (took no job)"), "{msg}");
}

#[test]
fn source_list_shows_records_that_did_not_parse() {
    let e = Env::new("badrec", None);
    e.fake.state.add_raw_snapshot_record("agents", json!({"name": "no id\u{1b}[31m"}));
    let v = json_of(&e.bgr(&["source", "list", "--json"]));
    assert_eq!(v[0]["status"], "connected");
    assert_eq!(v[0]["agents"], 3, "the good records arrive");
    assert_eq!(v[0]["parse_failures"], 1);
    let last = v[0]["last_parse_error"].as_str().unwrap();
    assert!(last.starts_with("agents: ") && last.contains("id"), "{last}");
    let text = ok(&e.bgr(&["source", "list"]));
    assert!(text.contains("1 record didn't parse; last: agents: "), "{text}");
    assert!(!text.contains('\u{1b}'), "{text:?}");
    // A clean source says nothing in text, and 0 / null in JSON.
    let e = Env::new("goodrec", None);
    let v = json_of(&e.bgr(&["source", "list", "--json"]));
    assert_eq!(v[0]["parse_failures"], 0);
    assert_eq!(v[0]["last_parse_error"], Value::Null);
    assert!(!ok(&e.bgr(&["source", "list"])).contains("didn't parse"));
}

// ----- asking an agent: `send --wait` follows the job's run by its job id -----

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

/// The id of the first job the fake has been asked for.
fn first_job(e: &Env) -> String {
    let t0 = Instant::now();
    loop {
        if let Some(j) = e.fake.state.jobs().first() {
            return j["job_id"].as_str().unwrap().to_string();
        }
        assert!(t0.elapsed() < Duration::from_secs(10), "no job came");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn ask_env(tag: &str) -> Env {
    let e = Env::new(tag, None);
    e.fake.state.set_control(Control::Ask);
    e
}

fn run_of(id: &str, started: u64, job: Option<&str>, outcome: &str, answer: Option<&str>) -> battleground_source::Run {
    let mut r = finished_run("morning-report", id, outcome, started, 2, None);
    if outcome == "running" {
        r.ended_at = None;
    }
    r.job_id = job.map(String::from);
    r.trigger_kind = job.map(|_| "operator".to_string());
    r.answer = answer.map(String::from);
    r
}

#[test]
fn send_wait_follows_the_run_with_the_jobs_id_when_two_start() {
    let e = ask_env("askpick");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    let now = now_secs();
    // Another run starts first and ends first (a timer's); it is not the job's.
    e.fake.state.push_run(run_of("aaaaaaaaaaaaaaaa", now, None, "running", None));
    e.fake.state.push_run(run_of("bbbbbbbbbbbbbbbb", now, Some(&job), "running", None));
    e.fake.state.push_run(run_of("aaaaaaaaaaaaaaaa", now, None, "succeeded", None));
    std::thread::sleep(Duration::from_millis(800));
    let mut child = child;
    assert!(child.try_wait().unwrap().is_none(), "returned when the other run ended");
    // The answer comes with the final state; the control characters are cleaned.
    e.fake.state.push_run(run_of("bbbbbbbbbbbbbbbb", now, Some(&job), "succeeded", Some("p99 rose at 14:10\n\u{1b}[2Jbecause of X")));
    let out = testkit::wait_output(child);
    let text = ok(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "queued for morning-report");
    assert_eq!(lines[1], format!("job {job}"));
    assert!(lines[2].starts_with("portal:run/bbbbbbbbbbbbbbbb succeeded"), "{text}");
    assert_eq!(&lines[3..], ["answer:", "p99 rose at 14:10", "[2Jbecause of X"], "{text}");
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn send_wait_json_has_the_job_and_the_answer_once() {
    let e = ask_env("askjson");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30", "--json"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    let now = now_secs();
    // The run is there, finished, with its answer, before the wait can look.
    let mut done = run_of("cccccccccccccccc", now, Some(&job), "succeeded", Some("the answer"));
    done.answer_truncated = Some(true);
    e.fake.state.push_run(done);
    let raw = String::from_utf8(testkit::wait_output(child).stdout).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["reply"]["job_id"], job.as_str());
    assert_eq!(v["run"]["job_id"], job.as_str());
    assert_eq!((v["run"]["answer"].as_str(), v["run"]["answer_truncated"].as_bool(), v["run"]["trigger_kind"].as_str()), (Some("the answer"), Some(true), Some("operator")));
    assert_eq!(v["run"]["node"], "portal:run/cccccccccccccccc");
    // Each field once: not again from `extra`.
    for k in ["job_id", "answer", "answer_truncated", "trigger_kind"] {
        assert_eq!(raw.matches(&format!("\"{k}\"")).count(), if k == "job_id" { 2 } else { 1 }, "{k} in {raw}");
    }
}

#[test]
fn send_wait_takes_a_job_id_that_comes_in_a_later_update() {
    let e = ask_env("asklate");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    let now = now_secs();
    // The run is seen first without its job id (and is not taken for the job's) ...
    e.fake.state.push_run(run_of("dddddddddddddddd", now, None, "running", None));
    std::thread::sleep(Duration::from_millis(600));
    // ... then finished, with the id, in one update: the run already seen.
    e.fake.state.push_run(run_of("dddddddddddddddd", now, Some(&job), "failed", None));
    let text = ok(&testkit::wait_output(child));
    assert!(text.contains("portal:run/dddddddddddddddd failed") && !text.contains("answer:"), "{text}");
}

#[test]
fn send_wait_times_out_with_and_without_the_jobs_run() {
    let e = ask_env("asktimeout");
    let (code, msg) = err(&e.bgr(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "1"]));
    assert_eq!(code, 1);
    let job = first_job(&e);
    assert!(msg.contains(&format!("no run started for job {job} yet")), "{msg}");
    // Its run is there and running: the timeout names it.
    let e = ask_env("asktimeout2");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "2"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    e.fake.state.push_run(run_of("eeeeeeeeeeeeeeee", now_secs(), Some(&job), "running", None));
    let (code, msg) = err(&testkit::wait_output(child));
    assert_eq!(code, 1);
    assert!(msg.contains("portal:eeeeeeeeeeeeeeee") || msg.contains("run/eeeeeeeeeeeeeeee"), "{msg}");
    assert!(msg.contains("still running"), "{msg}");
}

#[test]
fn send_to_an_agent_that_cannot_be_asked_is_refused() {
    let e = ask_env("askrefused");
    e.fake.state.set_askable("morning-report", false);
    let t0 = Instant::now();
    while !e.fake.state.0.lock().unwrap().model.agents["agent/morning-report"].actions.iter().all(|a| a != "enqueue_job") {
        assert!(t0.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
    let (code, msg) = err(&e.bgr(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "1"]));
    assert_eq!(code, 1);
    assert!(msg.contains("no action \"enqueue_job\""), "{msg}");
    assert!(e.fake.state.jobs().is_empty());
    // A refusal from the source is exit 1 too, and there is no job.
    let (code, msg) = err(&e.bgr(&["action", "portal:agent/o11y-triage", "run_now"]));
    assert_eq!(code, 1);
    assert!(msg.contains("refused") && msg.contains("only enqueue_job"), "{msg}");
    assert!(e.fake.state.jobs().is_empty());
}

#[test]
fn send_wait_prints_an_answer_that_comes_after_the_final_state() {
    let e = ask_env("asknatelate");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    let now = now_secs();
    e.fake.state.push_run(run_of("eeeeeeeeeeeeeeee", now, Some(&job), "succeeded", None));
    std::thread::sleep(Duration::from_millis(700));
    e.fake.state.push_run(run_of("eeeeeeeeeeeeeeee", now, Some(&job), "succeeded", Some("late\n\tindented")));
    let text = ok(&testkit::wait_output(child));
    assert!(text.contains("portal:run/eeeeeeeeeeeeeeee succeeded"), "{text}");
    assert!(text.ends_with("answer:\nlate\n    indented\n"), "{text}");
}

#[test]
fn send_wait_json_gets_an_answer_that_comes_after_the_final_state() {
    let e = ask_env("askjsonlate");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30", "--json"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    let now = now_secs();
    e.fake.state.push_run(run_of("ffffffffffffffff", now, Some(&job), "succeeded", None));
    std::thread::sleep(Duration::from_millis(700));
    e.fake.state.push_run(run_of("ffffffffffffffff", now, Some(&job), "succeeded", Some("late")));
    let v: Value = serde_json::from_str(&ok(&testkit::wait_output(child))).unwrap();
    assert_eq!(v["run"]["answer"], "late");
}

#[test]
fn send_wait_without_an_answer_ends_with_the_runs_exit_code() {
    let e = ask_env("asknoanswer");
    let child = e.cmd(&["send", "portal:agent/morning-report", "why?", "--wait", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let job = first_job(&e);
    e.fake.state.push_run(run_of("9999999999999999", now_secs(), Some(&job), "succeeded", None));
    let t0 = Instant::now();
    let text = ok(&testkit::wait_output(child));
    assert!(text.contains("portal:run/9999999999999999 succeeded") && !text.contains("answer:"), "{text}");
    assert!(t0.elapsed() < Duration::from_secs(10), "the grace is bounded");
}

// `token-file=`: an agent's desk source on a tagged machine. bgr reads the
// token from a 0400 file (a symlink to one, as clan provisions it) and the
// fake desk lets it read; a file open to others is refused before anything
// is sent, and neither the token nor the file's contents is printed.
#[test]
fn a_desk_source_with_a_token_file() {
    use battleground_source::fakedesk::{DeskActor, desk_items};
    use std::os::unix::fs::PermissionsExt;
    let fake = FakeFleet::serve("127.0.0.1:0", FakeState::desk(desk_items(), DeskActor::Agent).with_token("s3cret-desk")).unwrap();
    let root = Root::new("src-tokenfile");
    let dir = root.0.clone();
    let secret = dir.join("secret");
    std::fs::write(&secret, "s3cret-desk").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o400)).unwrap();
    let link = dir.join("herdr-orchestrator");
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    std::fs::write(dir.join("config.kdl"), format!("source \"desk\" url=\"{}\" topic=\"queue\" token-file=\"{}\"\n", fake.url(), link.display())).unwrap();
    let e = Env { fake, dir, _root: root };

    let v = json_of(&e.bgr(&["source", "list", "--json"]));
    assert_eq!((v[0]["status"].as_str(), v[0]["items"].as_u64(), v[0]["to_answer"].as_u64()), (Some("connected"), Some(7), Some(0)), "{v}");
    assert_eq!(v[0]["snoozed"].as_u64(), Some(1), "{v}");
    assert_eq!(v[0]["token"], json!({"file": link.display().to_string(), "set": true}));
    let t = ok(&e.bgr(&["read", "desk:item/01JD8M3Q7Z"]));
    assert!(t.contains("Drop the legacy invoices table?"), "{t}");
    assert!(!t.contains("s3cret-desk"), "{t}");

    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (code, msg) = err(&e.bgr(&["read", "desk:item/01JD8M3Q7Z"]));
    assert_eq!(code, 1, "{msg}");
    assert!(msg.contains(&format!("token file {}: open to group or others (mode 644)", link.display())), "{msg}");
    let shown = ok(&e.bgr(&["source", "list"]));
    assert!(shown.contains("unreachable") && shown.contains(" (refused)") && !shown.contains("s3cret-desk"), "{shown}");
    assert!(!msg.contains("s3cret-desk"), "{msg}");
}

/// A fake `bg-signoz` (topic `signoz`) and a config naming it.
fn signoz_env(tag: &str) -> Env {
    let s = FakeState::signoz(battleground_source::fakesignoz::signoz_alerts(now_secs()));
    let fake = FakeFleet::serve("127.0.0.1:0", s).unwrap();
    let root = Root::new(&format!("src-{tag}"));
    let dir = root.0.clone();
    std::fs::write(dir.join("config.kdl"), format!("source \"signoz\" url=\"{}\" topic=\"signoz\"\n", fake.url())).unwrap();
    Env { fake, dir, _root: root }
}

const CHECKOUT: &str = "signoz:alert/0199a1f2-checkout-p99";

#[test]
fn signoz_alerts_are_listed_and_read() {
    let e = signoz_env("signoz-read");
    let t = ok(&e.bgr(&["source", "list"]));
    assert!(t.contains("connected") && t.contains("2 firing, 1 pending"), "{t}");
    let v = json_of(&e.bgr(&["source", "list", "--json"]));
    assert_eq!((v[0]["topic"].as_str(), v[0]["alerts"].as_u64(), v[0]["firing"].as_u64()), (Some("signoz"), Some(3), Some(2)));
    let t = ok(&e.bgr(&["read", CHECKOUT]));
    assert!(t.starts_with("signoz:alert/0199a1f2-checkout-p99 checkout p99 latency\nstate: firing · critical · for 20m"), "{t}");
    let v = json_of(&e.bgr(&["read", CHECKOUT, "--json"]));
    assert_eq!((v["node"].as_str(), v["labels"]["service.name"].as_str()), (Some(CHECKOUT), Some("cms-backend")));
    let (code, msg) = err(&e.bgr(&["read", "signoz:alert/nope"]));
    assert_eq!(code, 1);
    assert!(msg.contains("no alert signoz:alert/nope is firing or pending") && msg.contains(CHECKOUT), "{msg}");
}

#[test]
fn wait_on_an_alert_until_it_changes_or_recovers() {
    let e = signoz_env("signoz-wait");
    let alert = |rule: &str| e.fake.state.model().alerts[&format!("alert/{rule}")].clone();
    // Without --ok: the first change (pending → firing) ends it.
    let child = e.cmd(&["wait", "signoz:alert/0199a1f4-auth-errors", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    e.fake.state.push_alert(battleground_source::Alert { state: "firing".into(), ..alert("0199a1f4-auth-errors") });
    let t = ok(&testkit::wait_output(child));
    assert!(t.starts_with("signoz:alert/0199a1f4-auth-errors firing · critical"), "{t}");

    // --ok: a change that isn't a recovery doesn't end it; the recovery does.
    let child = e.cmd(&["wait", CHECKOUT, "--ok", "--json", "--timeout", "30"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let checkout = alert("0199a1f2-checkout-p99");
    e.fake.state.push_alert(battleground_source::Alert { state: "recovering".into(), ..checkout.clone() });
    std::thread::sleep(Duration::from_millis(500));
    e.fake.state.push_alert(battleground_source::Alert { state: "inactive".into(), ended_at: Some(now_secs().into()), ..checkout });
    let v = json_of(&testkit::wait_output(child));
    assert_eq!((v["state"].as_str(), v["node"].as_str()), (Some("inactive"), Some(CHECKOUT)));

    // Timeout: exit 1 with where it is now.
    let (code, msg) = err(&e.bgr(&["wait", "signoz:alert/0199a1f3-email-ingest", "--ok", "--timeout", "1"]));
    assert_eq!(code, 1);
    assert!(msg.contains("timed out; signoz:alert/0199a1f3-email-ingest firing · warning"), "{msg}");
    // Not listed: said at once.
    let (_, msg) = err(&e.bgr(&["wait", "signoz:alert/nope", "--timeout", "5"]));
    assert!(msg.contains("no alert signoz:alert/nope is firing or pending"), "{msg}");
}

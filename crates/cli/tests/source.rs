//! `bgr` on source nodes, against the fake Fleet Channel (in-process, a
//! free port). No herdr-core is involved: these verbs don't need one.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use battleground_source::fake::{Control, FakeFleet, FakeState, demo_model, finished_run};
use serde_json::{Value, json};

struct Env {
    fake: FakeFleet,
    dir: PathBuf,
}

impl Env {
    fn new(tag: &str, token: Option<&str>) -> Env {
        let mut s = FakeState::new(demo_model());
        if let Some(t) = token {
            s = s.with_token(t);
        }
        let fake = FakeFleet::serve("127.0.0.1:0", s).unwrap();
        let dir = std::env::temp_dir().join(format!("bgr-source-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let token_env = if token.is_some() { " token-env=\"BG_TEST_PORTAL_TOKEN\"" } else { "" };
        std::fs::write(dir.join("config.kdl"), format!("source \"portal\" url=\"{}\"{token_env}\n", fake.url())).unwrap();
        Env { fake, dir }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bgr"));
        c.args(args).env("BG_CONFIG", self.dir.join("config.kdl")).env_remove("HC_TERMINAL_ID").env_remove("BG_HOST");
        c
    }

    fn bgr(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    fn with_token(&self, token: &str, args: &[&str]) -> Output {
        self.cmd(args).env("BG_TEST_PORTAL_TOKEN", token).output().unwrap()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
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
    assert!(v[0]["reason"].as_str().unwrap().contains("403"), "{v}");
    let text = ok(&e.with_token("tok", &["source", "list"]));
    assert!(text.starts_with("portal") && text.contains("3 agents"), "{text}");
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
    let out = child.wait_with_output().unwrap();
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
fn a_command_source() {
    // bg-fake-fleet sits beside bgr once the workspace is built.
    let fake = PathBuf::from(env!("CARGO_BIN_EXE_bgr")).with_file_name("bg-fake-fleet");
    if !fake.is_file() {
        eprintln!("skipped: {} isn't built", fake.display());
        return;
    }
    let dir = std::env::temp_dir().join(format!("bgr-source-cmd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.kdl"), format!("source \"fake\" command=\"{} --stdio\"\n", fake.display())).unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_bgr")).args(["read", "fake:agent/o11y-triage", "--json"]).env("BG_CONFIG", dir.join("config.kdl")).output().unwrap();
    let v = json_of(&o);
    assert_eq!(v["node"], "fake:agent/o11y-triage");
    let _ = std::fs::remove_dir_all(&dir);
}

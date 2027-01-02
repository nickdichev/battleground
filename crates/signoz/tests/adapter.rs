//! `bg-signoz` end to end: the real binary, started by the real source
//! client over `command=`, polling a fake SigNoz (plain HTTP on a free port).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use battleground_source::{Client, Endpoint, Source, Status};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(15);

/// What the fake answers, and what it was asked.
#[derive(Default)]
struct Fake {
    status: u16,
    body: String,
    /// (path and query, the SIGNOZ-API-KEY header) per request.
    asked: Vec<(String, String)>,
}

struct FakeSigNoz {
    url: String,
    state: Arc<Mutex<Fake>>,
}

impl FakeSigNoz {
    fn serve() -> FakeSigNoz {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let state = Arc::new(Mutex::new(Fake { status: 200, body: rules(&[]).to_string(), asked: Vec::new() }));
        let s = state.clone();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let Ok(mut conn) = conn else { continue };
                let mut r = BufReader::new(conn.try_clone().unwrap());
                let mut first = String::new();
                if r.read_line(&mut first).is_err() {
                    continue;
                }
                let mut key = String::new();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("signoz-api-key")
                    {
                        key = v.trim().to_string();
                    }
                }
                let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
                let (status, body) = {
                    let mut g = s.lock().unwrap();
                    g.asked.push((path, key));
                    (g.status, g.body.clone())
                };
                let _ = write!(conn, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        FakeSigNoz { url, state }
    }

    fn answer(&self, status: u16, body: Value) {
        let mut g = self.state.lock().unwrap();
        g.status = status;
        g.body = body.to_string();
    }
}

fn rules(list: &[(&str, &str, &str)]) -> Value {
    let rules: Vec<Value> = list.iter().map(|(id, state, sev)| json!({"id": id, "alert": format!("rule {id}"), "state": state, "labels": {"severity": sev}})).collect();
    json!({"status": "success", "data": {"rules": rules, "total": rules.len()}})
}

/// The client, running `bg-signoz` with `KEY=key` in its environment (through
/// `env`, so the test never changes its own environment).
fn client(f: &FakeSigNoz, key: &str) -> Client {
    let argv = ["env", &format!("BG_TEST_SIGNOZ_KEY={key}"), env!("CARGO_BIN_EXE_bg-signoz"), "--url", &f.url, "--key-env", "BG_TEST_SIGNOZ_KEY", "--every", "1"];
    Client::start_on("signoz", Endpoint::Command { argv: argv.iter().map(|s| s.to_string()).collect() }, "signoz", None)
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + T;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn alerts_arrive_change_and_recover() {
    let f = FakeSigNoz::serve();
    f.answer(200, rules(&[("r1", "firing", "critical"), ("r2", "pending", "warning")]));
    let c = client(&f, "k-123");
    c.wait_connected(T).unwrap();
    let m = c.model();
    assert_eq!(m.active_alerts().iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["alert/r1", "alert/r2"]);
    assert_eq!(m.alerts["alert/r1"].url, format!("{}/alerts/overview?ruleId=r1", f.url));
    assert_eq!(m.source.extra.get("signoz"), Some(&json!(f.url)));
    {
        let g = f.state.lock().unwrap();
        let (path, key) = &g.asked[0];
        assert_eq!(path, "/api/v3/rules?states=firing&states=pending&states=recovering&limit=200&offset=0");
        assert_eq!(key, "k-123");
    }

    // r2 fires, r1 recovers: both pushed within a poll or two.
    f.answer(200, rules(&[("r2", "firing", "warning")]));
    until("r1 to recover and r2 to fire", || {
        let m = c.model();
        m.alerts.get("alert/r1").is_some_and(|a| a.state == "inactive" && a.ended_at.is_some()) && m.alerts["alert/r2"].state == "firing"
    });
    assert_eq!(c.status(), Status::Connected);
}

#[test]
fn a_refused_key_refuses_the_join_and_names_the_variable_not_the_key() {
    let f = FakeSigNoz::serve();
    f.answer(401, json!({"error": "invalid key"}));
    let c = client(&f, "secret-key-value");
    let err = c.wait_connected(Duration::from_secs(5)).unwrap_err().to_string();
    assert!(err.contains("join refused: SigNoz refused the key (HTTP 401): check $BG_TEST_SIGNOZ_KEY"), "{err}");
    assert!(!err.contains("secret-key-value"), "{err}");
}

#[test]
fn no_key_is_said() {
    let f = FakeSigNoz::serve();
    let c = client(&f, "");
    let err = c.wait_connected(Duration::from_secs(5)).unwrap_err().to_string();
    assert!(err.contains("$BG_TEST_SIGNOZ_KEY is not set or is empty"), "{err}");
    assert!(f.state.lock().unwrap().asked.is_empty(), "nothing is polled without a key");
}

#[test]
fn signoz_failing_ends_the_session_with_why_and_it_comes_back() {
    let f = FakeSigNoz::serve();
    f.answer(200, rules(&[("r1", "firing", "critical")]));
    let c = client(&f, "k");
    c.wait_connected(T).unwrap();
    f.answer(503, json!({"error": "upstream busy"}));
    until("the session to end", || c.last_down().is_some());
    let why = c.last_down().unwrap();
    assert!(why.starts_with("the source closed the channel (phx_error): SigNoz failed 3 polls in a row; the last: SigNoz answered HTTP 503: "), "{why}");
    assert!(why.contains("upstream busy"), "{why}");
    // SigNoz answers again: the client restarts the adapter and rejoins.
    f.answer(200, rules(&[("r1", "firing", "critical")]));
    c.wait_connected(Duration::from_secs(40)).unwrap();
    assert!(c.model().alerts.contains_key("alert/r1"));
}

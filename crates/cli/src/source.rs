//! Source nodes in `bgr`: `bgr source list`, and `read`, `wait`, `send`,
//! `action` on `<source>:<kind>/<id>` (`docs/design/sources.md`): a Fleet
//! feed's agents and runs, and a Desk queue's items (`desk:item/<id>`,
//! `docs/design/desk.md`). None of these need a herdr-core, except
//! `action --open`, which makes a terminal.

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use battleground_config::SourceEntry;
use battleground_source::{self as source, ActionReply, Client, NodeAddr, Parsed, Source as _, Spawn, Status, Update, text};
use serde_json::{Value, json};

use crate::out::print_json;

/// How long a command waits for a source's snapshot.
const CONNECT: Duration = Duration::from_secs(10);
/// How long an action or a read waits for its reply.
const REPLY: Duration = Duration::from_secs(10);

/// The configured sources (problems in the config are `bgr config check`'s).
pub fn entries() -> Vec<SourceEntry> {
    battleground_config::load().config.sources
}

/// A source node, if `s` is one: `portal:agent/x`. An unknown source name
/// shaped like one is an error; anything else is `None` (a terminal, ...).
pub fn target(s: &str) -> Result<Option<(SourceEntry, NodeAddr)>> {
    let all = entries();
    let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
    match source::addr::parse(s, &names).map_err(|e| anyhow!(e))? {
        Parsed::NotSource => Ok(None),
        Parsed::Node(n) => {
            let e = all.iter().find(|e| e.name == n.source).cloned().expect("parsed against these names");
            Ok(Some((e, n)))
        }
    }
}

/// An action whose reply didn't come: exit 75, like a write whose outcome
/// stayed unknown.
#[derive(Debug)]
pub struct MayHaveHappened(pub String);

impl std::fmt::Display for MayHaveHappened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MayHaveHappened {}

/// `bgr wait` on a run the source deleted (`run_removed`: it took no job):
/// exit [`EXIT_RUN_REMOVED`].
#[derive(Debug)]
pub struct RunRemoved(pub String);

/// The exit code for [`RunRemoved`]: not 0 (nothing finished), not 1 (no
/// failure or timeout), not 75 (nothing is unknown).
pub const EXIT_RUN_REMOVED: i32 = 3;

impl std::fmt::Display for RunRemoved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: run removed (took no job)", self.0)
    }
}

impl std::error::Error for RunRemoved {}

fn connect(e: &SourceEntry) -> Result<Client> {
    let c = source::start(e);
    c.wait_connected(CONNECT).map_err(|err| anyhow!("source {} ({}): {}", e.name, c.describe(), err_text(&err)))?;
    Ok(c)
}

/// The hint for a refused token is already in a down reason (`source::client::TokenHint`).
fn err_text(err: &source::Error) -> String {
    match err {
        source::Error::Timeout => "no snapshot in time".to_string(),
        other => battleground_state::clean(&other.to_string()),
    }
}

fn kind_of(e: &SourceEntry) -> &'static str {
    if e.url.is_some() { "websocket" } else { "command" }
}

/// How the source's token is configured, for `source list`: the variable's
/// name or the file's path, and whether a usable token is there now
/// (`"set"`). Never the token.
fn token_json(e: &SourceEntry) -> Value {
    match (&e.token_env, &e.token_file) {
        (Some(v), _) => json!({"env": v, "set": std::env::var(v).is_ok_and(|t| !t.is_empty())}),
        (None, Some(f)) => {
            let path = battleground_config::expand_home(f);
            json!({"file": path, "set": source::read_token_file(std::path::Path::new(&path)).is_ok()})
        }
        (None, None) => Value::Null,
    }
}

/// `bgr source list`.
pub fn list(json: bool) -> Result<()> {
    let all = entries();
    if all.is_empty() {
        if json {
            print_json(&json!([]));
        } else {
            eprintln!("no sources configured (add `source \"portal\" url=…` to {})", battleground_config::path().display());
        }
        return Ok(());
    }
    // Connect to all at once; wait for each up to the same deadline.
    let clients: Vec<(SourceEntry, Client)> = all.into_iter().map(|e| (e.clone(), source::start(&e))).collect();
    let end = Instant::now() + Duration::from_secs(5);
    let mut rows = Vec::new();
    for (e, c) in &clients {
        let r = c.wait_connected(end.saturating_duration_since(Instant::now()));
        let connected = r.is_ok();
        let m = c.model();
        let token = token_json(e);
        let mut row = json!({
            "name": e.name, "transport": kind_of(e), "where": c.describe(),
            "status": match c.status() { Status::Connected => "connected", Status::Connecting if c.last_down().is_none() => "connecting", _ => "unreachable" },
            "token": token,
        });
        match r {
            Ok(()) if c.topic() == "signoz" => {
                row["source"] = json!(m.source);
                row["topic"] = json!("signoz");
                let active = m.active_alerts();
                row["alerts"] = json!(active.len());
                row["firing"] = json!(active.iter().filter(|a| a.state == "firing").count());
                row["pending"] = json!(active.iter().filter(|a| a.state == "pending").count());
                // Whether an alert needs you is still open (docs/design/signoz.md).
                row["attention"] = json!([]);
            }
            Ok(()) if c.topic() == "deploys" => {
                row["source"] = json!(m.source);
                row["topic"] = json!("deploys");
                row["targets"] = json!(m.targets.len());
                row["deploying"] = json!(m.deployments.values().filter(|d| !d.is_final()).count());
                row["fenced"] = json!(m.fenced);
                row["attention"] = json!(m.deploy_attention().into_iter().map(|(id, _, _)| format!("{}:{id}", e.name)).collect::<Vec<_>>());
            }
            Ok(()) if c.topic() == "queue" => {
                row["source"] = json!(m.source);
                row["topic"] = json!("queue");
                row["items"] = json!(m.active_items().len());
                row["to_answer"] = json!(m.items_to_answer().len());
                row["snoozed"] = json!(m.snoozed_items());
                row["attention"] = json!(m.items_needing_attention().iter().map(|i| format!("{}:{}", e.name, i.id)).collect::<Vec<_>>());
            }
            Ok(()) => {
                row["source"] = json!(m.source);
                row["agents"] = json!(m.agents.len());
                row["runs"] = json!(m.runs.len());
                row["live_runs"] = json!(m.runs.values().filter(|r| r.is_running()).count());
                row["attention"] = json!(m.needing_attention().iter().map(|r| format!("{}:{}", e.name, r.id)).collect::<Vec<_>>());
            }
            Err(err) => row["reason"] = json!(err_text(&err)),
        }
        // Records the source sent that didn't parse (every kind of source).
        if connected {
            row["parse_failures"] = json!(m.parse_failures);
            row["last_parse_error"] = json!(m.last_parse_error.as_deref().map(battleground_state::clean));
        }
        rows.push(row);
    }
    if json {
        print_json(&Value::Array(rows));
        return Ok(());
    }
    for r in &rows {
        let counts = if r["status"] == "connected" {
            let att = r["attention"].as_array().map_or(0, Vec::len);
            if r["topic"] == "signoz" {
                format!("{} firing, {} pending", r["firing"], r["pending"])
            } else if r["topic"] == "deploys" {
                format!("{} targets, {} deploying, {} need attention{}", r["targets"], r["deploying"], att, if r["fenced"] == true { ", restore fence holds" } else { "" })
            } else if r["topic"] == "queue" {
                format!("{} open items, {} to answer, {} snoozed, {} need attention", r["items"], r["to_answer"], r["snoozed"], att)
            } else {
                format!("{} agents, {} live runs, {} need attention", r["agents"], r["live_runs"], att)
            }
        } else {
            r["reason"].as_str().unwrap_or("").to_string()
        };
        let dropped = match r["parse_failures"].as_u64() {
            Some(n) if n > 0 => {
                let last = r["last_parse_error"].as_str().map(|e| format!("; last: {e}")).unwrap_or_default();
                format!("  {n} record{} didn't parse{last}", if n == 1 { "" } else { "s" })
            }
            _ => String::new(),
        };
        let token = match &r["token"] {
            Value::Null => String::new(),
            t if t["file"].is_string() => format!("  token file {}{}", t["file"].as_str().unwrap_or(""), if t["set"] == true { "" } else { " (refused)" }),
            t => format!("  token ${}{}", t["env"].as_str().unwrap_or(""), if t["set"] == true { "" } else { " (not set)" }),
        };
        println!("{:<10} {:<11} {:<52} {counts}{token}{dropped}", r["name"].as_str().unwrap_or(""), r["status"].as_str().unwrap_or(""), r["where"].as_str().unwrap_or(""));
    }
    Ok(())
}

/// The record of a node, with a run's events (a `run:<id>` join: the
/// snapshot has no events, and maybe not the run).
fn node_json(c: &Client, n: &NodeAddr) -> Result<Value> {
    let mut m = c.model();
    if n.kind() == "run" {
        match c.run(&n.path).wait(REPLY) {
            Ok((run, events)) => {
                m.upsert_run(run.clone());
                for e in events {
                    m.add_event(&run.id, e);
                }
            }
            Err(e) if !m.runs.contains_key(&n.path) => bail!("no run {n}: {e}"),
            Err(_) => {}
        }
    }
    let mut v = m.node_json(&n.path).ok_or_else(|| no_node(n, &m))?;
    v["node"] = json!(n.to_string());
    Ok(v)
}

fn no_node(n: &NodeAddr, m: &source::Model) -> anyhow::Error {
    match n.kind() {
        "agent" => {
            let names: Vec<&str> = m.agents.values().map(|a| a.name.as_str()).collect();
            anyhow!("no agent {n} (agents: {})", if names.is_empty() { "none".into() } else { names.join(", ") })
        }
        "run" => anyhow!("no run {n}"),
        "item" => anyhow!("no open item {n} (a decided one: `bgr read {n}`)"),
        "target" => {
            let names: Vec<&str> = m.targets.values().map(|t| t.name.as_str()).collect();
            anyhow!("no target {n} (targets: {})", if names.is_empty() { "none".into() } else { names.join(", ") })
        }
        "deployment" | "promotion" | "request" => anyhow!("no {} {n} in the snapshot (an older one: `bgr read {n}`)", n.kind()),
        "alert" => {
            let ids: Vec<String> = m.active_alerts().iter().map(|a| format!("{}:{}", n.source, a.id)).collect();
            anyhow!("no alert {n} is firing or pending (listed: {})", if ids.is_empty() { "none".into() } else { ids.join(", ") })
        }
        k => anyhow!("{n}: {} has no node kind {k:?} that bgr knows (agent, run, item, target, deployment, promotion, request, alert)", n.source),
    }
}

/// `bgr read <source>:<node>`.
pub fn read(e: &SourceEntry, n: &NodeAddr, lines: Option<usize>, json: bool) -> Result<()> {
    let c = connect(e)?;
    if json {
        print_json(&node_json(&c, n)?);
        return Ok(());
    }
    let t = source::read_text(&c, &n.path, Duration::from_secs(5)).map_err(|err| match err {
        source::Error::Reply(_) => no_node(n, &c.model()),
        other => anyhow!("{n}: {other}"),
    })?;
    let all: Vec<&str> = t.lines().collect();
    let from = lines.map_or(0, |k| all.len().saturating_sub(k));
    for l in &all[from..] {
        println!("{}", battleground_state::clean(&l.trim_end().replace('\t', "    ")));
    }
    Ok(())
}

/// Whether the wait is over, and the line to print.
fn settled(m: &source::Model, n: &NodeAddr) -> Option<bool> {
    match n.kind() {
        "run" => m.runs.get(&n.path).map(|r| !r.is_running()),
        // Both must say so: the agent's counter (a run the snapshot lacks,
        // or one just started for a job) and the runs the model holds.
        "agent" => m.agent(&n.path).map(|a| a.live_runs == 0 && !m.runs_of(&a.name).iter().any(|r| r.is_running())),
        _ => None,
    }
}

/// An item's wait is over once it is decided, or has left the state it
/// was in when the wait began (`open` → `sent_back`: the agent must reply).
fn item_settled(m: &source::Model, n: &NodeAddr, from: &str) -> Option<bool> {
    m.items.get(&n.path).map(|i| !i.is_active() || i.state != from)
}

fn item_line(m: &source::Model, n: &NodeAddr) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let Some(i) = m.items.get(&n.path) else { return format!("{n} gone") };
    let mut s = format!("{n} {}", text::item_status(i, now));
    if let Some(t) = i.answer.as_ref().and_then(|a| a.text.as_ref()) {
        s.push_str(&format!(": {t}"));
    }
    if i.state == "sent_back"
        && let Some(q) = i.messages.iter().rev().find(|m| m.kind == "question")
    {
        s.push_str(&format!("; asks: {} (reply: bgr send {n} \"…\")", q.body));
    }
    s
}

/// `bgr wait <source>:item/<id>`: until it is decided or changes state.
fn wait_item(c: &Client, n: &NodeAddr, end: Instant, json: bool) -> Result<()> {
    let updates = c.subscribe();
    let Some(from) = c.model().items.get(&n.path).map(|i| i.state.clone()) else {
        // Not on the canvas: decided already (the source can still read
        // it), or not there at all.
        return match c.read(&n.path).wait(REPLY) {
            Ok(_) => {
                println!("{n} is not open (`bgr read {n}` for how it ended)");
                Ok(())
            }
            Err(_) => Err(no_node(n, &c.model())),
        };
    };
    match until(c, &updates, end, |m| item_settled(m, n, &from).filter(|d| *d)) {
        Some(_) if json => print_json(&node_json(c, n)?),
        Some(_) => println!("{}", battleground_state::clean(&item_line(&c.model(), n))),
        None => bail!("timed out; {n} is still {from}{}", down_note(c)),
    }
    Ok(())
}

fn wait_line(m: &source::Model, n: &NodeAddr) -> String {
    match n.kind() {
        "run" => {
            m.runs.get(&n.path).map(|r| format!("{n} {}{}", text::run_status(r), r.failure_reason.as_ref().map(|f| format!(" ({f})")).unwrap_or_default())).unwrap_or_default()
        }
        _ => {
            let last = m.agent(&n.path).and_then(|a| {
                m.runs_of(&a.name)
                    .into_iter()
                    .find(|r| !r.is_running())
                    .map(|r| format!("{} {}", text::run_label(r), text::run_status(r)))
                    .or_else(|| a.last_run.as_ref().map(|l| format!("{} {}", l.id, l.outcome)))
            });
            format!("{n} idle{}", last.map(|l| format!("; last run {l}")).unwrap_or_default())
        }
    }
}

/// A deploy record's wait is over once it is final: a deployment
/// finished, a request decided, a promotion no longer `open` (approved
/// included). `Some((done, ok, line))`; `ok`: it went the way it was for
/// (succeeded; admitted or prepared; approved or consumed).
fn deploy_settled(m: &source::Model, n: &NodeAddr) -> Option<(bool, bool, String)> {
    match n.kind() {
        "deployment" => m.deployments.get(&n.path).map(|d| (d.is_final(), d.state == "succeeded", format!("{n} {}", text::deployment_status(d)))),
        "request" => m.requests.get(&n.path).map(|r| (r.is_decided(), matches!(r.state.as_str(), "admitted" | "prepared"), format!("{n} {}", text::request_status(r)))),
        "promotion" => m.promotions.get(&n.path).map(|p| (p.state != "open", matches!(p.state.as_str(), "approved" | "consumed"), format!("{n} {}", text::promotion_status(p)))),
        _ => None,
    }
}

/// `bgr wait <source>:deployment|request|promotion/<id>`: until it is final.
fn wait_deploy(c: &Client, n: &NodeAddr, end: Instant, json: bool, want_ok: bool) -> Result<()> {
    let updates = c.subscribe();
    if deploy_settled(&c.model(), n).is_none() {
        // Not in the snapshot: older, or not there at all.
        return match c.read(&n.path).wait(REPLY) {
            Ok(_) => bail!("{n} is not in the snapshot, so it finished a while ago (`bgr read {n}` for how)"),
            Err(_) => Err(no_node(n, &c.model())),
        };
    }
    let Some((ok, line)) = until(c, &updates, end, |m| deploy_settled(m, n).filter(|s| s.0).map(|s| (s.1, s.2))) else {
        let now = deploy_settled(&c.model(), n).map(|s| s.2).unwrap_or_else(|| n.to_string());
        bail!("timed out; {}{}", battleground_state::clean(&now), down_note(c));
    };
    if json {
        print_json(&node_json(c, n)?);
    } else {
        println!("{}", battleground_state::clean(&line));
    }
    if want_ok && !ok {
        bail!("{n} did not go through (--ok)");
    }
    Ok(())
}

/// Block until `f` gives a value, an update at a time, or `end`.
fn until<T>(c: &Client, updates: &async_channel::Receiver<Update>, end: Instant, mut f: impl FnMut(&source::Model) -> Option<T>) -> Option<T> {
    loop {
        if let Some(v) = f(&c.model()) {
            return Some(v);
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        let _: Option<Update> = futures_lite::future::block_on(futures_lite::future::or(async { updates.recv().await.ok() }, async {
            async_io::Timer::after(left.min(Duration::from_secs(1))).await;
            None
        }));
    }
}

fn down_note(c: &Client) -> String {
    match c.status() {
        // The reason can hold the source's own words.
        Status::Down { reason } => format!(" (source unreachable: {})", battleground_state::clean(&reason)),
        _ => String::new(),
    }
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Whether an alert's wait is over, and its line. Without `--ok`: once its
/// state is no longer `from`; with it: once it recovered. One the model lost
/// on a rejoin (the new snapshot doesn't list it) recovered unseen.
fn alert_settled(m: &source::Model, n: &NodeAddr, from: &str, recovered: bool) -> Option<String> {
    match m.alerts.get(&n.path) {
        None => Some(format!("{n} recovered (no longer listed)")),
        Some(a) if (recovered && !a.is_active()) || (!recovered && a.state != from) => Some(format!("{n} {}", text::alert_status(a, now_secs()))),
        Some(_) => None,
    }
}

/// `bgr wait <source>:alert/<rule id>`, with or without `--ok`.
fn wait_alert(c: &Client, n: &NodeAddr, end: Instant, json: bool, recovered: bool) -> Result<()> {
    let updates = c.subscribe();
    let from = match c.model().alerts.get(&n.path) {
        Some(a) => a.state.clone(),
        None => return Err(no_node(n, &c.model())),
    };
    let Some(line) = until(c, &updates, end, |m| alert_settled(m, n, &from, recovered)) else {
        let now = c.model().alerts.get(&n.path).map(|a| format!("{n} {}", text::alert_status(a, now_secs()))).unwrap_or_else(|| n.to_string());
        bail!("timed out; {}{}", battleground_state::clean(&now), down_note(c));
    };
    if json {
        match c.model().node_json(&n.path) {
            Some(mut v) => {
                v["node"] = json!(n.to_string());
                print_json(&v);
            }
            None => print_json(&json!({"node": n.to_string(), "id": n.path, "state": "inactive", "listed": false})),
        }
    } else {
        println!("{}", battleground_state::clean(&line));
    }
    Ok(())
}

/// `bgr wait <source>:run/<id>` (until it isn't running) or
/// `<source>:agent/<name>` (until it has no live run).
pub fn wait(e: &SourceEntry, n: &NodeAddr, timeout: Duration, json: bool, ok: bool) -> Result<()> {
    if !matches!(n.kind(), "run" | "agent" | "item" | "deployment" | "request" | "promotion" | "alert") {
        bail!("{n}: bgr waits on runs, agents, items, deployments, requests, promotions and alerts");
    }
    if ok && !matches!(n.kind(), "deployment" | "request" | "promotion" | "alert") {
        bail!("--ok is for a deployment, a request, a promotion or an alert");
    }
    let end = Instant::now() + timeout;
    let c = connect(e)?;
    if n.kind() == "item" {
        return wait_item(&c, n, end, json);
    }
    if n.kind() == "alert" {
        return wait_alert(&c, n, end, json, ok);
    }
    if matches!(n.kind(), "deployment" | "request" | "promotion") {
        return wait_deploy(&c, n, end, json, ok);
    }
    let updates = c.subscribe();
    // A run older than the snapshot: ask for it (also: it exists at all).
    if n.kind() == "run" && !c.model().runs.contains_key(&n.path) {
        c.run(&n.path).wait(REPLY).map_err(|err| anyhow!("no run {n}: {err}"))?;
    }
    loop {
        let m = c.model();
        match settled(&m, n) {
            // It was there (in the snapshot, or joined above): the source deleted it.
            None if n.kind() == "run" => return Err(RunRemoved(n.to_string()).into()),
            None => return Err(no_node(n, &m)),
            Some(true) => {
                if json {
                    print_json(&node_json(&c, n)?);
                } else {
                    println!("{}", battleground_state::clean(&wait_line(&m, n)));
                }
                return Ok(());
            }
            Some(false) => {}
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let down = down_note(&c);
            bail!("timed out; {} {}{down}", n, if n.kind() == "run" { "is still running" } else { "still has a live run" });
        }
        let _: Option<Update> = futures_lite::future::block_on(futures_lite::future::or(async { updates.recv().await.ok() }, async {
            async_io::Timer::after(left.min(Duration::from_secs(1))).await;
            None
        }));
    }
}

/// Run an action and wait for its reply. A refusal is a reply, not an error.
pub fn action(e: &SourceEntry, n: &NodeAddr, action: &str, args: Value) -> Result<ActionReply> {
    action_on(&connect(e)?, n, action, args)
}

/// Deploy actions that create a durable record take an attempt id
/// (deploy-control's idempotency key).
const ATTEMPT_ACTIONS: &[&str] = &["request_staging", "promotion_prepare", "ship"];

/// A new attempt id: `bgr-` and the time in nanoseconds, hex.
fn attempt_id() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("bgr-{t:x}")
}

fn action_on(c: &Client, n: &NodeAddr, action: &str, mut args: Value) -> Result<ActionReply> {
    let m = c.model();
    // A deploy action without an attempt id gets one; resend with the same
    // id after a lost reply, and the source joins the first request.
    if c.topic() == "deploys" && ATTEMPT_ACTIONS.contains(&action) && args.get("attempt_id").is_none() {
        let id = attempt_id();
        eprintln!("attempt {id} (after a lost reply, send again with --arg attempt_id={id})");
        args["attempt_id"] = json!(id);
    }
    let deploy_actions = m
        .targets
        .get(&n.path)
        .map(|t| t.actions.clone())
        .or_else(|| m.deployments.get(&n.path).map(|d| d.actions.clone()))
        .or_else(|| m.promotions.get(&n.path).map(|p| p.actions.clone()));
    let listed = deploy_actions
        .or_else(|| m.items.get(&n.path).map(|i| i.actions.clone()))
        .or_else(|| m.agents.get(&n.path).map(|a| a.actions.clone()))
        .or_else(|| m.runs.get(&n.path).and_then(|r| m.agents.get(&r.agent_path())).map(|a| a.actions.clone()));
    if let Some(actions) = &listed
        && !actions.iter().any(|a| a == action)
    {
        bail!("{n} has no action {action:?} (it has: {})", if actions.is_empty() { "none".into() } else { actions.join(", ") });
    }
    match c.action(&n.path, action, args).wait(REPLY) {
        Ok(r) => Ok(r),
        Err(source::Error::Timeout) => Err(MayHaveHappened(format!("{action} on {n}: no reply in {}s; it may have happened", REPLY.as_secs())).into()),
        Err(source::Error::MayHaveHappened(r)) => Err(MayHaveHappened(format!("{action} on {n}: the line went before the reply ({r}); it may have happened")).into()),
        Err(err) => Err(anyhow!("{action} on {n}: {err}")),
    }
}

/// Print a reply: its message, or the whole reply as JSON. Refused: exit 1.
pub fn print_reply(n: &NodeAddr, action: &str, r: &ActionReply, json: bool) -> Result<()> {
    if json {
        print_json(&serde_json::to_value(r)?);
    } else if r.accepted() {
        println!("{}", battleground_state::clean(if r.message.is_empty() { "accepted" } else { &r.message }));
        if let Some(node) = r.extra.get("node").and_then(Value::as_str) {
            println!("{}:{}", n.source, battleground_state::clean(node));
        }
        if let Some(j) = &r.job_id {
            println!("job {}", battleground_state::clean(j));
        }
        if let Some(s) = &r.spawn {
            println!("spawn on {}: {}", battleground_state::clean(&s.host), battleground_state::clean(&source::text::command(&s.argv)));
        }
    }
    if !r.accepted() {
        let code = r.extra.get("code").and_then(Value::as_str).map(|c| format!(" ({c})")).unwrap_or_default();
        let fields = r
            .extra
            .get("fields")
            .and_then(Value::as_array)
            .map(|f| f.iter().map(|x| format!("; {}: {}", x["field"].as_str().unwrap_or("?"), x["message"].as_str().unwrap_or(""))).collect::<String>())
            .unwrap_or_default();
        bail!("{action} on {n} {}{code}: {}{}", if r.status.is_empty() { "refused" } else { &r.status }, battleground_state::clean(&r.message), battleground_state::clean(&fields));
    }
    Ok(())
}

/// `bgr send <source>:agent/<name> "text"`: the `enqueue_job` action.
/// With `wait`: then until the job's run has finished: the run whose
/// `job_id` is the reply's when the reply has one (read from the model, so a
/// run that finished before the wait began, or that got its id in a later
/// update, counts), else a run of the agent that started after the send.
pub fn send(e: &SourceEntry, n: &NodeAddr, text: &str, wait: Option<Duration>, json: bool) -> Result<()> {
    if n.kind() == "item" {
        return send_item(e, n, text, wait, json);
    }
    if n.kind() != "agent" {
        bail!("{n}: send goes to an agent (<source>:agent/<name>) or an item sent back to you (<source>:item/<id>); a run takes no messages");
    }
    let end = wait.map(|w| Instant::now() + w);
    let c = connect(e)?;
    let updates = c.subscribe();
    // The runs there before the send, and when it was (the source's clock may
    // differ a little: a minute of slack, only to skip runs the model lacked).
    let m = c.model();
    let before: std::collections::HashSet<String> = m.agent(&n.path).map(|a| m.runs_of(&a.name).iter().map(|r| r.id.clone()).collect()).unwrap_or_default();
    let sent = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let r = action_on(&c, n, "enqueue_job", json!({ "message": text }))?;
    let Some(end) = end.filter(|_| r.accepted()) else { return print_reply(n, "enqueue_job", &r, json) };
    if !json {
        print_reply(n, "enqueue_job", &r, false)?;
    }
    let job = r.job_id.clone().filter(|j| !j.is_empty());
    let new_run = |m: &source::Model| -> Option<source::Run> {
        if let Some(j) = &job {
            return m.runs.values().find(|x| x.job_id.as_deref() == Some(j.as_str())).cloned();
        }
        let a = m.agent(&n.path)?;
        m.runs_of(&a.name).into_iter().find(|r| !before.contains(&r.id) && text::num(&r.started_at).is_none_or(|t| t >= sent - 60.0)).cloned()
    };
    let Some(run) = until(&c, &updates, end, |m| new_run(m).filter(|r| !r.is_running())) else {
        let what = match new_run(&c.model()) {
            Some(r) => format!("its run {}:{} is still running", n.source, r.id),
            None => match &job {
                Some(j) => format!("no run started for job {} yet", battleground_state::clean(j)),
                None => "no run started for the job yet".into(),
            },
        };
        bail!("timed out; {what}{}", down_note(&c));
    };
    let rn = NodeAddr::new(&n.source, &run.id);
    // The answer may be pushed just after the final state: a succeeded ask
    // run with no answer yet gets a short grace (inside the timeout). It only
    // adds time; the exit code stays the run's.
    if job.is_some() && run.outcome == "succeeded" && !has_answer(&run) {
        let grace = end.min(Instant::now() + ANSWER_GRACE);
        until(&c, &updates, grace, |m| m.runs.get(&rn.path).filter(|r| has_answer(r)).map(|_| ()));
    }
    if json {
        print_json(&json!({ "reply": serde_json::to_value(&r)?, "run": node_json(&c, &rn)? }));
    } else {
        // Read the run again: the snapshot from when it ended may predate the answer.
        let model = c.model();
        let run = match c.run(&rn.path).wait(REPLY) {
            Ok((fresh, _)) if has_answer(&fresh) || !model.runs.get(&rn.path).is_some_and(has_answer) => fresh,
            _ => model.runs.get(&rn.path).cloned().unwrap_or(run),
        };
        println!("{}", battleground_state::clean(&wait_line(&model, &rn)));
        print_answer(&run);
    }
    Ok(())
}

/// How long `send --wait` waits for an answer that comes after the final state.
const ANSWER_GRACE: Duration = Duration::from_secs(2);

fn has_answer(r: &source::Run) -> bool {
    r.answer.as_deref().is_some_and(|a| !a.trim().is_empty())
}

/// A finished ask run's answer, after the outcome line: `answer:` and its
/// lines (cleaned: it comes from another machine), and a note if cut short.
fn print_answer(r: &source::Run) {
    let Some(a) = r.answer.as_deref().filter(|a| !a.trim().is_empty()) else { return };
    println!("answer:");
    for l in a.trim_end().lines() {
        // Tabs are expanded first: `clean` drops them, and code is indented with them.
        println!("{}", battleground_state::clean(&l.trim_end().replace('\t', "    ")));
    }
    if r.answer_truncated == Some(true) {
        println!("(answer truncated by the source)");
    }
}

/// `bgr send <source>:item/<id> "text"`: the reply to an item sent back
/// (`enqueue_job`, which a Desk treats as `reply`). With `wait`: then until
/// the owner decides it or sends it back again.
fn send_item(e: &SourceEntry, n: &NodeAddr, text: &str, wait: Option<Duration>, json: bool) -> Result<()> {
    let end = wait.map(|w| Instant::now() + w);
    let c = connect(e)?;
    let r = action_on(&c, n, "enqueue_job", json!({ "message": text }))?;
    let Some(end) = end.filter(|_| r.accepted()) else { return print_reply(n, "enqueue_job", &r, json) };
    if !json {
        print_reply(n, "enqueue_job", &r, false)?;
    }
    // The reply makes it `open` again (the push may come after the reply).
    let updates = c.subscribe();
    let reopened =
        until(&c, &updates, Instant::now() + REPLY.min(end.saturating_duration_since(Instant::now())), |m| m.items.get(&n.path).filter(|i| i.state != "sent_back").map(|_| ()));
    if reopened.is_none() {
        bail!("timed out; {n} is still sent back{}", down_note(&c));
    }
    wait_item(&c, n, end, json)
}

/// `--arg k=v` pairs as an object of strings.
pub fn args_of(kv: &[String]) -> Result<Value> {
    let mut m = serde_json::Map::new();
    for s in kv {
        let (k, v) = s.split_once('=').filter(|(k, _)| !k.is_empty()).with_context(|| format!("{s:?} isn't KEY=VALUE"))?;
        m.insert(k.into(), json!(v));
    }
    Ok(Value::Object(m))
}

/// A spawn spec as an hc terminal name: 1-32 of a-z 0-9 - _ .
pub fn terminal_name(s: &Spawn) -> String {
    let base: String = s.title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    let base = base.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let base = if base.is_empty() { "step-in".to_string() } else { base };
    let suffix = format!("-{:04x}", fastrand_u16());
    let keep = 32 - suffix.len();
    format!("{}{suffix}", base[..base.len().min(keep)].trim_end_matches('-'))
}

fn fastrand_u16() -> u16 {
    (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0) & 0xffff) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_from_titles() {
        let s = Spawn { title: "o11y-triage (step in)".into(), ..Spawn::default() };
        let n = terminal_name(&s);
        assert!(n.starts_with("o11y-triage-step-in-") && n.len() <= 32, "{n}");
        let long = Spawn { title: "x".repeat(80), ..Spawn::default() };
        assert!(terminal_name(&long).len() <= 32);
        assert!(terminal_name(&Spawn::default()).starts_with("step-in-"));
    }

    #[test]
    fn args() {
        assert_eq!(args_of(&["a=1".into(), "b=x=y".into()]).unwrap(), json!({"a": "1", "b": "x=y"}));
        assert!(args_of(&["=1".into()]).is_err());
    }
}

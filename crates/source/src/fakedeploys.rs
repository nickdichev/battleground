//! The fake's Deploys side: deploy-control's deploys (topic `deploys`,
//! Deploy source protocol v1), for tests, `bg-fake-fleet --deploys` and the
//! `deploys` screenshot scene. It answers as deploy-control does in D1
//! (read-only): the snapshot on join, pushes after every change, `read`,
//! and `action` always refused as `unknown_action`.
//!
//! The scenario is the mockups' (`docs/design/deploys-mockups/`): cms-staging
//! is deploying the release train's c81d0b4 (migrate, step 3 of 6);
//! cms-production runs a41c9e2 and has promotion 8b2e41d0 of c81d0b4 open
//! for a passkey; staging-host is held for an operator; brand-builder-staging
//! is idle.

use serde_json::{Value, json};

use crate::DeployRecord;
use crate::deploys::{Deployment, LastDeployment, Observed, Promotion, Request, Step, Target};
use crate::model::{AttentionInfo, Model, SourceInfo};

pub const STAGING: &str = "cms-staging";
pub const PRODUCTION: &str = "cms-production";
pub const HOST: &str = "staging-host";
pub const BRAND: &str = "brand-builder-staging";

pub const TRAIN_SHA: &str = "c81d0b47e2a9f05b1c3d6e8a0f2b4c6d8e0a1b3c";
pub const PROD_SHA: &str = "a41c9e2d7b5f3a1c9e7d5b3f1a9c7e5d3b1f9a7c";
pub const HOST_SHA: &str = "5f07ab3c1e9d7b5a3c1e9f7d5b3a1c9e7f5d3b1a";

pub const STAGING_DEPLOYMENT: &str = "deployment/0193f0a1-7c2e-7d4b-9e1a-3c5d7e9f1a2b";
pub const HELD_DEPLOYMENT: &str = "deployment/0193f09c-41d8-7a2e-8b6c-1d3e5f7a9b0c";
pub const PROMOTION: &str = "promotion/8b2e41d0-5a3c-7e1f-9d2b-4c6e8a0b2d4f";

fn uuid(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn n(v: f64) -> Option<serde_json::Number> {
    Some((v.floor() as u64).into())
}

fn attention(reason: &str, text: &str) -> Option<AttentionInfo> {
    Some(AttentionInfo { reason: reason.into(), text: text.into(), ..AttentionInfo::default() })
}

fn step(position: u64, family: &str, subject: Option<&str>, state: &str, started: Option<f64>, finished: Option<f64>) -> Step {
    Step {
        position,
        family: family.into(),
        subject: subject.map(String::from),
        category: Some(if family == "notify" { "bookkeeping" } else { "execution" }.into()),
        state: state.into(),
        started_at: started.and_then(n),
        finished_at: finished.and_then(n),
        ..Step::default()
    }
}

/// cms-staging's deployment: 6 execution steps, the third (migrate) running.
fn staging_steps(now: f64, done: usize) -> Vec<Step> {
    let plan: [(&str, Option<&str>); 7] = [
        ("branch", Some("integration")),
        ("ecs_register_task_definition", Some("web")),
        ("ecs_run_task", Some("migrate")),
        ("ecs_update_service", Some("web")),
        ("ecs_update_service", Some("worker")),
        ("ecs_update_service", Some("scheduler")),
        ("notify", Some("slack")),
    ];
    plan.iter()
        .enumerate()
        .map(|(i, (family, subject))| {
            let t = now - 300.0 + i as f64 * 40.0;
            match i.cmp(&done) {
                std::cmp::Ordering::Less => step(i as u64, family, *subject, "succeeded", Some(t), Some(t + 35.0)),
                std::cmp::Ordering::Equal => step(i as u64, family, *subject, "running", Some(t), None),
                std::cmp::Ordering::Greater => step(i as u64, family, *subject, "planned", None, None),
            }
        })
        .collect()
}

fn target(name: &str, env: &str, observed: Option<Observed>, last: Option<LastDeployment>, waits: &[&str]) -> Target {
    Target {
        id: format!("target/{name}"),
        name: name.into(),
        environment: Some(env.into()),
        owner: "deploy_control".into(),
        title: name.into(),
        observed,
        last_deployment: last,
        in_flight: json!({}),
        waits: waits.iter().map(|w| w.to_string()).collect(),
        ..Target::default()
    }
}

fn observed(release: &str, state: &str, at: f64) -> Option<Observed> {
    Some(Observed { release: Some(release.into()), state: state.into(), source: Some("deployment".into()), observed_at: n(at), ..Observed::default() })
}

fn last(d: &Deployment) -> Option<LastDeployment> {
    Some(LastDeployment {
        id: d.record_id.clone(),
        kind: d.deployment_kind.clone(),
        state: d.state.clone(),
        commit: d.commit.clone(),
        requested_by: d.requested_by_id.clone(),
        inserted_at: d.inserted_at.clone(),
        finished_at: d.finished_at.clone(),
        ..LastDeployment::default()
    })
}

/// The staging deployment with `done` steps finished (7 = all: succeeded).
pub fn staging_deployment(now: f64, done: usize) -> Deployment {
    let finished = done >= 7;
    Deployment {
        id: STAGING_DEPLOYMENT.into(),
        record_id: uuid(STAGING_DEPLOYMENT),
        target: STAGING.into(),
        deployment_kind: "staging".into(),
        state: if finished { "succeeded" } else { "running" }.into(),
        commit: Some(TRAIN_SHA.into()),
        steps: if finished { staging_steps(now, 7).into_iter().map(|mut s| { s.state = "succeeded".into(); s }).collect() } else { staging_steps(now, done) },
        requested_by_kind: Some("service".into()),
        requested_by_id: Some("staging-policy".into()),
        inserted_at: n(now - 320.0),
        admitted_at: n(now - 300.0),
        finished_at: if finished { n(now) } else { None },
        title: format!("staging {STAGING}: {}", if finished { "succeeded" } else { "running" }),
        ..Deployment::default()
    }
}

fn held_deployment(now: f64) -> Deployment {
    Deployment {
        id: HELD_DEPLOYMENT.into(),
        record_id: uuid(HELD_DEPLOYMENT),
        target: HOST.into(),
        deployment_kind: "staging".into(),
        state: "needs_operator".into(),
        commit: Some(HOST_SHA.into()),
        steps: vec![step(0, "runner_activation", Some("staging-1"), "uncertain", Some(now - 2400.0), None)],
        requested_by_kind: Some("operator".into()),
        requested_by_id: Some("nick@example.com".into()),
        inserted_at: n(now - 2500.0),
        admitted_at: n(now - 2450.0),
        title: format!("staging {HOST}: needs_operator"),
        attention: attention("needs_operator", "held for an operator"),
        ..Deployment::default()
    }
}

fn promotion(now: f64) -> Promotion {
    Promotion {
        id: PROMOTION.into(),
        record_id: uuid(PROMOTION),
        target: PRODUCTION.into(),
        promotion_action: "promote".into(),
        state: "open".into(),
        candidate_id: Some("0193f0b2-1a2b-7c3d-8e4f-5a6b7c8d9e0f".into()),
        review_url: Some(format!("https://deploy-control.example.ts.net/approvals/{}", uuid(PROMOTION))),
        requested_by_id: Some("nick@example.com".into()),
        inserted_at: n(now - 900.0),
        title: format!("promote {PRODUCTION}: open"),
        attention: attention("awaiting_approval", &format!("promote of {PRODUCTION} asked by nick@example.com")),
        ..Promotion::default()
    }
}

/// The release train's staging requests: the admitted one and a newer one waiting.
fn train_requests(now: f64) -> Vec<Request> {
    vec![
        Request {
            id: "request/staging/0193f0a0-2b4d-7f6e-8a1c-3e5f7a9b1c2d".into(),
            record_id: "0193f0a0-2b4d-7f6e-8a1c-3e5f7a9b1c2d".into(),
            request_kind: "staging".into(),
            target: STAGING.into(),
            state: "admitted".into(),
            commit_sha: Some(TRAIN_SHA.into()),
            deployment_id: Some(uuid(STAGING_DEPLOYMENT)),
            requested_by_kind: Some("workload".into()),
            requested_by_id: Some("nixbot:release-train".into()),
            inserted_at: n(now - 330.0),
            finished_at: n(now - 320.0),
            title: format!("staging request {STAGING}: admitted"),
            ..Request::default()
        },
        Request {
            id: "request/staging/0193f0a6-9c1e-7b3d-8f5a-2c4e6a8b0d1f".into(),
            record_id: "0193f0a6-9c1e-7b3d-8f5a-2c4e6a8b0d1f".into(),
            request_kind: "staging".into(),
            target: STAGING.into(),
            state: "requested".into(),
            commit_sha: Some("e93a1f0c5b7d9e1a3c5f7b9d1e3a5c7f9b1d3e5a".into()),
            requested_by_kind: Some("workload".into()),
            requested_by_id: Some("nixbot:release-train".into()),
            inserted_at: n(now - 60.0),
            title: format!("staging request {STAGING}: requested"),
            ..Request::default()
        },
    ]
}

/// The mockups' moment, as deploy-control's snapshot would carry it.
pub fn deploys_model(now: f64) -> Model {
    let staging = staging_deployment(now, 2);
    let held = held_deployment(now);
    let mut m = Model { source: SourceInfo { name: "deploy".into(), protocol: 1, ..SourceInfo::default() }, ..Model::default() };
    let mut staging_target = target(STAGING, "staging", observed("b77e0d1", "coherent", now - 3600.0), last(&staging), &["deployment_unfinished", "staging_request_pending"]);
    staging_target.title = format!("{STAGING}: b77e0d1");
    let prod = target(PRODUCTION, "production", observed(PROD_SHA, "coherent", now - 240.0), None, &["promotion_open"]);
    let host = target(HOST, "staging", observed(HOST_SHA, "unknown", now - 2400.0), last(&held), &["deployment_unfinished"]);
    let brand = target(BRAND, "staging", observed("9d4c2b1", "coherent", now - 26.0 * 3600.0), None, &[]);
    for t in [staging_target, prod, host, brand] {
        m.upsert_target(t);
    }
    m.upsert_deployment(staging);
    m.upsert_deployment(held);
    m.upsert_promotion(promotion(now));
    for r in train_requests(now) {
        m.upsert_request(r);
    }
    m
}

/// The fake's join reply.
pub fn join_reply(m: &Model) -> Value {
    m.to_snapshot()
}

/// `read`: our own text view (deploy-control writes its own, with the log).
pub fn read(m: &Model, node: &str) -> Result<String, String> {
    crate::text::node_text(m, "deploy", node).ok_or_else(|| "not_found".to_string())
}

/// `action`: none in D1.
pub fn act(_m: &Model, _node: &str, _action: &str, _args: &Value) -> Result<Value, String> {
    Err("unknown_action".into())
}

/// The push for a record: (event, payload).
pub fn push_of(r: &DeployRecord) -> (&'static str, Value) {
    match r {
        DeployRecord::Target(t) => ("target", json!({ "target": t })),
        DeployRecord::Deployment(d) => ("deployment", json!({ "deployment": d })),
        DeployRecord::Promotion(p) => ("promotion", json!({ "promotion": p })),
        DeployRecord::Request(r) => ("request", json!({ "request": r })),
    }
}

/// `--play`: the staging deployment moves a step every `every`; once it
/// succeeds, cms-staging observes c81d0b4 and the next train request waits.
pub fn play_deploys(state: crate::fake::FakeState, every: std::time::Duration) {
    std::thread::spawn(move || {
        let start = now();
        for done in 3..=7 {
            std::thread::sleep(every);
            let d = staging_deployment(start, done);
            state.push_deploy(DeployRecord::Deployment(d.clone()));
            let mut t = state.model().targets.get(&format!("target/{STAGING}")).cloned().unwrap_or_default();
            t.last_deployment = last(&d);
            if d.is_final() {
                t.observed = observed(TRAIN_SHA, "coherent", now());
                t.title = format!("{STAGING}: {}", &TRAIN_SHA[..7]);
                t.waits = vec!["staging_request_pending".into()];
            }
            state.push_deploy(DeployRecord::Target(t));
        }
    });
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

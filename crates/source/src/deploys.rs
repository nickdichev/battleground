//! deploy-control's records (Deploy source protocol v1, topic `deploys`;
//! deploy-control `docs/deploy-control/battleground-source.md`): targets,
//! deployments, promotions and requests.
//!
//! Each is typed for what Battleground shows and keeps everything else in
//! `extra`. State words are shown as the source sent them: `cancelling` is
//! not cancelled, and a stale, `mixed` or `unknown` observation is not
//! healthy. Times are unix seconds.

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::model::{AttentionInfo, Extra};

/// A deployment's states that are final.
pub const DEPLOYMENT_FINAL: &[&str] = &["succeeded", "failed", "cancelled", "restored", "needs_revalidation"];

/// Finished deployments, decided requests and closed promotions kept (for
/// `bgr wait` and the cards' last word); past it the oldest go.
pub const FINISHED_KEPT: usize = 100;

/// An observation older than this is stale (as deploy-control's screens).
pub const FRESH_SECS: f64 = 15.0 * 60.0;

fn secs(n: &Option<Number>) -> Option<f64> {
    n.as_ref().and_then(Number::as_f64)
}

/// What deploy-control last recorded a target running: never a health verdict.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Observed {
    /// `coherent`, `mixed`, `unknown`, …
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// `deployment` or `ownership_transfer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A target's newest deployment, as `target.status` sums it up.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LastDeployment {
    /// The deployment's own id (its node is `deployment/<id>`).
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inserted_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// `Target`: a registered deploy target. `id` is `target/<name>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// `production` or `staging`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// `deploy_control` or `legacy` (the Go orchestrator).
    #[serde(default)]
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Observed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_deployment: Option<LastDeployment>,
    /// Per kind (`deployments`, `staging_requests`, …): `{records, truncated}`.
    #[serde(default)]
    pub in_flight: Value,
    /// Recorded reasons a new deployment would wait now. Empty promises nothing.
    #[serde(default)]
    pub waits: Vec<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionInfo>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Target {
    pub fn is_production(&self) -> bool {
        self.environment.as_deref() == Some("production")
    }

    /// The observation's age in seconds, if one was recorded.
    pub fn observed_age(&self, now: f64) -> Option<f64> {
        self.observed.as_ref().and_then(|o| secs(&o.observed_at)).map(|at| (now - at).max(0.0))
    }

    /// `fresh`, `stale` or `unknown` (nothing recorded).
    pub fn freshness(&self, now: f64) -> &'static str {
        match self.observed_age(now) {
            None => "unknown",
            Some(a) if a <= FRESH_SECS => "fresh",
            Some(_) => "stale",
        }
    }

    /// How many records of an `in_flight` kind, and whether there were more.
    pub fn in_flight_count(&self, kind: &str) -> (usize, bool) {
        let k = &self.in_flight[kind];
        (k["records"].as_array().map_or(0, Vec::len), k["truncated"].as_bool().unwrap_or(false))
    }
}

/// One planned step of a deployment, in order.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    #[serde(default)]
    pub position: u64,
    /// `ecs_run_task`, `ecs_update_service`, `runner_activation`, `notify`, …
    #[serde(default)]
    pub family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// `execution` or `bookkeeping`: a bookkeeping step failing never
    /// changes the deployment's outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Number>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Step {
    pub fn started(&self) -> Option<f64> {
        secs(&self.started_at)
    }

    pub fn finished(&self) -> Option<f64> {
        secs(&self.finished_at)
    }
}

/// `Deployment`. `id` is `deployment/<uuid>`; `record_id` the uuid.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Deployment {
    pub id: String,
    #[serde(default)]
    pub record_id: String,
    #[serde(default)]
    pub target: String,
    /// `staging`, `promote`, `hotfix`, `redeploy`, `restore`, …
    #[serde(default)]
    pub deployment_kind: String,
    /// `queued`, `running`, `cancelling`, `reconciling`, `needs_operator`;
    /// final: [`DEPLOYMENT_FINAL`].
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default)]
    pub steps: Vec<Step>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inserted_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Number>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionInfo>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Deployment {
    pub fn is_final(&self) -> bool {
        DEPLOYMENT_FINAL.contains(&self.state.as_str())
    }

    pub fn inserted(&self) -> f64 {
        secs(&self.inserted_at).unwrap_or(0.0)
    }

    pub fn finished(&self) -> Option<f64> {
        secs(&self.finished_at)
    }

    /// The step running now (or the first not yet done).
    pub fn current_step(&self) -> Option<&Step> {
        self.steps.iter().find(|s| s.state == "running").or_else(|| self.steps.iter().find(|s| s.finished().is_none() && s.state != "skipped"))
    }

    /// (done, all) execution steps, for a "3/6".
    pub fn progress(&self) -> (usize, usize) {
        let exec: Vec<&Step> = self.steps.iter().filter(|s| s.category.as_deref() != Some("bookkeeping")).collect();
        (exec.iter().filter(|s| s.finished().is_some()).count(), exec.len())
    }
}

/// `Promotion`: a release asked for production. `id` is `promotion/<uuid>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Promotion {
    pub id: String,
    #[serde(default)]
    pub record_id: String,
    #[serde(default)]
    pub target: String,
    /// `promote` or `hotfix`.
    #[serde(default)]
    pub promotion_action: String,
    /// `open` (waits for a passkey), `approved` (waits to ship); closed:
    /// `consumed`, `stale`, `declined`, `expired`.
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    /// The approval page, `https://<deploy-control>/approvals/<id>`: the
    /// passkey ceremony happens there, in the browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inserted_at: Option<Number>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionInfo>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Promotion {
    /// `open` or `approved`: still on its way to production.
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "open" | "approved")
    }

    pub fn inserted(&self) -> f64 {
        secs(&self.inserted_at).unwrap_or(0.0)
    }

    /// `review_url`, only when it is an `https://` URL.
    pub fn review_link(&self) -> Option<&str> {
        self.review_url.as_deref().filter(|u| u.starts_with("https://"))
    }
}

/// `Request`: asked for, not yet a deployment or promotion. `id` is
/// `request/<staging|candidate|promotion>/<uuid>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    #[serde(default)]
    pub record_id: String,
    /// `staging` (a staging request: the release train's, or by hand),
    /// `candidate` (a candidate preparation) or `promotion` (a promotion
    /// preparation).
    #[serde(default)]
    pub request_kind: String,
    #[serde(default)]
    pub target: String,
    /// `requested`; decided: `admitted` / `prepared`, or `refused`.
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promotion_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inserted_at: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Number>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<AttentionInfo>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Request {
    pub fn is_decided(&self) -> bool {
        self.state != "requested"
    }

    pub fn inserted(&self) -> f64 {
        secs(&self.inserted_at).unwrap_or(0.0)
    }

    /// The commit it is about (a staging request's, a candidate's source).
    pub fn commit(&self) -> Option<&str> {
        self.commit_sha.as_deref().or(self.source_sha.as_deref())
    }

    /// What it became, as a node path, once decided.
    pub fn outcome_path(&self) -> Option<String> {
        self.deployment_id.as_ref().map(|d| format!("deployment/{d}")).or_else(|| self.promotion_id.as_ref().map(|p| format!("promotion/{p}")))
    }
}

/// A commit's first 7 characters.
pub fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

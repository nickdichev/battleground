//! A fake `bg-signoz` (topic `signoz`): alerts as the adapter would send
//! them, for tests and demos that shouldn't need the adapter or SigNoz.
//! The adapter itself is tested against a fake SigNoz (`crates/signoz`).

use std::time::Duration;

use serde_json::{Value, json};

use crate::fake::FakeState;
use crate::model::{Model, SourceInfo};
use crate::signoz::{Alert, alert_path};

/// One alert as the adapter sends it.
pub fn alert(rule: &str, name: &str, state: &str, severity: &str, since: u64, labels: &[(&str, &str)]) -> Alert {
    Alert {
        id: alert_path(rule),
        rule_id: rule.into(),
        name: name.into(),
        state: state.into(),
        severity: severity.into(),
        labels: labels.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).chain([("severity".to_string(), severity.to_string())]).collect(),
        description: format!("{name} (demo)"),
        since: Some(since.into()),
        url: format!("https://demo.us2.signoz.cloud/alerts/overview?ruleId={rule}"),
        ..Alert::default()
    }
}

/// Three rules: a critical one firing for 20 minutes, a warning firing for
/// 5, and one pending.
pub fn signoz_alerts(now: u64) -> Vec<Alert> {
    vec![
        alert("0199a1f2-checkout-p99", "checkout p99 latency", "firing", "critical", now.saturating_sub(1200), &[("service.name", "cms-backend"), ("env", "production")]),
        alert("0199a1f3-email-ingest", "email ingest backlog", "firing", "warning", now.saturating_sub(300), &[("service.name", "email-ingest"), ("env", "production")]),
        alert("0199a1f4-auth-errors", "auth 5xx rate", "pending", "critical", now.saturating_sub(40), &[("service.name", "cms-auth"), ("env", "staging")]),
    ]
}

pub fn signoz_model(alerts: Vec<Alert>) -> Model {
    let mut m = Model { source: SourceInfo { name: "signoz".into(), protocol: 1, ..SourceInfo::default() }, ..Model::default() };
    for a in alerts {
        m.alerts.insert(a.id.clone(), a);
    }
    m
}

/// The join reply: the source and the active alerts.
pub fn join_reply(m: &Model) -> Value {
    json!({ "source": m.source, "alerts": m.active_alerts() })
}

/// `--play`: the pending rule fires after `step`, the warning recovers after
/// another, then both come back, in a loop.
pub fn play_signoz(state: FakeState, step: Duration) {
    std::thread::spawn(move || {
        loop {
            for (rule, to) in [("0199a1f4-auth-errors", "firing"), ("0199a1f3-email-ingest", "inactive"), ("0199a1f4-auth-errors", "pending"), ("0199a1f3-email-ingest", "firing")]
            {
                std::thread::sleep(step);
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let Some(mut a) = state.model().alerts.get(&alert_path(rule)).cloned() else { continue };
                if to == "inactive" {
                    a.ended_at = Some(now.into());
                } else if !a.is_active() {
                    a.since = Some(now.into());
                    a.ended_at = None;
                }
                a.state = to.into();
                eprintln!("bg-fake-source: {} {to}", a.id);
                state.push_alert(a);
            }
        }
    });
}

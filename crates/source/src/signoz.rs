//! SigNoz's alerts (topic `signoz`), as `bg-signoz` (`crates/signoz`) sends
//! them: one record per alert rule that SigNoz lists as firing, pending or
//! recovering. `docs/design/signoz.md` is the design.
//!
//! SigNoz can't speak this protocol itself; the adapter polls its REST API
//! and speaks for it. So every field is what SigNoz said, except `since` and
//! `ended_at`, which are when the adapter saw the rule start and stop being
//! listed (SigNoz's rule list carries no start time). Times are unix seconds.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Number;

use crate::model::Extra;

/// Recovered alerts kept (for `bgr wait` and a widget's last word); past it
/// the oldest go.
pub const RECOVERED_KEPT: usize = 100;

/// States in which a rule is still "on": SigNoz lists it.
pub const ACTIVE_STATES: &[&str] = &["firing", "pending", "recovering"];

fn secs(n: &Option<Number>) -> Option<f64> {
    n.as_ref().and_then(Number::as_f64)
}

/// `Alert`: one SigNoz alert rule that is (or was, while the adapter watched)
/// firing. `id` is `alert/<rule id>`. Its text is SigNoz's, written by
/// whoever wrote the rule: shown as text, never acted on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    #[serde(default)]
    pub rule_id: String,
    /// The rule's name (SigNoz's `alert`).
    #[serde(default)]
    pub name: String,
    /// `firing`, `pending`, `recovering`; `inactive` once SigNoz stops
    /// listing it (the adapter can't tell that from disabled or deleted).
    #[serde(default)]
    pub state: String,
    /// The rule's `severity` label, as written (`critical`, `warning`, …).
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub description: String,
    /// When the adapter first saw it listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<Number>,
    /// When the adapter saw it stop being listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Number>,
    /// The rule in SigNoz's web UI (built by the adapter, not sent by SigNoz).
    #[serde(default)]
    pub url: String,
    /// None yet: silencing stays in SigNoz.
    #[serde(default)]
    pub actions: Vec<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Alert {
    /// Still listed by SigNoz: firing, pending or recovering.
    pub fn is_active(&self) -> bool {
        ACTIVE_STATES.contains(&self.state.as_str())
    }

    pub fn since(&self) -> Option<f64> {
        secs(&self.since)
    }

    pub fn ended(&self) -> Option<f64> {
        secs(&self.ended_at)
    }

    /// For ordering: firing before pending before recovering, then by
    /// severity (unknown words last).
    pub fn rank(&self) -> (u8, u8) {
        let state = match self.state.as_str() {
            "firing" => 0,
            "pending" => 1,
            "recovering" => 2,
            _ => 3,
        };
        let severity = match self.severity.to_ascii_lowercase().as_str() {
            "critical" => 0,
            "error" | "high" => 1,
            "warning" | "medium" => 2,
            "info" | "low" => 3,
            _ => 4,
        };
        (state, severity)
    }
}

/// The alert node path for a rule id.
pub fn alert_path(rule_id: &str) -> String {
    if rule_id.starts_with("alert/") { rule_id.to_string() } else { format!("alert/{rule_id}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(state: &str, severity: &str) -> Alert {
        Alert { id: "alert/1".into(), state: state.into(), severity: severity.into(), ..Alert::default() }
    }

    #[test]
    fn active_states() {
        assert!(alert("firing", "").is_active());
        assert!(alert("pending", "").is_active());
        assert!(alert("recovering", "").is_active());
        assert!(!alert("inactive", "").is_active());
        assert!(!alert("", "").is_active());
    }

    #[test]
    fn firing_first_then_severity() {
        let mut v = [alert("pending", "critical"), alert("firing", "warning"), alert("firing", "CRITICAL"), alert("firing", "p1")];
        v.sort_by_key(Alert::rank);
        let got: Vec<(&str, &str)> = v.iter().map(|a| (a.state.as_str(), a.severity.as_str())).collect();
        assert_eq!(got, [("firing", "CRITICAL"), ("firing", "warning"), ("firing", "p1"), ("pending", "critical")]);
    }

    #[test]
    fn paths() {
        assert_eq!(alert_path("0199"), "alert/0199");
        assert_eq!(alert_path("alert/0199"), "alert/0199");
    }

    #[test]
    fn unknown_fields_survive_and_a_missing_field_is_default() {
        let a: Alert = serde_json::from_value(serde_json::json!({"id": "alert/7", "state": "firing", "new_thing": 3})).unwrap();
        assert_eq!(a.extra.get("new_thing"), Some(&serde_json::json!(3)));
        assert!(a.labels.is_empty() && a.since.is_none());
        assert_eq!(serde_json::to_value(&a).unwrap()["new_thing"], 3);
    }
}

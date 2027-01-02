//! From polls to records: what to push after each one.
//!
//! A rule listed as firing, pending or recovering is an active alert. It is
//! pushed when it first appears and whenever what Battleground would show
//! changes (state, name, severity, labels, description). A rule that stops
//! being listed is pushed once more as `inactive`, with `ended_at`, and then
//! forgotten. `since` is when this adapter first saw it listed: SigNoz's list
//! carries no start time.

use std::collections::BTreeMap;

use battleground_source::Alert;
use battleground_source::signoz::{ACTIVE_STATES, alert_path};

use crate::rules::Rule;

pub struct Tracker {
    /// SigNoz's web address, for each alert's link.
    base: String,
    /// The active alerts, by path.
    live: BTreeMap<String, Alert>,
}

impl Tracker {
    pub fn new(base: &str) -> Tracker {
        Tracker { base: base.trim_end_matches('/').to_string(), live: BTreeMap::new() }
    }

    /// The rule in SigNoz's UI. Built here (the API returns no link); the
    /// path is SigNoz's alert overview page and is not yet checked against
    /// the real UI (docs/design/signoz.md, Unknowns).
    pub fn url(&self, rule_id: &str) -> String {
        format!("{}/alerts/overview?ruleId={rule_id}", self.base)
    }

    /// The active alerts, firing first, then by severity.
    pub fn active(&self) -> Vec<Alert> {
        let mut v: Vec<Alert> = self.live.values().cloned().collect();
        v.sort_by(|a, b| a.rank().cmp(&b.rank()).then_with(|| a.id.cmp(&b.id)));
        v
    }

    /// Take a successful poll; return the records to push.
    pub fn update(&mut self, rules: Vec<Rule>, now: u64) -> Vec<Alert> {
        let mut changes = Vec::new();
        let mut next = BTreeMap::new();
        for r in rules.into_iter().filter(|r| ACTIVE_STATES.contains(&r.state.as_str())) {
            let id = alert_path(&r.id);
            let prev = self.live.get(&id);
            let a = Alert {
                severity: r.labels.get("severity").cloned().unwrap_or_default(),
                url: self.url(&r.id),
                since: Some(prev.and_then(|p| p.since.clone()).unwrap_or_else(|| now.into())),
                id,
                rule_id: r.id,
                name: r.name,
                state: r.state,
                labels: r.labels,
                description: r.description,
                ..Alert::default()
            };
            if prev != Some(&a) {
                changes.push(a.clone());
            }
            next.insert(a.id.clone(), a);
        }
        for (k, old) in &self.live {
            if !next.contains_key(k) {
                changes.push(Alert { state: "inactive".into(), ended_at: Some(now.into()), ..old.clone() });
            }
        }
        self.live = next;
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, state: &str, severity: &str) -> Rule {
        Rule { id: id.into(), name: format!("rule {id}"), state: state.into(), labels: [("severity".to_string(), severity.to_string())].into(), description: String::new() }
    }

    fn states(v: &[Alert]) -> Vec<(&str, &str)> {
        v.iter().map(|a| (a.rule_id.as_str(), a.state.as_str())).collect()
    }

    #[test]
    fn new_changed_unchanged_and_gone() {
        let mut t = Tracker::new("https://x.us2.signoz.cloud/");
        let first = t.update(vec![rule("a", "firing", "critical"), rule("b", "pending", "warning"), rule("c", "inactive", "")], 100);
        assert_eq!(states(&first), [("a", "firing"), ("b", "pending")]);
        assert_eq!(first[0].url, "https://x.us2.signoz.cloud/alerts/overview?ruleId=a");
        assert_eq!((first[0].severity.as_str(), first[0].since.as_ref().and_then(|n| n.as_u64())), ("critical", Some(100)));

        // Nothing changed: nothing to push.
        assert!(t.update(vec![rule("a", "firing", "critical"), rule("b", "pending", "warning")], 130).is_empty());

        // b fires (pushed, keeping its since), a is gone (pushed once as inactive).
        let next = t.update(vec![rule("b", "firing", "warning")], 160);
        assert_eq!(states(&next), [("b", "firing"), ("a", "inactive")]);
        assert_eq!(next[0].since.as_ref().and_then(|n| n.as_u64()), Some(100));
        assert_eq!(next[1].ended_at.as_ref().and_then(|n| n.as_u64()), Some(160));
        assert!(t.update(vec![rule("b", "firing", "warning")], 190).is_empty());

        // a comes back: a new since.
        let back = t.update(vec![rule("a", "firing", "critical"), rule("b", "firing", "warning")], 220);
        assert_eq!(states(&back), [("a", "firing")]);
        assert_eq!(back[0].since.as_ref().and_then(|n| n.as_u64()), Some(220));
        assert_eq!(states(&t.active()), [("a", "firing"), ("b", "firing")]);
    }

    #[test]
    fn a_label_change_is_pushed() {
        let mut t = Tracker::new("https://x");
        t.update(vec![rule("a", "firing", "warning")], 1);
        let c = t.update(vec![rule("a", "firing", "critical")], 2);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].severity, "critical");
    }
}

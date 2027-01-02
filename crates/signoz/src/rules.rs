//! SigNoz's rule list (`GET /api/v3/rules`), read defensively.
//!
//! The shape was taken from SigNoz's docs, not from a real reply: the list is
//! `data.rules` (or `data` itself, or `rules`), a rule's name is `alert` (or
//! `name`), its severity is its `severity` label. A rule without a usable
//! `id` is skipped (and counted); everything else missing is left empty.

use std::collections::BTreeMap;

use serde_json::Value;

/// One rule, as much of it as the alert record uses.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rule {
    pub id: String,
    pub name: String,
    /// Lower-cased: `firing`, `pending`, `recovering`, `inactive`, …
    pub state: String,
    pub labels: BTreeMap<String, String>,
    pub description: String,
}

/// One page of the list.
#[derive(Debug, Default, PartialEq)]
pub struct Page {
    pub rules: Vec<Rule>,
    /// `data.total`, when SigNoz sent it.
    pub total: Option<u64>,
    /// Rules skipped for having no usable id.
    pub skipped: usize,
}

/// A rule id becomes a node path segment (`alert/<id>`): SigNoz's are
/// UUIDs. Anything with other characters, or absurdly long, is refused
/// rather than escaped.
fn usable_id(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let ok = !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    ok.then_some(s)
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// `labels` as strings: a number or a bool is written out, anything nested
/// as JSON, so one odd label doesn't lose the whole rule.
fn labels(v: Option<&Value>) -> BTreeMap<String, String> {
    let Some(Value::Object(m)) = v else { return BTreeMap::new() };
    m.iter().map(|(k, v)| (k.clone(), text(Some(v)))).collect()
}

fn first<'a>(r: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| r.get(*k).filter(|v| !v.is_null()))
}

/// Read one page of `GET /api/v3/rules`.
pub fn parse_page(v: &Value) -> Result<Page, String> {
    let data = v.get("data").unwrap_or(v);
    let list = match data {
        Value::Array(a) => a,
        _ => data.get("rules").and_then(Value::as_array).ok_or("it has no data.rules list")?,
    };
    let mut page = Page { total: data.get("total").and_then(Value::as_u64), ..Page::default() };
    for r in list {
        let Some(id) = r.get("id").and_then(usable_id) else {
            page.skipped += 1;
            continue;
        };
        let description = first(r, &["description"]).or_else(|| r.get("annotations").and_then(|a| first(a, &["description", "summary"])));
        page.rules.push(Rule {
            id,
            name: text(first(r, &["alert", "name", "alertName"])),
            state: text(r.get("state")).to_ascii_lowercase(),
            labels: labels(r.get("labels")),
            description: text(description),
        });
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_documented_shape() {
        let v = json!({"status": "success", "data": {"total": 2, "rules": [
            {"id": "0199a1f2-aa", "alert": "checkout p99", "state": "firing", "labels": {"severity": "critical", "service.name": "checkout"}, "description": "p99 over 2s"},
            {"id": "0199a1f3-bb", "alert": "ingest backlog", "state": "Pending", "labels": {"severity": "warning", "threshold": 5, "on": true}}
        ]}});
        let p = parse_page(&v).unwrap();
        assert_eq!((p.total, p.skipped, p.rules.len()), (Some(2), 0, 2));
        assert_eq!(
            p.rules[0],
            Rule {
                id: "0199a1f2-aa".into(),
                name: "checkout p99".into(),
                state: "firing".into(),
                labels: [("service.name".into(), "checkout".into()), ("severity".into(), "critical".into())].into(),
                description: "p99 over 2s".into()
            }
        );
        assert_eq!(p.rules[1].state, "pending");
        assert_eq!((p.rules[1].labels["threshold"].as_str(), p.rules[1].labels["on"].as_str()), ("5", "true"));
    }

    #[test]
    fn other_shapes_and_names() {
        let p = parse_page(&json!({"data": [{"id": 7, "name": "by name", "annotations": {"summary": "from annotations"}}]})).unwrap();
        assert_eq!((p.rules[0].id.as_str(), p.rules[0].name.as_str(), p.rules[0].description.as_str()), ("7", "by name", "from annotations"));
        assert!(parse_page(&json!({"rules": []})).unwrap().rules.is_empty());
        assert_eq!(parse_page(&json!({"data": {"items": []}})).unwrap_err(), "it has no data.rules list");
    }

    #[test]
    fn a_rule_without_a_usable_id_is_skipped_and_counted() {
        let p = parse_page(&json!({"data": {"rules": [{"alert": "no id"}, {"id": "a/b"}, {"id": ""}, {"id": "x".repeat(129)}, {"id": "ok"}]}})).unwrap();
        assert_eq!((p.rules.len(), p.skipped), (1, 4));
    }
}

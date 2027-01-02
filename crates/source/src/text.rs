//! Plain-text views of source nodes: what `bgr read` prints when the source
//! has no `read` of its own, and the short labels the app draws. They hold
//! only what the records say (never message text: the records don't have it).

use serde_json::{Number, Value};

use crate::deploys::{Deployment, Promotion, Request, Target, short};
use crate::model::{Agent, Event, Item, Model, Run};
use crate::signoz::Alert;

/// `2026-12-24 07:00:03Z` from unix seconds.
pub fn time(secs: f64) -> String {
    let s = secs.floor() as i64;
    let (days, rem) = (s.div_euclid(86_400), s.rem_euclid(86_400));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// A time as a clock shows it, `offset` seconds east of UTC: `HH:MM` on
/// `now`'s day, else `MM-DD HH:MM`.
pub fn clock(secs: f64, offset: i64, now: f64) -> String {
    let (t, today) = (time(secs + offset as f64), time(now + offset as f64));
    let same_day = t.get(..10) == today.get(..10);
    t.get(if same_day { 11..16 } else { 5..16 }).unwrap_or(&t).to_string()
}

pub fn num(n: &Option<Number>) -> Option<f64> {
    n.as_ref().and_then(Number::as_f64)
}

/// `42s`, `3m05s`, `1h02m`.
pub fn duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
    }
}

/// `timer 07:00`, `manual`, `webhook`.
pub fn trigger(a: &Agent) -> String {
    match &a.trigger {
        Some(t) => match &t.on_calendar {
            Some(c) if !c.is_empty() => format!("{} {c}", t.kind),
            _ => t.kind.clone(),
        },
        None => "?".into(),
    }
}

pub fn cost(c: f64) -> String {
    format!("${c:.2}")
}

/// The first `n` characters of a run's id or `run/<id>` path. By character:
/// an id is whatever the source sends, and a cut inside one would panic.
pub fn short_id(id: &str, n: usize) -> String {
    id.trim_start_matches("run/").chars().take(n).collect()
}

/// An argv on one line, to read before running it: an argument that is empty
/// or holds spaces, quotes or control characters is quoted and escaped, so
/// the line shows where each one starts and ends.
pub fn command(argv: &[String]) -> String {
    let plain = |a: &str| !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'));
    argv.iter().map(|a| if plain(a) { a.clone() } else { format!("{a:?}") }).collect::<Vec<_>>().join(" ")
}

/// The run's short label: `run/8c1fd0e2a7b9`.
pub fn run_label(r: &Run) -> String {
    format!("run/{}", short_id(&r.id, 12))
}

/// `turn 3 · Bash · $0.12` for a live run, else `failed · 3m05s · $0.40`.
pub fn run_status(r: &Run) -> String {
    let mut parts = Vec::new();
    if r.is_running() {
        parts.push("running".to_string());
        if let Some(l) = &r.live {
            if let Some(t) = l.turn {
                parts.push(format!("turn {t}"));
            }
            if let Some(t) = &l.tool {
                parts.push(t.clone());
            }
            if let Some(c) = l.cost_usd.or(r.cost_usd) {
                parts.push(cost(c));
            }
        }
    } else {
        parts.push(r.outcome.clone());
        if let (Some(a), Some(b)) = (num(&r.started_at), num(&r.ended_at)) {
            parts.push(duration(b - a));
        }
        if let Some(c) = r.cost_usd {
            parts.push(cost(c));
        }
    }
    parts.join(" · ")
}

/// One timeline line.
pub fn event_line(e: &Event) -> String {
    let at = num(&e.at).map(|t| time(t)[11..19].to_string()).unwrap_or_else(|| "--:--:--".into());
    let summary = if e.summary.is_empty() { e.tool.clone().unwrap_or_default() } else { e.summary.clone() };
    format!("{at}  {:<9} {summary}", e.kind)
}

fn list(v: &[Value]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.iter()
        .map(|x| match x {
            Value::String(s) => s.clone(),
            Value::Object(o) => o.get("name").or_else(|| o.get("id")).or_else(|| o.get("kind")).and_then(Value::as_str).map(String::from).unwrap_or_else(|| x.to_string()),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn row(out: &mut String, k: &str, v: impl AsRef<str>) {
    out.push_str(&format!("{k:<10} {}\n", v.as_ref()));
}

pub fn agent_text(m: &Model, source: &str, a: &Agent) -> String {
    let mut s = format!("{source}:{}  {}{}\n", a.id, a.name, a.host.as_ref().map(|h| format!(" on {h}")).unwrap_or_default());
    row(&mut s, "trigger", trigger(a));
    if let Some(model) = &a.model {
        row(&mut s, "model", model);
    }
    if !a.slots.is_null() {
        row(&mut s, "slots", a.slots.to_string());
    }
    row(&mut s, "riglets", list(&a.riglets));
    row(&mut s, "outputs", list(&a.outputs));
    row(&mut s, "actions", if a.actions.is_empty() { "-".into() } else { a.actions.join(", ") });
    row(&mut s, "live runs", a.live_runs.to_string());
    let runs = m.runs_of(&a.name);
    if runs.is_empty() {
        if let Some(l) = &a.last_run {
            row(&mut s, "last run", format!("{} {}{}", l.id, l.outcome, num(&l.started_at).map(|t| format!(" {}", time(t))).unwrap_or_default()));
        }
    } else {
        s.push_str("runs\n");
        for r in runs.iter().take(10) {
            s.push_str(&format!(
                "  {}  {:<34} {}{}\n",
                run_label(r),
                run_status(r),
                num(&r.started_at).map(time).unwrap_or_default(),
                r.failure_reason.as_ref().map(|f| format!("  ({f})")).unwrap_or_default()
            ));
        }
    }
    s
}

pub fn run_text(m: &Model, source: &str, r: &Run) -> String {
    let mut s = format!("{source}:{}  {} · {}\n", r.id, r.agent, run_status(r));
    if let Some(a) = &r.attention {
        row(&mut s, "attention", format!("{}: {}", a.reason, a.text));
    }
    if let Some(f) = &r.failure_reason {
        row(&mut s, "failure", f);
    }
    if let Some(h) = &r.host {
        row(&mut s, "host", h);
    }
    if let Some(t) = num(&r.started_at) {
        row(&mut s, "started", time(t));
    }
    if let Some(t) = num(&r.ended_at) {
        row(&mut s, "ended", time(t));
    }
    if let Some(t) = num(&r.deadline_at) {
        row(&mut s, "deadline", time(t));
    }
    if let Some(t) = r.turns {
        row(&mut s, "turns", t.to_string());
    }
    if let Some(c) = r.cost_usd {
        row(&mut s, "cost", cost(c));
    }
    if let Some(x) = &r.model {
        row(&mut s, "model", x);
    }
    if let Some(x) = &r.session_id {
        row(&mut s, "session", x);
    }
    if let Some(x) = &r.job_id {
        row(&mut s, "job", x);
    }
    if !r.subjects.is_empty() {
        row(&mut s, "subjects", list(&r.subjects));
    }
    let events = m.events_of(&r.id);
    if !events.is_empty() {
        s.push_str("timeline\n");
        for e in events {
            s.push_str(&format!("  {}\n", event_line(e)));
        }
    }
    if let Some(a) = r.answer.as_deref().filter(|a| !a.is_empty()) {
        s.push_str(&format!("answer{}:\n{}\n", if r.answer_truncated == Some(true) { " (truncated)" } else { "" }, a.trim_end()));
    }
    s
}

/// `answered: choose_option "B"`, `open · urgent · due in 12m`.
pub fn item_status(i: &Item, now: f64) -> String {
    if let Some(a) = &i.answer {
        let mut s = format!("{}: {}", i.state, a.form);
        if let Some(o) = &a.option {
            s.push_str(&format!(" {o:?}"));
        }
        return s;
    }
    let mut parts = vec![i.state.clone()];
    if !i.is_decision() {
        parts.push(i.kind.clone());
    }
    match i.deferred_until() {
        Some(t) if t > now => parts.push(format!("snoozed until {}", time(t))),
        _ if i.deferred_at().is_some() => parts.push("pushed back".into()),
        _ => {}
    }
    if !i.urgency.is_empty() && i.urgency != "normal" {
        parts.push(i.urgency.clone());
    }
    if i.blocks_orchestrator {
        parts.push("blocks its orchestrator".into());
    }
    match (i.deadline(), num(&i.deadline_remaining_s)) {
        (Some(d), _) if d > now => parts.push(format!("due in {}", duration(d - now))),
        (Some(_), _) => parts.push("past its deadline".into()),
        (None, Some(left)) => parts.push(format!("deadline paused, {} left", duration(left))),
        _ => {}
    }
    parts.join(" · ")
}

/// Every field of an item, as lines: our view when the source has no
/// `read` (agent-desk has one). The text is the agent's.
pub fn item_text(source: &str, i: &Item, now: f64) -> String {
    let mut s = format!("{source}:{} {}\n", i.id, i.title);
    s.push_str(&format!("state: {}\n", item_status(i, now)));
    s.push_str(&format!("queue: {} · filed by {}{}\n", i.queue_owner, i.filer, if i.origin.is_empty() { String::new() } else { format!(" ({})", i.origin) }));
    if let Some(t) = num(&i.created_at) {
        s.push_str(&format!("filed: {}\n", time(t)));
    }
    s.push_str(&format!("\n{}\n", i.question));
    for o in &i.options {
        s.push_str(&format!("  {} {}{}\n", if o.recommended { "*" } else { "-" }, o.label, o.detail.as_ref().map(|d| format!(": {d}")).unwrap_or_default()));
    }
    for (k, v) in [("recommended because", &i.recommendation_reason), ("why", &i.why), ("blocks", &i.blocks), ("keeps running", &i.keeps_running)] {
        if !v.is_empty() {
            s.push_str(&format!("{k}: {v}\n"));
        }
    }
    for l in &i.links {
        s.push_str(&format!("link {}: {}\n", l.key, l.value));
    }
    for msg in &i.messages {
        s.push_str(&format!("{} from {}: {}\n", msg.kind, msg.author, msg.body));
    }
    if let Some(a) = &i.answer {
        s.push_str(&format!(
            "answer: {}{}{}\n",
            a.form,
            a.option.as_ref().map(|o| format!(" {o:?}")).unwrap_or_default(),
            a.text.as_ref().map(|t| format!(": {t}")).unwrap_or_default()
        ));
    }
    if let Some(u) = &i.url {
        s.push_str(&format!("page: {u}\n"));
    }
    if !i.actions.is_empty() {
        s.push_str(&format!("actions: {}\n", i.actions.join(", ")));
    }
    s
}

/// `firing · critical · for 12m`, `inactive · ended 3m ago`. The times are
/// when the adapter saw it start and stop being listed.
pub fn alert_status(a: &Alert, now: f64) -> String {
    let mut parts = vec![if a.state.is_empty() { "unknown".to_string() } else { a.state.clone() }];
    if !a.severity.is_empty() {
        parts.push(a.severity.clone());
    }
    match (a.is_active(), a.since(), a.ended()) {
        (true, Some(t), _) => parts.push(format!("for {}", duration(now - t))),
        (false, _, Some(e)) => parts.push(format!("ended {} ago", duration(now - e))),
        _ => {}
    }
    parts.join(" · ")
}

/// Every field of an alert, as lines (the adapter has no `read` of its own).
/// The name, labels and description are whoever wrote the rule's.
pub fn alert_text(source: &str, a: &Alert, now: f64) -> String {
    let mut s = format!("{source}:{} {}\n", a.id, a.name);
    s.push_str(&format!("state: {}\n", alert_status(a, now)));
    if let Some(t) = a.since() {
        s.push_str(&format!("seen since: {}\n", time(t)));
    }
    if let Some(t) = a.ended() {
        s.push_str(&format!("ended: {}\n", time(t)));
    }
    if !a.description.is_empty() {
        s.push_str(&format!("\n{}\n\n", a.description.trim_end()));
    }
    for (k, v) in &a.labels {
        s.push_str(&format!("label {k}: {v}\n"));
    }
    if !a.url.is_empty() {
        s.push_str(&format!("open: {}\n", a.url));
    }
    s
}

/// A target's one line: what was observed and how old that is, who owns it.
pub fn target_status(t: &Target, now: f64) -> String {
    let mut parts = Vec::new();
    match &t.observed {
        Some(o) if o.release.is_some() => parts.push(format!("observed {} {}", short(o.release.as_deref().unwrap_or("")), o.state)),
        Some(o) => parts.push(format!("observed {}", o.state)),
        None => parts.push("nothing observed".into()),
    }
    match (t.freshness(now), t.observed_age(now)) {
        ("stale", Some(a)) => parts.push(format!("stale, {} ago", duration(a))),
        (_, Some(a)) => parts.push(format!("{} ago", duration(a))),
        _ => {}
    }
    if t.owner != "deploy_control" && !t.owner.is_empty() {
        parts.push(format!("owned by {}", t.owner));
    }
    if !t.waits.is_empty() {
        parts.push(format!("waits: {}", t.waits.join(", ")));
    }
    parts.join(" · ")
}

/// A deployment's one line: `running 3/6 ecs_run_task migrate`, `succeeded in 4m10s`.
pub fn deployment_status(d: &Deployment) -> String {
    let (done, all) = d.progress();
    let mut s = d.state.clone();
    if !d.is_final() && all > 0 {
        s.push_str(&format!(" step {}/{all}", (done + 1).min(all)));
        if let Some(step) = d.current_step() {
            s.push_str(&format!(" {}{}", step.family, step.subject.as_ref().map(|x| format!(" {x}")).unwrap_or_default()));
        }
    }
    if let (Some(end), Some(start)) = (d.finished(), num(&d.admitted_at).or(num(&d.inserted_at))) {
        s.push_str(&format!(" in {}", duration(end - start)));
    }
    s
}

pub fn promotion_status(p: &Promotion) -> String {
    match p.state.as_str() {
        "open" => "open: waits for a passkey approval".into(),
        "approved" => "approved: waits to ship".into(),
        other => other.into(),
    }
}

pub fn request_status(r: &Request) -> String {
    match (&r.refusal, r.outcome_path()) {
        (Some(why), _) => format!("{}: {why}", r.state),
        (None, Some(p)) => format!("{} → {p}", r.state),
        _ => r.state.clone(),
    }
}

fn attention_line(s: &mut String, a: &Option<crate::model::AttentionInfo>) {
    if let Some(a) = a {
        s.push_str(&format!("attention: {} ({})\n", a.text, a.reason));
    }
}

pub fn target_text(m: &Model, source: &str, t: &Target, now: f64) -> String {
    let mut s = format!("{source}:{} {}{}\n", t.id, t.name, t.environment.as_ref().map(|e| format!(" ({e})")).unwrap_or_default());
    row(&mut s, "status", target_status(t, now));
    if let Some(d) = &t.last_deployment {
        row(
            &mut s,
            "last",
            format!("{} {} {}{}", d.kind, d.state, d.commit.as_deref().map(short).unwrap_or(""), d.requested_by.as_ref().map(|b| format!(" by {b}")).unwrap_or_default()),
        );
    }
    for d in m.deployments_of(&t.name).iter().filter(|d| !d.is_final()) {
        row(&mut s, "deploying", format!("{source}:{} {}", d.id, deployment_status(d)));
    }
    for p in m.promotions_of(&t.name) {
        row(&mut s, "promotion", format!("{source}:{} {}", p.id, promotion_status(p)));
    }
    for r in m.requests_of(&t.name).iter().filter(|r| !r.is_decided()) {
        row(&mut s, "requested", format!("{source}:{} {}", r.id, r.commit().map(short).unwrap_or("")));
    }
    s
}

pub fn deployment_text(source: &str, d: &Deployment) -> String {
    let mut s = format!("{source}:{} {} {}\n", d.id, d.deployment_kind, d.target);
    row(&mut s, "state", deployment_status(d));
    if let Some(c) = &d.commit {
        row(&mut s, "commit", c);
    }
    if let Some(by) = &d.requested_by_id {
        row(&mut s, "asked by", format!("{}{by}", d.requested_by_kind.as_ref().map(|k| format!("{k}:")).unwrap_or_default()));
    }
    attention_line(&mut s, &d.attention);
    for st in &d.steps {
        s.push_str(&format!(
            "  {:>2} {:<10} {}{}{}\n",
            st.position,
            st.state,
            st.family,
            st.subject.as_ref().map(|x| format!(" {x}")).unwrap_or_default(),
            st.error_code.as_ref().map(|e| format!(" ({e})")).unwrap_or_default()
        ));
    }
    s
}

pub fn promotion_text(source: &str, p: &Promotion) -> String {
    let mut s = format!("{source}:{} {} {}\n", p.id, p.promotion_action, p.target);
    row(&mut s, "state", promotion_status(p));
    if let Some(u) = p.review_link() {
        row(&mut s, "review", u);
    }
    attention_line(&mut s, &p.attention);
    s
}

pub fn request_text(source: &str, r: &Request) -> String {
    let mut s = format!("{source}:{} {} {}\n", r.id, r.request_kind, r.target);
    row(&mut s, "state", request_status(r));
    if let Some(c) = r.commit() {
        row(&mut s, "commit", c);
    }
    attention_line(&mut s, &r.attention);
    s
}

/// The text view of any node the model has.
pub fn node_text(m: &Model, source: &str, path: &str) -> Option<String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    if let Some(t) = m.targets.get(path) {
        return Some(target_text(m, source, t, now));
    }
    if let Some(d) = m.deployments.get(path) {
        return Some(deployment_text(source, d));
    }
    if let Some(p) = m.promotions.get(path) {
        return Some(promotion_text(source, p));
    }
    if let Some(r) = m.requests.get(path) {
        return Some(request_text(source, r));
    }
    if let Some(i) = m.items.get(path) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        return Some(item_text(source, i, now));
    }
    if let Some(a) = m.alerts.get(path) {
        return Some(alert_text(source, a, now));
    }
    if let Some(a) = m.agent(path).filter(|_| path.starts_with("agent/")) {
        return Some(agent_text(m, source, a));
    }
    if let Some(r) = m.runs.get(path) {
        return Some(run_text(m, source, r));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_id_is_cut_by_character() {
        assert_eq!(short_id("run/8c1fd0e2a7b9ff", 12), "8c1fd0e2a7b9");
        assert_eq!(short_id("run/1234567é9", 8), "1234567é");
        assert_eq!(short_id("é", 8), "é");
    }

    #[test]
    fn a_command_shows_where_its_arguments_end() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(command(&argv(&["/bin/agent", "--resume", "5a1e"])), "/bin/agent --resume 5a1e");
        assert_eq!(command(&argv(&["sh", "-c", "a\nb c", ""])), r#"sh -c "a\nb c" """#);
    }

    #[test]
    fn times_and_durations() {
        assert_eq!(time(0.0), "1970-01-01 00:00:00Z");
        assert_eq!(time(1_766_534_400.0), "2025-12-24 00:00:00Z");
        assert_eq!(time(951_782_400.0 + 3_723.0), "2000-02-29 01:02:03Z");
        assert_eq!((duration(42.0), duration(185.0), duration(3720.0)), ("42s".into(), "3m05s".into(), "1h02m".into()));
        let t = 1_766_534_400.0 + 15.5 * 3600.;
        assert_eq!(clock(t, 3600, t), "16:30");
        assert_eq!(clock(t + 86_400., 0, t), "12-25 15:30");
        assert_eq!(clock(t + 9. * 3600., -3600, t), "23:30", "the same local day");
    }

    #[test]
    fn an_alerts_status_and_text() {
        let mut a = Alert { id: "alert/7".into(), name: "checkout p99".into(), state: "firing".into(), severity: "critical".into(), since: Some(1000.into()), ..Alert::default() };
        assert_eq!(alert_status(&a, 1720.0), "firing · critical · for 12m00s");
        a.labels.insert("service.name".into(), "checkout".into());
        a.url = "https://x.us2.signoz.cloud/alerts/overview?ruleId=7".into();
        let t = alert_text("signoz", &a, 1720.0);
        assert!(t.starts_with("signoz:alert/7 checkout p99\nstate: firing · critical · for 12m00s\nseen since: 1970-01-01 00:16:40Z\n"), "{t}");
        assert!(t.contains("label service.name: checkout\nopen: https://x.us2.signoz.cloud/alerts/overview?ruleId=7\n"), "{t}");
        a.state = "inactive".into();
        a.ended_at = Some(1600.into());
        assert_eq!(alert_status(&a, 1720.0), "inactive · critical · ended 2m00s ago");
        assert_eq!(alert_status(&Alert::default(), 0.0), "unknown");
    }
}

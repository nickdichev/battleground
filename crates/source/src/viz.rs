//! What the fleet visuals draw, computed from a [`Model`] once per change
//! (not per frame): per agent its state, the 24 h and 12 h strips, the
//! 7 × 24 heat grid, rates and spend; per source the KPI row and the
//! clusters agents are grouped in. Pure functions of the model and the
//! clock, so they are tested here and the app only paints.
//!
//! Outcome classes follow the mockups (`docs/design/fleet-viz.md`): a
//! `failed` run whose `failure_reason` says timeout is a **timeout**
//! (amber), not a failure (red).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::model::{Agent, HistoryRun, Model, Run};

pub const DAY: f64 = 86_400.0;
pub const HOUR: f64 = 3_600.0;
/// An agent's timeout when nothing says otherwise (the console's default).
pub const DEFAULT_TIMEOUT: f64 = 1_800.0;

/// An outcome as drawn. Ordered by how much it matters in one heat cell
/// ("worst" wins): running over failed over timeout over interrupted over ok.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    /// Skipped, unknown: grey.
    Other,
    Ok,
    Interrupted,
    Timeout,
    Fail,
    Running,
}

impl Class {
    /// Failed or timed out: what raises a toast and counts as a failure.
    pub fn bad(self) -> bool {
        matches!(self, Class::Fail | Class::Timeout)
    }

    pub fn glyph(self) -> &'static str {
        match self {
            Class::Ok => "✓",
            Class::Fail => "✗",
            Class::Timeout => "⏱",
            Class::Interrupted => "⊘",
            Class::Running => "▸",
            Class::Other => "·",
        }
    }

    /// The word for a chip: `success`, `failed`, `timeout`, `interrupted`.
    pub fn word(self) -> &'static str {
        match self {
            Class::Ok => "success",
            Class::Fail => "failed",
            Class::Timeout => "timeout",
            Class::Interrupted => "interrupted",
            Class::Running => "live",
            Class::Other => "other",
        }
    }
}

pub fn class(outcome: &str, failure_reason: Option<&str>) -> Class {
    let timeout_reason = failure_reason.is_some_and(|r| {
        let r = r.to_ascii_lowercase();
        r.contains("timeout") || r.contains("timed out") || r.contains("deadline")
    });
    match outcome {
        "" | "running" => Class::Running,
        "succeeded" | "success" | "ok" => Class::Ok,
        "timeout" | "timed_out" => Class::Timeout,
        "failed" | "error" if timeout_reason => Class::Timeout,
        "failed" | "error" => Class::Fail,
        "interrupted" | "cancelled" | "canceled" => Class::Interrupted,
        _ => Class::Other,
    }
}

pub fn class_of(h: &HistoryRun) -> Class {
    class(&h.outcome, h.failure_reason.as_deref())
}

/// One run on a strip: `x0..x1` is where it sits in the span (0 = the
/// span's start, 1 = now); `h` is its duration over the timeout (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub x0: f32,
    pub x1: f32,
    pub h: f32,
    pub class: Class,
}

/// One hour of the heat grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cell {
    pub worst: Class,
    pub n: u32,
}

/// What an agent is doing, for its dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Live,
    /// Its latest finished run failed and nobody has looked.
    NeedsYou,
    Last(Class),
    Idle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveView {
    /// `run/<id>`.
    pub run: String,
    pub tool: Option<String>,
    pub turn: u64,
    /// When it started (unix s): the elapsed time is drawn from it, so a
    /// redraw needs no recompute.
    pub started: f64,
    /// At [`FleetViz::at`].
    pub elapsed: f64,
    pub timeout: f64,
    pub cost: Option<f64>,
    /// The run's first subject (`PR #791`, `bead clan-bzj`), else the trigger.
    pub subject: String,
    /// Other live runs of the same agent.
    pub more: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LastView {
    pub run: String,
    pub class: Class,
    pub ago: f64,
    pub duration: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentViz {
    /// `agent/<name>`.
    pub path: String,
    pub name: String,
    pub host: String,
    pub model: String,
    /// `⚡ webhook`, `⏱ Mon..Fri 07:30`, `▸ manual`.
    pub trigger: String,
    pub state: State,
    pub live: Option<LiveView>,
    pub last: Option<LastView>,
    pub timeout: f64,
    pub strip24: Vec<Bar>,
    pub strip12: Vec<Bar>,
    /// 7 days × 24 hours, oldest day first, local hours.
    pub heat: Vec<Option<Cell>>,
    /// Cells from this index on are in the future.
    pub heat_now: usize,
    /// The heat rows' day letters (`M`, `T`, …), oldest first.
    pub heat_days: [char; 7],
    pub runs7d: usize,
    pub ok7d: usize,
    pub runs24: usize,
    pub ok24: usize,
    pub fails24: usize,
    pub cost24: f64,
    /// The run that needs the user (`run/<id>`), if any.
    pub needs: Option<String>,
    /// When it runs next, as the source says (or its trigger).
    pub next: String,
}

impl AgentViz {
    pub fn rate7d(&self) -> Option<f32> {
        (self.runs7d > 0).then(|| self.ok7d as f32 / self.runs7d as f32)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kpis {
    pub live: usize,
    pub runs24: usize,
    pub success24: Option<f32>,
    pub needs: usize,
    pub spend24: f64,
}

/// Agents grouped for layout: by host, then by a shared name prefix
/// (`pr-review-*`) when two or more share it.
#[derive(Clone, Debug, PartialEq)]
pub struct Cluster {
    pub host: String,
    /// `pr-review-*`, or the host's short name for the agents that share
    /// no prefix.
    pub label: String,
    /// Indexes into [`FleetViz::agents`].
    pub agents: Vec<usize>,
    pub live: usize,
    pub needs: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FleetViz {
    pub agents: Vec<AgentViz>,
    pub kpis: Kpis,
    pub clusters: Vec<Cluster>,
    /// When it was computed (unix seconds).
    pub at: f64,
}

impl FleetViz {
    pub fn agent(&self, path: &str) -> Option<&AgentViz> {
        self.agents.iter().find(|a| a.path == path)
    }
}

/// A subject as a few words: `PR #791`, `bead clan-bzj`, or the string.
pub fn subject_label(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => {
            let kind = o.get("kind").and_then(Value::as_str).unwrap_or("");
            let s = |k: &str| o.get(k).and_then(|x| x.as_str().map(String::from).or_else(|| x.as_u64().map(|n| n.to_string())));
            match (kind, s("number"), s("id").or_else(|| s("name"))) {
                ("pr" | "pull_request", Some(n), _) => format!("PR #{n}"),
                (_, Some(n), _) if !kind.is_empty() => format!("{kind} #{n}"),
                (_, _, Some(id)) if !kind.is_empty() => format!("{kind} {id}"),
                (_, _, Some(id)) => id,
                _ => kind.to_string(),
            }
        }
        other => other.to_string(),
    }
}

/// A systemd `OnCalendar` in a few words, for the common forms:
/// `*-*-* 00/2:10:00 UTC` → `every 2h :10`, `Mon..Fri *-*-* 08:00:00
/// America/Los_Angeles` → `Mon–Fri 08:00 PT`, `*-*-* 07:00:00` → `daily
/// 07:00`; anything else as it is.
pub fn humanize_calendar(cal: &str) -> String {
    let parts: Vec<&str> = cal.split_whitespace().collect();
    if parts.is_empty() {
        return cal.to_string();
    }
    let zone = |z: &str| -> Option<&'static str> {
        Some(match z {
            "UTC" | "Etc/UTC" => "UTC",
            "America/Los_Angeles" | "US/Pacific" | "PST8PDT" => "PT",
            "America/New_York" | "US/Eastern" | "EST5EDT" => "ET",
            "America/Chicago" | "US/Central" => "CT",
            "Europe/London" => "UK",
            "Europe/Berlin" | "Europe/Paris" | "CET" => "CET",
            _ => return None,
        })
    };
    let (mut rest, mut tz) = (&parts[..], None);
    if let Some(last) = rest.last()
        && let Some(z) = zone(last)
    {
        tz = Some(z);
        rest = &rest[..rest.len() - 1];
    } else if rest.last().is_some_and(|l| l.contains('/') && l.chars().next().is_some_and(char::is_alphabetic)) {
        return cal.to_string();
    }
    let days = match rest.first() {
        Some(d) if d.chars().next().is_some_and(char::is_alphabetic) => {
            let d = *d;
            rest = &rest[1..];
            Some(d.replace("..", "–").replace(',', ", "))
        }
        _ => None,
    };
    if rest.first() == Some(&"*-*-*") {
        rest = &rest[1..];
    }
    let [time] = rest else { return cal.to_string() };
    let f: Vec<&str> = time.split(':').collect();
    if f.len() < 2 || f.len() > 3 || f.get(2).is_some_and(|s| *s != "00" && *s != "0") {
        return cal.to_string();
    }
    let (h, m) = (f[0], f[1]);
    let num = |s: &str| s.parse::<u32>().ok();
    let words = if let Some((start, step)) = h.split_once('/') {
        let (Some(_), Some(step), Some(m)) = (num(start), num(step), num(m)) else { return cal.to_string() };
        // Every N hours: the zone barely matters.
        let every = if step == 1 { "hourly".to_string() } else { format!("every {step}h") };
        return match days {
            Some(d) => format!("{d} {every} :{m:02}"),
            None => format!("{every} :{m:02}"),
        };
    } else if h == "*" {
        let Some(m) = num(m) else { return cal.to_string() };
        format!("hourly :{m:02}")
    } else {
        let (Some(h), Some(m)) = (num(h), num(m)) else { return cal.to_string() };
        format!("{} {h:02}:{m:02}", days.clone().unwrap_or_else(|| "daily".into()))
    };
    match tz {
        Some(z) => format!("{words} {z}"),
        None => words,
    }
}

/// The trigger chip: `⚡ webhook`, `⏱ every 2h :10`, `▸ manual`.
pub fn trigger_label(a: &Agent) -> String {
    let Some(t) = &a.trigger else { return "? trigger".into() };
    let detail = t
        .on_calendar
        .as_deref()
        .filter(|c| !c.is_empty())
        .map(humanize_calendar)
        .or_else(|| t.extra.get("path").or_else(|| t.extra.get("event")).and_then(Value::as_str).map(String::from));
    match t.kind.as_str() {
        "timer" => format!("⏱ {}", detail.unwrap_or_else(|| "timer".into())),
        "webhook" => format!("⚡ {}", detail.unwrap_or_else(|| "webhook".into())),
        "manual" => "▸ manual".into(),
        k => format!("· {}", detail.unwrap_or_else(|| k.to_string())),
    }
}

/// The timeout the agent declares (`timeout_sec`, the console's; or
/// `timeout_secs`, `timeout`).
pub fn configured_timeout(a: &Agent) -> Option<f64> {
    ["timeout_sec", "timeout_secs", "timeout_s", "timeout"].iter().find_map(|k| a.extra.get(*k).and_then(Value::as_f64)).filter(|t| *t > 0.0)
}

/// A run's timeout: the agent's declared one, else the run's deadline
/// minus its start, else `fallback`.
pub fn run_timeout(a: Option<&Agent>, r: &Run, fallback: f64) -> f64 {
    a.and_then(configured_timeout).or_else(|| r.deadline_at.as_ref().and_then(|d| d.as_f64()).map(|d| d - r.started()).filter(|t| *t > 0.0)).unwrap_or(fallback)
}

/// An agent's timeout: [`configured_timeout`], else what its runs'
/// deadlines say, else [`DEFAULT_TIMEOUT`].
pub fn agent_timeout(a: Option<&Agent>, runs: &[&HistoryRun]) -> f64 {
    if let Some(t) = a.and_then(configured_timeout) {
        return t;
    }
    runs.iter().rev().find_map(|h| Some(h.deadline_at.as_ref()?.as_f64()? - h.started()).filter(|t| *t > 0.0)).unwrap_or(DEFAULT_TIMEOUT)
}

/// The bars of the runs in the `span` seconds before `now`.
pub fn strip(runs: &[&HistoryRun], now: f64, span: f64, timeout: f64) -> Vec<Bar> {
    let from = now - span;
    runs.iter()
        .filter_map(|h| {
            let start = h.started();
            if start > now || start <= 0.0 {
                return None;
            }
            let end = if h.is_running() { now } else { h.ended().unwrap_or(start) };
            if end < from {
                return None;
            }
            let x0 = ((start.max(from) - from) / span) as f32;
            let x1 = (((end.min(now)) - from) / span) as f32;
            Some(Bar { x0, x1: x1.max(x0), h: ((end - start) / timeout).clamp(0.0, 1.0) as f32, class: class_of(h) })
        })
        .collect()
}

/// Days since the epoch → weekday letter (1970-01-01 was a Thursday).
fn day_letter(days: i64) -> char {
    ['S', 'M', 'T', 'W', 'T', 'F', 'S'][(days + 4).rem_euclid(7) as usize]
}

/// The 7 × 24 grid of `runs` (by start), in local time `tz_offset`
/// seconds east of UTC; and the index of the cell holding `now`.
pub fn heat(runs: &[&HistoryRun], now: f64, tz_offset: i64) -> (Vec<Option<Cell>>, usize, [char; 7]) {
    let tz = tz_offset as f64;
    let today = ((now + tz) / DAY).floor();
    let first_day = today - 6.0;
    let grid_start = first_day * DAY - tz;
    let mut cells: Vec<Option<Cell>> = vec![None; 7 * 24];
    for h in runs {
        let start = h.started();
        if start < grid_start || start > now {
            continue;
        }
        let i = ((start - grid_start) / HOUR).floor() as usize;
        if i >= cells.len() {
            continue;
        }
        let c = class_of(h);
        let cell = cells[i].get_or_insert(Cell { worst: c, n: 0 });
        cell.n += 1;
        cell.worst = cell.worst.max(c);
    }
    let now_i = (((now - grid_start) / HOUR).floor() as usize).min(7 * 24 - 1);
    let mut days = [' '; 7];
    for (d, slot) in days.iter_mut().enumerate() {
        *slot = day_letter(first_day as i64 + d as i64);
    }
    (cells, now_i, days)
}

/// Shared name prefixes: `pr-review-backend` and `pr-review-tests` →
/// `pr-review`; a name that shares its prefix with no other gets none.
pub fn prefixes<'a>(names: impl Iterator<Item = &'a str> + Clone) -> BTreeMap<String, Option<String>> {
    let prefix = |n: &str| n.rsplit_once('-').map(|(p, _)| p.to_string());
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for n in names.clone() {
        if let Some(p) = prefix(n) {
            *count.entry(p).or_default() += 1;
        }
    }
    names.map(|n| (n.to_string(), prefix(n).filter(|p| count.get(p).copied().unwrap_or(0) >= 2))).collect()
}

/// Everything the fleet visuals of one source draw. `seen(run_path)`:
/// the user has looked at that run (it no longer needs them).
pub fn compute(m: &Model, now: f64, tz_offset: i64, seen: impl Fn(&str) -> bool) -> FleetViz {
    let needing: BTreeMap<&str, &Run> = m.needing_attention().into_iter().filter(|r| !seen(&r.id)).map(|r| (r.agent.as_str(), r)).collect();
    let mut agents: Vec<&Agent> = m.agents.values().collect();
    agents.sort_by(|a, b| (a.host.as_deref(), &a.name).cmp(&(b.host.as_deref(), &b.name)));
    let mut out = FleetViz { at: now, ..FleetViz::default() };
    // One pass over the history, by agent (not agents × rows).
    let mut by_agent: BTreeMap<&str, Vec<&HistoryRun>> = BTreeMap::new();
    for h in m.history.values() {
        by_agent.entry(h.agent.as_str()).or_default().push(h);
    }
    for v in by_agent.values_mut() {
        v.sort_by(|a, b| a.started().total_cmp(&b.started()).then_with(|| a.run_id.cmp(&b.run_id)));
    }
    let mut live_by: BTreeMap<&str, Vec<&Run>> = BTreeMap::new();
    for r in m.runs.values().filter(|r| r.is_running()) {
        live_by.entry(r.agent.as_str()).or_default().push(r);
    }
    for a in agents {
        let hist = by_agent.remove(a.name.as_str()).unwrap_or_default();
        let timeout = agent_timeout(Some(a), &hist);
        let mut live_runs: Vec<&Run> = live_by.remove(a.name.as_str()).unwrap_or_default();
        live_runs.sort_by(|x, y| y.started().total_cmp(&x.started()));
        let live = live_runs.first().map(|r| {
            let trace = m.trace_of(&r.id);
            let l = r.live.as_ref();
            LiveView {
                run: r.id.clone(),
                tool: l.and_then(|l| l.tool.clone()).or_else(|| trace.and_then(|t| t.tool.clone())),
                turn: l.and_then(|l| l.turn).unwrap_or(0).max(trace.map_or(0, |t| t.turns)),
                started: r.started(),
                elapsed: (now - r.started()).max(0.0),
                timeout: run_timeout(Some(a), r, timeout),
                cost: l.and_then(|l| l.cost_usd).or(trace.and_then(|t| t.cost_usd)).or(r.cost_usd),
                subject: r.subjects.first().map(subject_label).unwrap_or_else(|| trigger_label(a)),
                more: live_runs.len() - 1,
            }
        });
        let finished: Vec<&&HistoryRun> = hist.iter().filter(|h| !h.is_running()).collect();
        let last = finished.last().map(|h| LastView {
            run: h.path(),
            class: class_of(h),
            ago: (now - h.ended().unwrap_or(h.started())).max(0.0),
            duration: h.ended().map(|e| e - h.started()),
        });
        let ended_within = |h: &HistoryRun, span: f64| h.ended().unwrap_or(h.started()) > now - span;
        let in7: Vec<&&&HistoryRun> = finished.iter().filter(|h| ended_within(h, 7.0 * DAY)).collect();
        let in24: Vec<&&&HistoryRun> = finished.iter().filter(|h| ended_within(h, DAY)).collect();
        let cost24: f64 = hist.iter().filter(|h| h.started() > now - DAY).map(|h| h.cost_usd.unwrap_or(0.0)).sum::<f64>();
        let needs = needing.get(a.name.as_str()).map(|r| r.id.clone());
        let state = if live.is_some() {
            State::Live
        } else if needs.is_some() {
            State::NeedsYou
        } else {
            last.as_ref().map_or(State::Idle, |l| State::Last(l.class))
        };
        let (heat, heat_now, heat_days) = heat(&hist, now, tz_offset);
        let next = a.extra.get("next_run_at").and_then(Value::as_f64).map(|t| format!("next {}", short((t - now).max(0.0)))).unwrap_or_else(|| {
            match a.trigger.as_ref().map(|t| t.kind.as_str()) {
                Some("webhook") => "on webhook".into(),
                Some("timer") => a.trigger.as_ref().and_then(|t| t.on_calendar.clone()).map(|c| humanize_calendar(&c)).unwrap_or_else(|| "timer".into()),
                Some(k) => k.to_string(),
                None => String::new(),
            }
        });
        out.agents.push(AgentViz {
            path: a.id.clone(),
            name: a.name.clone(),
            host: a.host.clone().unwrap_or_default(),
            model: a.model.clone().unwrap_or_default(),
            trigger: trigger_label(a),
            state,
            live,
            last,
            timeout,
            strip24: strip(&hist, now, DAY, timeout),
            strip12: strip(&hist, now, 12.0 * HOUR, timeout),
            heat,
            heat_now,
            heat_days,
            runs7d: in7.len(),
            ok7d: in7.iter().filter(|h| class_of(h) == Class::Ok).count(),
            runs24: in24.len(),
            ok24: in24.iter().filter(|h| class_of(h) == Class::Ok).count(),
            fails24: in24.iter().filter(|h| class_of(h).bad()).count(),
            cost24,
            needs,
            next,
        });
    }
    let live_total = m.runs.values().filter(|r| r.is_running()).count();
    let runs24: usize = out.agents.iter().map(|a| a.runs24).sum();
    let ok24: usize = out.agents.iter().map(|a| a.ok24).sum();
    out.kpis = Kpis {
        live: live_total,
        runs24,
        success24: (runs24 > 0).then(|| ok24 as f32 / runs24 as f32),
        needs: out.agents.iter().filter(|a| a.needs.is_some()).count(),
        spend24: out.agents.iter().map(|a| a.cost24).sum(),
    };
    // Clusters: by host, then shared prefix; prefixless agents last, together.
    let pre = prefixes(out.agents.iter().map(|a| a.name.as_str()));
    let mut by: BTreeMap<(String, u8, String), Vec<usize>> = BTreeMap::new();
    for (i, a) in out.agents.iter().enumerate() {
        let key = match pre.get(&a.name).cloned().flatten() {
            Some(p) => (a.host.clone(), 0, format!("{p}-*")),
            None => (a.host.clone(), 1, String::new()),
        };
        by.entry(key).or_default().push(i);
    }
    for ((host, _, label), idx) in by {
        let label =
            if label.is_empty() { if pre.values().any(Option::is_some) { "other".to_string() } else { host.split('.').next().unwrap_or(&host).to_string() } } else { label };
        let live = idx.iter().map(|&i| out.agents[i].live.as_ref().map_or(0, |l| 1 + l.more)).sum();
        let needs = idx.iter().filter(|&&i| out.agents[i].needs.is_some()).count();
        out.clusters.push(Cluster { host, label, agents: idx, live, needs });
    }
    // Per host: the biggest clusters first, the prefixless last.
    out.clusters.sort_by(|a, b| {
        (&a.host, a.label == "other", std::cmp::Reverse(a.agents.len()), &a.label).cmp(&(&b.host, b.label == "other", std::cmp::Reverse(b.agents.len()), &b.label))
    });
    out
}

/// `6m 16s`, `1h 02m`, `3d 4h` (the mockups' durations).
pub fn fmt_dur(secs: f64) -> String {
    let s = secs.max(0.0).floor() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m {:02}s", s / 60, s % 60),
        3600..172_800 => format!("{}h {:02}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

/// `45s`, `12m`, `5h`, `3d`.
pub fn short(secs: f64) -> String {
    let s = secs.max(0.0).floor() as u64;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..172_800 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// `12.6k`.
pub fn kilo(n: u64) -> String {
    if n < 1000 { n.to_string() } else { format!("{:.1}k", n as f64 / 1000.0) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AttentionInfo, Live, Trigger};
    use serde_json::json;

    const NOW: f64 = 1_766_620_800.0; // 2025-12-25 00:00:00Z, a Thursday

    fn hist(agent: &str, id: &str, outcome: &str, start: f64, secs: f64, reason: Option<&str>) -> HistoryRun {
        HistoryRun {
            run_id: id.into(),
            agent: agent.into(),
            outcome: outcome.into(),
            started_at: serde_json::Number::from_f64(start),
            ended_at: (outcome != "running").then(|| serde_json::Number::from_f64(start + secs)).flatten(),
            failure_reason: reason.map(String::from),
            cost_usd: Some(0.5),
            ..HistoryRun::default()
        }
    }

    fn agent(name: &str) -> Agent {
        Agent {
            id: format!("agent/{name}"),
            name: name.into(),
            host: Some("h".into()),
            trigger: Some(Trigger { kind: "webhook".into(), ..Trigger::default() }),
            ..Agent::default()
        }
    }

    #[test]
    fn classes_rank_and_timeouts_are_their_own() {
        assert_eq!(class("failed", Some("timeout: deadline passed after 600s")), Class::Timeout);
        assert_eq!(class("failed", Some("error_max_turns")), Class::Fail);
        assert_eq!(class("succeeded", None), Class::Ok);
        assert_eq!(class("running", None), Class::Running);
        assert_eq!(class("skipped", None), Class::Other);
        assert!(Class::Running > Class::Fail && Class::Fail > Class::Timeout && Class::Timeout > Class::Interrupted && Class::Interrupted > Class::Ok);
    }

    #[test]
    fn strips_place_runs_in_the_span_and_scale_by_timeout() {
        let a = hist("a", "1", "succeeded", NOW - 6.0 * HOUR, 900.0, None);
        let old = hist("a", "2", "failed", NOW - 30.0 * HOUR, 60.0, None);
        let live = hist("a", "3", "running", NOW - 600.0, 0.0, None);
        let bars = strip(&[&a, &old, &live], NOW, DAY, 1800.0);
        assert_eq!(bars.len(), 2);
        assert!((bars[0].x0 - 0.75).abs() < 1e-4);
        assert!((bars[0].h - 0.5).abs() < 1e-4);
        assert_eq!(bars[1].class, Class::Running);
        assert!((bars[1].x1 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn heat_grid_worst_outcome_per_local_hour_and_future_cells() {
        // 2 h east of UTC: NOW is 02:00 local on Thursday.
        let tz = 2 * 3600;
        let ok = hist("a", "1", "succeeded", NOW - 1800.0, 60.0, None); // 01:30 local today
        let bad = hist("a", "2", "failed", NOW - 1700.0, 60.0, None);
        let week_ago = hist("a", "3", "succeeded", NOW - 5.5 * DAY, 60.0, None);
        let too_old = hist("a", "4", "failed", NOW - 6.5 * DAY, 60.0, None);
        let (cells, now_i, days) = heat(&[&ok, &bad, &week_ago, &too_old], NOW, tz);
        assert_eq!(now_i, 6 * 24 + 2);
        let c = cells[6 * 24 + 1].unwrap();
        assert_eq!((c.worst, c.n), (Class::Fail, 2));
        assert_eq!(days[6], 'T');
        assert_eq!(days[0], 'F');
        // 5.5 days before 02:00 Thu local is 14:00 Fri local: row 0; 6.5 days is before the grid.
        assert_eq!(cells[14].map(|c| c.worst), Some(Class::Ok));
        assert_eq!(cells.iter().flatten().map(|c| c.n).sum::<u32>(), 3);
    }

    #[test]
    fn prefixes_cluster_only_shared_ones() {
        let names = ["pr-review-backend", "pr-review-tests", "o11y-triage", "morning-report"];
        let p = prefixes(names.iter().copied());
        assert_eq!(p["pr-review-backend"].as_deref(), Some("pr-review"));
        assert_eq!(p["o11y-triage"], None);
    }

    #[test]
    fn compute_states_kpis_and_needs_you() {
        let mut m = Model::default();
        for n in ["pr-review-a", "pr-review-b", "solo"] {
            m.upsert_agent(agent(n));
        }
        m.merge_history(&json!({"since": 0, "until": NOW, "runs": [
            {"run_id": "h1", "agent": "pr-review-a", "outcome": "succeeded", "started_at": NOW - 3600.0, "ended_at": NOW - 3000.0, "cost_usd": 1.0},
            {"run_id": "h2", "agent": "pr-review-b", "outcome": "failed", "started_at": NOW - 7200.0, "ended_at": NOW - 7000.0, "failure_reason": "timeout", "cost_usd": 2.0},
            {"run_id": "h3", "agent": "solo", "outcome": "succeeded", "started_at": NOW - 9.0 * DAY, "ended_at": NOW - 9.0 * DAY + 10.0}
        ]}));
        m.upsert_run(Run {
            id: "run/f1".into(),
            run_id: "f1".into(),
            agent: "solo".into(),
            outcome: "failed".into(),
            started_at: Some((NOW as u64 - 500).into()),
            ended_at: Some((NOW as u64 - 400).into()),
            attention: Some(AttentionInfo::default()),
            ..Run::default()
        });
        m.upsert_run(Run {
            id: "run/l1".into(),
            run_id: "l1".into(),
            agent: "pr-review-a".into(),
            outcome: "running".into(),
            started_at: Some((NOW as u64 - 120).into()),
            deadline_at: Some((NOW as u64 + 480).into()),
            live: Some(Live { turn: Some(2), tool: Some("Grep".into()), ..Live::default() }),
            ..Run::default()
        });
        let v = compute(&m, NOW, 0, |_| false);
        let a = v.agent("agent/pr-review-a").unwrap();
        assert_eq!(a.state, State::Live);
        let l = a.live.as_ref().unwrap();
        assert_eq!((l.turn, l.tool.as_deref(), l.timeout), (2, Some("Grep"), 600.0));
        assert_eq!(v.agent("agent/pr-review-b").unwrap().state, State::Last(Class::Timeout));
        assert_eq!(v.agent("agent/solo").unwrap().state, State::NeedsYou);
        assert_eq!(v.kpis.live, 1);
        assert_eq!(v.kpis.runs24, 3);
        assert_eq!(v.kpis.needs, 1);
        assert!((v.kpis.spend24 - 3.0).abs() < 1e-9);
        assert_eq!(v.clusters.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["pr-review-*", "other"]);
        // Seen: no longer needs you.
        let v = compute(&m, NOW, 0, |p| p == "run/f1");
        assert_eq!(v.agent("agent/solo").unwrap().state, State::Last(Class::Fail));
        assert_eq!(v.kpis.needs, 0);
    }

    #[test]
    fn calendars_in_words() {
        assert_eq!(humanize_calendar("*-*-* 00/2:10:00 UTC"), "every 2h :10");
        assert_eq!(humanize_calendar("Mon..Fri *-*-* 08:00:00 America/Los_Angeles"), "Mon–Fri 08:00 PT");
        assert_eq!(humanize_calendar("Mon..Fri 07:30"), "Mon–Fri 07:30");
        assert_eq!(humanize_calendar("*-*-* 07:00:00"), "daily 07:00");
        assert_eq!(humanize_calendar("*-*-* *:15:00"), "hourly :15");
        assert_eq!(humanize_calendar("every 2h :10"), "every 2h :10");
        assert_eq!(humanize_calendar("*-*-01 04:00:00"), "*-*-01 04:00:00");
        assert_eq!(humanize_calendar("Sat 03:00 Asia/Tokyo"), "Sat 03:00 Asia/Tokyo");
        assert_eq!(humanize_calendar("weekly"), "weekly");
    }

    #[test]
    fn the_declared_timeout_wins_over_the_deadline() {
        let mut a = agent("x");
        let r = Run { started_at: Some(1000.into()), deadline_at: Some(2800.into()), ..Run::default() };
        assert_eq!(run_timeout(Some(&a), &r, 60.0), 1800.0);
        a.extra.insert("timeout_sec".into(), json!(1500));
        assert_eq!(run_timeout(Some(&a), &r, 60.0), 1500.0);
        assert_eq!(run_timeout(None, &Run::default(), 60.0), 60.0);
    }

    #[test]
    fn durations() {
        assert_eq!((fmt_dur(376.0), fmt_dur(3720.0), short(2700.0), kilo(12_600)), ("6m 16s".into(), "1h 02m".into(), "45m".into(), "12.6k".into()));
    }
}

//! Recorded source sessions: what a source sent a client, kept as a small
//! text file, scrubbed, and replayed to a client over the command transport
//! (`bg-fake-source --replay FILE`). Test machinery, behind the `fake`
//! feature; `docs/testing.md` ("Source recordings") has the how-to.
//!
//! The file, one item per line:
//!
//! ```text
//! # bg-source-recording 1
//! # topic: queue
//! # from: the real agent-desk
//! # made-by: bg-fake-source --record --for 60
//! # recorded: 2027-01-01
//! # scrubbed: 2027-01-01, scrub rules 4
//! # text: replaced (only the keep-list's fields are as sent)
//! # time-base: 1800000000
//! # tried-against-real: not yet
//! > ["1","1","queue","phx_join",{}]
//! < ["1","1","queue","phx_reply",{"response":{…},"status":"ok"}]
//! < [null,null,"queue","item",{"item":{"id":"item/text-4","state":"open","title":"text-5",…}}]
//! ```
//!
//! `>` is a frame the client sent, `<` one the source sent, each the
//! Phoenix v2 frame exactly as the command transport carries it (one JSON
//! array per line, object keys sorted). Lines starting with `#` are the
//! header (`key: value`); blank lines are ignored. Times are moved so the
//! session starts at `time-base`; the replayer moves them to its own clock.
//!
//! The recorder ([`record`]) joins the topic (and for `fleet` asks for
//! `history`, as the client does) and sends nothing else: never an `action`
//! or a `read`. The scrubber ([`scrub`]) runs before anything is written.
//! It is default-deny: every string value becomes a placeholder unless the
//! keep-list ([`KEEP`]) names its place and the value is one of its fixed
//! set, and every key the protocol does not have is replaced too
//! ([`TextMode::Replaced`]); only a recording of the fake may keep its text
//! ([`TextMode::Kept`]). What is written as it is must pass the checks, run
//! on every decoded form of it, and the endpoint's own token in what would
//! be written stops the recording (see [`scrub`] for the exact rules).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use serde_json::{Number, Value, json};

use crate::frame::Frame;
use crate::wire::{Endpoint, Tls};

/// The first line of every recording.
pub const MAGIC: &str = "# bg-source-recording 1";
/// The version of the rules in [`scrub`], written in the `scrubbed` header.
pub const SCRUB_RULES: u32 = 4;
/// A recording's times are moved so its session starts here (unix seconds,
/// 2027-01-15): a fixed value, so a committed file does not change per run.
pub const TIME_BASE: u64 = 1_800_000_000;

/// Which way a frame went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// `>`: the client sent it.
    Sent,
    /// `<`: the source sent it.
    Got,
}

/// One recorded frame: the 5-element array, as JSON.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub dir: Dir,
    pub frame: Value,
}

impl Line {
    fn field(&self, i: usize) -> Option<&str> {
        self.frame.as_array().and_then(|a| a.get(i)).and_then(Value::as_str)
    }

    /// The frame's topic.
    pub fn topic(&self) -> &str {
        self.field(2).unwrap_or("")
    }

    /// The frame's event.
    pub fn event(&self) -> &str {
        self.field(3).unwrap_or("")
    }
}

/// A session: the header (in order) and the frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    pub header: Vec<(String, String)>,
    pub lines: Vec<Line>,
}

impl Recording {
    /// A header value.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.header.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// Set a header value (replacing one that is there, else added last).
    pub fn set(&mut self, key: &str, value: &str) {
        match self.header.iter_mut().find(|(k, _)| k == key) {
            Some(kv) => kv.1 = value.to_string(),
            None => self.header.push((key.to_string(), value.to_string())),
        }
    }

    /// The topic the session joined.
    pub fn topic(&self) -> &str {
        self.get("topic").unwrap_or("fleet")
    }

    /// Read a recording. Every frame must be a Phoenix v2 frame.
    pub fn parse(text: &str) -> Result<Recording, String> {
        let mut lines = text.lines().enumerate();
        match lines.next() {
            Some((_, l)) if l.trim_end() == MAGIC => {}
            _ => return Err(format!("line 1: not a recording (want {MAGIC:?})")),
        }
        let mut r = Recording::default();
        for (i, l) in lines {
            let n = i + 1;
            if l.trim().is_empty() {
                continue;
            }
            if let Some(h) = l.strip_prefix('#') {
                let (k, v) = h.trim().split_once(':').ok_or_else(|| format!("line {n}: a header line is `# key: value`"))?;
                r.header.push((k.trim().to_string(), v.trim().to_string()));
                continue;
            }
            let (dir, rest) = match (l.strip_prefix("> "), l.strip_prefix("< ")) {
                (Some(rest), _) => (Dir::Sent, rest),
                (_, Some(rest)) => (Dir::Got, rest),
                _ => return Err(format!("line {n}: a frame line starts with `> ` (sent) or `< ` (got)")),
            };
            Frame::decode(rest).map_err(|e| format!("line {n}: {e}"))?;
            let frame: Value = serde_json::from_str(rest).map_err(|e| format!("line {n}: {e}"))?;
            r.lines.push(Line { dir, frame });
        }
        Ok(r)
    }

    /// The file's text: the magic line, the header, one frame per line with
    /// object keys sorted (the same bytes whichever serde_json features a
    /// build has).
    pub fn to_text(&self) -> String {
        let mut s = format!("{MAGIC}\n");
        for (k, v) in &self.header {
            s.push_str(&format!("# {k}: {}\n", v.replace('\n', " ")));
        }
        for l in &self.lines {
            s.push_str(if l.dir == Dir::Sent { "> " } else { "< " });
            canonical(&l.frame, &mut s);
            s.push('\n');
        }
        s
    }
}

/// JSON with every object's keys sorted.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            out.push('{');
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonical(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Scrubbing

/// How a recording writes the text the source sent (the `text` header).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextMode {
    /// The default, and the only mode for a source that is not the fake:
    /// every string value becomes a placeholder (`text-N`, `person-N`,
    /// `host-N`; the same text, the same placeholder) unless [`KEEP`] keeps
    /// it (its place, one of its values), and every key the protocol does
    /// not have becomes `key-N`.
    Replaced,
    /// Text kept as it came, after the checks: only for a recording of the
    /// fake itself (`bg-fake-source --record … --keep-text`), so the
    /// committed recordings stay readable. [`record`] and [`finish`] refuse
    /// it for any other source ([`is_the_fake`]).
    Kept,
}

impl TextMode {
    /// The `text` header's value.
    pub fn header(self) -> &'static str {
        match self {
            TextMode::Replaced => "replaced (only the keep-list's fields are as sent)",
            TextMode::Kept => "kept (a recording of the fake, --keep-text)",
        }
    }

    /// The mode a recording's `text` header names: `kept…` is
    /// [`TextMode::Kept`], anything else (or no header) [`TextMode::Replaced`].
    pub fn of(rec: &Recording) -> TextMode {
        if rec.get("text").is_some_and(|t| t.starts_with("kept")) { TextMode::Kept } else { TextMode::Replaced }
    }
}

/// Which protocol a recording speaks, from the topic it joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// `fleet`: the agent console's Fleet Channel.
    Fleet,
    /// `queue`: agent-desk.
    Desk,
    /// `deploys`: deploy-control.
    Deploys,
    /// Any other topic: only the fields common to all are known.
    Other,
}

impl SourceKind {
    pub fn of_topic(topic: &str) -> SourceKind {
        match topic {
            "fleet" => SourceKind::Fleet,
            "queue" => SourceKind::Desk,
            "deploys" => SourceKind::Deploys,
            _ => SourceKind::Other,
        }
    }

    /// A field name of this protocol: written as it is in
    /// [`TextMode::Replaced`] (its value still follows the keep-list).
    pub fn knows_key(self, k: &str) -> bool {
        let own: &[&str] = match self {
            SourceKind::Fleet => FLEET_KEYS,
            SourceKind::Desk => DESK_KEYS,
            SourceKind::Deploys => DEPLOYS_KEYS,
            SourceKind::Other => &[],
        };
        COMMON_KEYS.contains(&k) || own.contains(&k)
    }

    /// An event of this protocol: written as it is in [`TextMode::Replaced`].
    pub fn knows_event(self, e: &str) -> bool {
        let own: &[&str] = match self {
            SourceKind::Fleet => &["agent", "run", "run_removed", "event", "history"],
            SourceKind::Desk => &["item"],
            SourceKind::Deploys => &["target", "deployment", "promotion", "request"],
            SourceKind::Other => &[],
        };
        COMMON_EVENTS.contains(&e) || own.contains(&e)
    }
}

/// Phoenix's own events, and the fence every source may send.
const COMMON_EVENTS: &[&str] = &["phx_join", "phx_reply", "phx_error", "phx_close", "phx_leave", "heartbeat", "fence"];

/// One entry of the keep-list: a field [`TextMode::Replaced`] writes as it
/// is, in the protocols of `kinds`, only at its exact place in the
/// protocol's messages, and only when the value is one of `values`. Any
/// other value there, and the same key anywhere else, becomes a placeholder.
pub struct Keep {
    pub kinds: &'static [SourceKind],
    /// The record the field is in: (the join reply's list, the push's
    /// event), e.g. `("items", "item")`, so the field is kept at
    /// `phx_reply` `response.items[].<field>` and at `item` `item.<field>`.
    /// `None`: in the reply itself (`phx_reply` `<field>`).
    pub record: Option<(&'static str, &'static str)>,
    /// The field's path in the record, by key; `[]` is an array's elements.
    pub field: &'static str,
    /// The values the client knows: every other value is replaced.
    pub values: &'static [&'static str],
    /// Where in the client those values come from (what it matches on).
    pub from: &'static str,
}

impl Keep {
    /// Whether this entry names the field at `path` (from the payload, by
    /// key, `[]` for an array's elements) in a frame of `event`.
    pub fn is_at(&self, event: &str, path: &str) -> bool {
        match self.record {
            None => event == "phx_reply" && path == self.field,
            Some((list, push)) => {
                let under = |prefix: &str| path.strip_prefix(prefix).and_then(|p| p.strip_prefix('.')) == Some(self.field);
                (event == "phx_reply" && under(&format!("response.{list}[]"))) || (event == push && under(push))
            }
        }
    }
}

const ANY_KIND: &[SourceKind] = &[SourceKind::Fleet, SourceKind::Desk, SourceKind::Deploys, SourceKind::Other];
const FLEET: &[SourceKind] = &[SourceKind::Fleet];
const DESK: &[SourceKind] = &[SourceKind::Desk];
const DEPLOYS: &[SourceKind] = &[SourceKind::Deploys];

const RUN_OUTCOMES: &[&str] = &["running", "succeeded", "success", "ok", "failed", "error", "timeout", "timed_out", "interrupted", "cancelled", "canceled"];
const RUN_OUTCOMES_FROM: &str = "`viz::class` (`viz.rs`), `Run::is_running` (`model.rs`)";
const DEPLOY_REASONS: &[&str] = &["awaiting_approval", "needs_operator", "failed", "refused"];
const DEPLOY_REASONS_FROM: &str = "the app's `deploy_attention` and `deploy_pressing` (`src/canvas/deploys.rs`)";
const DEPLOYMENT_STATES: &[&str] = &["queued", "running", "cancelling", "reconciling", "needs_operator", "succeeded", "failed", "cancelled", "restored", "needs_revalidation"];
const DEPLOYMENT_STATES_FROM: &str = "`Deployment::state` and `DEPLOYMENT_FINAL` (`deploys.rs`), the app's `deployment_tone`";
const DEPLOYMENT_KINDS: &[&str] = &["staging", "promote", "hotfix", "redeploy", "restore"];
const DEPLOYMENT_KINDS_FROM: &str = "`Deployment::deployment_kind` (`deploys.rs`)";

/// The keep-list, the one place that says which string values a recording
/// of a real source holds as sent: each at its exact place in the
/// protocol's messages, each a fixed set of the words the client's models
/// (and the app) match on, so a replay behaves as the session did. Short on
/// purpose; every other value is replaced. A kept value also passes every
/// check ([`scrub`]).
pub const KEEP: &[Keep] = &[
    Keep { kinds: ANY_KIND, record: None, field: "status", values: &["ok", "error"], from: "`ok` takes the reply, else it is an error (`client.rs`, the session loop)" },
    // The Fleet Channel.
    Keep { kinds: FLEET, record: Some(("runs", "run")), field: "outcome", values: RUN_OUTCOMES, from: RUN_OUTCOMES_FROM },
    Keep { kinds: FLEET, record: Some(("agents", "agent")), field: "last_run.outcome", values: RUN_OUTCOMES, from: RUN_OUTCOMES_FROM },
    Keep {
        kinds: FLEET,
        record: Some(("runs", "run")),
        field: "trigger_kind",
        values: &["operator", "timer", "webhook"],
        from: "`Run::trigger_kind` (`model.rs`); the app's `operator` (`src/canvas/fleetviz.rs`)",
    },
    Keep { kinds: FLEET, record: Some(("runs", "run")), field: "attention.reason", values: &["failed", "interrupted"], from: "`AttentionInfo` (`model.rs`)" },
    Keep { kinds: FLEET, record: Some(("runs", "run")), field: "subjects[].kind", values: &["pr", "pull_request"], from: "`viz::subject_label` (`viz.rs`)" },
    Keep {
        kinds: FLEET,
        record: Some(("agents", "agent")),
        field: "actions[]",
        values: &["run_now", "enqueue_job", "step_in"],
        from: "`ActionReply::job_id` (`model.rs`); the app's `ask.rs`, `fleet.rs`, `fleetviz.rs`; `bgr`'s `main.rs`",
    },
    Keep {
        kinds: FLEET,
        record: Some(("agents", "agent")),
        field: "trigger.kind",
        values: &["timer", "webhook", "manual"],
        from: "`viz::trigger_label` and `viz::compute` (`viz.rs`)",
    },
    Keep {
        kinds: FLEET,
        record: Some(("events", "event")),
        field: "kind",
        values: &["init", "turn", "tool", "tool_done", "result", "error"],
        from: "`Event` and `Trace::fold` (`model.rs`)",
    },
    // agent-desk.
    Keep {
        kinds: DESK,
        record: Some(("items", "item")),
        field: "state",
        values: &["open", "sent_back", "answered", "expired", "withdrawn", "closed"],
        from: "`Item::state`, `is_active`, `needs_answer` (`model.rs`)",
    },
    Keep {
        kinds: DESK,
        record: Some(("items", "item")),
        field: "kind",
        values: &["decision", "fyi", "reminder"],
        from: "`Item::kind`, `is_decision` (`model.rs`); the app's `desk.rs`",
    },
    Keep { kinds: DESK, record: Some(("items", "item")), field: "urgency", values: &["low", "normal", "urgent"], from: "`Item::urgency`, `urgency_rank` (`model.rs`)" },
    Keep {
        kinds: DESK,
        record: Some(("items", "item")),
        field: "actions[]",
        values: &["answer", "reply", "enqueue_job", "withdraw"],
        from: "`Item::actions`, `needs_answer` (`model.rs`)",
    },
    Keep {
        kinds: DESK,
        record: Some(("items", "item")),
        field: "attention.reason",
        values: &["urgent", "blocks_orchestrator", "deadline"],
        from: "`Item::attention` (`model.rs`), as `fakedesk::attention_for` sets it",
    },
    Keep { kinds: DESK, record: Some(("items", "item")), field: "messages[].kind", values: &["question", "reply"], from: "`ItemMessage` (`model.rs`); the app's `desk.rs`" },
    // deploy-control.
    Keep {
        kinds: DEPLOYS,
        record: Some(("targets", "target")),
        field: "environment",
        values: &["production", "staging"],
        from: "`Target::environment`, `is_production` (`deploys.rs`)",
    },
    Keep {
        kinds: DEPLOYS,
        record: Some(("targets", "target")),
        field: "actions[]",
        values: &["request_staging", "release_start", "promotion_prepare"],
        from: "the app's target card (`src/canvas/deploys.rs`)",
    },
    Keep {
        kinds: DEPLOYS,
        record: Some(("targets", "target")),
        field: "observed.state",
        values: &["coherent", "mixed", "unknown"],
        from: "`Observed::state` (`deploys.rs`); the app's `target_tone`",
    },
    Keep { kinds: DEPLOYS, record: Some(("targets", "target")), field: "last_deployment.state", values: DEPLOYMENT_STATES, from: DEPLOYMENT_STATES_FROM },
    Keep { kinds: DEPLOYS, record: Some(("targets", "target")), field: "last_deployment.kind", values: DEPLOYMENT_KINDS, from: DEPLOYMENT_KINDS_FROM },
    Keep { kinds: DEPLOYS, record: Some(("targets", "target")), field: "attention.reason", values: DEPLOY_REASONS, from: DEPLOY_REASONS_FROM },
    Keep { kinds: DEPLOYS, record: Some(("deployments", "deployment")), field: "state", values: DEPLOYMENT_STATES, from: DEPLOYMENT_STATES_FROM },
    Keep { kinds: DEPLOYS, record: Some(("deployments", "deployment")), field: "deployment_kind", values: DEPLOYMENT_KINDS, from: DEPLOYMENT_KINDS_FROM },
    Keep {
        kinds: DEPLOYS,
        record: Some(("deployments", "deployment")),
        field: "steps[].state",
        values: &["dispatched", "running", "succeeded", "failed", "skipped", "uncertain", "needs_operator"],
        from: "`Deployment::current_step` (`deploys.rs`); the app's `step_color`",
    },
    Keep {
        kinds: DEPLOYS,
        record: Some(("deployments", "deployment")),
        field: "steps[].category",
        values: &["execution", "bookkeeping"],
        from: "`Step::category`, `Deployment::progress` (`deploys.rs`)",
    },
    Keep { kinds: DEPLOYS, record: Some(("deployments", "deployment")), field: "actions[]", values: &["cancel"], from: "the app's deployment card (`src/canvas/deploys.rs`)" },
    Keep { kinds: DEPLOYS, record: Some(("deployments", "deployment")), field: "attention.reason", values: DEPLOY_REASONS, from: DEPLOY_REASONS_FROM },
    Keep {
        kinds: DEPLOYS,
        record: Some(("promotions", "promotion")),
        field: "state",
        values: &["open", "approved", "consumed", "stale", "declined", "expired"],
        from: "`Promotion::state`, `is_active` (`deploys.rs`), `promotion_status` (`text.rs`)",
    },
    Keep {
        kinds: DEPLOYS,
        record: Some(("promotions", "promotion")),
        field: "promotion_action",
        values: &["promote", "hotfix"],
        from: "`Promotion::promotion_action` (`deploys.rs`)",
    },
    Keep { kinds: DEPLOYS, record: Some(("promotions", "promotion")), field: "actions[]", values: &["ship"], from: "the app's target card (`src/canvas/deploys.rs`)" },
    Keep { kinds: DEPLOYS, record: Some(("promotions", "promotion")), field: "attention.reason", values: DEPLOY_REASONS, from: DEPLOY_REASONS_FROM },
    Keep {
        kinds: DEPLOYS,
        record: Some(("requests", "request")),
        field: "state",
        values: &["requested", "admitted", "prepared", "refused"],
        from: "`Request::state`, `is_decided` (`deploys.rs`); the app's `prepared`",
    },
    Keep {
        kinds: DEPLOYS,
        record: Some(("requests", "request")),
        field: "request_kind",
        values: &["staging", "candidate", "promotion"],
        from: "`Request::request_kind` (`deploys.rs`)",
    },
    Keep { kinds: DEPLOYS, record: Some(("requests", "request")), field: "attention.reason", values: DEPLOY_REASONS, from: DEPLOY_REASONS_FROM },
];

/// The kinds of record an id names (`agent/x`, `run/y`, `request/candidate/z`):
/// [`TextMode::Replaced`] keeps this first part and replaces the rest.
pub const RECORD_KINDS: &[&str] = &["agent", "run", "item", "target", "deployment", "promotion", "request"];

/// Field names every protocol has (replies, attention, titles).
pub const COMMON_KEYS: &[&str] = &[
    "response",
    "status",
    "reason",
    "source",
    "name",
    "protocol",
    "id",
    "title",
    "state",
    "kind",
    "actions",
    "attention",
    "text",
    "at",
    "since",
    "until",
    "truncated",
    "fenced",
    "result",
    "message",
];
/// The Fleet Channel's fields (`Agent`, `Run`, `Event`, `HistoryRun` in `model.rs`).
pub const FLEET_KEYS: &[&str] = &[
    "agents",
    "runs",
    "agent",
    "run",
    "event",
    "events",
    "run_id",
    "host",
    "trigger",
    "on_calendar",
    "model",
    "slots",
    "riglets",
    "outputs",
    "live_runs",
    "last_run",
    "outcome",
    "failure_reason",
    "started_at",
    "ended_at",
    "deadline_at",
    "turns",
    "cost_usd",
    "session_id",
    "subjects",
    "live",
    "job_id",
    "trigger_kind",
    "answer",
    "answer_truncated",
    "turn",
    "tool",
    "tokens",
    "in",
    "out",
    "last_event_at",
    "seq",
    "summary",
    "subtype",
    "is_error",
];
/// agent-desk's fields (`Item` and its parts in `model.rs`).
pub const DESK_KEYS: &[&str] = &[
    "items",
    "item",
    "item_id",
    "queue_owner",
    "acting_for",
    "filer",
    "origin",
    "urgency",
    "blocks_orchestrator",
    "deadline",
    "deadline_remaining_s",
    "question",
    "options",
    "label",
    "detail",
    "recommended",
    "recommendation_reason",
    "why",
    "blocks",
    "keeps_running",
    "links",
    "key",
    "value",
    "href",
    "askers",
    "messages",
    "author",
    "body",
    "answer",
    "form",
    "option",
    "by",
    "created_at",
    "updated_at",
    "deferred_until",
    "deferred_at",
    "url",
];
/// deploy-control's fields (`deploys.rs`).
pub const DEPLOYS_KEYS: &[&str] = &[
    "targets",
    "deployments",
    "promotions",
    "requests",
    "target",
    "deployment",
    "promotion",
    "request",
    "environment",
    "owner",
    "observed",
    "release",
    "observed_at",
    "last_deployment",
    "commit",
    "requested_by",
    "inserted_at",
    "finished_at",
    "in_flight",
    "waits",
    "steps",
    "position",
    "family",
    "subject",
    "category",
    "attempts",
    "error_code",
    "started_at",
    "record_id",
    "deployment_kind",
    "requested_by_kind",
    "requested_by_id",
    "admitted_at",
    "promotion_action",
    "candidate_id",
    "review_url",
    "request_kind",
    "refusal",
    "commit_sha",
    "source_sha",
    "deployment_id",
    "promotion_id",
];

/// Keys whose value is replaced by `<scrubbed>` wherever they are. Keys are
/// compared after [`norm_key`] (`X-Api-Key`, `xApiKey` and `x_api_key` are
/// one key).
pub const REDACT_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "api_key",
    "apikey",
    "x_api_key",
    "key",
    "password",
    "passwd",
    "pwd",
    "passphrase",
    "secret",
    "client_secret",
    "authorization",
    "cookie",
    "set_cookie",
    "private_key",
    "sig",
    "signature",
    "jwt",
];
/// Words that make a key look like it holds a secret, anywhere in it (its
/// [`norm_key`] with the `_` taken out: `api-key` and `apiKey` both hold
/// `apikey`). A key holding one (and not in [`REDACT_KEYS`],
/// [`PERSON_KEYS`] or [`HOST_KEYS`]) with a value that is not a number, a
/// boolean, null, or made only of those, stops the recording. The same
/// names stop a `name=value` or `name: value` in free text.
pub const SECRET_WORDS: &[&str] =
    &["token", "secret", "passw", "passphrase", "pwd", "credential", "auth", "cookie", "bearer", "apikey", "privatekey", "signature", "signing", "jwt"];
/// Short words that make a key look like it holds a secret when they are a
/// whole part of it (between `_`): `sort_key`, `url_sig`, `db_pass`.
pub const SECRET_PARTS: &[&str] = &["key", "sig", "pass"];
/// Fields that are named like a secret and are not one, by the key of the
/// object (or list) that holds them: `(parent, key)`. agent-desk's links
/// are `{"key": "pr", "href": …}`. Their text is still checked.
pub const NOT_SECRET: &[(&str, &str)] = &[("links", "key")];
/// Keys naming a person: each different text becomes `person-N`, and the
/// same text anywhere else in the recording (as a whole word) too. A key
/// ending in `_by` counts as well.
pub const PERSON_KEYS: &[&str] =
    &["author", "by", "filer", "owner", "queue_owner", "acting_for", "askers", "requested_by", "requested_by_id", "user", "username", "login", "email", "person", "actor"];
/// Values of a person key that are roles, not people: kept.
pub const ROLE_WORDS: &[&str] = &["agent", "person", "owner", "operator", "service", "system", "human", "user", "you", "me", "deploy_control", "policy"];
/// Keys naming a machine: each different text becomes `host-N`, and the
/// same text anywhere else (as a whole word) too.
pub const HOST_KEYS: &[&str] = &["host", "hostname", "machine", "origin"];
/// Keys whose value is an id, a commit or a digest: the shape rules for
/// long words (mixed case, hex, letters and digits) skip them. Listed one by
/// one (the ids the fleet, desk and deploys records have), not by suffix:
/// any other key holding a long hex run stops the recording. The token
/// prefixes and the endpoint's own token are checked here too. Only with
/// [`TextMode::Kept`]: by default an id is replaced, never written as it is.
pub const ID_KEYS: &[&str] = &[
    "id",
    "sha",
    "commit",
    "commit_sha",
    "source_sha",
    "release",
    "digest",
    "ref",
    "version",
    "record_id",
    "item_id",
    "run_id",
    "job_id",
    "agent_id",
    "target_id",
    "deployment_id",
    "promotion_id",
    "request_id",
    "candidate_id",
    // A Claude session's uuid, not a login session.
    "session_id",
];

fn id_key(k: &str) -> bool {
    ID_KEYS.contains(&k)
}

/// A key as the rules compare it: lower case, words split by `_`
/// (`X-Api-Key` and `xApiKey` become `x_api_key`, `userID` `user_id`).
pub fn norm_key(k: &str) -> String {
    let mut out = String::with_capacity(k.len() + 4);
    let mut prev_lower = false;
    for c in k.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        out.push(if matches!(c, '-' | '.' | ' ') { '_' } else { c.to_ascii_lowercase() });
    }
    out
}

/// A key (normalized) named like a secret: [`SECRET_WORDS`] or [`SECRET_PARTS`].
fn secret_name(n: &str) -> bool {
    let joined: String = n.chars().filter(|&c| c != '_').collect();
    SECRET_WORDS.iter().any(|w| joined.contains(w)) || n.split('_').any(|p| SECRET_PARTS.contains(&p))
}

/// A time: [`TIME_KEYS`] or a key ending in `_at` or `_until`, when its value is a
/// number of unix seconds (1e9 to 1e10).
fn time_key(k: &str) -> bool {
    TIME_KEYS.contains(&k) || k.ends_with("_at") || k.ends_with("_until")
}

/// Keys holding a time (besides `*_at`).
pub const TIME_KEYS: &[&str] = &["at", "deadline", "since", "until", "time", "timestamp", "ts", "expires"];

/// Prefixes of well-known token formats (and JWTs, `eyJ`).
const TOKEN_PREFIXES: &[&str] =
    &["dca_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "glpat-", "sk-", "sk_live_", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "AKIA", "ASIA", "tskey-", "eyJ"];

/// Why a recording could not be scrubbed: where and which rule, never the
/// value. `at` names keys the rules let through on the way (a key that is
/// itself the problem is not named).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubError {
    /// `line N: payload.response.items[0].api_token` (N counts frames from 1).
    pub at: String,
    pub why: String,
}

impl std::fmt::Display for ScrubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The keys in `at` came from the source: untrusted.
        write!(f, "{}: {}", clean(&self.at), self.why)
    }
}

/// Zero-width, joining and direction characters: shown as nothing.
fn invisible(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{061C}' | '\u{00AD}' | '\u{180E}' | '\u{FEFF}')
}

/// A line break of any kind.
fn line_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Text from a source without control and invisible characters, for
/// printing to a terminal (as `battleground_state::clean`).
pub fn clean(s: &str) -> String {
    s.chars().filter(|&c| !c.is_control() && !invisible(c) && !line_break(c)).collect()
}

/// The host name from the system (`gethostname`, no program started), else
/// `$HOSTNAME` or `$HOST`.
fn host_name() -> Option<String> {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            // POSIX; in the C library every unix build links.
            fn gethostname(name: *mut std::ffi::c_char, len: usize) -> std::ffi::c_int;
        }
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for writes of `buf.len()` bytes, the length
        // passed; gethostname writes at most that many and nothing else.
        let r = unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len()) };
        if r == 0 {
            // Not NUL-terminated when the name was cut: then the whole buffer.
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let h = String::from_utf8_lossy(buf.get(..end).unwrap_or_default()).trim().to_string();
            if !h.is_empty() {
                return Some(h);
            }
        }
    }
    ["HOSTNAME", "HOST"].iter().filter_map(|v| std::env::var(v).ok()).map(|h| h.trim().to_string()).find(|h| !h.is_empty())
}

/// The forms the endpoint's own token could take in a recording: as it is,
/// percent-encoded (as `socket_url` writes it) and in hex, each compared in
/// any case; and in base64 (standard and URL-safe, at each of the three
/// alignments it can have inside a longer base64 text, such as `Basic`
/// credentials), compared exactly. [`scrub`] looks for them in every
/// canonical form of what it would write ([`canonical_forms`]), so a form
/// percent-encoded again, JSON-escaped or split by an invisible character
/// or a line break is found too. Kept in memory only; `Debug` never shows
/// them.
#[derive(Clone, Default)]
pub struct Secrets(Vec<(String, bool)>);

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secrets({} forms, not shown)", self.0.len())
    }
}

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64 without padding.
fn base64(bytes: &[u8], abc: &[u8; 64]) -> String {
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let b = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let n = (b(0) << 16) | (b(1) << 8) | b(2);
        for k in 0..=chunk.len() {
            // `& 63` keeps the index inside the 64-entry table.
            out.push(char::from(abc[((n >> (18 - 6 * k)) & 63) as usize]));
        }
    }
    out
}

impl Secrets {
    /// Add a token's forms. Base64 forms shorter than 8 characters are left
    /// out (they would match ordinary text); the token itself never is
    /// ([`record`] refuses a token shorter than [`MIN_TOKEN`]).
    pub fn add(&mut self, token: &str) {
        let t = token.trim();
        if t.is_empty() {
            return;
        }
        let hex: String = t.bytes().map(|b| format!("{b:02x}")).collect();
        // Compared in any case (kept lowered): the token, its percent-encoding, its hex.
        let mut forms: Vec<(String, bool)> = [t.to_string(), crate::wire::percent(t), hex].into_iter().map(|f| (f.to_ascii_lowercase(), true)).collect();
        let n = t.len();
        for abc in [B64_STD, B64_URL] {
            for k in 0..3usize {
                let mut bytes = vec![0u8; k];
                bytes.extend_from_slice(t.as_bytes());
                let enc = base64(&bytes, abc);
                // The characters made only of the token's bits: the same
                // whatever bytes stand around it.
                let first = (8 * k).div_ceil(6);
                let end = 8 * (k + n) / 6;
                if let Some(mid) = enc.get(first..end).filter(|m| m.len() >= 8) {
                    forms.push((mid.to_string(), false));
                }
            }
        }
        for f in forms {
            if !self.0.contains(&f) {
                self.0.push(f);
            }
        }
    }

    /// Whether any form of a token added is in `s` (as it is: [`scrub`]
    /// decodes first).
    pub fn found_in(&self, s: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let lower = s.to_ascii_lowercase();
        self.0.iter().any(|(f, any_case)| if *any_case { lower.contains(f.as_str()) } else { s.contains(f.as_str()) })
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What the scrubber also removes, beyond the fields it knows: words seen
/// on this computer (the user's name, the home directory, the host name) and
/// any given with `--name`. Each is replaced as a whole word, whatever its
/// case. And the endpoint's own token ([`Known::add_secret`]): a recording
/// holding it stops.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// (text, replacement), longest first.
    pub words: Vec<(String, String)>,
    secrets: Secrets,
}

impl Known {
    /// Nothing beyond the field rules (tests; checking a committed file).
    pub fn none() -> Known {
        Known::default()
    }

    /// `$USER`, `$LOGNAME`, `$HOME` (and its last part), the host name (from
    /// the system's `gethostname`, else `$HOSTNAME` or `$HOST`; whole and up
    /// to the first dot; no program is started), and `extra`. Words
    /// shorter than 3 characters are left out (they would match too much).
    pub fn of_this_computer(extra: &[String]) -> Known {
        let mut k = Known::default();
        for v in ["USER", "LOGNAME"] {
            if let Ok(u) = std::env::var(v) {
                k.add(&u, "user");
            }
        }
        if let Ok(h) = std::env::var("HOME") {
            k.add(&h, "/home/user");
            if let Some(last) = h.rsplit('/').find(|s| !s.is_empty()) {
                k.add(last, "user");
            }
        }
        if let Some(h) = host_name() {
            if let Some(short) = h.split('.').next() {
                k.add(short, "host");
            }
            k.add(&h, "host");
        }
        for e in extra {
            k.add(e, "name");
        }
        k
    }

    pub fn add(&mut self, word: &str, as_: &str) {
        if word.chars().count() >= 3 && !word.eq_ignore_ascii_case(as_) && !self.words.iter().any(|(w, _)| w.eq_ignore_ascii_case(word)) {
            self.words.push((word.to_string(), as_.to_string()));
            self.words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        }
    }

    /// The endpoint's own token: a recording that would hold it (in any of
    /// the [`Secrets`] forms) stops. [`finish`] adds the token [`record`]
    /// connected with.
    pub fn add_secret(&mut self, token: &str) {
        self.secrets.add(token);
    }
}

/// Numbers of what [`scrub`] changed, for the recorder's summary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scrubbed {
    pub redacted: usize,
    pub persons: usize,
    pub hosts: usize,
    pub times: usize,
    /// Texts changed in place ([`TextMode::Kept`]: a name, a path, a port).
    pub texts: usize,
    /// Values, keys and events replaced by a placeholder ([`TextMode::Replaced`]).
    pub replaced: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ctx {
    Plain,
    Person,
    Host,
    /// Under a key the protocol does not have, or in an event it does not
    /// have ([`TextMode::Replaced`]): every key and every text replaced.
    Unknown,
}

/// What each placeholder starts with: `text-3`, `person-1`, `key-2`.
const PLACEHOLDERS: &[&str] = &["text", "person", "host", "key", "event", "topic"];

/// `text-3`, `person-1`: shaped like a placeholder. Kept as it is only when
/// a recording already scrubbed is scrubbed again ([`Names::rescrub`]), so
/// that changes nothing; in a fresh one it is the source's text, replaced.
fn placeholder(s: &str) -> bool {
    s.split_once('-').is_some_and(|(p, n)| PLACEHOLDERS.contains(&p) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The placeholders of one recording: the same text, the same placeholder,
/// so equal values stay equal and references still match.
#[derive(Default)]
struct Names {
    /// Text (and, for people and machines, the text in lower case) to its placeholder.
    map: HashMap<String, String>,
    /// Every placeholder in use, those the recording already held included.
    taken: HashSet<String>,
    next: HashMap<&'static str, u32>,
    /// The recording was scrubbed before ([`already_scrubbed`]): its
    /// placeholders are the scrubber's, kept as they are. Else a text shaped
    /// like one (`text-15551234567`) is the source's, replaced like any other.
    rescrub: bool,
}

impl Names {
    /// Take the placeholders a recording already holds (in a value, a key,
    /// or a part of one between `/` or `:`), so a new one is never one of them.
    fn reserve(&mut self, v: &Value) {
        match v {
            Value::String(s) => self.reserve_text(s),
            Value::Array(a) => a.iter().for_each(|x| self.reserve(x)),
            Value::Object(m) => {
                for (k, x) in m {
                    self.reserve_text(k);
                    self.reserve(x);
                }
            }
            _ => {}
        }
    }

    fn reserve_text(&mut self, s: &str) {
        for part in s.split(['/', ':']) {
            if placeholder(part) {
                self.taken.insert(part.to_string());
            }
        }
    }

    /// `s`'s placeholder, made with `prefix` the first time (`fold`: `Nick`
    /// and `nick` are one). The bool: made now.
    fn get(&mut self, s: &str, prefix: &'static str, fold: bool) -> (String, bool) {
        if self.rescrub && placeholder(s) {
            return (s.to_string(), false);
        }
        let lower = s.to_lowercase();
        if let Some(p) = self.map.get(s).or_else(|| if fold { self.map.get(&lower) } else { None }) {
            return (p.clone(), false);
        }
        let n = self.next.entry(prefix).or_insert(0);
        let p = loop {
            *n = n.saturating_add(1);
            let c = format!("{prefix}-{n}");
            if !self.taken.contains(&c) {
                break c;
            }
        };
        self.taken.insert(p.clone());
        self.map.insert(s.to_string(), p.clone());
        if fold {
            self.map.insert(lower, p.clone());
        }
        (p, true)
    }
}

struct Scrubber<'a> {
    known: &'a Known,
    mode: TextMode,
    kind: SourceKind,
    /// The topic the session joined (kept as it is).
    topic: String,
    /// The event of the frame being scrubbed (where [`KEEP`] looks).
    event: String,
    /// Seconds added to every time.
    shift: f64,
    names: Names,
    /// Person and host values in the order first seen: (text, pseudonym)
    /// ([`TextMode::Kept`]: replaced in free text too).
    seen: Vec<(String, String)>,
    /// `seen` and the known words, longest first (for the text pass).
    words: Vec<(String, String)>,
    count: Scrubbed,
}

/// The stop rule for the endpoint's own token.
const OWN_TOKEN: &str = "the endpoint's own token (as it is in any case, percent-encoded, in hex or in base64, once decoded)";

/// Whether any form of the endpoint's token is in any canonical form of
/// `text` ([`canonical_forms`]), or in one with its white space taken out.
fn holds_secret(secrets: &Secrets, text: &str) -> bool {
    !secrets.is_empty() && canonical_forms(text).iter().any(|f| secrets.found_in(f) || secrets.found_in(&without_space(f)))
}

/// Whether `rec` was scrubbed before, by these rules: its `scrubbed` header
/// ends `scrub rules N` ([`SCRUB_RULES`]). [`finish`] leaves that header
/// empty until its scrub is done, so what a source sent never counts.
pub fn already_scrubbed(rec: &Recording) -> bool {
    rec.get("scrubbed").is_some_and(|s| s.ends_with(&format!("scrub rules {SCRUB_RULES}")))
}

/// Scrub a recording. `t0` is when the session began (unix seconds): times
/// are moved by `TIME_BASE - t0`. `mode` is [`TextMode::Replaced`] for
/// every recording but one of the fake (`finish` enforces it); the source's
/// protocol ([`SourceKind`]) comes from the header's `topic`.
///
/// **[`TextMode::Replaced`]**, default-deny. In every frame:
///
/// - every string value becomes a placeholder, the same text the same one
///   within the recording: `person-N` under a person's key ([`PERSON_KEYS`],
///   `*_by`; a role in [`ROLE_WORDS`] is kept), `host-N` under a machine's
///   ([`HOST_KEYS`]), else `text-N`. A record id's kind (`agent/`, `run/`,
///   [`RECORD_KINDS`]) is kept and each part after it replaced, so
///   `agent/x` and a run's `agent: "x"` still match. Empty strings stay;
/// - except a field [`KEEP`] names for this protocol, at its exact place
///   (the event, and the path from the payload: `response.items[].state`
///   in the join's reply, `item.state` in an `item` push), holding one of
///   that entry's fixed values; it must pass every check below (else it
///   stops). Any other value there, and the same key anywhere else, is
///   replaced;
/// - a text shaped like a placeholder (`text-15551234567`) is the source's,
///   replaced like any other; only in a recording already scrubbed
///   ([`already_scrubbed`]) are placeholders kept as they are;
/// - every key the protocol does not have ([`SourceKind::knows_key`]: the
///   fields of the client's models) becomes `key-N`, and all under it is
///   replaced; an event it does not have becomes `event-N`, its payload all
///   replaced; a topic other than the one joined (`phoenix`, `run:<id>`
///   with the id replaced) becomes `topic-N`; a ref that is not digits is
///   replaced;
/// - numbers, booleans and null are kept; times moved, pids 0, and
///   [`REDACT_KEYS`] become `<scrubbed>` (as below).
///
/// **[`TextMode::Kept`]** (the fake only): text is kept, and these rules
/// run on every key and value at any depth (keys compared after [`norm_key`]):
///
/// 0. The key itself is checked by the text rules below (a key that stops
///    is not named in the error) and scrubbed as text is.
/// 1. [`REDACT_KEYS`]: the value becomes `"<scrubbed>"`.
/// 2. [`PERSON_KEYS`] (and `*_by`): each text becomes `person-N` (the same
///    text in any case, the same N), unless it is one of [`ROLE_WORDS`].
/// 3. [`HOST_KEYS`]: each text becomes `host-N`.
/// 4. Times ([`TIME_KEYS`] and `*_at`) holding unix seconds: moved.
///    `pid` and `ppid` become 0.
/// 5. A key named like a secret ([`SECRET_WORDS`], [`SECRET_PARTS`]) whose
///    value is anything but numbers, booleans and null: **stop**, nothing is
///    written. [`NOT_SECRET`] lists the exceptions.
///
/// **The checks**, on every text written as it is (every kept value and
/// key in either mode, topics and events), each run on every one of its
/// [`canonical_forms`] (percent-decoded, JSON escapes undone, invisible
/// characters taken out, lines joined, round after round), split into
/// fragments of the characters a token can hold (`A-Za-z0-9+/=_-`):
///
/// - **stop** on: a well-known token prefix (`ghp_`, `sk-`, `xoxb-`, `eyJ`,
///   …) at the start of a fragment or after a `=`, `/`, `+`, `-` or `_` in
///   it; `Bearer ` or `Basic ` before a credential; a URL with a user or
///   password in it; a `name=value` or `name: value` (a URL's query too)
///   whose name is named like a secret, unless the value is a number; and
///   outside [`ID_KEYS`]: a fragment of 20 or more with a digit, an upper-
///   and a lower-case letter, a run of 32 or more hex digits, or a run of 24
///   or more letters and digits with both in it;
/// - **stop** on the endpoint's own token ([`Known::add_secret`]) in any of
///   its [`Secrets`] forms, in the field and then in every canonical form of
///   the **whole** line as it would be written (and the header), white
///   space taken out too: no key exempts from it;
/// - ([`TextMode::Kept`]) the person and host texts found by rules 2 and 3,
///   and [`Known`] words: replaced where they stand as whole words,
///   whatever their case; paths: `/Users/<name>` and `/home/<name>` become
///   `/home/user`; `/tmp/…`, `/private/…`, `/var/folders/…` become
///   `/tmp/scrubbed`; `127.0.0.1:<port>` and `localhost:<port>` lose the
///   port (`:0`); `<name>.<tailnet>.ts.net` becomes `host.example.ts.net`;
///   an e-mail address becomes `person@example.com`.
///
/// Scrubbing a scrubbed recording (with `t0` = [`TIME_BASE`], in the same
/// mode) changes nothing. The shape rules see shapes, not meaning: in
/// [`TextMode::Kept`] a short secret, or one written as prose, passes.
/// `docs/testing.md` says what can still go wrong.
pub fn scrub(rec: &Recording, t0: f64, known: &Known, mode: TextMode) -> Result<(Recording, Scrubbed), ScrubError> {
    let topic = rec.topic().to_string();
    let mut s = Scrubber {
        known,
        mode,
        kind: SourceKind::of_topic(&topic),
        topic,
        event: String::new(),
        shift: TIME_BASE as f64 - t0,
        names: Names { rescrub: already_scrubbed(rec), ..Names::default() },
        seen: Vec::new(),
        words: Vec::new(),
        count: Scrubbed::default(),
    };
    if s.names.rescrub {
        for l in &rec.lines {
            s.names.reserve(&l.frame);
        }
    }
    // First pass: the keyed rules (and the stops), which also learn the
    // person and host texts; second ([`TextMode::Kept`]): those texts in free text.
    let mut lines = Vec::new();
    for (i, l) in rec.lines.iter().enumerate() {
        let at = format!("line {}", i + 1);
        let mut frame = l.frame.clone();
        if let Some(a) = frame.as_array_mut() {
            s.envelope(a, &at)?;
        }
        lines.push(Line { dir: l.dir, frame });
    }
    s.words = s.seen.clone();
    s.words.extend(s.known.words.iter().cloned());
    s.words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
    if mode == TextMode::Kept {
        for (i, l) in lines.iter_mut().enumerate() {
            if let Some(p) = l.frame.as_array_mut().and_then(|a| a.get_mut(4)) {
                s.text_pass(p).map_err(|why| ScrubError { at: format!("line {}: payload", i + 1), why })?;
            }
        }
    }
    let mut out = Recording { header: rec.header.clone(), lines };
    // The header's free text (`from`) is scrubbed as text too.
    for (_, v) in &mut out.header {
        *v = s.text(v);
    }
    // Last, what would be written, whole, decoded: never the endpoint's token.
    if out.header.iter().any(|(k, v)| holds_secret(&known.secrets, k) || holds_secret(&known.secrets, v)) {
        return Err(ScrubError { at: "the header".into(), why: format!("{OWN_TOKEN} is in it") });
    }
    for (i, l) in out.lines.iter().enumerate() {
        let mut text = String::new();
        canonical(&l.frame, &mut text);
        if holds_secret(&known.secrets, &text) {
            let n = i + 1;
            return Err(ScrubError { at: format!("line {n}"), why: format!("{OWN_TOKEN} appears in message {n}") });
        }
    }
    Ok((out, s.count))
}

impl Scrubber<'_> {
    /// The stop rules for one text written as it is (a value, a key, a
    /// topic), on each of its canonical forms.
    fn check(&self, t: &str, id_field: bool) -> Result<(), String> {
        for f in canonical_forms(t) {
            check_text(&f, id_field)?;
            if self.known.secrets.found_in(&f) || self.known.secrets.found_in(&without_space(&f)) {
                return Err(OWN_TOKEN.into());
            }
        }
        Ok(())
    }

    /// One frame: the refs, the topic, the event, then the payload.
    fn envelope(&mut self, a: &mut [Value], at: &str) -> Result<(), ScrubError> {
        let stop = |what: &str| {
            let at = format!("{at}: {what}");
            move |why| ScrubError { at, why }
        };
        let replaced = self.mode == TextMode::Replaced;
        for (j, what) in [(0, "join ref"), (1, "ref")] {
            if let Some(Value::String(r)) = a.get_mut(j) {
                if replaced && !r.bytes().all(|b| b.is_ascii_digit()) {
                    *r = self.replace_text(r);
                } else {
                    self.check(r, false).map_err(stop(what))?;
                }
            }
        }
        if let Some(Value::String(t)) = a.get_mut(2) {
            if !replaced || *t == self.topic || t == "phoenix" {
                self.check(t, false).map_err(stop("topic"))?;
            } else if let Some(id) = t.strip_prefix("run:") {
                let id = self.names.get(id, "text", false).0;
                *t = format!("run:{id}");
            } else {
                *t = self.names.get(t, "topic", false).0;
            }
        }
        let mut ctx = Ctx::Plain;
        self.event = a.get(3).and_then(Value::as_str).unwrap_or("").to_string();
        if let Some(Value::String(e)) = a.get_mut(3) {
            if !replaced || self.kind.knows_event(e) {
                self.check(e, false).map_err(stop("event"))?;
            } else {
                let p = self.names.get(e, "event", false).0;
                self.count.replaced += usize::from(p != *e);
                *e = p;
                ctx = Ctx::Unknown;
            }
        }
        if let Some(p) = a.get_mut(4) {
            self.walk(p, None, "", ctx, &format!("{at}: payload"))?;
        }
        Ok(())
    }

    /// `key`: the key `v` is under (normalized); `at`: where `v` is, from
    /// the payload, by key as sent, `[]` for an array's elements (what
    /// [`KEEP`] names); `path`: where, for an error.
    fn walk(&mut self, v: &mut Value, key: Option<&str>, at: &str, ctx: Ctx, path: &str) -> Result<(), ScrubError> {
        match v {
            Value::Object(m) => {
                // Sorted, so placeholders are numbered the same whichever order the map keeps.
                let mut keys: Vec<String> = m.keys().cloned().collect();
                keys.sort();
                for k in keys {
                    let n = norm_key(&k);
                    let not_secret = key.is_some_and(|p| NOT_SECRET.contains(&(p, n.as_str())));
                    let redact = !not_secret && REDACT_KEYS.contains(&n.as_str());
                    // Written as it is: every key when text is kept; else a
                    // secret's name, or a field of the protocol.
                    let as_is = self.mode == TextMode::Kept || redact || (ctx != Ctx::Unknown && self.kind.knows_key(&k));
                    if as_is {
                        // A key that stops is not named: it may be the secret.
                        self.check(&k, false).map_err(|why| ScrubError { at: format!("{path}: a key"), why })?;
                    }
                    let Some(mut x) = m.remove(&k) else { continue };
                    let k2 = if as_is {
                        k.clone()
                    } else {
                        let (p, _) = self.names.get(&k, "key", false);
                        self.count.replaced += usize::from(p != k);
                        p
                    };
                    let here = format!("{path}.{k2}");
                    if m.contains_key(&k2) {
                        return Err(ScrubError { at: here, why: "two keys of one object are the same once scrubbed".into() });
                    }
                    let inner = if as_is && ctx != Ctx::Unknown { ctx } else { Ctx::Unknown };
                    let here_at = if at.is_empty() { k.clone() } else { format!("{at}.{k}") };
                    self.field(&mut x, &n, &here_at, redact, not_secret, inner, &here)?;
                    m.insert(k2, x);
                }
                Ok(())
            }
            Value::Array(a) => {
                for (i, x) in a.iter_mut().enumerate() {
                    self.walk(x, key, &format!("{at}[]"), ctx, &format!("{path}[{i}]"))?;
                }
                Ok(())
            }
            Value::String(t) => {
                let stop = |why: String| ScrubError { at: path.to_string(), why };
                if self.mode == TextMode::Kept {
                    self.check(t, key.is_some_and(id_key)).map_err(stop)?;
                    match ctx {
                        Ctx::Person if !ROLE_WORDS.contains(&t.as_str()) && !t.is_empty() => *t = self.pseudonym(t, true),
                        Ctx::Host if !t.is_empty() => *t = self.pseudonym(t, false),
                        _ => {}
                    }
                    return Ok(());
                }
                if t.is_empty() {
                    return Ok(());
                }
                let new = match ctx {
                    Ctx::Person if ROLE_WORDS.contains(&t.as_str()) => None,
                    Ctx::Person => Some(self.pseudonym(t, true)),
                    Ctx::Host => Some(self.pseudonym(t, false)),
                    Ctx::Plain if self.kept(at, t) => None,
                    Ctx::Plain | Ctx::Unknown => {
                        let p = self.replace_text(t);
                        self.count.replaced += usize::from(p != *t);
                        Some(p)
                    }
                };
                match new {
                    None => self.check(t, false).map_err(stop)?,
                    Some(p) => *t = p,
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// One object field's value: `n` its key (normalized), `at` where it
    /// is ([`Self::walk`]), `ctx` what it is under.
    #[allow(clippy::too_many_arguments, reason = "one call site; the walk's state")]
    fn field(&mut self, x: &mut Value, n: &str, at: &str, redact: bool, not_secret: bool, ctx: Ctx, here: &str) -> Result<(), ScrubError> {
        if redact {
            if !x.is_null() && x.as_str() != Some("<scrubbed>") {
                *x = Value::String("<scrubbed>".into());
                self.count.redacted += 1;
            }
            return Ok(());
        }
        let own = if PERSON_KEYS.contains(&n) || n.ends_with("_by") {
            Some(Ctx::Person)
        } else if HOST_KEYS.contains(&n) {
            Some(Ctx::Host)
        } else {
            None
        };
        if time_key(n)
            && let Some(t) = x.as_f64().filter(|t| (1e9..1e10).contains(t))
        {
            *x = shift_time(t, self.shift, x);
            self.count.times += usize::from(self.shift != 0.0);
            return Ok(());
        }
        if matches!(n, "pid" | "ppid") && x.is_number() {
            *x = json!(0);
            return Ok(());
        }
        // Under a person's key too: only the key's own name exempts it.
        // (Replaced text never reaches the file: no stop is needed.)
        if self.mode == TextMode::Kept && own.is_none() && !not_secret && secret_name(n) && !only_numbers(x) {
            return Err(ScrubError { at: here.to_string(), why: "a field named like a secret holds text (add it to the scrubber's rules if it is not one)".into() });
        }
        let ctx = if ctx == Ctx::Unknown { ctx } else { own.unwrap_or(ctx) };
        self.walk(x, Some(n), at, ctx, here)
    }

    /// Whether [`KEEP`] keeps the value `t` at `at` in this frame: an entry
    /// of this protocol names the place, and `t` is one of its values.
    fn kept(&self, at: &str, t: &str) -> bool {
        KEEP.iter().any(|k| k.kinds.contains(&self.kind) && k.is_at(&self.event, at) && k.values.contains(&t))
    }

    /// `text-N`, keeping a record id's kind: `agent/x` is `agent/` and x's
    /// placeholder, each part after the kind replaced on its own.
    fn replace_text(&mut self, t: &str) -> String {
        if let Some((kind, rest)) = t.split_once('/')
            && RECORD_KINDS.contains(&kind)
            && !rest.is_empty()
        {
            let mut out = format!("{kind}/");
            for (i, part) in rest.split('/').enumerate() {
                if i > 0 {
                    out.push('/');
                }
                if !part.is_empty() {
                    out.push_str(&self.names.get(part, "text", false).0);
                }
            }
            return out;
        }
        self.names.get(t, "text", false).0
    }

    fn pseudonym(&mut self, t: &str, person: bool) -> String {
        let (p, new) = self.names.get(t, if person { "person" } else { "host" }, true);
        if new {
            self.seen.push((t.to_string(), p.clone()));
            if person {
                self.count.persons += 1;
            } else {
                self.count.hosts += 1;
            }
        }
        p
    }

    /// Every text and every key scrubbed as text. `Err` when two keys of
    /// one object would become the same key.
    fn text_pass(&mut self, v: &mut Value) -> Result<(), String> {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<String> = m.keys().cloned().collect();
                keys.sort();
                let mut out = serde_json::Map::new();
                for k in keys {
                    let Some(mut x) = m.remove(&k) else { continue };
                    self.text_pass(&mut x)?;
                    let k2 = self.text(&k);
                    if out.contains_key(&k2) {
                        return Err("two keys of one object are the same once scrubbed".into());
                    }
                    out.insert(k2, x);
                }
                *m = out;
                Ok(())
            }
            Value::Array(a) => a.iter_mut().try_for_each(|x| self.text_pass(x)),
            Value::String(t) => {
                *t = self.text(t);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn text(&mut self, t: &str) -> String {
        let mut s = t.to_string();
        for (w, p) in &self.words {
            s = replace_word(&s, w, p);
        }
        s = scrub_paths(&s);
        s = scrub_ports(&s);
        s = scrub_tailnet(&s);
        s = scrub_emails(&s);
        if s != t {
            self.count.texts += 1;
        }
        s
    }
}

fn shift_time(t: f64, shift: f64, was: &Value) -> Value {
    let moved = t + shift;
    if was.is_u64() || was.is_i64() { json!(moved.round() as i64) } else { Number::from_f64(moved).map(Value::Number).unwrap_or(Value::Null) }
}

fn only_numbers(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::Array(a) => a.iter().all(only_numbers),
        Value::Object(m) => m.values().all(only_numbers),
        Value::String(_) => false,
    }
}

/// A character a token can hold (base64, base64url, and the usual
/// `_`/`-`): text is split on every other character before the shape rules,
/// so a token inside a URL, after a `:` or in quotes is a fragment of its own.
fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-')
}

/// `Err(why)` when a text looks like a secret. `why` names the rule, never
/// the text.
fn check_text(t: &str, id_field: bool) -> Result<(), String> {
    if t.contains("-----BEGIN") {
        return Err("a PEM block (-----BEGIN…)".into());
    }
    for w in t.split(|c: char| !token_char(c)).filter(|w| !w.is_empty()) {
        // At the fragment's start, or after a separator inside it
        // (`token=ghp_…`, `/ghp_…`), not inside a word (`task-…`).
        for p in TOKEN_PREFIXES {
            for (i, _) in w.match_indices(p) {
                let after_sep = w.get(..i).and_then(|b| b.chars().next_back()).is_none_or(|c| !c.is_ascii_alphanumeric());
                if after_sep && w.len().saturating_sub(i + p.len()) > 3 {
                    return Err(format!("text that starts like a token ({p}…)"));
                }
            }
        }
        if id_field {
            continue;
        }
        let mixed = w.chars().any(|c| c.is_ascii_digit()) && w.chars().any(|c| c.is_ascii_uppercase()) && w.chars().any(|c| c.is_ascii_lowercase());
        if w.len() >= 20 && mixed {
            return Err("a long word of mixed case and digits, shaped like a token".into());
        }
        if w.split(|c: char| !c.is_ascii_hexdigit()).any(|r| r.len() >= 32) {
            return Err("a run of 32 or more hex digits, shaped like a token or a key (outside an id field)".into());
        }
        if w.split(|c: char| !c.is_ascii_alphanumeric()).any(|r| r.len() >= 24 && r.chars().any(|c| c.is_ascii_digit()) && r.chars().any(|c| c.is_ascii_alphabetic())) {
            return Err("a run of 24 or more letters and digits, shaped like a token".into());
        }
    }
    if t.starts_with("Bearer ") || t.starts_with("Basic ") {
        return Err("an Authorization header's value".into());
    }
    let words: Vec<&str> = t.split_whitespace().collect();
    for pair in words.windows(2) {
        let [scheme, cred] = pair else { continue };
        let scheme = scheme.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let cred = cred.trim_end_matches(['"', '\'', '`', ',', ';', ')', ']', '}', '>']);
        let all = |f: fn(char) -> bool| cred.len() >= 8 && cred.chars().all(f);
        if scheme.eq_ignore_ascii_case("bearer") && all(|c| token_char(c) || matches!(c, '.' | '~')) {
            return Err("a Bearer credential".into());
        }
        let b64ish = cred.chars().any(|c| c.is_ascii_digit() || c == '=') || (cred.chars().skip(1).any(|c| c.is_ascii_uppercase()) && cred.chars().any(|c| c.is_ascii_lowercase()));
        if scheme.eq_ignore_ascii_case("basic") && all(token_char) && b64ish {
            return Err("a Basic credential".into());
        }
    }
    if secret_pair(t) {
        return Err("a name=value or name: value whose name is named like a secret (a URL's query too)".into());
    }
    for (i, _) in t.match_indices("://") {
        let rest = t.get(i + 3..).unwrap_or("");
        let authority = rest.split(['/', '?', '#', ' ']).next().unwrap_or("");
        if authority.contains('@') {
            return Err("a URL with a user or password in it".into());
        }
    }
    Ok(())
}

/// A `name=value` or `name: value` in free text (`?token=…`,
/// `&access_token=…`, `password: …`, `"api_key": "…"`) whose name is named
/// like a secret ([`secret_name`]) and whose value is not a number.
fn secret_pair(t: &str) -> bool {
    let name_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    for (i, c) in t.char_indices() {
        if c != '=' && c != ':' {
            continue;
        }
        let before = t.get(..i).unwrap_or("").trim_end_matches(' ').trim_end_matches(['"', '\'', '\\']);
        let start = before.char_indices().rev().find(|&(_, c)| !name_char(c)).map_or(0, |(j, c)| j + c.len_utf8());
        let name = before.get(start..).unwrap_or("");
        if name.is_empty() || !secret_name(&norm_key(name)) {
            continue;
        }
        let after = t.get(i + c.len_utf8()..).unwrap_or("").trim_start_matches([' ', '"', '\'', '\\']);
        let value = after.split(|c: char| c.is_whitespace() || matches!(c, '&' | ',' | ';' | '"' | '\'' | ')' | '>' | '#')).next().unwrap_or("");
        if value.is_empty() || value.chars().all(|c| c.is_ascii_digit() || c == '.') {
            continue;
        }
        return true;
    }
    false
}

/// A text and each form it takes while it is decoded: round after round
/// (at most 8, until nothing changes), it is percent-decoded (`%2F`, and
/// `%252F` over two rounds), its JSON escapes undone (`\"`, `\\`, `\/`,
/// `\n`, `\uXXXX`: a JSON document quoted in a text), its invisible and
/// control characters taken out (zero-width spaces, direction marks), and
/// its lines joined (a run of white space holding a line break removed).
/// Every form after each step is in the list, the text itself first; the
/// checks run on each.
pub fn canonical_forms(t: &str) -> Vec<String> {
    let mut forms = vec![t.to_string()];
    let mut cur = t.to_string();
    for _ in 0..8 {
        let mut next = cur.clone();
        for step in [percent_decode as fn(&str) -> String, unescape, strip_invisible, join_lines] {
            let s = step(&next);
            if s != next {
                if !forms.contains(&s) {
                    forms.push(s.clone());
                }
                next = s;
            }
        }
        if next == cur {
            break;
        }
        cur = next;
    }
    forms
}

/// `%XX` (hex, either case) as the byte it stands for; anything else as it
/// is. `+` stays (a base64 character, not a space here).
fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let hex = |j: usize| b.get(j).and_then(|c| char::from(*c).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c == b'%'
            && let (Some(h), Some(l)) = (hex(i + 1), hex(i + 2))
        {
            // Two hex digits: at most 255.
            out.push(u8::try_from(h * 16 + l).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(c);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// JSON's (and most languages') string escapes undone; an unknown one kept.
fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some(q @ ('"' | '\\' | '/' | '\'')) => {
                it.next();
                out.push(q);
            }
            Some(e @ ('n' | 'r' | 't')) => {
                it.next();
                out.push(match e {
                    'n' => '\n',
                    'r' => '\r',
                    _ => '\t',
                });
            }
            Some('b' | 'f') => {
                it.next();
            }
            Some('u') => {
                let hex: String = it.clone().skip(1).take(4).collect();
                match (hex.len() == 4 && hex.chars().all(|c| c.is_ascii_hexdigit())).then(|| u32::from_str_radix(&hex, 16).ok()).flatten() {
                    Some(n) => {
                        for _ in 0..5 {
                            it.next();
                        }
                        // A lone surrogate half stands for nothing.
                        out.extend(char::from_u32(n));
                    }
                    None => out.push('\\'),
                }
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// Invisible and control characters (but white space) taken out.
fn strip_invisible(s: &str) -> String {
    s.chars().filter(|&c| !invisible(c) && !(c.is_control() && !c.is_whitespace())).collect()
}

/// Lines joined: each run of white space that holds a line break removed.
fn join_lines(s: &str) -> String {
    if !s.contains(line_break) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    for c in s.chars() {
        if c.is_whitespace() {
            run.push(c);
            continue;
        }
        if !run.contains(line_break) {
            out.push_str(&run);
        }
        run.clear();
        out.push(c);
    }
    if !run.contains(line_break) {
        out.push_str(&run);
    }
    out
}

fn without_space(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `word` replaced by `with` where it is not inside a longer word, whatever
/// its case (ASCII case: lowering keeps every byte where it was).
fn replace_word(s: &str, word: &str, with: &str) -> String {
    let (ls, lw) = (s.to_ascii_lowercase(), word.to_ascii_lowercase());
    if word.is_empty() || !ls.contains(&lw) {
        return s.to_string();
    }
    let edge = |c: Option<char>, w: Option<char>| c.is_none_or(|c| !is_word_char(c) || w.is_some_and(|w| !is_word_char(w)));
    let mut out = String::new();
    let mut pos = 0;
    while let Some(off) = ls.get(pos..).and_then(|r| r.find(&lw)) {
        let (i, j) = (pos + off, pos + off + lw.len());
        let before = s.get(..i).and_then(|b| b.chars().next_back());
        let after = s.get(j..).and_then(|a| a.chars().next());
        let whole = edge(before, word.chars().next()) && edge(after, word.chars().next_back());
        out.push_str(s.get(pos..i).unwrap_or(""));
        out.push_str(if whole { with } else { s.get(i..j).unwrap_or("") });
        pos = j;
    }
    out.push_str(s.get(pos..).unwrap_or(""));
    out
}

fn path_end(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | ':')
}

/// Home and temp paths made the same everywhere.
fn scrub_paths(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while let Some(c) = s.get(i..).and_then(|r| r.chars().next()) {
        let rest = s.get(i..).unwrap_or("");
        let starts_path = c == '/' && s.get(..i).and_then(|b| b.chars().next_back()).is_none_or(|p| !is_word_char(p) && p != '/' && p != '.');
        if starts_path {
            if let Some(home) = ["/Users/", "/home/"].iter().find(|p| rest.starts_with(**p)) {
                let name_len = rest.get(home.len()..).unwrap_or("").find(|c: char| c == '/' || path_end(c)).unwrap_or(rest.len() - home.len());
                if name_len > 0 {
                    out.push_str("/home/user");
                    i += home.len() + name_len;
                    continue;
                }
            }
            if ["/tmp/", "/private/", "/var/folders/"].iter().any(|p| rest.starts_with(p)) {
                let len = rest.find(path_end).unwrap_or(rest.len());
                out.push_str("/tmp/scrubbed");
                i += len;
                continue;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// A local port is a per-run value.
fn scrub_ports(s: &str) -> String {
    let mut s = s.to_string();
    for host in ["127.0.0.1:", "localhost:"] {
        let mut out = String::new();
        let mut rest = s.as_str();
        while let Some(i) = rest.find(host) {
            out.push_str(rest.get(..i + host.len()).unwrap_or(""));
            rest = rest.get(i + host.len()..).unwrap_or("");
            let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
            if digits > 0 {
                out.push('0');
                rest = rest.get(digits..).unwrap_or("");
            }
        }
        out.push_str(rest);
        s = out;
    }
    s
}

/// `name.tailnet.ts.net` names a machine on the owner's tailnet.
fn scrub_tailnet(s: &str) -> String {
    const TAIL: &str = ".ts.net";
    const SAFE: &str = "host.example.ts.net";
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(TAIL) {
        let head = rest.get(..i).unwrap_or("");
        let start = head.rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.')).map_or(0, |j| j + 1);
        let name = head.get(start..).unwrap_or("");
        out.push_str(head.get(..start).unwrap_or(""));
        out.push_str(if name.is_empty() { TAIL } else { SAFE });
        rest = rest.get(i + TAIL.len()..).unwrap_or("");
    }
    out.push_str(rest);
    out
}

/// Any e-mail address.
fn scrub_emails(s: &str) -> String {
    const SAFE: &str = "person@example.com";
    if !s.contains('@') {
        return s.to_string();
    }
    let local = |c: char| c.is_ascii_alphanumeric() || "._%+-".contains(c);
    let domain = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('@') {
        let head = rest.get(..i).unwrap_or("");
        let tail = rest.get(i + 1..).unwrap_or("");
        let l0 = head.rfind(|c: char| !local(c)).map_or(0, |j| j + 1);
        let d1 = tail.find(|c: char| !domain(c)).unwrap_or(tail.len());
        let (user, dom) = (head.get(l0..).unwrap_or(""), tail.get(..d1).unwrap_or("").trim_end_matches('.'));
        if !user.is_empty() && dom.contains('.') {
            out.push_str(head.get(..l0).unwrap_or(""));
            out.push_str(SAFE);
            rest = tail.get(dom.len()..).unwrap_or("");
        } else {
            out.push_str(head);
            out.push('@');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// Move every time in a payload by `shift` seconds (the replayer's clock).
pub fn shift_times(v: &mut Value, shift: f64) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if time_key(&k.to_ascii_lowercase())
                    && let Some(t) = x.as_f64().filter(|t| (1e9..1e10).contains(t))
                {
                    *x = shift_time(t, shift, x);
                } else {
                    shift_times(x, shift);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| shift_times(x, shift)),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Recording

/// What [`record`] captured: the frames, unscrubbed (kept in memory only),
/// when the session began, and the token it connected with ([`finish`]
/// stops if the recording would hold it).
pub struct Raw {
    pub lines: Vec<Line>,
    pub t0: f64,
    secrets: Secrets,
    /// What it connected to was the fake ([`is_the_fake`]).
    fake: bool,
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Text from the source or the wire, for an error or stderr: cleaned, and
/// never the endpoint's token.
fn shown(s: &str, secrets: &Secrets) -> String {
    if holds_secret(secrets, s) { "(not shown: it holds the endpoint's token)".into() } else { clean(s) }
}

/// The shortest token [`record`] connects with: the scrubber looks for the
/// token in what it writes, and a shorter one would match ordinary text
/// (and stop every recording).
pub const MIN_TOKEN: usize = 12;

/// Why [`record`] and [`finish`] refuse [`TextMode::Kept`].
const KEEP_TEXT_REFUSED: &str =
    "--keep-text is only for a recording of the fake (a command source running bg-fake-source); this source is not one, so its text is replaced: record it without --keep-text";

/// Whether an endpoint is the fake: a command source started exactly as
/// `record-fakes.sh` starts it, `bg-fake-source [--desk | --deploys]
/// [--play] --stdio`, those arguments in that order and no other (so not
/// replaying a file, not recording, not `--replay=…`). Only then may text
/// be kept ([`TextMode::Kept`]). A URL never is, even on this computer: a
/// real service can be reached through a local port.
pub fn is_the_fake(endpoint: &Endpoint) -> bool {
    match endpoint {
        Endpoint::Command { argv } => {
            let Some((program, args)) = argv.split_first() else { return false };
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            std::path::Path::new(program).file_name().is_some_and(|n| n == "bg-fake-source")
                && matches!(args.as_slice(), ["--stdio"] | ["--play", "--stdio"] | ["--desk" | "--deploys", "--stdio"] | ["--desk" | "--deploys", "--play", "--stdio"])
        }
        Endpoint::Url { .. } | Endpoint::UrlTokenFile { .. } => false,
    }
}

/// Connect to a source and record `for_` of its session on `topic`: the
/// join and its reply, for `fleet` the `history` request and its reply, and
/// every push. Sends nothing else (never an `action` or a `read`); on a
/// websocket, heartbeats every 30 s (not recorded). Ends early when the
/// source closes the channel or the line. A token file is read once, here,
/// and that token is the one sent and the one [`finish`] looks for.
///
/// Refuses before connecting: `text` [`TextMode::Kept`] for an endpoint
/// that is not the fake ([`is_the_fake`]), and a token shorter than
/// [`MIN_TOKEN`].
pub fn record(endpoint: &Endpoint, topic: &str, for_: Duration, tls: Option<&Tls>, text: TextMode) -> Result<Raw, String> {
    let fake = is_the_fake(endpoint);
    if text == TextMode::Kept && !fake {
        return Err(KEEP_TEXT_REFUSED.into());
    }
    let (endpoint, token) = match endpoint {
        Endpoint::UrlTokenFile { url, file, bearer } => {
            let t = crate::read_token_file(file)?;
            (Endpoint::Url { url: url.clone(), token: Some(t.clone()), bearer: *bearer }, Some(t))
        }
        Endpoint::Url { token, .. } => (endpoint.clone(), token.clone()),
        Endpoint::Command { .. } => (endpoint.clone(), None),
    };
    let mut secrets = Secrets::default();
    if let Some(t) = &token {
        if t.trim().chars().count() < MIN_TOKEN {
            return Err(format!(
                "the source's token is shorter than {MIN_TOKEN} characters: too short for the scrubber to look for it in what it writes (it would match ordinary text); nothing was recorded"
            ));
        }
        secrets.add(t);
    }
    let (lines, t0) = record_on(&endpoint, topic, for_, tls, &secrets).map_err(|e| shown(&e, &secrets))?;
    Ok(Raw { lines, t0, secrets, fake })
}

fn record_on(endpoint: &Endpoint, topic: &str, for_: Duration, tls: Option<&Tls>, secrets: &Secrets) -> Result<(Vec<Line>, f64), String> {
    let mut wire = endpoint.open_with(tls)?;
    let t0 = now_secs();
    let start = Instant::now();
    let mut lines = Vec::new();
    let join = Frame::new(Some("1"), Some("1"), topic, "phx_join", json!({}));
    wire.send(&join.encode())?;
    lines.push(Line { dir: Dir::Sent, frame: frame_value(&join) });
    let mut next_ref = 2u64;
    let mut beat = Instant::now();
    let mut joined = false;
    while start.elapsed() < for_ {
        if wire.wants_heartbeat() && beat.elapsed() >= Duration::from_secs(30) {
            beat = Instant::now();
            wire.send(&Frame::new(None, Some(&next_ref.to_string()), "phoenix", "heartbeat", json!({})).encode())?;
            next_ref += 1;
        }
        let text = match wire.recv() {
            Ok(Some(t)) => t,
            Ok(None) => continue,
            Err(e) if joined => {
                eprintln!("the line ended: {}", shown(&e, secrets));
                break;
            }
            Err(e) => return Err(e),
        };
        let Ok(f) = Frame::decode(&text) else { continue };
        if f.topic == "phoenix" {
            continue;
        }
        lines.push(Line { dir: Dir::Got, frame: frame_value(&f) });
        if let (Some((status, resp)), Some("1")) = (f.reply(), f.r#ref.as_deref()) {
            if status != "ok" {
                let why = resp.get("reason").and_then(Value::as_str).unwrap_or(status);
                return Err(format!("join refused: {why}"));
            }
            joined = true;
            if topic == "fleet" {
                let since = (now_secs() - crate::client::HISTORY_SPAN).floor() as u64;
                let h = Frame::new(Some("1"), Some(&next_ref.to_string()), topic, "history", json!({ "since": since }));
                next_ref += 1;
                wire.send(&h.encode())?;
                lines.push(Line { dir: Dir::Sent, frame: frame_value(&h) });
            }
        }
        if f.topic == topic && matches!(f.event.as_str(), "phx_error" | "phx_close") {
            break;
        }
    }
    wire.close();
    if !joined {
        return Err(format!("no reply to the join in {} s", for_.as_secs()));
    }
    Ok((lines, t0))
}

fn frame_value(f: &Frame) -> Value {
    json!([f.join_ref, f.r#ref, f.topic, f.event, f.payload])
}

/// A unix time's UTC date, `YYYY-MM-DD`.
pub fn date(secs: f64) -> String {
    // Days to civil date (Howard Hinnant's algorithm).
    let z = (secs / 86_400.0).floor() as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A recording from what [`record`] captured, scrubbed in `text` mode: the
/// header says what made it, from what, when it was recorded and scrubbed,
/// and how its text was written. [`TextMode::Kept`] is refused unless
/// [`record`] connected to the fake.
pub fn finish(raw: &Raw, topic: &str, from: &str, made_by: &str, known: &Known, text: TextMode) -> Result<(Recording, Scrubbed), ScrubError> {
    if text == TextMode::Kept && !raw.fake {
        return Err(ScrubError { at: "the recorder".into(), why: KEEP_TEXT_REFUSED.into() });
    }
    let today = date(now_secs());
    let mut rec = Recording { header: Vec::new(), lines: raw.lines.clone() };
    rec.set("topic", topic);
    rec.set("from", from);
    rec.set("made-by", made_by);
    rec.set("recorded", &date(raw.t0));
    // Empty until the scrub is done: the source's text is never taken for
    // placeholders of an earlier scrub ([`already_scrubbed`]).
    rec.set("scrubbed", "");
    rec.set("text", text.header());
    rec.set("time-base", &TIME_BASE.to_string());
    rec.set("tried-against-real", "not yet");
    let mut known = known.clone();
    known.secrets.0.extend(raw.secrets.0.iter().cloned());
    let (mut out, n) = scrub(&rec, raw.t0, &known, text)?;
    out.set("scrubbed", &format!("{today}, scrub rules {SCRUB_RULES}"));
    Ok((out, n))
}

// ---------------------------------------------------------------------------
// Replaying

/// Play a recording as a command source: read the client's frames from
/// `input`, write the source's to `out`, one per line, in the recorded
/// order. Each recorded `>` frame waits for the client's frame with the
/// same topic and event, and the refs of the replies after it are the
/// client's. Times are moved to this clock. After the last frame it keeps
/// the line open until `input` ends, and answers what the client asks: a
/// `read` with `replayed N frames` (a test's barrier: every push was written
/// before it), anything else with an error `not in the recording`. A frame
/// that came while a `>` frame was awaited is answered then too.
pub fn replay(rec: &Recording, input: impl BufRead, mut out: impl Write) -> std::io::Result<()> {
    let base = rec.get("time-base").and_then(|b| b.parse::<f64>().ok()).unwrap_or(TIME_BASE as f64);
    let shift = now_secs() - base;
    let mut refs: BTreeMap<String, String> = BTreeMap::new();
    let mut later: Vec<Frame> = Vec::new();
    let mut input = input.lines();
    let mut sent = 0usize;
    for l in &rec.lines {
        match l.dir {
            Dir::Sent => loop {
                let Some(line) = input.next() else { return Ok(()) };
                let Ok(f) = Frame::decode(&line?) else { continue };
                if f.topic == l.topic() && f.event == l.event() {
                    let a = l.frame.as_array();
                    for (i, got) in [(0usize, &f.join_ref), (1, &f.r#ref)] {
                        if let (Some(rec_ref), Some(got)) = (a.and_then(|a| a.get(i)).and_then(ref_text), got) {
                            refs.insert(rec_ref, got.clone());
                        }
                    }
                    break;
                }
                later.push(f);
            },
            Dir::Got => {
                let mut frame = l.frame.clone();
                if let Some(a) = frame.as_array_mut() {
                    for slot in a.iter_mut().take(2) {
                        if let Some(r) = ref_text(slot).and_then(|r| refs.get(&r)) {
                            *slot = Value::String(r.clone());
                        }
                    }
                    if let Some(p) = a.get_mut(4) {
                        shift_times(p, shift);
                    }
                }
                writeln!(out, "{frame}")?;
                out.flush()?;
                sent += 1;
            }
        }
    }
    let answer = |f: &Frame, out: &mut dyn Write| -> std::io::Result<()> {
        if f.r#ref.is_none() || f.event == "phx_reply" {
            return Ok(());
        }
        let r = match f.event.as_str() {
            "read" => Frame::reply_to(f, "ok", json!({ "text": format!("replayed {sent} frames") })),
            "heartbeat" | "phx_leave" => Frame::reply_to(f, "ok", json!({})),
            _ => Frame::reply_to(f, "error", json!({ "reason": "not in the recording" })),
        };
        writeln!(out, "{}", r.encode())?;
        out.flush()
    };
    for f in later {
        answer(&f, &mut out)?;
    }
    for line in input {
        if let Ok(f) = Frame::decode(&line?) {
            answer(&f, &mut out)?;
        }
    }
    Ok(())
}

fn ref_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(lines: &[(&str, Value)]) -> Recording {
        let mut r = Recording::default();
        r.set("topic", "queue");
        r.set("time-base", &TIME_BASE.to_string());
        for (d, f) in lines {
            r.lines.push(Line { dir: if *d == ">" { Dir::Sent } else { Dir::Got }, frame: f.clone() });
        }
        r
    }

    fn push(payload: Value) -> Recording {
        rec(&[("<", json!([null, null, "queue", "item", payload]))])
    }

    /// `r` with the `scrubbed` header [`finish`] writes after its scrub.
    fn marked(mut r: Recording) -> Recording {
        r.set("scrubbed", &format!("2027-01-15, scrub rules {SCRUB_RULES}"));
        r
    }

    fn scrubbed(payload: Value) -> Value {
        let (r, _) = scrub(&push(payload), TIME_BASE as f64, &Known::none(), TextMode::Kept).unwrap();
        r.lines[0].frame[4].clone()
    }

    fn stops(payload: Value) -> ScrubError {
        scrub(&push(payload), TIME_BASE as f64, &Known::none(), TextMode::Kept).unwrap_err()
    }

    #[test]
    fn a_recording_reads_back_as_it_was_written_with_sorted_keys() {
        let r =
            rec(&[(">", json!(["1", "1", "queue", "phx_join", {}])), ("<", json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"z": 1, "a": [true, null]}}]))]);
        let text = r.to_text();
        assert!(text.starts_with(MAGIC));
        assert!(text.contains(r#"< ["1","1","queue","phx_reply",{"response":{"a":[true,null],"z":1},"status":"ok"}]"#), "{text}");
        assert_eq!(Recording::parse(&text).unwrap(), r);
        assert!(Recording::parse("# something else\n").is_err());
        assert!(Recording::parse(&format!("{MAGIC}\n< [1,2]\n")).unwrap_err().contains("line 2"));
        assert!(Recording::parse(&format!("{MAGIC}\n? []\n")).is_err());
    }

    #[test]
    fn known_secret_fields_are_redacted_and_unknown_ones_stop_the_recording() {
        assert_eq!(
            scrubbed(json!({"token": "abc", "authorization": "x", "tokens": {"in": 3, "out": 4}, "tokens_in": 5})),
            json!({"token": "<scrubbed>", "authorization": "<scrubbed>", "tokens": {"in": 3, "out": 4}, "tokens_in": 5})
        );
        let e = stops(json!({"item": {"session_token": "abc"}}));
        assert_eq!(e.at, "line 1: payload.item.session_token");
        assert!(!e.to_string().contains("abc"), "the value is never in the error: {e}");
        assert!(stops(json!({"x": {"oauth": {"code": "q"}}})).at.ends_with(".oauth"));
        // A number, a boolean, null are not secrets.
        assert_eq!(scrubbed(json!({"auth_required": true, "token_count": 3})), json!({"auth_required": true, "token_count": 3}));
    }

    #[test]
    fn text_shaped_like_a_token_stops_the_recording() {
        for t in ["ghp_0123456789abcdef", "sk-abcdefghij", "eyJhbGciOiJIUzI1NiJ9.e30.x", "Bearer abc", "see https://me:pw@example.com/x", "k=Zq8XwP2mN5vB7cR1tY4uI0oLp"] {
            assert!(scrub(&push(json!({"body": t})), TIME_BASE as f64, &Known::none(), TextMode::Kept).is_err(), "{t}");
        }
        // Ids, hex shas, uuids and ordinary words pass.
        let ok = json!({"id": "item/01JD8M3Q7ZAbcdefGhijk9", "commit": "0123456789abcdef0123456789abcdef01234567", "body": "a1b2c3d4-e5f6-7081-92a3-b4c5d6e7f809 portal-review-database-interactive"});
        assert_eq!(scrubbed(ok.clone()), ok);
        assert!(stops(json!({"topic_id": "ghp_0123456789abcdef"})).why.contains("token"), "a token prefix stops even in an id field");
    }

    #[test]
    fn people_and_machines_become_pseudonyms_everywhere_they_appear() {
        let p = scrubbed(json!({
            "filer": "nick", "queue_owner": "nick", "author": "agent", "requested_by_id": "nick@corp.example",
            "approved_by": "sam", "host": "netc-man-agents-1", "origin": "box/t7", "askers": ["sam", "owner"],
            "title": "nick asked sam to step in on netc-man-agents-1; mail nick@corp.example, or nickel"
        }));
        assert!(p["filer"].as_str().unwrap().starts_with("person-") && p["filer"] != p["approved_by"]);
        assert_eq!(p["queue_owner"], p["filer"]);
        assert_eq!(p["author"], "agent", "a role is kept");
        assert_eq!(p["askers"], json!([p["approved_by"].clone(), "owner"]));
        assert!(p["host"].as_str().unwrap().starts_with("host-") && p["origin"].as_str().unwrap().starts_with("host-"));
        let title = p["title"].as_str().unwrap();
        assert!(!title.contains("nick ") && !title.contains("sam") && !title.contains("netc-man") && !title.contains("corp.example"), "{title}");
        assert!(title.contains("nickel"), "only whole words: {title}");
    }

    #[test]
    fn paths_ports_tailnet_names_and_words_of_this_computer_are_replaced() {
        let mut known = Known::none();
        known.add("rohan", "host");
        let (r, _) = scrub(
            &push(json!({"cwd": "/Users/nick/Workspace/x", "text": "in /home/sam/a and /tmp/bg-XYZ/hc.sock, /var/folders/ab/T/x; ws://127.0.0.1:53121/desk on rohan.tailb22a98.ts.net (rohan)"})),
            TIME_BASE as f64,
            &known,
            TextMode::Kept,
        )
        .unwrap();
        let p = &r.lines[0].frame[4];
        assert_eq!(p["cwd"], "/home/user/Workspace/x");
        assert_eq!(p["text"], "in /home/user/a and /tmp/scrubbed, /tmp/scrubbed; ws://127.0.0.1:0/desk on host.example.ts.net (host)");
    }

    #[test]
    fn times_move_to_the_base_and_back_to_the_replay_clock() {
        let t0 = 1_767_000_000.0;
        let (r, n) = scrub(
            &push(json!({"created_at": 1_766_999_000, "deadline": 1_767_000_060.5, "seq": 1_767_000_000u64, "deadline_remaining_s": 60, "pid": 4242})),
            t0,
            &Known::none(),
            TextMode::Kept,
        )
        .unwrap();
        let p = &r.lines[0].frame[4];
        assert_eq!(p["created_at"], json!(TIME_BASE - 1000));
        assert_eq!(p["deadline"], json!(TIME_BASE as f64 + 60.5));
        assert_eq!(p["seq"], json!(1_767_000_000u64), "only time keys move");
        assert_eq!(p["deadline_remaining_s"], json!(60));
        assert_eq!(p["pid"], json!(0));
        assert_eq!(n.times, 2);
        let mut back = p.clone();
        shift_times(&mut back, 100.0);
        assert_eq!(back["created_at"], json!(TIME_BASE - 900));
    }

    #[test]
    fn scrubbing_a_scrubbed_recording_changes_nothing() {
        let raw = rec(&[
            (">", json!(["1", "1", "queue", "phx_join", {}])),
            (
                "<",
                json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"items": [{"id": "item/a", "filer": "zed", "origin": "m1/t2", "created_at": 1_767_000_000, "why": "zed said /Users/zed/x"}]}}]),
            ),
            ("<", json!([null, null, "queue", "item", {"item": {"id": "item/b", "filer": "amy", "author": "zed", "token": "q"}}])),
        ]);
        let once = marked(scrub(&raw, 1_767_000_100.0, &Known::none(), TextMode::Kept).unwrap().0);
        let (twice, n) = scrub(&once, TIME_BASE as f64, &Known::none(), TextMode::Kept).unwrap();
        assert_eq!(twice, once);
        assert_eq!(n, Scrubbed::default(), "nothing counted as changed");
        assert_eq!(Recording::parse(&once.to_text()).unwrap(), once);
    }

    #[test]
    fn the_replay_answers_with_the_clients_refs_and_keeps_the_line_open() {
        let r = rec(&[
            (">", json!(["1", "1", "queue", "phx_join", {}])),
            ("<", json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"items": [{"id": "item/a", "created_at": TIME_BASE}]}}])),
            ("<", json!([null, null, "queue", "item", {"item": {"id": "item/b"}}])),
        ]);
        // The client joins with ref 7, asks to read before the join is
        // answered, and acts once after.
        let input = ["[\"7\",\"8\",\"queue\",\"read\",{\"node\":\"x\"}]", "[\"7\",\"7\",\"queue\",\"phx_join\",{}]", "[\"7\",\"9\",\"queue\",\"action\",{}]"].join("\n");
        let mut out = Vec::new();
        replay(&r, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Frame> = String::from_utf8(out).unwrap().lines().map(|l| Frame::decode(l).unwrap()).collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!((lines[0].join_ref.as_deref(), lines[0].r#ref.as_deref(), lines[0].event.as_str()), (Some("7"), Some("7"), "phx_reply"));
        let created = lines[0].payload.pointer("/response/items/0/created_at").and_then(Value::as_f64).unwrap();
        assert!((created - now_secs()).abs() < 5.0, "moved to now: {created}");
        assert_eq!(lines[1].event, "item");
        assert_eq!((lines[2].r#ref.as_deref(), lines[2].payload.pointer("/response/text")), (Some("8"), Some(&json!("replayed 2 frames"))));
        assert_eq!((lines[3].r#ref.as_deref(), lines[3].payload["status"].as_str()), (Some("9"), Some("error")));
    }

    #[test]
    fn dates_are_utc_days() {
        assert_eq!(date(0.0), "1970-01-01");
        assert_eq!(date(TIME_BASE as f64), "2027-01-15");
        assert_eq!(date(1_798_761_600.0), "2027-01-01");
    }

    fn why(payload: Value) -> String {
        stops(payload).why
    }

    /// The review's probes: each stopped nothing before.
    #[test]
    fn a_token_inside_a_url_or_after_a_separator_stops_the_recording() {
        for t in [
            "https://desk.example/x?token=Zq8XwP2mN5vB7cR1tY4uI0",
            "see https://x.example/?a=1&access_token=9f86d081884c7d659a2feaa0c55ad015",
            "token:ghp_0123456789abcdefghij",
            "header Authorization: Bearer 9f86d081884c7d65",
        ] {
            let e = stops(json!({"href": t}));
            assert_eq!(e.at, "line 1: payload.href", "{t}");
            assert!(!e.to_string().contains(t.split(['=', ':']).next_back().unwrap()), "the value is never in the error: {e}");
        }
    }

    /// Each rule on its own, where no other rule would stop the text.
    #[test]
    fn each_text_rule_stops_on_its_own() {
        // A prefix after a separator inside a fragment (the name `x` is not a secret's).
        assert!(why(json!({"body": "see x=ghp_0123456789abcdefghij"})).contains("(ghp_"));
        assert!(why(json!({"body": "at /api/xoxb-1111-2222-abc"})).contains("(xoxb-"));
        // A secret-named query parameter or pair, whatever its value, unless a number.
        for t in ["https://desk.example/x?token=abc", "then ?a=1&access_token=short", "password: hunter", r#"{"api_key": "xyz"}"#, "X-Api-Key=abc", "sig=abc"] {
            assert!(why(json!({"body": t})).contains("named like a secret"), "{t}");
        }
        assert_eq!(scrubbed(json!({"body": "max_tokens=5, tokens: 12"})), json!({"body": "max_tokens=5, tokens: 12"}));
        // A credential after `Bearer` or `Basic` in the middle of a text.
        assert!(why(json!({"body": "then send Bearer abcdefgh12 to it"})).contains("Bearer"));
        assert!(why(json!({"body": "use Basic dXNlcjpwYXNz now"})).contains("Basic"));
        assert!(why(json!({"body": "k\n-----BEGIN OPENSSH PRIVATE KEY-----"})).contains("PEM"));
        // A long lower-case hex run, or letters and digits, outside an id field.
        assert!(why(json!({"note": "9f86d081884c7d659a2feaa0c55ad015"})).contains("hex"));
        assert!(why(json!({"note": "was q8xwp2mn5vb7cr1ty4ui0olpkz then"})).contains("letters and digits"));
        let ids = json!({"record_id": "9f86d081884c7d659a2feaa0c55ad015", "commit_sha": "0123456789abcdef0123456789abcdef01234567", "run_id": "q8xwp2mn5vb7cr1ty4ui0olpkz"});
        assert_eq!(scrubbed(ids.clone()), ids, "the listed id fields keep their ids");
        assert!(why(json!({"build_id": "9f86d081884c7d659a2feaa0c55ad015"})).contains("hex"), "an id field not listed is checked");
    }

    #[test]
    fn more_secret_key_names_are_redacted_or_stop() {
        let p = scrubbed(
            json!({"key": "9f86", "pwd": "a", "Passphrase": "b", "sig": "c", "signature": "d", "JWT": "e", "X-Api-Key": "f", "x_api_key": "g", "apiKey": "h", "privateKey": "i"}),
        );
        for (k, v) in p.as_object().unwrap() {
            assert_eq!(v, "<scrubbed>", "{k}");
        }
        for k in ["sort_key", "url_sig", "db_pass", "db-passphrase", "userPwd", "id_jwt", "signing_blob"] {
            assert!(stops(json!({"x": {k: "plain"}})).why.contains("named like a secret"), "{k}");
        }
        // Under a person's key the rule still applies (only the key's own name exempts it).
        assert!(stops(json!({"owner": {"session_token": "x"}})).at.ends_with("owner.session_token"));
        // agent-desk's links keep their `key`; its text is still checked.
        let links = json!({"links": [{"key": "pr", "href": "https://github.com/example/app/pull/812"}]});
        assert_eq!(scrubbed(links.clone()), links);
        assert!(stops(json!({"links": [{"key": "ghp_0123456789abcdefghij"}]})).why.contains("token"));
    }

    #[test]
    fn object_keys_are_checked_and_scrubbed() {
        let e = stops(json!({"x": {"ghp_0123456789abcdefghij": 1}}));
        assert_eq!(e.at, "line 1: payload.x: a key");
        assert!(!e.to_string().contains("ghp_0123"), "the key is not named: {e}");
        assert!(stops(json!({"x": {"https://h.example/?token=abc": 1}})).why.contains("named like a secret"));
        let mut known = Known::none();
        known.add("rohan-laptop", "host");
        let (r, _) =
            scrub(&push(json!({"by_machine": {"rohan-laptop": {"n": 1}, "/Users/nick/x": 2}, "filer": "sam", "by_person": {"sam": 3}})), TIME_BASE as f64, &known, TextMode::Kept)
                .unwrap();
        let p = &r.lines[0].frame[4];
        assert_eq!(p["by_machine"], json!({"host": {"n": 1}, "/home/user/x": 2}));
        assert_eq!(p["by_person"], json!({"person-1": 3}), "a person found by a key rule, as a key");
        // Two keys that would become one stop rather than lose a value.
        let mut k2 = Known::none();
        k2.add("rohan", "host");
        assert!(scrub(&push(json!({"m": {"Rohan": 1, "host": 2}})), TIME_BASE as f64, &k2, TextMode::Kept).unwrap_err().why.contains("same once scrubbed"));
    }

    #[test]
    fn names_are_replaced_whatever_their_case() {
        let mut known = Known::none();
        known.add("rohan", "host");
        known.add("Zelda", "name");
        let (r, _) = scrub(
            &push(json!({"filer": "nick", "approved_by": "Sam", "title": "Nick asked NICK and sam; ROHAN and zelda; nickel and Rohanna stay"})),
            TIME_BASE as f64,
            &known,
            TextMode::Kept,
        )
        .unwrap();
        let p = &r.lines[0].frame[4];
        // Keys are walked sorted: `approved_by` (Sam) is person-1.
        assert_eq!(p["title"], json!("person-2 asked person-2 and person-1; host and name; nickel and Rohanna stay"));
        // `Nick` as a filer elsewhere is the same person.
        let p = scrubbed(json!({"a": {"filer": "nick"}, "b": {"filer": "Nick"}}));
        assert_eq!(p["a"]["filer"], p["b"]["filer"]);
    }

    /// A token used only in these tests: short, and none of its forms is
    /// caught by a shape rule, so the own-token rule is the one that stops.
    const OWN: &str = "lake~stone?";

    fn with_own() -> Known {
        let mut k = Known::none();
        k.add_secret(OWN);
        k
    }

    fn own_stop(text: &str) -> ScrubError {
        let r = rec(&[(">", json!(["1", "1", "queue", "phx_join", {}])), ("<", json!([null, null, "queue", "item", {"body": text}]))]);
        assert!(scrub(&r, TIME_BASE as f64, &Known::none(), TextMode::Kept).is_ok(), "only the own-token rule stops {text:?}");
        scrub(&r, TIME_BASE as f64, &with_own(), TextMode::Kept).unwrap_err()
    }

    #[test]
    fn the_endpoints_own_token_stops_the_recording_in_every_form() {
        for text in [
            "raw lake~stone? here",
            "ws://h.example/x?vsn=2.0.0&t=lake~stone%3F",
            "lower lake~stone%3f",
            // base64 of the token alone, standard (`printf 'lake~stone?' | base64`)
            "b bGFrZX5zdG9uZT8= c",
            // inside longer base64 at another alignment (`printf 'alake~stone?' | base64`), standard and URL-safe
            "YWxha2V+c3RvbmU/",
            "YWxha2V-c3RvbmU_",
        ] {
            let e = own_stop(text);
            assert_eq!(e.at, "line 2: payload.body", "{text}");
            assert!(e.why.contains("own token"), "{text}: {e}");
            let shown = e.to_string();
            assert!(!shown.contains("stone") && !shown.contains("c3RvbmU") && !shown.contains("bGFrZX5"), "no form of the token in the error: {shown}");
        }
        // In a key, in a topic, in the header.
        assert!(scrub(&push(json!({"x": {"lake~stone?": 1}})), TIME_BASE as f64, &with_own(), TextMode::Kept).unwrap_err().why.contains("own token"));
        let mut r = push(json!({}));
        r.set("from", "made with lake~stone?");
        let e = scrub(&r, TIME_BASE as f64, &with_own(), TextMode::Kept).unwrap_err();
        assert_eq!((e.at.as_str(), e.why.contains("own token")), ("the header", true));
        // Under a key it redacts, it is not written: no stop.
        assert!(scrub(&push(json!({"token": "lake~stone?"})), TIME_BASE as f64, &with_own(), TextMode::Kept).is_ok());
        assert!(!format!("{:?}", with_own()).contains("stone"), "Debug never shows it");
    }

    #[test]
    fn finish_looks_for_the_token_the_recorder_connected_with() {
        let mut secrets = Secrets::default();
        secrets.add(OWN);
        // Text kept (the fake): the token percent-encoded in a text.
        let lines = vec![Line { dir: Dir::Got, frame: json!([null, null, "queue", "item", {"body": "echo lake~stone%3F"}]) }];
        let raw = Raw { lines, t0: TIME_BASE as f64, secrets: secrets.clone(), fake: true };
        let e = finish(&raw, "queue", "a test", "the test", &Known::none(), TextMode::Kept).unwrap_err();
        assert!(e.why.contains("own token"), "{e}");
        // Text replaced: the token in hex in the header's `from` stops; in a
        // value, even under a kept key, it is replaced (not one of its values).
        let lines = vec![Line { dir: Dir::Got, frame: json!([null, null, "queue", "item", {"item": {"id": "item/a", "state": hex(OWN)}}]) }];
        let raw = Raw { lines, t0: TIME_BASE as f64, secrets, fake: false };
        let e = finish(&raw, "queue", &format!("a test {}", hex(OWN)), "the test", &Known::none(), TextMode::Replaced).unwrap_err();
        assert!(e.why.contains("own token") && e.at == "the header", "{e}");
        let (r, _) = finish(&raw, "queue", "a test", "the test", &Known::none(), TextMode::Replaced).unwrap();
        assert!(!r.to_text().contains(&hex(OWN)) && r.lines[0].frame[4]["item"]["state"].as_str().is_some_and(|s| s.starts_with("text-")));
    }

    #[test]
    fn base64_matches_the_standard_encoding() {
        assert_eq!(base64(b"hello", B64_STD), "aGVsbG8");
        assert_eq!(base64(b"alake~stone?", B64_STD), "YWxha2V+c3RvbmU/");
        assert_eq!(base64(b"alake~stone?", B64_URL), "YWxha2V-c3RvbmU_");
    }

    #[test]
    fn what_the_source_sent_is_cleaned_before_it_is_printed() {
        assert_eq!(clean("join \u{1b}[31mrefused\u{202e}x\n"), "join [31mrefusedx");
        let mut s = Secrets::default();
        s.add(OWN);
        assert!(!shown("reason: lake~stone?", &s).contains("stone"));
        assert!(!shown("reason: LAKE~STONE%253F", &s).contains("STONE"), "decoded first, any case");
        let e = stops(json!({"x\u{1b}]0;t\u{7}": {"session_token": "abc"}}));
        assert!(!e.to_string().contains('\u{1b}'), "{e}");
    }

    // --- The default mode: text replaced but the keep-list -----------------

    fn hex(s: &str) -> String {
        s.bytes().map(|b| format!("{b:02x}")).collect()
    }

    /// One frame of `topic`, scrubbed with text replaced.
    fn replaced_frame(topic: &str, frame: Value, known: &Known) -> Result<(Value, Scrubbed), ScrubError> {
        let mut r = Recording::default();
        r.set("topic", topic);
        r.lines.push(Line { dir: Dir::Got, frame });
        scrub(&r, TIME_BASE as f64, known, TextMode::Replaced).map(|(r, n)| (r.lines[0].frame.clone(), n))
    }

    fn replaced(topic: &str, event: &str, payload: Value) -> Value {
        replaced_frame(topic, json!([null, null, topic, event, payload]), &Known::none()).unwrap().0[4].clone()
    }

    #[test]
    fn by_default_every_text_is_replaced_but_the_keep_lists_fields() {
        let p = replaced(
            "queue",
            "item",
            json!({"item": {
                "id": "item/01JD8M3Q7Z", "item_id": "01JD8M3Q7Z", "title": "Drop the legacy invoices table?", "state": "open", "urgency": "urgent",
                "filer": "nick", "queue_owner": "Nick", "acting_for": "agent", "recommended": "Keep read-only",
                "options": [{"label": "Keep read-only", "recommended": true}, {"label": "Drop it", "recommended": false}],
                "attention": {"reason": "urgent", "text": "Drop it?"}, "actions": ["answer"], "blocks": "", "blocks_orchestrator": true,
                "created_at": 1_799_990_000, "messages": [{"kind": "question", "author": "nick", "body": "which one, Alice?"}],
                "by_person": {"Alice Smith": {"state": "asked"}}, "links": [{"key": "pr", "href": "https://github.com/acme/secret-repo/pull/1"}]
            }}),
        );
        let it = &p["item"];
        // The keep-list's fields, as sent.
        assert_eq!(
            (&it["state"], &it["urgency"], &it["attention"]["reason"], &it["actions"], &it["messages"][0]["kind"]),
            (&json!("open"), &json!("urgent"), &json!("urgent"), &json!(["answer"]), &json!("question"))
        );
        // Numbers, booleans, empty texts and roles stay.
        assert_eq!((&it["blocks_orchestrator"], &it["created_at"], &it["blocks"], &it["acting_for"]), (&json!(true), &json!(1_799_990_000), &json!(""), &json!("agent")));
        // Everything else is a placeholder; equal values stay equal and references match.
        assert!(it["title"].as_str().unwrap().starts_with("text-"), "{it}");
        assert_eq!(it["id"], json!(format!("item/{}", it["item_id"].as_str().unwrap())), "an id keeps its kind and matches the bare id");
        assert!(it["filer"].as_str().unwrap().starts_with("person-") && it["filer"] == it["queue_owner"] && it["messages"][0]["author"] == it["filer"]);
        assert_eq!(it["recommended"], it["options"][0]["label"]);
        assert_ne!(it["options"][0]["label"], it["options"][1]["label"]);
        // A key the protocol does not have is replaced, and all under it.
        let text = p.to_string();
        for gone in ["legacy", "nick", "Nick", "Alice", "by_person", "acme", "asked", "Drop", "01JD8M3Q7Z", "pr\""] {
            assert!(!text.contains(gone), "{gone} stayed: {text}");
        }
        assert!(it.as_object().unwrap().keys().any(|k| k.starts_with("key-")), "{it}");
    }

    #[test]
    fn the_keep_list_is_per_protocol_and_keeps_only_its_values() {
        let p = replaced(
            "deploys",
            "target",
            json!({"target": {"environment": "production", "urgency": "urgent", "state": "has spaces in it", "reason": "failed", "attention": {"reason": "failed"}}}),
        );
        let t = &p["target"];
        assert_eq!(t["environment"], "production", "a deploys field, kept in deploys");
        assert!(
            t.get("urgency").is_none() && t.as_object().unwrap().iter().any(|(k, v)| k.starts_with("key-") && v.as_str().is_some_and(|s| s.starts_with("text-"))),
            "a desk field is not a deploys field: key and value replaced: {t}"
        );
        assert!(t["state"].as_str().unwrap().starts_with("text-"), "a kept field's value outside its set is replaced");
        assert!(t["reason"].as_str().unwrap().starts_with("text-"), "`reason` is kept only under `attention`");
        assert_eq!(t["attention"]["reason"], "failed");
        // A word of this computer in a kept field is not one of its values: replaced.
        let mut known = Known::none();
        known.add("quillon", "user");
        let (f, _) = replaced_frame("queue", json!([null, null, "queue", "item", {"item": {"state": "quillon"}}]), &known).unwrap();
        assert!(f[4]["item"]["state"].as_str().unwrap().starts_with("text-"));
    }

    #[test]
    fn unknown_events_topics_and_refs_are_replaced() {
        let (f, _) = replaced_frame("queue", json!(["x9", "12", "queue", "secret_event", {"title": "hi", "state": "open"}]), &Known::none()).unwrap();
        assert_eq!((&f[1], &f[2]), (&json!("12"), &json!("queue")), "digit refs and the joined topic stay");
        assert!(f[0].as_str().unwrap().starts_with("text-") && f[3].as_str().unwrap().starts_with("event-"), "{f}");
        let p = f[4].as_object().unwrap();
        assert!(p.keys().all(|k| k.starts_with("key-")) && p.values().all(|v| v.as_str().is_some_and(|s| s.starts_with("text-"))), "in an unknown event all is replaced: {f}");
        let (f, _) = replaced_frame("fleet", json!([null, null, "run:d4e5f607", "event", {"run_id": "d4e5f607"}]), &Known::none()).unwrap();
        assert_eq!(f[2], json!(format!("run:{}", f[4]["run_id"].as_str().unwrap())), "{f}");
        let (f, _) = replaced_frame("fleet", json!([null, null, "elsewhere", "run", {}]), &Known::none()).unwrap();
        assert!(f[2].as_str().unwrap().starts_with("topic-"));
    }

    #[test]
    fn replacing_a_replaced_recording_changes_nothing() {
        let mut raw = rec(&[
            (">", json!(["1", "1", "queue", "phx_join", {}])),
            (
                "<",
                json!(["1", "1", "queue", "phx_reply", {"status": "ok", "response": {"source": {"name": "desk"}, "items": [{"id": "item/a", "title": "text-2", "filer": "zed", "origin": "m1/t2", "created_at": 1_767_000_000, "extra": {"k": "v"}}]}}]),
            ),
            ("<", json!([null, null, "queue", "item", {"item": {"id": "item/b", "title": "other", "filer": "amy", "token": "q", "state": "open"}}])),
        ]);
        raw.set("topic", "queue");
        let (once, n1) = scrub(&raw, 1_767_000_100.0, &Known::none(), TextMode::Replaced).unwrap();
        assert!(n1.replaced > 0 && n1.persons == 2 && n1.hosts == 1 && n1.redacted == 1, "{n1:?}");
        let title = |r: &Recording, i: usize, j: &str| r.lines[i].frame[4].pointer(j).cloned().unwrap();
        assert_ne!(title(&once, 1, "/response/items/0/title"), "text-2", "in a fresh recording a text shaped like a placeholder is the source's: replaced");
        let once = marked(once);
        let (twice, n) = scrub(&once, TIME_BASE as f64, &Known::none(), TextMode::Replaced).unwrap();
        assert_eq!(twice, once);
        assert_eq!(n, Scrubbed::default(), "nothing counted as changed");
    }

    // --- The second review's probes: each passed before ----------------------

    fn stops_with(text: &str, rule: &str) {
        let e = stops(json!({"url": text}));
        assert!(e.why.contains(rule), "{text}: {e}");
        assert!(!e.to_string().contains(text), "the value is never in the error: {e}");
    }

    #[test]
    fn a_percent_encoded_token_in_a_url_stops() {
        stops_with("https://h.example/?q=wJalrX%2FUtnFEM%2FK7MDENG%2FbPxRfi%2BCYEXAM%2FPLEKEY", "mixed case");
    }

    #[test]
    fn a_percent_encoded_token_prefix_stops() {
        stops_with("https://h.example/?q=%67hp_aB3dE5fG7hJ9", "(ghp_");
    }

    #[test]
    fn a_double_percent_encoded_token_prefix_stops() {
        stops_with("https://h.example/?q=%2567hp_aB3dE5", "(ghp_");
    }

    #[test]
    fn a_secret_pair_inside_escaped_json_stops() {
        stops_with(r#"{"cfg":"{\"token\":\"hunter2hunter2\"}"}"#, "named like a secret");
        stops_with(r#"{"cfg":"{\"password\":\"hunter2\"}"}"#, "named like a secret");
        assert!(secret_pair(r#"{\"token\":\"hunter2hunter2\"}"#), "the pair rule reads past the backslashes on its own too");
    }

    /// The endpoint's token in a form of the second review; `at` is where it stops.
    fn own_form_stops(payload: Value) {
        let r = push(payload.clone());
        assert!(scrub(&r, TIME_BASE as f64, &Known::none(), TextMode::Kept).is_ok(), "only the own-token rule stops {payload}");
        let e = scrub(&r, TIME_BASE as f64, &with_own(), TextMode::Kept).unwrap_err();
        assert!(e.why.contains("own token"), "{payload}: {e}");
        assert!(!e.to_string().to_ascii_lowercase().contains("stone") && !e.to_string().contains(&hex(OWN)), "{e}");
    }

    #[test]
    fn the_own_token_in_hex_stops_even_under_an_id_field() {
        own_form_stops(json!({"digest": hex(OWN)}));
    }

    #[test]
    fn the_own_token_in_upper_case_hex_stops_under_id() {
        own_form_stops(json!({"id": hex(OWN).to_ascii_uppercase()}));
    }

    #[test]
    fn the_own_token_split_by_a_zero_width_character_stops() {
        own_form_stops(json!({"body": "lake\u{200B}~stone?"}));
        own_form_stops(json!({"id": "lake~\u{2060}stone?"}));
        own_form_stops(json!({"body": "lake~st\n   one?"}));
    }

    #[test]
    fn the_own_token_in_another_case_stops() {
        own_form_stops(json!({"body": "LAKE~STONE?"}));
        own_form_stops(json!({"body": "Lake~Stone%3f"}));
    }

    #[test]
    fn the_own_token_is_looked_for_in_the_whole_line_not_per_field() {
        // The default mode writes as sent only protocol keys, the keep-list's
        // fixed values, the joined topic and known events: none can hold it.
        // In a kept field it is not one of the values, so it is replaced;
        // what the owner wrote in the header is looked at whole.
        let (f, _) = replaced_frame("queue", json!([null, null, "queue", "item", {"item": {"state": "open"}}]), &with_own()).unwrap();
        assert_eq!(f[4]["item"]["state"], "open");
        let (f, _) = replaced_frame("queue", json!([null, null, "queue", "item", {"item": {"state": hex(OWN).to_ascii_uppercase()}}]), &with_own()).unwrap();
        assert!(f[4]["item"]["state"].as_str().is_some_and(|s| s.starts_with("text-")), "{f}");
        let mut r = push(json!({}));
        r.set("from", &format!("made with {}", hex(OWN)));
        assert_eq!(scrub(&r, TIME_BASE as f64, &with_own(), TextMode::Replaced).unwrap_err().at, "the header");
    }

    #[test]
    fn canonical_forms_decode_round_after_round() {
        let f = canonical_forms("%2567");
        assert!(f.contains(&"%67".to_string()) && f.contains(&"g".to_string()), "{f:?}");
        assert!(canonical_forms(r#"{\"a\":\"bA\"}"#).contains(&r#"{"a":"bA"}"#.to_string()));
        assert!(canonical_forms("a\u{200B}b\u{7}c").contains(&"abc".to_string()));
        assert!(canonical_forms("ab\r\n   cd ef").contains(&"abcd ef".to_string()));
        assert_eq!(canonical_forms("plain words"), ["plain words"]);
        // Bounded: each round decodes one level.
        let deep = (0..20).fold("g".to_string(), |s, _| s.replace('%', "%25").replacen('g', "%67", 1));
        assert!(canonical_forms(&deep).len() <= 1 + 8 * 4);
    }

    // --- The third review's probes: each value was written as sent before ---

    /// After the default scrub of one frame: the value at each pointer is a
    /// placeholder, and none of `words` is anywhere in what is written.
    fn replaced_at(topic: &str, event: &str, payload: Value, pointers: &[&str], words: &[&str]) {
        let p = replaced(topic, event, payload);
        for ptr in pointers {
            let v = p.pointer(ptr).and_then(Value::as_str).unwrap_or_else(|| panic!("{ptr}: {p}"));
            assert!(placeholder(v), "{topic} {event} {ptr} = {v}: written as sent");
        }
        let text = p.to_string();
        for w in words {
            assert!(!text.contains(w), "{w} was written: {text}");
        }
    }

    const NAMES: [&str; 3] = ["JaneDoe", "Jane.Doe", "acme-corp-customer"];

    #[test]
    fn a_name_in_an_items_status_state_kind_actions_or_urgency_is_replaced() {
        for name in NAMES {
            replaced_at(
                "queue",
                "item",
                json!({"item": {"status": name, "state": name, "kind": name, "actions": [name], "urgency": name}}),
                &["/item/status", "/item/state", "/item/kind", "/item/actions/0", "/item/urgency"],
                &[name],
            );
        }
    }

    #[test]
    fn a_name_as_an_attention_reason_is_replaced() {
        for (topic, event) in [("queue", "item"), ("fleet", "run"), ("deploys", "deployment"), ("deploys", "target")] {
            for name in NAMES {
                replaced_at(topic, event, json!({event: {"attention": {"reason": name}}}), &[&format!("/{event}/attention/reason")], &[name]);
            }
        }
    }

    #[test]
    fn a_name_as_a_runs_outcome_or_trigger_kind_is_replaced() {
        for name in NAMES {
            replaced_at("fleet", "run", json!({"run": {"outcome": name, "trigger_kind": name}}), &["/run/outcome", "/run/trigger_kind"], &[name]);
        }
    }

    #[test]
    fn a_customer_name_in_a_deploys_field_is_replaced() {
        let c = "acme-customer-prod";
        replaced_at(
            "deploys",
            "target",
            json!({"target": {"environment": c, "category": c, "deployment_kind": c, "request_kind": c, "promotion_action": c}}),
            &["/target/environment", "/target/category", "/target/deployment_kind", "/target/request_kind", "/target/promotion_action"],
            &[c],
        );
        // And at each field's own place.
        replaced_at(
            "deploys",
            "deployment",
            json!({"deployment": {"deployment_kind": c, "steps": [{"category": c, "state": c}]}}),
            &["/deployment/deployment_kind", "/deployment/steps/0/category", "/deployment/steps/0/state"],
            &[c],
        );
        replaced_at("deploys", "request", json!({"request": {"request_kind": c}}), &["/request/request_kind"], &[c]);
        replaced_at("deploys", "promotion", json!({"promotion": {"promotion_action": c}}), &["/promotion/promotion_action"], &[c]);
    }

    #[test]
    fn a_short_secret_in_a_kept_field_is_replaced() {
        for s in ["hunter2hunter2", "aB3dE5gH7jK9mN1p"] {
            replaced_at("queue", "item", json!({"item": {"state": s}}), &["/item/state"], &[s]);
            replaced_at("deploys", "deployment", json!({"deployment": {"state": s}}), &["/deployment/state"], &[s]);
        }
    }

    #[test]
    fn the_own_token_split_by_a_dot_in_a_kept_field_is_replaced() {
        let token = "Zq8XwP2mN5vB7cR1tY4uI0oLpK";
        let mut known = Known::none();
        known.add_secret(token);
        let (f, _) = replaced_frame("queue", json!([null, null, "queue", "item", {"item": {"state": "Zq8XwP2mN5vB.7cR1tY4uI0oLpK"}}]), &known).unwrap();
        assert!(f[4]["item"]["state"].as_str().is_some_and(placeholder), "{f}");
        for part in ["Zq8XwP2mN5vB", "7cR1tY4uI0oLpK"] {
            assert!(!f.to_string().contains(part), "{f}");
        }
    }

    #[test]
    fn a_kept_key_in_another_structure_is_replaced_even_with_a_known_value() {
        replaced_at(
            "queue",
            "item",
            json!({"status": "ok", "item": {"links": [{"state": "open"}], "form": {"status": "ok", "kind": "question"}, "options": [{"kind": "reply"}], "answer": {"form": {"kind": "question"}}}}),
            &["/status", "/item/links/0/state", "/item/form/status", "/item/form/kind", "/item/options/0/kind", "/item/answer/form/kind"],
            &[],
        );
        // In the join's reply too; only the reply's own `status` is kept.
        let p = replaced("queue", "phx_reply", json!({"status": "ok", "response": {"items": [{"links": [{"state": "open"}], "form": {"status": "ok"}, "state": "open"}]}}));
        assert_eq!((&p["status"], &p["response"]["items"][0]["state"]), (&json!("ok"), &json!("open")));
        for ptr in ["/response/items/0/links/0/state", "/response/items/0/form/status"] {
            assert!(p.pointer(ptr).and_then(Value::as_str).is_some_and(placeholder), "{ptr}: {p}");
        }
    }

    #[test]
    fn source_text_shaped_like_a_placeholder_is_replaced() {
        replaced_at("queue", "item", json!({"item": {"title": "text-15551234567", "filer": "person-15551234567"}}), &["/item/title", "/item/filer"], &["15551234567"]);
        // Only a recording already scrubbed keeps its placeholders.
        let mut r = push(json!({"item": {"title": "text-15551234567"}}));
        let fresh = scrub(&r, TIME_BASE as f64, &Known::none(), TextMode::Replaced).unwrap().0;
        assert_ne!(fresh.lines[0].frame[4]["item"]["title"], "text-15551234567");
        r = marked(r);
        assert!(already_scrubbed(&r));
        let again = scrub(&r, TIME_BASE as f64, &Known::none(), TextMode::Replaced).unwrap().0;
        assert_eq!(again.lines[0].frame[4]["item"]["title"], "text-15551234567");
    }

    /// `{"a": {"b": [v]}}` for `a.b[]`.
    fn nest(path: &str, v: &str) -> Value {
        path.rsplit('.').fold(json!(v), |inner, seg| match seg.strip_suffix("[]") {
            Some(k) => json!({ k: [inner] }),
            None => json!({ seg: inner }),
        })
    }

    /// `/a/b/0` for `a.b[]`.
    fn pointer(path: &str) -> String {
        path.split('.').map(|s| s.strip_suffix("[]").map_or_else(|| format!("/{s}"), |k| format!("/{k}/0"))).collect()
    }

    #[test]
    fn every_keep_list_entry_keeps_only_its_values_at_its_places() {
        for k in KEEP {
            assert!(!k.values.is_empty() && !k.from.is_empty(), "{}", k.field);
            for kind in k.kinds {
                let topic = match kind {
                    SourceKind::Fleet => "fleet",
                    SourceKind::Desk => "queue",
                    SourceKind::Deploys => "deploys",
                    SourceKind::Other => "elsewhere",
                };
                let places = match k.record {
                    None => vec![("phx_reply".to_string(), k.field.to_string())],
                    Some((list, push)) => vec![("phx_reply".to_string(), format!("response.{list}[].{}", k.field)), (push.to_string(), format!("{push}.{}", k.field))],
                };
                for (event, path) in places {
                    for v in k.values {
                        let p = replaced(topic, &event, nest(&path, v));
                        assert_eq!(p.pointer(&pointer(&path)), Some(&json!(v)), "{topic} {event} {path}: {v} kept: {p}");
                    }
                    let p = replaced(topic, &event, nest(&path, "JaneDoe"));
                    let got = p.pointer(&pointer(&path)).and_then(Value::as_str).unwrap_or_else(|| panic!("{topic} {event} {path}: {p}"));
                    assert!(placeholder(got), "{topic} {event} {path}: an unknown word was written: {p}");
                }
            }
        }
    }

    // --- Who may keep text, and the token's length ---------------------------

    fn cmd(argv: &[&str]) -> Endpoint {
        Endpoint::Command { argv: argv.iter().map(|s| s.to_string()).collect() }
    }

    #[test]
    fn keep_text_is_refused_for_anything_but_the_fake() {
        assert!(is_the_fake(&cmd(&["/nix/store/x/bin/bg-fake-source", "--desk", "--play", "--stdio"])));
        assert!(is_the_fake(&cmd(&["bg-fake-source", "--stdio"])));
        assert!(is_the_fake(&cmd(&["/x/bg-fake-source", "--deploys", "--stdio"])) && is_the_fake(&cmd(&["bg-fake-source", "--play", "--stdio"])));
        for not in [
            cmd(&["bg-fake-source", "--replay", "x.rec"]),
            cmd(&["/x/bg-fake-source", "--replay=f"]),
            cmd(&["/x/bg-fake-source", "--replay=f", "--stdio"]),
            cmd(&["/x/bg-fake-source", "--listen", "0.0.0.0:1", "--stdio"]),
            cmd(&["/x/bg-fake-source", "--play", "--desk", "--stdio"]),
            cmd(&["/x/bg-fake-source", "--desk", "--play"]),
            cmd(&["/x/bg-fake-source"]),
            cmd(&["ssh", "box", "bg-fake-source"]),
            cmd(&["/x/bg-fake-source-real"]),
            cmd(&[]),
        ] {
            assert!(!is_the_fake(&not), "{not:?}");
        }
        let local = Endpoint::Url { url: "ws://127.0.0.1:9/desk/socket/websocket".into(), token: None, bearer: false };
        assert!(!is_the_fake(&local), "a URL never is, even a local one");
        // The recorder refuses before it connects (nothing listens there: the error is the refusal).
        let e = record(&local, "queue", Duration::from_millis(50), None, TextMode::Kept).err().unwrap();
        assert!(e.contains("--keep-text is only for a recording of the fake"), "{e}");
        // And `finish` refuses what it was not told came from the fake.
        let raw = |fake| Raw {
            lines: vec![Line { dir: Dir::Got, frame: json!([null, null, "queue", "item", {"item": {"title": "t"}}]) }],
            t0: TIME_BASE as f64,
            secrets: Secrets::default(),
            fake,
        };
        let e = finish(&raw(false), "queue", "x", "y", &Known::none(), TextMode::Kept).unwrap_err();
        assert!(e.to_string().contains("--keep-text"), "{e}");
        let (kept, _) = finish(&raw(true), "queue", "x", "y", &Known::none(), TextMode::Kept).unwrap();
        assert_eq!((kept.get("text"), TextMode::of(&kept)), (Some(TextMode::Kept.header()), TextMode::Kept));
        assert_eq!(kept.lines[0].frame[4]["item"]["title"], "t");
        let (repl, _) = finish(&raw(false), "queue", "x", "y", &Known::none(), TextMode::Replaced).unwrap();
        assert_eq!(TextMode::of(&repl), TextMode::Replaced);
        assert_eq!(repl.lines[0].frame[4]["item"]["title"], "text-1");
    }

    #[test]
    fn a_token_shorter_than_the_minimum_is_refused_before_connecting() {
        let e =
            record(&Endpoint::Url { url: "ws://127.0.0.1:9/x".into(), token: Some("ab12cd".into()), bearer: false }, "queue", Duration::from_millis(50), None, TextMode::Replaced)
                .err()
                .unwrap();
        assert!(e.contains(&format!("shorter than {MIN_TOKEN} characters")) && !e.contains("ab12cd"), "{e}");
    }

    #[test]
    fn the_host_name_comes_without_starting_a_program() {
        assert!(host_name().is_some_and(|h| !h.is_empty()));
    }
}

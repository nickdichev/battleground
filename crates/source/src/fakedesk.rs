//! The fake's Desk side: agent-desk's decision queue (topic `queue`, Desk
//! source protocol v1), for tests, `bg-fake-source --desk` and the `desk`
//! screenshot scene. It answers as agent-desk's README specifies: the open
//! and sent-back items on join, `item` pushes after every change (the one
//! that makes an item terminal included), `read`, and `action` with
//! `answer`, `reply` (= `enqueue_job`) and `withdraw`.
//!
//! One fake serves one kind of actor ([`DeskActor`]): the person who owns
//! the queue (the Battleground app, no token), or the agent that filed the
//! items (`bgr` with a token). Each item's `actions` follow from that.

use serde_json::Value;

use crate::model::{ActionReply, AttentionInfo, Item, ItemAnswer, ItemLink, ItemMessage, ItemOption, Model, SourceInfo};

/// Who is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeskActor {
    /// The queue owner (no token, through Tailscale Serve): answers.
    Person,
    /// The agent that filed every item (a token): replies, withdraws.
    Agent,
}

/// The queue owner and the filing agent in the demo.
pub const OWNER: &str = "nick@example.com";
pub const FILER: &str = "orchestrator-7";

pub const ANSWER_FORMS: &[&str] = &["accept_recommendation", "choose_option", "own_words", "send_back", "close_stale", "decide_yourself"];

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// What `actor` may do on the item now.
pub fn actions_for(i: &Item, actor: DeskActor) -> Vec<String> {
    let mut v = Vec::new();
    match actor {
        DeskActor::Person if i.is_active() => v.push("answer"),
        DeskActor::Agent if i.state == "sent_back" => v.extend(["reply", "enqueue_job", "withdraw"]),
        DeskActor::Agent if i.state == "open" => v.push("withdraw"),
        _ => {}
    }
    v.into_iter().map(String::from).collect()
}

/// `attention` as agent-desk sets it: urgent, blocks an orchestrator, or a
/// deadline (the first that applies is the reason).
pub fn attention_for(i: &Item) -> Option<AttentionInfo> {
    if !i.is_active() {
        return None;
    }
    let mut facts = Vec::new();
    if i.urgency == "urgent" {
        facts.push("urgent");
    }
    if i.blocks_orchestrator {
        facts.push("blocks its orchestrator");
    }
    if i.deadline.is_some() || i.deadline_remaining_s.is_some() {
        facts.push("has a deadline");
    }
    let reason = if i.urgency == "urgent" {
        "urgent"
    } else if i.blocks_orchestrator {
        "blocks_orchestrator"
    } else if !facts.is_empty() {
        "deadline"
    } else {
        return None;
    };
    Some(AttentionInfo { reason: reason.into(), text: format!("{}: {}", i.title, facts.join(", ")), ..AttentionInfo::default() })
}

/// The derived fields again, after a change.
pub fn refresh(i: &mut Item, actor: DeskActor) {
    i.actions = actions_for(i, actor);
    i.attention = attention_for(i);
    i.updated_at = Some((now().floor() as u64).into());
}

#[allow(clippy::too_many_arguments, reason = "a fixture written as one call")]
fn item(
    id: &str,
    title: &str,
    urgency: &str,
    blocks_orch: bool,
    deadline_in: Option<f64>,
    age: f64,
    question: &str,
    options: &[(&str, Option<&str>)],
    recommended: usize,
    reason: &str,
    why: &str,
    blocks: &str,
) -> Item {
    let t = now();
    Item {
        id: format!("item/{id}"),
        item_id: id.into(),
        title: title.into(),
        state: "open".into(),
        queue_owner: OWNER.into(),
        acting_for: OWNER.into(),
        filer: FILER.into(),
        origin: "box/t7".into(),
        urgency: urgency.into(),
        blocks_orchestrator: blocks_orch,
        deadline: deadline_in.map(|d| ((t + d).floor() as u64).into()),
        question: question.into(),
        options: options
            .iter()
            .enumerate()
            .map(|(k, (l, d))| ItemOption { label: (*l).into(), detail: d.map(String::from), recommended: k == recommended, ..ItemOption::default() })
            .collect(),
        recommended: options.get(recommended).map(|(l, _)| (*l).into()),
        recommendation_reason: reason.into(),
        why: why.into(),
        blocks: blocks.into(),
        keeps_running: "the other workers".into(),
        created_at: Some(((t - age).floor() as u64).into()),
        updated_at: Some(((t - age).floor() as u64).into()),
        kind: "decision".into(),
        ..Item::default()
    }
}

/// The demo queue: an urgent item due soon that blocks an orchestrator, two
/// ordinary ones, one sent back to its agent, an FYI, a reminder pushed back
/// once and a decision snoozed for two hours.
pub fn desk_items() -> Vec<Item> {
    let mut v = vec![
        item(
            "01JD8M3Q7Z",
            "Drop the legacy invoices table?",
            "urgent",
            true,
            Some(14. * 60.),
            25. * 60.,
            "The migration can drop `legacy_invoices` (no reads in 90 days) or keep it read-only for another quarter. Which?",
            &[
                ("Drop it", Some("frees 41 GB; restore from the nightly backup if needed")),
                ("Keep read-only", Some("rename to legacy_invoices_ro, revoke writes")),
                ("Ask finance first", None),
            ],
            1,
            "Finance's year-end close may still read it; read-only costs nothing.",
            "The schema cleanup PR is waiting on this.",
            "orchestrator-7 and 3 workers",
        ),
        item(
            "01JD8N0K2A",
            "Which retry policy for the webhook sender?",
            "normal",
            false,
            None,
            2. * 3600.,
            "Webhook deliveries fail ~0.4% of the time. Exponential backoff to 1 h, or a fixed 3 × 30 s then dead-letter?",
            &[("Exponential to 1 h", None), ("3 × 30 s, then dead-letter", Some("simpler; the queue shows what failed"))],
            0,
            "Most failures are receivers restarting; an hour covers a deploy.",
            "",
            "",
        ),
        item(
            "01JD8P9X4C",
            "Rename `orders.state` to `orders.status`?",
            "low",
            false,
            None,
            26. * 3600.,
            "Every other table says `status`. The rename touches 31 files.",
            &[("Rename", None), ("Leave it", None)],
            1,
            "Churn for little gain; add a view alias if it confuses people.",
            "",
            "",
        ),
    ];
    let mut back = item(
        "01JD8Q1B7E",
        "Pin the Postgres minor version?",
        "normal",
        false,
        None,
        5. * 3600.,
        "The CI image floats on 17.x. Pin to 17.4?",
        &[("Pin 17.4", None), ("Keep floating", None)],
        0,
        "Two flaky runs last week were a minor bump.",
        "",
        "",
    );
    back.state = "sent_back".into();
    back.deadline_remaining_s = None;
    back.messages = vec![ItemMessage {
        kind: "question".into(),
        author: OWNER.into(),
        body: "Which runs flaked? Link them.".into(),
        at: Some(((now() - 3600.).floor() as u64).into()),
        ..ItemMessage::default()
    }];
    v.push(back);
    // agent-desk's attention queue: an FYI, a reminder the owner pushed back
    // once, and a decision snoozed for two hours (its `attention` still set,
    // as a source may send it). No `url`, as from an agent-desk before it:
    // the app makes the page's address from the socket's URL.
    let t = now();
    let mut fyi = item(
        "01JD8R2F9M",
        "Nightly restore drill passed",
        "normal",
        false,
        None,
        40. * 60.,
        "Restored last night's backup to a scratch instance in 11 min; row counts match production. Nothing to do.",
        &[],
        0,
        "",
        "",
        "",
    );
    fyi.kind = "fyi".into();
    fyi.keeps_running.clear();
    let mut reminder =
        item("01JD8S4H1K", "Check the canary dashboard", "low", false, None, 3. * 3600., "Before the 16:00 release: error rate and p99 on the canary.", &[], 0, "", "", "");
    reminder.kind = "reminder".into();
    reminder.keeps_running.clear();
    reminder.deferred_at = Some(((t - 30. * 60.).floor() as u64).into());
    let mut snoozed = item(
        "01JD8T6J3N",
        "Archive the 2024 audit logs?",
        "normal",
        true,
        None,
        6. * 3600.,
        "Move 2024's audit logs to cold storage (retrieval takes hours), or keep them hot until the audit closes?",
        &[("Archive now", None), ("Keep hot until the audit closes", None)],
        1,
        "The auditors asked for 2024 samples last week.",
        "",
        "",
    );
    snoozed.deferred_until = Some(((t + 2. * 3600.).floor() as u64).into());
    snoozed.deferred_at = Some(((t - 15. * 60.).floor() as u64).into());
    v.extend([fyi, reminder, snoozed]);
    v[0].links = vec![
        ItemLink { key: "pr".into(), value: "https://github.com/example/app/pull/812".into(), href: Some("https://github.com/example/app/pull/812".into()), ..ItemLink::default() },
        ItemLink { key: "table".into(), value: "legacy_invoices".into(), ..ItemLink::default() },
    ];
    v
}

/// A model holding `items`, as a Desk source's snapshot would.
pub fn desk_model(items: Vec<Item>, actor: DeskActor) -> Model {
    let mut m = Model { source: SourceInfo { name: "desk".into(), protocol: 1, ..SourceInfo::default() }, ..Model::default() };
    for mut i in items {
        i.actions = actions_for(&i, actor);
        i.attention = attention_for(&i);
        m.items.insert(i.id.clone(), i);
    }
    m
}

/// A new item for the demo to file while it plays.
pub fn filed_item(k: u64) -> Item {
    let questions = [
        (
            "Ship the feature flag to 10% today?",
            "normal",
            "Error rates on the canary are flat for 2 h. Go to 10%, or hold until Monday?",
            &[("Go to 10%", None), ("Hold until Monday", None)][..],
        ),
        (
            "Rotate the staging API keys now?",
            "urgent",
            "A key showed up in a CI log (masked, but in the raw artifact). Rotate now, or after the release at 16:00?",
            &[("Rotate now", Some("breaks 2 preview envs for ~10 min")), ("After the release", None)][..],
        ),
        ("Bump the Node base image?", "low", "node:22.12 → 22.14. No breaking changes in the notes.", &[("Bump", None), ("Wait for the next sprint", None)][..]),
    ];
    let (title, urgency, q, opts) = questions[(k as usize) % questions.len()];
    let deadline = (urgency == "urgent").then_some(10. * 60.);
    item(&format!("01JDPLAY{k:04}"), title, urgency, urgency == "urgent", deadline, 0., q, opts, 0, "The agent's guess; it has the context.", "", "")
}

fn reply(status: &str, message: impl Into<String>) -> ActionReply {
    ActionReply { status: status.into(), message: message.into(), ..ActionReply::default() }
}

fn text_arg<'a>(args: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| args.get(*k).and_then(Value::as_str)).map(str::trim).filter(|s| !s.is_empty())
}

/// An `action` on an item node, as agent-desk answers it. `Ok` with the
/// reply, and the item as it now is when it changed; `Err` for an unknown
/// node or action (an `error` reply).
pub fn act(m: &Model, actor: DeskActor, node: &str, action: &str, args: &Value) -> Result<(ActionReply, Option<Item>), String> {
    if !matches!(action, "answer" | "reply" | "enqueue_job" | "withdraw") {
        return Err(format!("unknown action {action:?}; one of answer, reply, enqueue_job, withdraw"));
    }
    let i = m.items.get(node).ok_or_else(|| format!("unknown node {node:?}"))?;
    if !i.has_action(action) {
        let why = match action {
            "answer" if actor == DeskActor::Agent => "an agent token never answers",
            "answer" => "the item is no longer open",
            "reply" | "enqueue_job" => "only an asking agent replies, and only while the item is sent back",
            _ => "only the filing agent withdraws, while the item is open or sent back",
        };
        return Ok((reply("refused", why), None));
    }
    let mut n = i.clone();
    let note = text_arg(args, &["text"]).map(String::from);
    let msg = match action {
        "answer" => {
            let form = args.get("form").and_then(Value::as_str).unwrap_or("");
            if !ANSWER_FORMS.contains(&form) {
                return Ok((reply("refused", format!("args.form is one of {}", ANSWER_FORMS.join(", "))), None));
            }
            if n.state == "sent_back" && !matches!(form, "close_stale" | "decide_yourself") {
                return Ok((reply("refused", "a sent-back item takes only close_stale or decide_yourself"), None));
            }
            if !n.is_decision() && !matches!(form, "close_stale" | "decide_yourself") {
                let what = if n.kind == "fyi" { "an FYI" } else { "a reminder" };
                return Ok((reply("refused", format!("{what} takes only close_stale or decide_yourself here; mark it done on the page")), None));
            }
            let ans = |form: &str, option: Option<String>, text: Option<String>| ItemAnswer {
                form: form.into(),
                option,
                text,
                by: Some(OWNER.into()),
                at: Some((now().floor() as u64).into()),
                ..ItemAnswer::default()
            };
            match form {
                "accept_recommendation" => {
                    n.state = "answered".into();
                    n.answer = Some(ans(form, n.recommended_option().map(|o| o.label.clone()), note));
                    "answered: the recommendation".to_string()
                }
                "choose_option" => {
                    let Some(o) = text_arg(args, &["option"]).filter(|o| n.options.iter().any(|x| x.label == *o)) else {
                        return Ok((reply("refused", format!("args.option is one of: {}", n.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>().join(", "))), None));
                    };
                    n.state = "answered".into();
                    n.answer = Some(ans(form, Some(o.into()), note));
                    format!("answered: {o}")
                }
                "own_words" => {
                    let Some(t) = note else { return Ok((reply("refused", "own_words needs args.text"), None)) };
                    n.state = "answered".into();
                    n.answer = Some(ans(form, None, Some(t)));
                    "answered in your words".to_string()
                }
                "send_back" => {
                    let Some(q) = text_arg(args, &["question", "text"]) else { return Ok((reply("refused", "send_back needs args.question"), None)) };
                    n.state = "sent_back".into();
                    if let Some(d) = n.deadline() {
                        n.deadline_remaining_s = Some(((d - now()).max(0.).floor() as u64).into());
                        n.deadline = None;
                    }
                    n.messages.push(ItemMessage {
                        kind: "question".into(),
                        author: OWNER.into(),
                        body: q.into(),
                        at: Some((now().floor() as u64).into()),
                        ..ItemMessage::default()
                    });
                    "sent back to the agent".to_string()
                }
                "close_stale" => {
                    n.state = "closed".into();
                    n.answer = Some(ans("stale", None, note));
                    "closed as stale".to_string()
                }
                _ => {
                    n.state = "closed".into();
                    n.answer = Some(ans("decide_yourself", None, note));
                    "closed: the agent decides".to_string()
                }
            }
        }
        "reply" | "enqueue_job" => {
            let Some(t) = text_arg(args, &["message", "text"]) else { return Ok((reply("refused", "reply needs args.message"), None)) };
            n.state = "open".into();
            if let Some(left) = n.deadline_remaining_s.take().and_then(|l| l.as_f64()) {
                n.deadline = Some(((now() + left).floor() as u64).into());
            }
            n.messages.push(ItemMessage { kind: "reply".into(), author: FILER.into(), body: t.into(), at: Some((now().floor() as u64).into()), ..ItemMessage::default() });
            "replied; the item is back with its owner".to_string()
        }
        _ => {
            n.state = "withdrawn".into();
            "withdrawn".to_string()
        }
    };
    refresh(&mut n, actor);
    Ok((reply("accepted", msg), Some(n)))
}

/// Play a busy queue forever: every `every` a new item is filed (one in
/// three urgent, with a deadline), and an item the owner sent back gets its
/// agent's reply a few seconds later.
pub fn play_desk(state: crate::fake::FakeState, every: std::time::Duration) {
    std::thread::spawn(move || {
        let mut k = 0u64;
        let mut replied: std::collections::HashSet<(String, usize)> = std::collections::HashSet::new();
        loop {
            for _ in 0..(every.as_millis() / 500).max(1) {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let back: Vec<Item> = state.0.lock().unwrap().model.items.values().filter(|i| i.state == "sent_back").cloned().collect();
                for mut i in back {
                    let key = (i.id.clone(), i.messages.len());
                    let asked = i.messages.last().and_then(|m| m.at.as_ref()).and_then(serde_json::Number::as_f64).unwrap_or(0.);
                    if now() - asked < 4. || !replied.insert(key) {
                        continue;
                    }
                    i.state = "open".into();
                    if let Some(left) = i.deadline_remaining_s.take().and_then(|l| l.as_f64()) {
                        i.deadline = Some(((now() + left).floor() as u64).into());
                    }
                    i.messages.push(ItemMessage {
                        kind: "reply".into(),
                        author: i.filer.clone(),
                        body: "Looked again: the recommendation stands; details are in the linked PR.".into(),
                        at: Some((now().floor() as u64).into()),
                        ..ItemMessage::default()
                    });
                    eprintln!("bg-fake-source: {} replied to, back with its owner", i.id);
                    state.push_item(i);
                }
            }
            k += 1;
            let i = filed_item(k);
            eprintln!("bg-fake-source: filed {} ({})", i.id, i.title);
            state.push_item(i);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_person_answers_and_the_agent_replies() {
        let m = desk_model(desk_items(), DeskActor::Person);
        let open = "item/01JD8M3Q7Z";
        assert_eq!(m.items[open].actions, ["answer"]);
        assert_eq!(m.items[open].attention.as_ref().unwrap().reason, "urgent");
        assert!(m.items["item/01JD8P9X4C"].attention.is_none());
        let (r, i) = act(&m, DeskActor::Person, open, "answer", &json!({"form": "accept_recommendation"})).unwrap();
        assert!(r.accepted(), "{r:?}");
        let i = i.unwrap();
        assert_eq!((i.state.as_str(), i.answer.unwrap().option.as_deref()), ("answered", Some("Keep read-only")));
        assert!(i.actions.is_empty());
        let (r, _) = act(&m, DeskActor::Person, open, "answer", &json!({"form": "choose_option", "option": "nope"})).unwrap();
        assert_eq!(r.status, "refused");
        let (r, i) = act(&m, DeskActor::Person, open, "answer", &json!({"form": "send_back", "question": "how big?"})).unwrap();
        assert!(r.accepted());
        let i = i.unwrap();
        assert_eq!(i.state, "sent_back");
        assert!(i.deadline.is_none() && i.deadline_remaining_s.is_some());
        let back = "item/01JD8Q1B7E";
        let (r, _) = act(&m, DeskActor::Person, back, "answer", &json!({"form": "accept_recommendation"})).unwrap();
        assert_eq!(r.status, "refused");
        // An FYI or a reminder takes only close_stale and decide_yourself.
        let fyi = "item/01JD8R2F9M";
        let (r, _) = act(&m, DeskActor::Person, fyi, "answer", &json!({"form": "accept_recommendation"})).unwrap();
        assert!(r.status == "refused" && r.message.contains("mark it done on the page"), "{r:?}");
        let (r, i) = act(&m, DeskActor::Person, fyi, "answer", &json!({"form": "close_stale"})).unwrap();
        assert!(r.accepted() && i.unwrap().state == "closed", "{r:?}");
        assert!(act(&m, DeskActor::Person, "item/nope", "answer", &json!({})).is_err());
        assert!(act(&m, DeskActor::Person, open, "step_in", &json!({})).is_err());

        let m = desk_model(desk_items(), DeskActor::Agent);
        let (r, _) = act(&m, DeskActor::Agent, open, "answer", &json!({"form": "accept_recommendation"})).unwrap();
        assert_eq!(r.status, "refused");
        let (r, i) = act(&m, DeskActor::Agent, back, "enqueue_job", &json!({"message": "runs 4411 and 4419"})).unwrap();
        assert!(r.accepted());
        let i = i.unwrap();
        assert_eq!((i.state.as_str(), i.messages.last().unwrap().kind.as_str()), ("open", "reply"));
        assert_eq!(i.actions, ["withdraw"]);
    }
}

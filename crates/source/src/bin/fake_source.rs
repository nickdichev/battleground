//! `bg-fake-source`: a fake source (the agent console's Fleet Channel,
//! agent-desk, deploy-control, or SigNoz as `bg-signoz` speaks for it), for
//! trying `bgr` and the app without the real service; a recorded session
//! replayed; and the recorder. Built only with `battleground-source`'s
//! `fake` feature (`nix run .#bg-fake-source`).
//!
//! ```text
//! bg-fake-source [--listen 127.0.0.1:4000] [--token T] [--accept] [--no-read] [--no-history] [--fleet [--seed N]] [--play]
//! bg-fake-source --stdio [--play]          (the command= transport)
//! bg-fake-source --desk [--as-agent] [--play] [--listen …] [--token T] [--stdio]
//! bg-fake-source --deploys [--play] [--listen …] [--token T]
//! bg-fake-source --signoz [--play] [--listen …] [--stdio]
//! bg-fake-source --replay FILE            (a recording, on stdio: the command= transport)
//! bg-fake-source --record FILE --source NAME [--for SECS] [--from TEXT] [--name WORD]… [--keep-text]
//! ```
//!
//! `--replay FILE`: play a recorded session (`docs/testing.md`, "Source
//! recordings") to the client on stdin/stdout, as `source "x"
//! command="bg-fake-source --replay FILE" topic="…"` would run it.
//!
//! `--record FILE --source NAME`: connect to the configured source NAME (the
//! config `bgr` reads, `BG_CONFIG` included, with its `url`, `topic`,
//! `token-env`/`token-file` and `token-in`), join its topic, for `fleet` ask
//! for `history`, record what it sends for `--for` seconds (20), scrub it,
//! and write FILE. It sends no action and no read. `--from` says in the
//! header what was recorded; `--name` adds a word to scrub (a person, a
//! machine) beyond the user's and host's names. Every text the source sent
//! is replaced by a placeholder but the few fields the client needs as they
//! are (`recording::KEEP`). `--keep-text` keeps the text, and only for a
//! recording of the fake itself: a command source running `bg-fake-source`;
//! for any other source it refuses before connecting. A recording the
//! scrubber stops on is not written.
//!
//! `--deploys`: deploy-control's deploys instead (topic `deploys`, at
//! `/deploy/socket/websocket`): the mockups' four targets, a staging
//! deployment mid-migrate, a held one and an open promotion. A `--token`
//! must come as `Authorization: Bearer` (`token-header=true`); one in the URL
//! is refused. `--play` moves the staging deployment a step every 10 s.
//!
//! `--signoz`: SigNoz alerts as `bg-signoz` sends them (topic `signoz`, at
//! `/signoz/socket/websocket`): a critical rule firing for 20 minutes, a
//! warning for 5, and a pending one. `--play` fires the pending one and
//! recovers the warning, 15 s apart, and back, in a loop.
//!
//! `--desk`: agent-desk's decision queue instead (topic `queue`, at
//! `/desk/socket/websocket`): four items, one urgent with a deadline, one
//! sent back. The connection is the queue's owner (answers), or with
//! `--as-agent` the agent that filed them (replies, withdraws). `--play`
//! files a new item every 20 s and has the agent reply to an item sent back.
//!
//! Both rosters answer `history` with a week of runs (`--no-history`: an
//! older console that replies `error`). `--fleet`: the mockups' nine agents
//! (5 PR reviewers, 3 observability agents, the morning report) with a
//! busy week; with `--play` they keep running forever: pull requests (all
//! five reviewers), alerts and timers, 8–40 s runs streaming events, with
//! failures and timeouts sometimes.
//!
//! `--play` finishes the demo's live run (`run/d4e5f60718293a4b`) after
//! 8 s, then plays runs in a loop: o11y-triage succeeds, morning-report
//! succeeds, portal-review-database fails, each about 6 s, 3 s apart; then a
//! morning-report run that took no job appears for 2 s and is removed
//! (`run_removed`).

use std::time::Duration;

use battleground_source::fake::{Control, FakeFleet, FakeState, demo_model, fleet_model, play_fleet, play_removed_run, play_run};
use battleground_source::fakedeploys::{deploys_model, play_deploys};
use battleground_source::fakedesk::{DeskActor, desk_items, play_desk};
use battleground_source::fakesignoz::{play_signoz, signoz_alerts};
use battleground_source::recording::{self, Known, Recording};

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut listen, mut token, mut stdio, mut accept, mut read, mut play) = ("127.0.0.1:4000".to_string(), None, false, false, true, false);
    let (mut history, mut fleet, mut seed) = (true, false, 20261225u64);
    let (mut desk, mut as_agent, mut deploys, mut signoz) = (false, false, false, false);
    let (mut replay, mut record, mut source, mut secs, mut from, mut names, mut keep_text) = (None, None, None, 20u64, String::new(), Vec::new(), false);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => listen = args.next().expect("--listen ADDR"),
            "--token" => token = Some(args.next().expect("--token T")),
            "--stdio" => stdio = true,
            "--accept" => accept = true,
            "--no-read" => read = false,
            "--play" => play = true,
            "--no-history" => history = false,
            "--fleet" => fleet = true,
            "--desk" => desk = true,
            "--as-agent" => as_agent = true,
            "--deploys" => deploys = true,
            "--signoz" => signoz = true,
            "--seed" => seed = args.next().and_then(|s| s.parse().ok()).expect("--seed N"),
            "--replay" => replay = Some(args.next().expect("--replay FILE")),
            "--record" => record = Some(args.next().expect("--record FILE")),
            "--source" => source = Some(args.next().expect("--source NAME")),
            "--for" => secs = args.next().and_then(|s| s.parse().ok()).expect("--for SECS"),
            "--from" => from = args.next().expect("--from TEXT"),
            "--name" => names.push(args.next().expect("--name WORD")),
            "--keep-text" => keep_text = true,
            "-h" | "--help" => {
                eprintln!(
                    "bg-fake-source [--listen ADDR] [--token T] [--accept] [--no-read] [--no-history] [--fleet [--seed N]] [--play] | --stdio [--play] | --desk [--as-agent] [--play] | --deploys [--play] | --signoz [--play] | --replay FILE | --record FILE --source NAME [--for SECS] [--from TEXT] [--name WORD]... [--keep-text]"
                );
                return;
            }
            other => {
                eprintln!("bg-fake-source: unknown argument {other:?}");
                std::process::exit(2);
            }
        }
    }
    if let Some(file) = replay {
        return replay_file(&file);
    }
    if let Some(file) = record {
        let text = if keep_text { recording::TextMode::Kept } else { recording::TextMode::Replaced };
        return record_file(&file, source.as_deref(), secs, &from, &names, text);
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut state = if signoz {
        FakeState::signoz(signoz_alerts(now))
    } else if deploys {
        FakeState::deploys(deploys_model(now as f64))
    } else if desk {
        FakeState::desk(desk_items(), if as_agent { DeskActor::Agent } else { DeskActor::Person })
    } else {
        FakeState::new(if fleet { fleet_model(now, seed) } else { demo_model() })
    };
    if let Some(t) = &token {
        state = state.with_token(t);
    }
    state.set_control(if accept { Control::Accept } else { Control::Refuse });
    state.set_read(read);
    state.set_history(history);
    if play && signoz {
        play_signoz(state.clone(), Duration::from_secs(15));
    } else if play && deploys {
        play_deploys(state.clone(), Duration::from_secs(10));
    } else if play && desk {
        play_desk(state.clone(), Duration::from_secs(20));
    } else if play && fleet {
        play_fleet(state.clone(), seed);
    } else if play {
        let s = state.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            let live = s.0.lock().unwrap().model.runs.get("run/d4e5f60718293a4b").cloned();
            if let Some(r) = live {
                let end = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                s.push_run(battleground_source::Run { outcome: "succeeded".into(), ended_at: Some(end.into()), turns: Some(3), cost_usd: Some(0.21), live: None, ..r });
                eprintln!("bg-fake-source: run/d4e5f60718293a4b of o11y-triage succeeded");
            }
            loop {
                for (agent, outcome) in [("o11y-triage", "succeeded"), ("morning-report", "succeeded"), ("portal-review-database", "failed")] {
                    let id = play_run(&s, agent, outcome, Duration::from_millis(700));
                    eprintln!("bg-fake-source: run/{id} of {agent} {outcome}");
                    std::thread::sleep(Duration::from_secs(3));
                }
                let id = play_removed_run(&s, "morning-report", Duration::from_secs(2));
                eprintln!("bg-fake-source: run/{id} of morning-report removed (took no job)");
                std::thread::sleep(Duration::from_secs(3));
            }
        });
    }
    if stdio {
        battleground_source::fake::serve_stdio(state);
        return;
    }
    let f = FakeFleet::serve(&listen, state).unwrap_or_else(|e| {
        eprintln!("bg-fake-source: listen on {listen}: {e}");
        std::process::exit(1);
    });
    eprintln!("bg-fake-source: listening on {}{}", f.url(), if token.is_some() { " (token required)" } else { "" });
    loop {
        std::thread::park();
    }
}

/// `--replay FILE`: the recording on stdin/stdout.
fn replay_file(file: &str) {
    let rec = std::fs::read_to_string(file).map_err(|e| e.to_string()).and_then(|t| Recording::parse(&t)).unwrap_or_else(|e| {
        eprintln!("bg-fake-source: {file}: {e}");
        std::process::exit(1);
    });
    let stdin = std::io::stdin();
    if let Err(e) = recording::replay(&rec, stdin.lock(), std::io::stdout()) {
        eprintln!("bg-fake-source: replaying {file}: {e}");
        std::process::exit(1);
    }
}

/// `--record FILE --source NAME`: record, scrub, write.
fn record_file(file: &str, source: Option<&str>, secs: u64, from: &str, names: &[String], text: recording::TextMode) {
    let fail = |why: String| -> ! {
        eprintln!("bg-fake-source: {why}");
        std::process::exit(1);
    };
    let Some(name) = source else { fail("--record needs --source NAME (a source in the config)".into()) };
    let loaded = battleground_config::load();
    let Some(entry) = loaded.config.sources.iter().find(|s| s.name == name) else {
        fail(format!("no source {name:?} in {}", loaded.path.display()));
    };
    let endpoint = battleground_source::endpoint(entry);
    let topic = entry.topic().to_string();
    let kept = text == recording::TextMode::Kept;
    eprintln!(
        "bg-fake-source: recording {secs} s of source {name:?} (topic {topic}); it sends no action and no read; text {}",
        if kept { "kept (the fake only)" } else { "replaced but the keep-list's fields" }
    );
    let raw = recording::record(&endpoint, &topic, Duration::from_secs(secs), None, text).unwrap_or_else(|e| fail(format!("source {name:?}: {}", recording::clean(&e))));
    let from = if from.is_empty() { format!("source {name:?}") } else { from.to_string() };
    let made_by = format!("bg-fake-source --record --for {secs}{}", if kept { " --keep-text" } else { "" });
    let (rec, n) = recording::finish(&raw, &topic, &from, &made_by, &Known::of_this_computer(names), text)
        .unwrap_or_else(|e| fail(format!("the recording was not written: {e}. The scrubber stops on a kept field or text that may hold a secret, and on the source's own token; the error says where and which rule, never the value (docs/testing.md)")));
    if let Err(e) = std::fs::write(file, rec.to_text()) {
        fail(format!("{file}: {e}"));
    }
    let got = rec.lines.iter().filter(|l| l.dir == recording::Dir::Got).count();
    eprintln!(
        "bg-fake-source: wrote {file}: {} frames ({got} from the source); {} values, keys and events replaced, {} secret fields, {} people, {} machines, {} times, {} texts scrubbed. Read it before committing it.",
        rec.lines.len(),
        n.replaced,
        n.redacted,
        n.persons,
        n.hosts,
        n.times,
        n.texts
    );
}

//! `bg-fake-fleet`: a fake agent-console Fleet Channel, for trying `bgr` and
//! the app without the console.
//!
//! ```text
//! bg-fake-fleet [--listen 127.0.0.1:4000] [--token T] [--accept] [--no-read] [--no-history] [--fleet [--seed N]] [--play]
//! bg-fake-fleet --stdio [--play]          (the command= transport)
//! bg-fake-fleet --desk [--as-agent] [--play] [--listen …] [--token T] [--stdio]
//! bg-fake-fleet --deploys [--play] [--listen …] [--token T]
//! ```
//!
//! `--deploys`: deploy-control's deploys instead (topic `deploys`, at
//! `/deploy/socket/websocket`): the mockups' four targets, a staging
//! deployment mid-migrate, a held one and an open promotion. A `--token`
//! must come as `Authorization: Bearer` (`token-header=true`); one in the URL
//! is refused. `--play` moves the staging deployment a step every 10 s.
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

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut listen, mut token, mut stdio, mut accept, mut read, mut play) = ("127.0.0.1:4000".to_string(), None, false, false, true, false);
    let (mut history, mut fleet, mut seed) = (true, false, 20261225u64);
    let (mut desk, mut as_agent, mut deploys) = (false, false, false);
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
            "--seed" => seed = args.next().and_then(|s| s.parse().ok()).expect("--seed N"),
            "-h" | "--help" => {
                eprintln!(
                    "bg-fake-fleet [--listen ADDR] [--token T] [--accept] [--no-read] [--no-history] [--fleet [--seed N]] [--play] | --stdio [--play] | --desk [--as-agent] [--play] | --deploys [--play]"
                );
                return;
            }
            other => {
                eprintln!("bg-fake-fleet: unknown argument {other:?}");
                std::process::exit(2);
            }
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut state = if deploys {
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
    if play && deploys {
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
                eprintln!("bg-fake-fleet: run/d4e5f60718293a4b of o11y-triage succeeded");
            }
            loop {
                for (agent, outcome) in [("o11y-triage", "succeeded"), ("morning-report", "succeeded"), ("portal-review-database", "failed")] {
                    let id = play_run(&s, agent, outcome, Duration::from_millis(700));
                    eprintln!("bg-fake-fleet: run/{id} of {agent} {outcome}");
                    std::thread::sleep(Duration::from_secs(3));
                }
                let id = play_removed_run(&s, "morning-report", Duration::from_secs(2));
                eprintln!("bg-fake-fleet: run/{id} of morning-report removed (took no job)");
                std::thread::sleep(Duration::from_secs(3));
            }
        });
    }
    if stdio {
        battleground_source::fake::serve_stdio(state);
        return;
    }
    let f = FakeFleet::serve(&listen, state).unwrap_or_else(|e| {
        eprintln!("bg-fake-fleet: listen on {listen}: {e}");
        std::process::exit(1);
    });
    eprintln!("bg-fake-fleet: listening on {}{}", f.url(), if token.is_some() { " (token required)" } else { "" });
    loop {
        std::thread::park();
    }
}

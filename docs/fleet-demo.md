# Fleet demo against the real agent-console (I1, Battleground half)

## Fleet visuals (2026-12-25)

What the app shows of a source now (`docs/design/fleet-viz.md`; screenshots
in [`docs/fleet/viz/`](fleet/viz/)):

- **Zoom out** (pinch, ⌘-scroll): agents become dots (blue halo live, red
  glow and a badge when a failure needs you); **middle**: chips with a 24 h
  sparkline; **zoom in** past 1.45: cards with the 24 h strip, the live run's
  tool and progress against its timeout, and the 7 × 24 heat grid. The
  region header shows live now · runs 24 h · success 24 h · needs you ·
  spend 24 h; agents sharing a prefix (`pr-review-*`) are boxed together.
- **Open a run**: click a card's footer, double-click an agent, ⌘J (a
  failed run), a toast's *Open run*, or `bgr open portal:run/<id>`. The run
  node streams the trace, shows turns, tools, tokens, cost and elapsed
  against the timeout, and has **Step in** (the gated path below), **Pin**
  (keep it when another run of the agent opens), × or ⌘W to close.
- **HUD** at the top of the window, **⌘⇧F** toggles it: every agent's 12 h
  micro-timeline, `● live ✗ need you ⌘J $ 24h`; click an agent to fly to
  its card. A run failing live raises a **toast** (9 s): *Step in*, *Open
  run*, *Dismiss* (acknowledges it, like visiting it with ⌘J).

Try it without the console: `bg-fake-source --fleet --play` (`nix run .#bg-fake-source -- --fleet --play`) (nine agents, a
busy week of history, runs forever) and the config line below with its URL;
or `BG_SHOT_SCENE=fleetviz` (`docs/design/sources.md` "Try it").

Run on 2026-12-24 on the Mac, with no remote machine. The console was the
agent-console `feat/fleet-live` branch running `scripts/fleet-demo.sh`: a scratch
ledger (schema 2), a manifest with three agents, the Replay source looping two
successes and one `turn_limit` failure, and token `demo-token`.

## Setup

```sh
# console (another shell)
cd ~/Workspace/portal/agent-console.fleet-live && scripts/fleet-demo.sh
# battleground
printf 'source "portal" url="ws://127.0.0.1:4000/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"\n' > /tmp/bg-fleet.kdl
export BG_CONFIG=/tmp/bg-fleet.kdl BG_PORTAL_TOKEN=demo-token
```

The app, live from the console: `BG_SHOT_SCENE=fleetlive` (run it with an
isolated core, as in `docs/design/sources.md` "Try it", plus the two variables
above). Screenshot: [`docs/fleet/live/fleetlive-1-real.png`](fleet/live/fleetlive-1-real.png).

## Transcript

```
$ bgr source list
portal     connected   ws://127.0.0.1:4000/fleet/socket/websocket           3 agents, 2 live runs, 0 need attention  token $BG_PORTAL_TOKEN

$ bgr read portal:agent/o11y-triage
agent o11y-triage on netc-man-staging-private-app-1
trigger: webhook /hooks/signoz
model: claude-sonnet-4-5  slots: 1
riglets: self.signoz, self.github
outputs: slack:#o11y-alerts
live runs: 0
last run: 45672233b1676ec1248a8e582cd3ee1f succeeded, started 2026-12-25 02:38:24 UTC, ended 2026-12-25 02:38:32 UTC
actions: run_now, enqueue_job, step_in

$ bgr read portal:agent/morning-report
agent morning-report on netc-man-staging-private-app-1
trigger: timer OnCalendar=Mon..Fri 07:30
model: claude-sonnet-4-5  slots: 1
riglets: self.portal-board, self.slack-webhook
outputs: slack:#morning, board
live runs: 1
last run: 784b0f07543edfcbaedcdbc82ced4de3 running, started 2026-12-25 02:38:33 UTC
actions: run_now, enqueue_job, step_in

$ bgr source list --json | head
[
  {
    "agents": 3,
    "attention": [],
    "live_runs": 2,
    "name": "portal",
    "runs": 3,
    "source": {
      "name": "portal",
      "protocol": 1
    },
    "status": "connected",
    "token": {
      "env": "BG_PORTAL_TOKEN",
      "set": true
    },
    "transport": "websocket",
    "where": "ws://127.0.0.1:4000/fleet/socket/websocket"
  }
]

$ bgr wait portal:run/784b0f07543edfcbaedcdbc82ced4de3 --timeout 60
portal:run/784b0f07543edfcbaedcdbc82ced4de3 failed · 5s · $0.10 (turn_limit)
real 0.00
user 0.00
sys 0.00
exit=0

$ bgr read portal:run/784b0f07543edfcbaedcdbc82ced4de3
run 784b0f07543edfcbaedcdbc82ced4de3 (morning-report on netc-man-staging-private-app-1)
outcome: failed (turn_limit)
started: 2026-12-25 02:38:33 UTC  ended: 2026-12-25 02:38:38 UTC
turns: 8  cost: $0.1013
model: claude-sonnet-4-5
session: a62a7d3d-e4bf-9914-9e1c-21c7d0555e63
subjects: bead clan-bzj
attention: turn_limit: Reached the maximum number of turns (8) before the report was complete
timeline:
  02:38:33 init session started
  02:38:34 turn turn 1
  02:38:34 tool tool mcp__beads__list (turn 1)
  02:38:36 tool_done mcp__beads__list done
  02:38:36 turn turn 7
  02:38:37 tool tool WebFetch (turn 8)
  02:38:37 tool_done WebFetch done
  02:38:38 error error error_max_turns 8 turns $0.1013

$ bgr send portal:agent/o11y-triage "look at X"
bgr: enqueue_job on portal:agent/o11y-triage refused: control disabled: enqueue_job for o11y-triage was recorded and refused
exit=1

$ bgr action portal:run/784b0f07543edfcbaedcdbc82ced4de3 step_in --json
{
  "message": "spawn spec on netc-man-staging-private-app-1: resumes session a62a7d3d-e4bf-9914-9e1c-21c7d0555e63",
  "spawn": {
    "argv": [
      "/nix/store/00000000000000000000000000000000-agent-morning-report-interactive/bin/agent-morning-report-interactive",
      "--resume",
      "a62a7d3d-e4bf-9914-9e1c-21c7d0555e63"
    ],
    "host": "netc-man-staging-private-app-1",
    "title": "step in: morning-report (run 784b0f07)"
  },
  "status": "accepted"
}

$ bgr wait (already finished run)
portal:run/784b0f07543edfcbaedcdbc82ced4de3 failed · 5s · $0.10 (turn_limit)
real 0.00
user 0.00
sys 0.00
exit=0

$ bgr source list
portal     connected   ws://127.0.0.1:4000/fleet/socket/websocket           3 agents, 1 live runs, 1 need attention  token $BG_PORTAL_TOKEN

# AE1: wait on a live run blocks until it finishes
$ date; bgr wait portal:run/439a9402dda24be6f63d07d8ba478a97 --timeout 60; date
18:38:51
portal:run/439a9402dda24be6f63d07d8ba478a97 succeeded · 7s · $0.19
exit=0
18:38:53
```

## After the review fixes (re-run 2026-12-24 ~19:05 PT)

```
$ bgr source list
portal     connected   ws://127.0.0.1:4000/fleet/socket/websocket           3 agents, 1 live runs, 0 need attention  token $BG_PORTAL_TOKEN

$ bgr read portal:agent/morning-report
agent morning-report on netc-man-staging-private-app-1
trigger: timer OnCalendar=Mon..Fri 07:30
model: claude-sonnet-4-5  slots: 1
riglets: self.portal-board, self.slack-webhook
outputs: slack:#morning, board
live runs: 1
last run: 8ba8c03dbe83bdbcb8a3aefe41ba7f9e running, started 2026-12-25 03:05:47 UTC
actions: run_now, enqueue_job, step_in

$ bgr send portal:agent/o11y-triage "look at X"
bgr: enqueue_job on portal:agent/o11y-triage refused: control disabled: enqueue_job for o11y-triage was recorded and refused
exit=1

$ bgr wait portal:agent/portal-review-database --timeout 40   # until no live runs
19:05:52
portal:agent/portal-review-database idle; last run run/a62f2e515442 succeeded · 7s · $0.19
exit=0
19:05:52

$ bgr action portal:run/8ba8c03dbe83bdbcb8a3aefe41ba7f9e step_in --open   # spec host is not an hc machine
bgr: not opened: the spawn spec names host "netc-man-staging-private-app-1", which isn't one of hc's machines (`hc machine ls`), so it would run on this computer: /nix/store/00000000000000000000000000000000-agent-morning-report-interactive/bin/agent-morning-report-interactive --resume fc476f67-6b14-2cf5-d417-3c9e52a74350   (--allow-local runs it here)
exit=1

$ bgr action portal:agent/o11y-triage run_now --open   # only step_in may open
bgr: --open is for step_in: only a step_in reply's spawn spec is opened (got "run_now")
exit=1
```

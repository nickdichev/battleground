# Fleet visuals

How Battleground draws a source's agents and runs, built from the four
pieces Nick approved in the mockups (`docs/design/fleet-node-mockups/`,
options **D**, **E**, **F**, **G**). One data path, rendered four ways.
Code: `crates/source/src/viz.rs` (what is drawn, computed and tested),
`src/canvas/fleet.rs` (data, layout, actions) and `src/canvas/fleetviz.rs`
(painting). Status: **built** (first on the `fleet/spike` branch, 2026-12-25;
it has been on `main` since).

Screenshots: `docs/fleet/viz/` (`BG_SHOT_SCENE=fleetviz`, below).

## Data path

1. **Join** `fleet` gives the snapshot (agents, recent runs).
2. Right after, the client pushes **`history`** `{since: now − 7 d}`
   (protocol addition, `sources.md`). The reply's rows go into
   `Model::history`, one row per run, merged with the snapshot's runs and
   every later `run` push (a full record wins over its row; a finished row is
   never replaced by a running one). `run_removed` drops the row. Rows older
   than 7 days are pruned. A reconnect keeps the history and asks again.
   - A source that answers `error` (an older console) leaves the history to
     the snapshot's runs plus pushes (`HistoryState::Unsupported`); an
     "unknown event" reply stops the client asking. If the channel *closes*
     while `history` is out, it asks again on the rejoin, and gives up after
     three closes in a row. A rejoin drops running rows the new snapshot
     doesn't list, and a `history` reply drops running rows it doesn't list
     (unless held as live records), so nothing stays "running" forever.
3. Every `event` push folds into the run's **trace** (`Model::traces`):
   turns, tool calls, tool errors, cumulative tokens and cost (the digest's
   `tokens` and `cost_usd` are running totals), first and last event, the
   tool running now, the result. Events per run stay bounded (200); the
   counts don't. Traces are kept for 256 runs: the least recently touched
   goes first, never a running run's or the one just loaded, and a run
   node's (joined) trace only after every other; a run node whose trace was
   evicted asks for its backlog again.
4. Opening a run node joins **`run:<id>`**: its backlog is merged with what
   is held and the trace is folded again from all of it.
5. The app takes the model as an `Arc` (the client keeps it copy-on-write,
   so the copy happens on the source's thread, not the UI's). On each
   update (coalesced per burst) and every 30 s, it computes a **`FleetViz`**
   per source (one pass over the history, grouped by agent)
   (`viz::compute`): per agent its state, the 24 h and 12 h strips, the
   7 × 24 heat grid, rates, spend, what needs the user; per source the KPI
   row and the clusters. Frames only paint it: no per-frame work over the
   week of history (≈1000 runs for 9 agents). While a run is live the app
   redraws once a second; elapsed times are drawn from start times. Run
   nodes borrow their events and trace and use a timeout worked out on
   update. The client drops rows past 7 days every 30 s, and the heat
   grid's local UTC offset is read again every 30 s (summer time).

Outcome classes (the mockups' hex colors are now theme tokens, so they
follow the scheme; `src/canvas/fleetviz.rs`): `succeeded` is `ok`, `failed`
is `err`, **timeout** (`failed` whose `failure_reason` says timeout) is
`warn`, `interrupted` is `text-dim`, running is `info`, any other outcome is
`text-faint`; the accent is `accent`. An
agent's timeout is its `timeout_sec` (the console sends it), else what its
runs' deadlines say, else 30 min; a run's is the agent's `timeout_sec`, else
its deadline − start. Timer triggers are put in words (`*-*-* 00/2:10:00
UTC` → `every 2h :10`, `Mon..Fri *-*-* 08:00:00 America/Los_Angeles` →
`Mon–Fri 08:00 PT`), other calendars shown as they are; strip bars are as tall as duration over
timeout.

## E: semantic zoom

Agents keep their place on the canvas; their form follows the zoom, at a
fixed size on screen like the mockups:

| Zoom | Form |
|---|---|
| < 0.7 (far) | a dot: colour by state, blue halo when live, red glow and a badge (failures in 24 h) when it needs you |
| 0.7 – 1.45 (mid) | a chip: dot, name, 24 h sparkline (bars by outcome, height ∝ duration/timeout) |
| ≥ 1.45 (near) | the card: header with the trigger chip, 24 h strip with axis, a live footer (current tool, turn and elapsed, progress against the timeout, subject, cost) or the last outcome, its age, 7 d rate, model and next run; then the 7 × 24 heat grid (D) |

The card grows a little past 1.45 (up to 1.8×). Agents are grouped in
**clusters** inside the source's region: by host, then by a shared name
prefix when two or more share one (`pr-review-*`, `o11y-*`), the rest in
`other`. Cluster labels say `· N live · N ✗`. The region header carries the
**KPI row** (D) at mid and near zoom: live now, runs 24 h, success 24 h,
needs you, spend 24 h.

## F: run node

Opened from a card's footer, a double-click on an agent (any form), a HUD
segment (via the card), a toast, ⌘J, or `bgr open <source>:run/<id>`. It
sits right of the region, level with its agent:

- header: agent, short run id, `live` or the outcome chip; host · subject
  (or trigger) · started · session; the attention text when there is one;
- the trace, newest at the bottom, older rows fading: offset from the start,
  kind, label (`▸ tool`, `✓ tool`, `✗ error tool`, `turn N`, the result);
- meters: elapsed against the timeout (amber past 80 %), turns, tool calls,
  tokens in / out, cost when known;
- actions: **Step in** (the existing gated `step_in` path: on an hc machine
  it opens there; on another named host, a focused terminal here that
  `ssh -t`s to it; with no host the argv is held on the node until **Run
  here**),
  **Pin**, and Send… / Cancel shown disabled (no control in the app);
- the step-in command: the exact `bgr action … step_in --open`, then the
  reply's argv once there is one (before: the console's launcher, marked as
  such);
- a note that the digest has no message text or tool input.

It stays until closed (× or ⌘W). An unpinned run node is reused when another
run of the same agent is opened; **Pin** keeps it.

## G: HUD and toasts

A strip docked at the top of the window (screen space), on by default,
**⌘⇧F** toggles it: one segment per agent (state dot, short name such as
`pr·backend`, 12 h micro-timeline); a click flies to that agent's card.
Right side: `● N live  ✗ N need you ⌘J  $X 24h` (the ⌘J part jumps).

A run that **fails or times out while the app watched it run** raises a
toast bottom right (above the minimap) for 9 s, at most three: agent and
outcome, subject · duration · turns · cost, and **Step in** (opens the run
node and steps in from it), **Open run**, **Dismiss**. Dismiss acknowledges
the run exactly as visiting it with ⌘J does.

## Attention

Unchanged rule (`sources.md`): a run with `attention` that is its agent's
latest finished run needs the user until seen. ⌘J now lands on the agent
while the run has no node: the jump opens the run node and focuses it
(which is "seen"). A dismissed toast is seen too. "Seen" stays in memory.

## Keys

| Key | What |
|---|---|
| ⌘⇧F | HUD on/off |
| ⌘J | next thing that needs you; a failed fleet run opens its run node |
| double-click an agent · click a card's footer | open its run node (live, else the one needing you, else the latest) |
| ⌘W · × | close the focused run node |

## Screenshots (`BG_SHOT_SCENE=fleetviz`)

The scene starts the 9-agent fake (`fake::fleet_model` + `play_fleet`)
in-process and reaches it as a real websocket source, so the history request,
pushes and run joins are all exercised. Run it with an isolated core
(`sources.md` "Try it"; `BG_SHOT_SCENE=fleetviz`). In screenshot mode the
window is a pop-up so a tiling window manager leaves it at 1200 × 800.

| File | Shows |
|---|---|
| `fleetviz-0-far.png` | far: dots, a red glow and badge |
| `fleetviz-1-mid.png` | mid: chips with sparklines, clusters, KPI row, HUD |
| `fleetviz-2-near.png`, `fleetviz-3-near-o11y.png` | near: cards with heat grids, a live footer |
| `fleetviz-4-hud-toast.png` | a run failing live: the toast, HUD and KPI counting it |
| `fleetviz-6-run-live.png` | a live run node streaming |
| `fleetviz-7-run-failed.png` | the failed run's node (opened from the toast's run) |
| `fleetviz-8-bgr-open.png` | `bgr open` of an old run known only from the history (run join backlog) |
| `fleetviz-9-far-after.png` | far again, with the run nodes |

## Deviations from the mockups

- No animation: live dots have a static halo, not a pulse (a pulse would
  redraw every frame).
- "Needs you" keeps the existing rule (latest finished run, until seen), not
  "every failure in 24 h until dismissed"; the far badge counts failures in
  24 h but only shows on an agent that needs you.
- The toast only appears for a failure seen live; the mockup's fallback
  toast for an older unacknowledged failure is the HUD's count and ⌘J.
- Far dots have no name labels (as the mockup); the HUD names them.
- Heat-grid hours are local time; days are the last 7 calendar days.
- "Next run" shows the source's `next_run_at` when it sends one, else the
  trigger (`timer Mon..Fri 08:00`, `on webhook`): protocol v1 has no next
  timer.
- Send… and Cancel are drawn disabled always: the app has no Send yet and
  the protocol has no cancel.

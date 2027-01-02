# Sources

How Battleground shows things that are not terminals (the clan's declared
agents and their runs, first; trackers and CI later) and lets people and
agents act on them with the same verbs as on terminals. Code:
`crates/source` (the client), `bgr source`, and `src/canvas/fleet.rs` (the
app). Written 2026-12-24 for the Fleet Live spike
(`clan:docs/plans/2026-12-24-1749-feat-fleet-live-plan.md`, units B1–B4).
Status: **built**, except what "Not built" near the end lists and two things
called out below (unknown node kinds and a newer protocol version; both were
left out on purpose, decision of 2026-12-31). It amends the Plugin System
note's runtime decision for this kind of plugin; see
[Plugins](#how-this-relates-to-the-plugin-notes).

The second source, agent-desk's decision queue (topic `queue`, `item`
nodes, answered in the app), is `desk.md`; the third, deploy-control's
deploys (topic `deploys`, target cards and deployment nodes), is `deploys.md`.

## Decisions in one screen

1. **A source is a first-class thing, beside hosts.** A host gives
   Battleground terminals; a source gives it **nodes that are data**. It is a
   configured connection to a program that owns a namespace, and nothing
   else: `source "portal" url=…` or `source "beads" command=…`.
2. **A source owns its namespace.** Its nodes are `<source>:<kind>/<id>`:
   `portal:agent/o11y-triage`, `portal:run/8c1f…`. Battleground never invents
   or stores a node a source didn't send; it only keeps where to draw it.
3. **Node verbs dispatch on the address.** `bgr read`, `bgr wait` and
   `bgr send` take a terminal (`t7`, `box/t7`, a name) or a source node. An
   orchestrator agent waits on a headless run exactly as it waits on a
   worker. Every source verb has `--json`.
4. **Nodes are declarative records with a few rich views.** The source sends
   typed JSON (`Agent`, `Run`, `Event`, and the desk's and deploys' records);
   unknown fields are kept (`--json` shows them). Unknown *kinds* are not
   built: the model has a place only for the kinds it knows. Views are built in: badges, a timeline, a
   text view. **No source code runs in the app or in `bgr`.**
5. **Actions are the source's.** Each node lists its `actions`; Battleground
   sends `{node, action, args}` and shows the reply (`accepted` / `refused`
   and a message). The source decides who may do what; Battleground adds no
   gate of its own in this spike.
6. **A `step_in` reply may carry a spawn spec** (`host`, `argv`, `cwd`,
   `title`). Battleground turns it into an **ordinary terminal through the
   state layer**, on that host when it is one of hc's machines, labelled
   with the node it came from, and always shows the argv. A spec that would
   run on this computer is held until the user confirms it
   ([Security](#security-what-a-source-can-make-this-computer-do)). From
   then on it is a terminal like any other.
7. **One protocol, two transports.** Phoenix Channels v2 frames
   (`[join_ref, ref, topic, event, payload]`): over a websocket, or one frame
   per line on a child's stdio (`command=`). The same client code speaks
   both; a source written in shell is a `jq` loop.
8. **The snapshot wins.** Join gives the whole state; pushes change it; a
   reconnect rejoins and replaces everything. Backoff as hosts: 250 ms
   doubling to 30 s, ±20 %, reset after 20 s up.
9. **Attention: a failed or interrupted run counts once, until seen or
   superseded.** It joins the ⌘J queue like a blocked terminal; a later run of
   the same agent that is not failed takes it away.
10. **Layout (built):** agents get entries in region documents under the key
    kind `s/<source>/<path>` (`NodeRef::Source`, `crates/state/src/keys.rs`);
    runs are never stored, they are drawn with their agent. An agent with no
    entry is drawn in its source's fleet block (`s/<source>/fleet`). See
    Layout below.

## What a source is

A **source** is a program that knows about things, and a Battleground
config entry that says how to reach it. Battleground connects to it, joins
topic `fleet`, and receives:

- a **snapshot**: the source's name and protocol version, and its nodes
  (for Portal: `agents` and `runs`);
- **changes**: a node upserted (`agent`, `run`) or an `event` on a run;
- **replies** to the client's `read` and `action` pushes.

The app and `bgr` both use `crates/source`. The app keeps one connection per
source for its whole life and redraws on changes. `bgr` connects per
command, reads the snapshot, does one thing and exits; a `wait` stays
connected until its condition holds.

What a source is **not**:

- **Not a host.** It has no terminals, no PTYs, no hc. A source that wants a
  terminal returns a spawn spec, and the state layer makes it on a host.
- **Not a terminal-shaped plugin.** It doesn't draw. It can't type into
  anything. It never sees Battleground's documents.
- **Not a harness** (`harness.md`): a harness is in-process policy for an
  agent program in a terminal. A source's agents run elsewhere, headless.

## The node namespace

```
<source>:<kind>/<id>
portal:agent/o11y-triage
portal:run/8c1fd0e2a7b94c3e9a0f1d2c3b4a5e6f
```

- `<source>`: the config name, 1–32 of `a-z 0-9 - _`, starting with a letter.
  **Reserved** because they already mean something before a `:` in `bgr`
  arguments: `role`, `tag`, `card`, `self`, `all`, `local`, `t`.
  `bgr config check` reports them.
- `<kind>/<id>`: the node's `id` exactly as the source sends it (`Agent.id`
  is `agent/<name>`, `Run.id` is `run/<run_id>`). Battleground treats the
  path as opaque apart from the kind before the first `/`, which picks the
  view.
- **How `bgr` parses an argument:** if it contains `:` and the part before
  the first `:` is a configured source, it is a source node. A reserved
  prefix keeps its old meaning. Anything else shaped `x:kind/id` is
  `no source "x" (bgr source list)`. Everything else is a terminal, as
  before. A machine-qualified terminal (`box/t7`) has no `:`, so the two
  never meet.
- `bgr read portal:o11y-triage` (no kind) is refused with the list of kinds,
  rather than guessed.

## Transports

| Config | Speaks | Heartbeat | Reconnect |
|---|---|---|---|
| `url="ws://…/websocket"` or `url="wss://…"` | Phoenix v2 frames, one per websocket text message | `phoenix` / `heartbeat` every 30 s; no reply within 60 s drops the line | backoff, then a fresh join |
| `command="prog args"` | the same frames, one JSON array per line, on the child's stdin/stdout | none: the pipe is the liveness | the child is started again, with the same backoff |

- The websocket URL gets `vsn=2.0.0` and, with `token-env=NAME`, the token
  from `$NAME` as `token=` (the Fleet Channel's connect param). The token is
  read from the environment, never from the config file, and never printed
  (`bgr source list` says `token: from $BG_PORTAL_TOKEN` or `missing`).
- `wss://` is TLS with rustls (ring; no OpenSSL): the certificate is checked
  by the platform's verifier (`rustls-platform-verifier`: the roots the
  system trusts, Keychain on macOS), and its name against the URL's host,
  which is also sent as SNI. There is no setting to skip the check. The
  TLS handshake comes before the websocket's, within the same 10 s, and a
  refusal says why (`tls agent-console.…: invalid peer certificate:
  UnknownIssuer`), then reconnects with the usual backoff. The port
  defaults to 443. Tests use `Client::start_with_tls` with a CA of their
  own (`Tls::with_roots`) against `FakeFleet::serve_tls`.
- `command=` is split on whitespace like `host command=`. The child's stderr
  goes to ours. It is killed when the source is dropped.
- **Why not `crates/transport`?** That crate gives an hc byte stream with
  hc-specific child cleanup, on `async-io`. A source client needs message
  framing and its own reconnect, and runs on a thread of its own (the
  blocking `tungstenite` crate; no tokio in the app). The backoff numbers
  are the same as `transport.md`'s, so a host and a source come back alike.
- **Why the same frames over stdio:** one engine, one test suite, and a
  command source can be developed against a recorded websocket session. A
  `command=` source answers `phx_join` on `fleet` with the snapshot and
  replies to `action`/`read` with `phx_reply`; that is the whole contract.

## Protocol (Fleet Channel v1, as Battleground uses it)

The contract is the plan's "Fleet Channel protocol v1"; this is what the
client relies on. Field names are not renamed here; additions are listed in
[Additions](#additions-to-the-protocol).

- Join `fleet` (params: none needed; the token is a socket param): reply
  `ok` `{"source": {"name", "protocol": 1}, "agents": [Agent], "runs": [Run]}`.
- Pushes on `fleet`: `agent` `{"agent": Agent}`, `run` `{"run": Run}`,
  `event` `{"run_id", "event": Event}`, and `run_removed` `{"run_id"}`
  (also on `agent:<name>` and `run:<id>`): the console deleted the run's
  ledger row, a run that took no job. The client drops the run and its
  events and tells `Update::RunRemoved`; the app drops the node; `bgr wait`
  on it exits **3** with `<node>: run removed (took no job)`.
- Pushes may repeat what the snapshot already holds, or arrive twice:
  `agent` and `run` are upserts, `run_removed` of a run not held is
  ignored, and an `event` is kept once per (run, `seq`) (an event without
  `seq`: once per equal event).
- Client push `action` `{"node": "agent/<name>" | "run/<id>", "action",
  "args"}` → reply `ok` `{"result": {"status": "accepted" | "refused",
  "message", "spawn"?}}` or `error` `{"reason"}`.
- Client push `read` `{"node"}` → reply `ok` `{"text"}`.
- Join `run:<id>` → reply `{"run", "events": [Event]}`, then `event` and
  `run` pushes on that topic.

Node addresses on the wire are the path only (`agent/o11y-triage`): a
source doesn't know what Battleground calls it.

**Records keep what they don't know.** `Agent`, `Run`, `Event`, `Spawn` are
typed for the fields above and carry every other field through
(`#[serde(flatten)] extra`), so `--json` output shows a newer console's
fields and nothing is lost on the way to the app.

**A protocol other than 1** in the join reply: **not built**. The client
stores the number (`SourceInfo.protocol`) and never looks at it, so a newer
source is read as version 1 and its actions are not refused. The rule that
was proposed: read what it can and refuse actions, as for a document with a
newer `v`.

### Additions to the protocol

Recorded here and in `console:README.md` as the plan asks.

1. **`enqueue_job` args are `{"message": "<text>"}`.** `bgr send` and the
   app's "Send" use exactly this. (The plan leaves `args` open; AE3 says the
   helper receives "the agent and message".)
2. **`step_in` and `run_now` take `{}`.** `bgr action … --arg k=v` adds
   string args for anything else.
3. **Command transport framing:** the v2 frame as one JSON array per line
   (above). The console doesn't need to implement it; it is for other
   sources.
4. **A `read` the source refuses or doesn't know** (`error` reply, or no
   reply within 5 s) falls back to Battleground's own text view of the
   record. So a minimal source needs only join and `action`.
5. **`history`** (2026-12-25, for the fleet visuals, `fleet-viz.md`): right
   after the join the client pushes `history` `{"since": <unix s>,
   "agents"?: [name]}` (since = now − 7 d) → reply `ok` `{"since", "until",
   "truncated", "runs": [{"run_id", "agent", "outcome", "started_at",
   "ended_at"?, "turns"?, "cost_usd"?, "failure_reason"?}]}`, oldest first
   (the console: default 7 d, at most 31 d and 5000 rows, newest kept). The
   rows merge with the snapshot's runs and `run` pushes (`Model::history`).
   An `error` reply (an older source) is fine: the history is then what the
   snapshot and pushes bring ("unknown event": not asked again). If the
   channel closes while `history` is out, the client asks again on the
   rejoin, and stops after three closes in a row. A week is one frame of ~70 KB; the
   websocket client takes messages up to tungstenite's defaults (64 MiB).
6. **Agent `timeout_sec`, `max_turns`; `live.tokens`** (cumulative
   `{in, out}`): used for bar heights and the elapsed-against-timeout meter.
   Event `tokens` and `cost_usd` are read as running totals.

## Nodes and views

| Kind | From | Header | Badges | Body | Colour |
|---|---|---|---|---|---|
| `agent` | `Agent` | name · host | trigger (`timer 07:00`, `manual`, `webhook`), model, `slots N` | live run (`turn 3 · Bash · $0.12`) or last run (`failed 2h ago: timeout`) | by last run's outcome; blue while a run is live |
| `run` | `Run` | agent · short run id | outcome, turns, cost, model | timeline: one line per `Event.summary`, newest last; `failure_reason` and `attention.text` on top | by outcome |
| `item`, `target`, `deployment`, `promotion`, `request` | the desk's and deploys' records | see `desk.md`, `deploys.md` | | | |
| anything else | not built (a generic `title`/`text` card for unknown kinds was proposed): the client has no record for it | | | | |

Outcomes (the ledger's): `running` blue, `succeeded` green, `failed` red,
`interrupted` orange, `skipped` grey; anything else grey.

**The text view** (`bgr read`, and the fallback for `read`) is the same
information as lines: for an agent, its settings and its last runs; for a
run, its fields then its timeline. It contains only what the record says.
The digest never carries message text, tool input or output (clan R3), so
neither does any view: a "log tail" is the event summaries, not the
journal.

**Runs on the canvas.** The app draws an agent's live runs and its latest
finished run (and any run needing attention) beside it, newest first, at
most four; the rest are in `bgr read <agent>`. Runs are never moved by the
user, so they need no layout.

## Verbs

| Verb | Terminal | Source node |
|---|---|---|
| `bgr read X` | its screen | the text view (the source's `read`, else ours); `--json`: the record, plus `events` for a run |
| `bgr wait X` | until blocked or done | a run: until `outcome != running` (exit 3 if the source removes it: `run_removed`); an agent: until it has no live run (its `live_runs` is 0 and none of its runs in the model is running), so right after a `send` it may return at once, before the job's run starts. Returns at once if already so. `--timeout S` (default 600), exit 1 on timeout. Prints one line, or the record with `--json`. Exit 0 for every finished outcome: the outcome is in the output |
| `bgr send X "text"` | mail (`bgr mail send X`, delivery `auto`) | an agent: action `enqueue_job` `{"message"}`; prints the reply's message, `--json` the reply. Exit 1 when refused. `--wait [--timeout S]`: then until a run of the agent that wasn't in the model at the send (and started no earlier than a minute before it) has finished; prints that run (`--json`: `{"reply", "run"}`), exit 1 on timeout. The protocol has no job id, so "the job's run" is the agent's next new run |
| `bgr action X ACTION [--arg k=v]... [--open [--allow-local]]` | (none) | any action the node lists. `--open` (`step_in` only): the reply's spawn spec as a terminal on its host (below), the argv on stderr, prints `{"id", "argv"}`; a spec for this computer only with `--allow-local` |
| `bgr source list` | | each source: transport, connected or why not, counts of agents, live runs and runs needing attention. `--json` |

`bgr guide` teaches agents the source verbs in five lines (see
`crates/cli/src/guide.md`).

`wait` on a run that the snapshot doesn't hold (older than the last 50
finished) joins `run:<id>` to learn it; a run the source doesn't know at all
is `no run …` (exit 1) rather than an endless wait.

## Actions and spawn specs

```json
{"result": {"status": "accepted", "message": "step in on box",
  "spawn": {"host": "netc-man-agents-1",
            "argv": ["/run/current-system/sw/bin/agent-o11y-triage-interactive", "--resume", "5a1e…"],
            "cwd": "/var/lib/agent-o11y-triage", "title": "o11y-triage (step in)"}}}
```

**Who may run them:** the source. The console refuses write actions by
default (`Fleet.Control.Refuse`) and authenticates the socket (token or
Tailscale login). Battleground shows a refusal as it comes, in the status
bar or on stdout, and never retries an action by itself (an action is not
known to be safe to repeat). An action with no reply in 10 s (`bgr`) or
15 s (the app) is reported as "may have happened" (exit 75, as for a write
whose outcome is unknown); a reply that comes later is dropped. An action
asked for while the source is down or not yet joined fails at once
(`source not connected`): it is never queued and sent after a reconnect,
when whoever asked has stopped waiting.

**A spawn spec becomes a terminal** like this. Only a `step_in` reply's
spec is opened; one in the reply to any other action is shown and ignored
(`bgr action X run_now --open` is refused before the action is sent).

1. `host` is looked up among hc's machines (`machine.list` names), then in
   the source's `machine` map in the config (`source "portal" … { machine
   "netc-man-agents-1" "agents" }`, proposal, not built). Found: the
   terminal is made there (`terminal.run on=<machine>`), and the status
   bar (app) or stderr (`bgr`) says where and the whole argv.
2. Not found, but a plain host name (letters, digits, `-`, `.`, `_`; not
   starting with `-` or `.`): the app opens a terminal **here** that runs
   `ssh -t -- <host> 'cd <cwd> && <argv>; exec "${SHELL:-/bin/sh}" -l'`,
   so the agent's command runs on its host and a login shell there is
   left when it ends. It is placed and focused like any new terminal.
   `bgr action … step_in --open` does not do this (yet): it refuses, as
   below.
3. Not found and not a plain host name, or `host` empty or `local`:
   **not opened**. The app shows
   the argv on the node's card (`would run on this computer: …`) and in
   the status bar, with "Run here" and "Dismiss" buttons; only "Run here"
   starts it, on this computer. `bgr action … step_in --open` refuses
   (exit 1, the argv in the message) unless given `--allow-local`.
4. The terminal gets `argv`, `cwd`, the name from `title` (made hc-safe),
   and labels `bg=1`, `bg.name`, **`bg.source=portal:run/<id>`**,
   `bg.role=step-in`. It is placed beside the node it came from.
5. From then on it is an ordinary terminal: harness detection, attention,
   mail and resume work as for any other. `bg.source` lets the node draw a
   link to it, and lets a later "Step in" focus it instead of making a
   second one.

### Security: what a source can make this computer do

A source is a remote program, and its replies are input, not orders. A
compromised or buggy source must not be able to run commands on the
computer the app runs on. So:

- Battleground runs a spawn spec only after a user's act that **saw its
  argv**: "Step in" opens a spec on its host (a machine the user added to
  hc, or any other host over `ssh` from here), and the status bar names
  the host and the argv; a spec for this
  computer needs a second click, "Run here", on a card that shows the
  argv. `bgr action … step_in --open` prints the argv on stderr and runs
  a spec here only with `--allow-local`. Clicking "Step in" is consent to
  run the agent's command **on the agent's host**, not to run whatever the
  reply names on this computer.
- Only `step_in` replies open anything; `run_now` and `enqueue_job` never
  do, whatever the reply carries.
- Nothing is opened from a push, a snapshot or a late reply: an action's
  reply that comes after its caller gave up is dropped, and an action is
  never sent after a reconnect on the caller's behalf.

This is decision 11 of `state.md` in another form: a source can't start
programs on its own. It does not protect a machine in hc's list from the
source: a spec for `netc-man-agents-1` runs there once "Step in" is
clicked, as the agent's own runs do. The same holds for any host this
computer can `ssh` to: a source can name one, and "Step in" runs its argv
there as the user. The host name is checked to be a plain name and passed
after `--`, so it can't be read as an ssh option (such as `-oProxyCommand`,
which would run on this computer).

## Attention

A run with `attention` set (the console sets it for `failed` and
`interrupted`) **needs the user** when:

- it is the **latest finished run** of its agent (a later run that didn't
  fail supersedes it, whether or not anyone looked), and
- it hasn't been **seen**: focused in the app, or `bgr seen <node>` (not
  built in the spike).

It is queued in ⌘J after blocked terminals and before plain `done`s, as
`portal:agent/o11y-triage · failed: timeout`. The spike keeps "seen" in
memory per app run. Proposal: a `bg-seen` document on the local core,
`{"bg": "seen", "v": 1, "nodes": {"portal:run/…": <ms>}}`, pruned to
200 entries, so two laptops don't share it (unlike terminal `bg.seen`,
which is a label because the terminal has one; a source node has nowhere
shared to put it).

A source that is **down** shows its nodes dimmed from the last snapshot,
with `portal · unreachable` on the region, like an unreachable host. Its
runs don't raise new attention while it is down.

## Widgets

**Built** (2026-12-31; code in `src/canvas/widgets.rs` and `wfilter.rs`).
This replaces "one block per source". All four steps of
[Widgets as containers](#widgets-as-containers), the proposal that makes
a widget and its items move like the rest of the canvas, are built and
described here.

- **A widget is an entry** `s/<source>/widget/<id>` (8 of `[a-z0-9]`) in
  a region document on this computer's core. The older `s/<source>/fleet`
  is a widget too, so saved layouts carry over. A source may have any
  number of widgets, on any canvas, several on one. A source with no
  entry gets a stand-in on the Inbox. The stand-in is saved the first
  time it is moved, resized or filtered.
- **The entry holds the frame and the filter**: `w` and `h` (world units)
  and `filter` (≤ 200 chars), next to the usual `x`/`y`. `place` copies
  them, so they survive a move. `LayoutChange::Extent` and
  `LayoutChange::Filter` write them.
- **The widget's node is its whole frame** (2027-01-01, step 1 of
  [Widgets as containers](#widgets-as-containers)). It behaves like a
  workspace: its header strip is what you grab, ⇧-click, lasso and wand;
  its body is canvas (a click there pans, starts the wand or a lasso; a
  lasso inside takes the items, not the widget); its corner is
  `Zone::Grip`, resized by `Drag::Resize` like a terminal or a card, the
  contents reflowing as it goes, and `save_layout` writes `Extent` on
  mouse-up (the height as asked, so the frame shrinks back with its
  contents). So arrange, selection bounds, workspace fitting and ⌘K "Go
  to widget" all see the frame. Clicking the strip brings the widget's
  items to the front with it. The rule is `widgets::part_at`.
- **Reflow:** the width is the user's (drag the corner). What is inside is
  laid out again to fit: fleet clusters take as many columns as fit and
  wrap, desk cards fill columns, and deployments wrap under one another
  beside their target. The height never drops below what that layout
  needs. With no saved width, a widget is as wide as the old block was.
- **Filter** (`wfilter.rs`): terms separated by spaces or commas. A bare
  word matches the name; `key:value` matches a field. `*` is a wildcard,
  otherwise a value matches as a substring. `a|b` means either. Terms on
  the same key are alternatives, different keys must all match, and a
  leading `-` excludes. An unknown key matches nothing. The keys:
  - fleet: `host:`, `state:` (live, needs, failed, ok, timeout,
    interrupted, idle), `model:`
  - desk: `urgency:`, `from:` (filer, origin, acting for), `state:`
  - deploys: `env:`, `owner:`, `state:` (deploying, flagged, idle),
    `observed:`, and `kind:`, which picks the deployments shown in each
    target's row rather than the targets
- **Items are nodes per widget**, placed from the widget's corner each
  frame (`Node::in_widget`), so a thing in two widgets has two nodes. ⌘J
  queues it once, preferring the node on the canvas on screen.
- **An item sits in its slot until you move it** (2027-01-02, step 3 of
  [Widgets as containers](#widgets-as-containers)). Dropped somewhere
  else inside its widget's frame, an agent, a decision or a deploy card
  (a target's or a deployment's) is **pinned** there: `LayoutChange::ItemAt`
  on the widget's entry, keyed by its path, an offset from the widget's
  corner (an agent: its middle). A pinned item leaves the flow and the
  rest close the gap (the flow does not route around pins, so a pin may
  sit over a slot); a pinned agent is left out of its cluster's box; the
  frame is never shorter than the flow and every pin drawn, and a
  narrower frame draws its pins inside it (the saved offset is kept). A
  pin whose thing is not listed (filtered out, gone, the source down) is
  kept and not drawn. What a drop writes is one pure function,
  `widgets::drop_rule` (the table in
  [What `fleet_save` does](#what-fleet_save-does)): dragged out of its
  frame, an item is placed on its own (next bullet) or, a deployment, goes
  back to its slot and the status line says so; dropped on another widget
  of its source, any item goes back. A click is not a drop. Runs are never
  pinned or saved.
- **An agent, a decision or a deploy target can be placed on its own**
  (agents: 2026-12-31; decisions and deploy targets: 2027-01-02, step 4
  of [Widgets as containers](#widgets-as-containers)). Dragged out of its
  widget's frame (its middle on no widget of its source), it gets an
  entry of its own, `s/<source>/<path>` in the region it lands in (the
  workspace its middle is in), at its middle (an agent) or its corner (a
  card), as `State::place` writes any entry; its pin in the widget it
  left, if any, is taken out in the same drop. The widgets of its source
  then leave it out: not drawn, not counted, and the rest close the gap
  (a loose target's deployments stay in its row, as a pinned target's
  do). It is drawn as it is in a widget (the same body, size, title and
  colour, `look_of_loose_cards`), and kept when its source no longer
  lists it (its body says it is gone). A decision decided while on its
  own (answered, withdrawn, expired: the desk keeps a few decided ones)
  is drawn faint, its header saying what became of it ("… · answered")
  and its body that instead of the question, until it is cleared. Dropped on any widget of its
  source, or with **⋯ → Back in its widgets** on it (⌘K: "Put focused
  item placed on its own back in its widgets"; the way to clear one where
  no widget of its source is at hand), its entry is removed and it is back
  in the flow. Nothing removes that entry on its own. A deployment
  is not placed on its own: it goes back beside its target
  (`Why::Deployment`), as it is gone when it finishes.
- **A group follows the same rule, node by node.** An item whose widget is
  selected too (or is in a selected workspace) rides with it: the
  selection's movers and an arrangement leave it out (`riding_items`).
  Arranging items (grid, row, column) pins each where it lands, one write
  of several `ItemAt` per widget (`save_layouts` gathers them), as does
  dropping several at once. A pin is shown at once (`cfg_pending`) and
  held (`hold_until`) until its write lands; a first pin saves a
  stand-in widget, as a first move, resize or filter does; a refused
  write lets the documents win.
- **⋯ → Reset layout** on a widget (shown when it keeps a pin) clears its
  pins (`ItemsCleared`); **⋯ → Back to its slot** on a pinned item clears
  that one (`ItemAt` with no place). ⌘K has both for the focused widget
  or item: "Reset focused widget's layout" and "Put focused item back in
  its widget slot".
- **Sidebar WIDGETS** lists only the widgets (and loose agents, not
  loose decisions or deploy targets) on the canvas on screen, with how
  many things each one shows and how many need you. Right-click a row,
  or use its ⋯, for the widget's menu. ⌘K → "Go to widget" still
  searches every canvas.
- **Verbs:** ⌘K → "Add widget to this canvas…" (a list: the source, then a filter), and
  ⌘K → "Filter focused widget". On the header's ⋯: Filter…, Add another
  here, Reset layout (with pins), Move to project, Remove widget. A source keeps at least one widget:
  turn the source off in Settings to hide it everywhere. Settings → "Add
  to this canvas" also adds one.

## Widgets as containers

**Built** (proposed 2027-01-01; all four steps of
[the plan](../plans/widget-containers.md) built by 2027-01-02), all
described in [Widgets](#widgets): step 1, the frame is the node; step 2,
the `items` pins in the state crate (`Entry::items`,
`LayoutChange::ItemAt` and `ItemsCleared`, `Layout::items`; see
[state-layer.md](../architecture/state-layer.md)); step 3, pins in the
app (`drop_rule`, the flows, the group rule, the two menu verbs); step 4,
decisions and deploy targets placed on their own outside a widget
(decision 4). What follows is the proposal as it was, each part marked
with the step that built it. The owner's complaint: everything in a widget
feels outside the node, pane and terminal system. It can't be grabbed,
lassoed or reorganized like the rest of the canvas.

### What was wrong

- ~~A widget's node is only its header strip; resize is a second
  mechanism.~~ Fixed by step 1: the node is the frame, the corner is
  `Drag::Resize` (see Widgets).
- ~~Items can't keep a position.~~ Fixed by step 3: an item dropped inside
  its frame is pinned there.
- ~~A drop has rules per kind, all inside `fleet_save`.~~ Fixed by step 3:
  one pure function, `drop_rule`, decides; `fleet_save` makes the write it
  names. ~~Dragging a lasso's selection detaches the agents one at a time
  and leaves the rest where they were.~~ Each item follows the same rule,
  and an item whose widget moves too rides with it.

### Decisions

1. **Built (step 1).** **The widget's node is its frame.** `Node::size` is the whole frame;
   `Inst.size`, `widget_rect`'s second table, `widget_grip_at`,
   `Drag::WidgetResize` and `fleet.resizing` go. The corner is
   `Zone::Grip`, the drag is `Drag::Resize`, and the save is
   `save_layout` writing `LayoutChange::Extent`. The content still
   reflows to the width, and the height still never drops below what the
   flow needs.
2. **Built (steps 1 and 3).** **A widget behaves like a workspace, not like a card.** Its header
   strip is what you grab, ⇧-click and lasso to select it. Its body is
   canvas: a click there pans or starts the wand, and a lasso inside it
   takes the items, not the widget. This is the rule workspaces have
   (`select_in_lasso`, `region_handle_at`), so `node_at` skips a
   widget's body. A selected or dragged widget carries its items, pinned
   or not: their places are offsets from its corner.
3. **Built (step 3).** **An item is automatic until you move it.** The widget's flow
   (`lay_fleet`, `lay_desk`, `lay_deploys`) proposes a slot. Dropping an
   item somewhere else **inside the frame pins it there**, for every
   kind. The pin is an offset from the widget's corner (an agent: its
   centre, as its own entry already is).
4. **Built (agents before, step 3 for their pins, step 4 for decisions
   and deploy targets).** **Dropped outside the frame, an item is placed
   on its own**, as an agent was already (`s/<source>/<path>` in the
   region it lands in), and the widgets of its source stop showing it.
   Dropped back on a widget of its source, that entry is removed. A
   pinned item's pin is taken out. A deployment is the exception: it
   goes back beside its target (`Why::Deployment`), since it is shown
   only while it runs.
5. **Built (step 3).** **A group follows the same rule, node by node**, with one exception:
   an item whose widget is moving too is carried, not dropped.
   `selection_movers` (and an arrangement's targets) leave such items
   out. Arranging a selection of items (grid, row, column) pins each
   where it lands, in one write per widget.
6. **Built (step 3).** **⋯ → Reset layout** on a widget clears its pins. ⋯ → "Back to its
   slot" on a pinned item clears one.
7. **Built (step 3).** **Runs stay unsaved**, a thing in two widgets stays two nodes, and the
   filter, the stand-in on the Inbox and ⌘J do not change. A first pin
   saves a stand-in, as a first move, resize or filter does.

### The document change

**Built (step 2).** A widget's entry gains `items`, an object keyed by the item's path in
its source:

```json
"s/portal/widget/k3f9a2bq": {
  "x": 40, "y": 60, "w": 900, "h": 420, "filter": "state:needs",
  "items": { "agent/o11y-triage": { "x": 310, "y": 96, "at": 1798761600000 } }
}
```

- `x`, `y`: from the widget's corner, clamped like any position. `at`:
  when it was pinned (ms).
- One new operation, `LayoutChange::ItemAt { path, at: Option<(f64, f64)> }`
  (`None` unpins), and `LayoutChange::ItemsCleared`. Both are pure and
  safe to apply twice; they touch only `items`.
- `State::place` copies the whole entry, so pins survive a move to
  another canvas, also when an older client makes the move. An older
  client draws the widget without them.
- **A pin whose thing is not listed is kept and not drawn** (filtered
  out, or the source is down). Decisions do go away for good, so `items`
  holds at most 200 pins: a write that would exceed it drops the oldest
  by `at`. This is the rule `bg-seen` has.
- This is a wire format. It lives only in this computer's documents, as
  every source entry does.

### What `fleet_save` does

**Built (steps 3 and 4).** `widgets::drop_rule(what,
in_widget, landed, loose, widget_moving)` decides, with this table as its
unit tests; `fleet_save` makes the one write it names. Where an item
landed is its middle: inside its own widget's frame, on another widget of
its source, or elsewhere (`Landed`; for a loose item, "its frame" is any
widget of its source).

| Dropped | Where | Write |
|---|---|---|
| A widget | anywhere | its entry's place (as before) |
| An item in a widget | inside its frame | `ItemAt` on the widget's entry |
| An agent, a decision or a deploy target in a widget | outside it | its own entry; `ItemAt(None)` on the widget's, if it was pinned |
| A deployment in a widget | outside it | nothing: back to its slot, said on the status line |
| An item in a widget | on another widget of its source | nothing: back to its slot |
| A loose item | on a widget of its source | its entry removed |
| A loose item | elsewhere | its entry's place (as before) |
| An item whose widget moved with it | — | nothing |
| A run | anywhere | nothing |

An item that did not move (a click) writes nothing.

### Order of work

1. **The frame is the node.** Built. No format change. Updates the
   `widgets` scene. This alone fixes arrange, bounds, workspace fitting
   and resize.
2. **`items` in `crates/state`**: built. The two operations,
   `Entry::parse`, unit tests in `ops.rs`.
3. **Pins in the app**: built. The table above for agents, decisions and
   deploy cards inside a frame; the two menu verbs; the group rule.
   Proved by harness tests (`src/canvas/tests/pins.rs`) rather than the
   `widget-pins` scene the plan named: the harness pins all three kinds,
   rebuilds from documents holding the pins, drags the widget, lassoes
   and arranges, and resets. The round trip through a real core is
   `crates/state/tests/local.rs`.
4. **Loose decisions and deploy targets** (decision 4): built. The app
   draws them outside a widget, the desk and deploys flows leave a loose
   one out, and `drop_rule` places them on their own instead of sending
   them back. Proved by harness tests in `src/canvas/tests/pins.rs` (out,
   opened again from the documents, back in), not a scene.

### Decided, and risks

The owner answered the open questions as proposed (2027-01-02); step 3
built them so:

- **The flow does not avoid pins.** A pinned item leaves the flow, so the
  others close the gap, and a pin can sit on top of a slot. Making the
  flow route around pins is possible later.
- **Pins and the frame's height.** The frame never drops below the flow
  and every pin drawn, so a pin can't end up outside the frame it belongs
  to. A narrower frame draws pins inside its width (`pin_drawn`; the
  saved offset is kept).
- **Fleet cluster boxes** are drawn around where agents are
  (`layout_fleet_boxes`). A pinned agent is left out of its cluster's box
  (and its counts).
- **Draw order.** Built in step 1: clicking a widget's header brings its
  items to the front with it.
- **An arrangement that reaches past the frame** follows the drop rule
  for each item: one whose middle lands outside is placed on its own (an
  agent, a decision, a deploy target) or goes back (a deployment). The
  frame does not widen for pins.
- **The smaller option, not taken:** items always flow and only step 1
  is done. It fixes the widget as a box but not "reorganize them".

## Layout

**Built** (2026-12-29, issue #4: widgets saved per canvas; see Widgets above for what replaced the block). Below the
proposal, then what was built and how it differs.

**Proposal:** an agent node is an entry in a region document under a new
key kind:

```json
"nodes": { "s/portal/agent/o11y-triage": { "x": 40, "y": 60, "placed": 1766491290000, "label": "o11y-triage · portal" } }
```

- `s/<source>/<path>`. Older clients keep it as an unknown kind (state.md:
  "anything else: kept, drawn as a placeholder"), so nothing breaks.
- It is **near** only in a document on the local core: a source node has no
  machine of its own, so another host's documents can place it but never
  outrank this computer's.
- An agent the source no longer lists keeps its entry, shown as a
  placeholder with its label, until the user removes it. Nothing is cleaned
  up because a source is down.
- Runs are never entries.

The alternative is one document per source (`bg-src-portal`) holding just
that source's layout. It is simpler, but agents couldn't sit in a project's
region next to the terminals working on the same thing, which is the point.

**In the spike** the app drew the source's agents in a computed "Fleet"
region to the right of everything else, in a grid by host, and wrote
nothing.

**Built:**

- `NodeRef::Source { source, path }` in `crates/state` (`s/<source>/<path>`;
  the path may hold `/`, never an empty segment), shown as
  `NodeWhat::Source`. It has no core: near only in this computer's
  documents; layout before any entry goes into this computer's `home`; its
  `label` is `o11y-triage · portal`. Tests: `canvas::tests::source_nodes_*`,
  `tests/local.rs` `source_nodes_are_entries`.
- **The fleet block is a node too:** `s/portal/fleet`, at the block's
  top-left corner. Its header (label, KPI row) is what you drag; its ⋯ is
  the node menu, so "Move to project" moves the whole block. With no entry
  the block is on the Inbox, right of everything else (as in the spike).
- **An agent with no entry is in its block.** Dragging it out places it on
  its own (`s/portal/agent/x`, its **centre**: agents are drawn at a fixed
  size on screen, so a corner would drift with the zoom); dropping it back
  onto its block removes its entry. The app writes source entries only into
  this computer's documents (a drop on another machine's workspace lands in
  the canvas on screen).
  A decision or a deploy target is placed on its own the same way since
  step 4 of [Widgets as containers](#widgets-as-containers), at its corner
  (its size is fixed); see [Widgets](#widgets).
- A source that is off (below) or not configured: its entries are kept
  and not drawn. A placed agent the source stops listing is drawn as
  `name · not listed` until moved back.
- Runs stay unsaved; a run node opens beside its agent (right of the
  block, or of an agent placed on its own) and is on its agent's canvas.
- **Jumping:** the sidebar's WIDGETS (each fleet, with its canvas and
  needs-you count, then agents placed on their own), ⌘K "Go to widget"
  (by name: exact, containing, then letters in order), HUD segments and
  ⌘J all switch to the widget's canvas first.
- **HUD per canvas:** shown where widgets are, unless turned on or off for
  that canvas (⌘⇧F); collapsible to a small bar (its chevron). Toasts show
  where the HUD does. `bg-view` keys: `fleet_hud: {collapsed, on: {<canvas>:
  bool}}` (canvases keyed as `cameras`), and `sources_off: [names]`.
- **Settings** (⌘,, ⌘K "Settings", the gear by PROJECTS): each configured
  source on or off with its connection, where its fleet is and "Place on
  this canvas", and the HUD's two switches. Off means not connected (the
  client is dropped). Saved in `bg-view`, never in the KDL file (Nix writes
  it). Sources start once `bg-view` is read (or after 3 s without it), so
  one turned off never connects.
- Tests: `src/canvas/tests/dashboard.rs` (`the_widgets_scene`, the restart
  included, and `the_prefs_scene`). The scene `BG_SHOT_SCENE=widgets` is
  left with a machine's menu, which needs herdr-core.

## Config (KDL)

```kdl
// A Phoenix Channels source: the agent console's Fleet feed.
source "portal" url="ws://127.0.0.1:4000/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"
// The real console, through Tailscale Serve (a Let's Encrypt certificate):
// source "portal" url="wss://agent-console.tailb22a98.ts.net/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"
// Any program that speaks the frames on stdio.
// source "beads" command="bg-source-beads --db portal_clan"
```

- `url=` or `command=`, not both; `token-env=` only with `url=`.
- `token-file="PATH"` (`~/` expanded) instead of `token-env=`, never both:
  the token is read from the file at every connect. The file must be a
  regular file (or a symlink to one) that group and others cannot read or
  write, and hold one token; a missing, empty or open file keeps the source
  down (`token file PATH: …`) and nothing is sent. `bgr source list` shows
  `token file PATH` (`"token": {"file", "set"}` in `--json`).
- `topic=`: the channel joined, `fleet` (default), `queue` (agent-desk,
  `desk.md`) or `deploys` (deploy-control, `deploys.md`).
- `token-in=`: `"query"` (default, `?token=`) or `"header"` (`Authorization:
  Bearer`, which deploy-control requires); only with `token-env=` or
  `token-file=`.
- Unknown settings and reserved or repeated names are reported by
  `bgr config check` and in the app's status bar, and the entry is skipped.
- `BG_SOURCES` is not read; sources come only from the file (they carry
  tokens' names, so tests point `BG_CONFIG` at their own file).

## How this relates to the plugin notes

The Plugin System note decided (2026-10-22) that a plugin is **a process
with a manifest and a scoped token, speaking the daemon protocol** like
agents and the GUI, with declarative node cards and no plugin code in the
GPU process. Since then the daemon protocol is gone (hc replaced it), and
this first real plugin is a remote service, not a local process.

**Proposed replacement, for plugins that own nodes:**

| Plugin System (2026-10-22) | Sources (this proposal) |
|---|---|
| The plugin connects into Battleground's daemon protocol | **Battleground connects to the plugin**: it serves the Fleet Channel frames (a server, or a command on stdio) |
| A manifest declares `needs: [nodes:create, …]` | The snapshot says what it has (`source`, node kinds); each node lists its `actions` |
| A scoped token issued by Battleground | The **source's own auth** (a token from the environment, Tailscale login); Battleground holds no plugin capabilities |
| `runs-on: local \| any \| host:<name>` | A source runs wherever it likes; **what it opens runs on the spawn spec's `host`** |
| Declarative cards (`title, body, badges, actions, color`) | Typed records with built-in views for known kinds (a generic `title`/`text` fallback for unknown kinds was proposed and is not built) |
| Hook into events | Pushes (`run`, `event`) on the source's own feed |

Why: it is the only shape that works when the plugin is a web service run
by someone else (the console is Portal's, on a server, behind Tailscale),
it keeps Battleground free of any plugin runtime, and a local plugin loses
nothing: it is a `command=` source.

**Not replaced:** harness adapters stay in-process (`harness.md` rejected
external harnesses), and other machines are reached by herdr-core
(`transport.md`). The Providers note's interfaces (worktree, tracker,
review, notifier) are a different thing: Battleground *calls* them during a
playbook. A tracker provider could be a source as well (its issues as
nodes), which is the beads card idea of the Plugin System note.

## Built in the spike

- `crates/source`: records, addresses, the frame codec, the client engine
  (websocket and command), a `Source` trait with the client and an
  in-memory `StaticSource` (tests, the screenshot scene), and
  `bg-fake-source`, a fake console (websocket or stdio) that answers as the
  protocol says and can play runs in a loop.
- `bgr source list`, `bgr read|wait|send` on source nodes, `bgr action`
  (with `--open`), config `source` entries, `bgr guide` lines. `bgr send` to
  a terminal is `bgr mail send` (delivery `auto`); `bgr read --json` on a
  terminal prints `{"id", "text"}`.
- The app (`src/canvas/fleet.rs`): a computed Fleet region per source with
  agent and run nodes, badges and a timeline, failed runs in ⌘J, "Step in"
  and "Run now" buttons, the spawn spec opened through the state layer
  (`create`, labels `bg.source`, `bg.role=step-in`) on its host, or held on
  the card with its argv until "Run here", and
  `BG_SHOT_SCENE=fleet` (`docs/fleet/`).

**Fleet visuals** (`fleet-viz.md`, 2026-12-25) replace the agent and run
cards above: agents as dots, chips or cards by zoom, clusters with a KPI
row, run nodes opened on demand (no runs drawn beside agents any more), the
HUD (⌘⇧F) and failure toasts; `bgr open <source>:run/<id>` (or `agent/…`)
asks the app on this computer to show a node (through `bg-view`'s `open`
field, which hc reports as `Change::View`).

**Not built:** `bgr seen` for source nodes, the `bg-seen` document, the
`machine` map,
"Send" in the app (agents get jobs from `bgr send` only), a confirm before
`run_now`, and the agent's next timer and spool depth (not in protocol v1).

### Try it

```sh
# A fake console on :4000 that plays runs (token "tok"):
devenv shell -- cargo run -p battleground-source --features fake --bin bg-fake-source -- --token tok --play
# Or the mockups' nine agents with a busy week, playing forever:
#   ... bg-fake-source -- --token tok --fleet --play   (--no-history: an older console)
# Another shell: point bgr (./target/debug/bgr) at it, or put the line in
# ~/.config/battleground/config.kdl.
printf 'source "portal" url="ws://127.0.0.1:4000/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"\n' > /tmp/bg-fleet.kdl
export BG_CONFIG=/tmp/bg-fleet.kdl BG_PORTAL_TOKEN=tok
bgr source list
bgr read portal:agent/o11y-triage
bgr read portal:run/b2c3d4e5f6071829 --json
bgr wait portal:run/d4e5f60718293a4b      # blocks until --play finishes it (~8 s), exit 0
bgr wait portal:run/b2c3d4e5f6071829      # finished already: at once
bgr send portal:agent/o11y-triage "look at X"        # refused: control disabled (exit 1)
bgr action portal:run/b2c3d4e5f6071829 step_in --json
bgr open portal:run/b2c3d4e5f6071829       # the app (with herdr-core) opens its run node
```

Against the real console (Tailscale Serve, `wss://`):

```kdl
source "portal" url="wss://agent-console.tailb22a98.ts.net/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"
```

with `BG_PORTAL_TOKEN` set to one of its `FLEET_TOKENS`.

The screenshot scene, with an isolated core (never the default one):

```sh
D=$(mktemp -d /tmp/bgshot-XXXXXX)
env -u XDG_RUNTIME_DIR -u HC_TERMINAL_SOCKET -u HC_TERMINAL_ID \
  XDG_STATE_HOME=$D/state XDG_CONFIG_HOME=$D/config HC_SESSION=bgshot HC_SOCKET=$D/hc.sock \
  BG_SHOT_DIR=docs/fleet BG_SHOT_SCENE=fleet devenv shell -- cargo run --features screenshot
# The fleet visuals (zoom levels, HUD and toast, run nodes): BG_SHOT_DIR=docs/fleet/viz BG_SHOT_SCENE=fleetviz
env -u XDG_RUNTIME_DIR XDG_STATE_HOME=$D/state XDG_CONFIG_HOME=$D/config HC_SESSION=bgshot HC_SOCKET=$D/hc.sock \
  devenv shell -- hc server stop      # stop that core
```

## Open for Nick

1. **Replace the plugin runtime decision for node-owning plugins** with
   sources, as in [the table](#how-this-relates-to-the-plugin-notes)?
   *Recommendation:* yes; keep the old note's "declarative, no code in the
   GPU process" rule, which this keeps.
2. **Layout in region documents (`s/<source>/<path>`)**, or a per-source
   document? *Recommendation:* region documents, so agents can live in a
   project's region.
3. **Where "seen" lives** for source nodes: a local `bg-seen` document
   (per computer), or ask the source to keep it (shared, needs a write
   action)? *Recommendation:* local, until two laptops matter.
4. **Should Battleground gate actions** (a confirm for `run_now`, an
   allow-list per source in the config), or leave it entirely to the
   source? *Recommendation:* leave it to the source, but confirm in the app
   for any action that isn't `step_in`.
5. **`bgr wait` exit code for a failed run:** 0 (the run finished; the
   outcome is printed) as built, or 1 so `bgr wait … && next` stops?
   *Recommendation:* keep 0 and add `--ok` (exit 1 unless `succeeded`) when
   an orchestrator needs it.
6. **Host mapping for spawn specs:** clan machine names
   (`netc-man-agents-1`) aren't hc machine names. A `machine` map per
   source, or name hc machines after clan machines? *Recommendation:* name
   them alike, and add the map only if that fails.
7. **Agents as mail targets:** should `bgr mail send portal:agent/x` work
   too (mail becoming a job, as the Declared Agents note says), or is
   `bgr send` enough? *Recommendation:* `bgr send` is the one verb; mail
   stays terminal-to-terminal.

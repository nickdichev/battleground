# Sources (`crates/source`)

A **source** is an outside program that owns things Battleground shows but
that are not terminals: declared agents and their runs, decisions waiting for
a person, deployments. Battleground connects, receives a snapshot and then
live changes, and can ask the source to do something (an **action**). Every
such thing has an address, `<source>:<kind>/<id>`, and `bgr read`, `wait`,
`send`, `action` and `open` work on it as they do on terminals. No source
code runs inside Battleground; a source only sends data.

Four sources exist, told apart by the channel topic they serve:

| | Fleet (agent console) | Desk (agent-desk) | Deploys (deploy-control) | SigNoz (through `bg-signoz`) |
|---|---|---|---|---|
| Config | `source "portal" url=…` | `… topic="queue"` | `… topic="deploys" token-in="header"` | `… topic="signoz" command="bg-signoz --url … --key-env …"` |
| Topic | `fleet` (default) | `queue` | `deploys` | `signoz` |
| Records | `Agent`, `Run`, `Event`, history rows | `Item` | `Target`, `Deployment`, `Promotion`, `Request`, `fenced` | `Alert` |
| Token | `?token=` | none for a person (Tailscale Serve identifies them) | `Authorization: Bearer` only | none on the wire; the adapter reads SigNoz's key from `--key-env` |
| Design note | `docs/design/sources.md`, `fleet-viz.md` | `docs/design/desk.md` | `docs/design/deploys.md` | `docs/design/signoz.md` |
| Tried against the real service | yes (`docs/fleet-demo.md`); no recording | not yet (recording: plan 5.8 part 2) | not yet (recording: plan 5.8 part 2) | no: against a fake SigNoz only |

The wire contracts of the first three are written down in the services' own
repositories. Here, the fake is the only local copy. SigNoz can't speak the
protocol, so `bg-signoz` (`crates/signoz`) speaks it for SigNoz. The adapter
is the contract, and its reading of SigNoz's API is in `crates/signoz/src/rules.rs`.

## Files

| File | Job |
|---|---|
| `lib.rs` | The public face: the `Source` trait, `Status`, `Update`, `Error`, `Pending<T>`, `start()` from a config entry, `StaticSource` (in-memory) |
| `frame.rs` | The frame codec |
| `wire.rs` | The two transports (`Ws`, `Stdio_`) and TLS |
| `client.rs` | The engine: one thread per source; `engine()`, `session()`, `push()`, backoff |
| `model.rs` | The typed records and the `Model` a client keeps |
| `deploys.rs` | deploy-control's records |
| `signoz.rs` | SigNoz's `Alert` record (topic `signoz`) |
| `addr.rs` | Node addresses, and how `bgr` tells them from terminals |
| `text.rs` | Plain-text views (`bgr read`'s fallback) and short status lines |
| `viz.rs` | What the fleet visuals draw, computed from a `Model`. Pure functions |
| `fake.rs`, `fakedesk.rs`, `fakedeploys.rs`, `fakesignoz.rs` | The fake server for all four topics, with demo data and players (`fake` feature) |
| `recording.rs` | Recorded sessions: the file format, the recorder, the scrubber, the replayer (`fake` feature; `docs/testing.md`, "Source recordings") |
| `bin/fake_source.rs` | `bg-fake-source`: the fake on a port or on stdio, `--replay FILE`, `--record FILE` (`fake` feature) |

Callers: `crates/cli/src/source.rs` for `bgr`; `src/canvas/fleet.rs`,
`fleetviz.rs`, `desk.rs`, `deploys.rs`, `deploys_act.rs`, `alerts.rs` in the
app. A `signoz` source gets alerts widgets (`WKind::Alerts`, `lay_alerts` in
`widgets.rs`; the cards in `alerts.rs`; `docs/design/signoz.md`, step 1b).

**`crates/signoz`** is `bg-signoz`, the adapter: `rules.rs` reads SigNoz's
rule list, `track.rs` turns polls into records to push, `api.rs` is the
HTTP call (blocking `ureq`, the platform's certificate verifier),
`adapter.rs` is the protocol on stdio. Its tests run the real binary
through the real client against a fake SigNoz (`tests/adapter.rs`).

## Wire protocol

**Frames.** Phoenix Channels version 2: a JSON array
`[join_ref, ref, topic, event, payload]`. `ref` numbers a request so its
reply can be matched. A reply is event `phx_reply` with payload
`{"status": "ok"|"error", "response": …}`.

**Transports.** Both are blocking and polled by the engine thread every
100 ms.

| | Websocket (`url=`) | Command (`command=`) |
|---|---|---|
| Framing | One frame per text message | One frame per line on the child's stdin and stdout |
| Heartbeat | Every 30 s; no reply for 60 s ends the connection | None |
| End | Close frame | Child killed |
| Program | — | A bare name is looked for beside the running program first (`bgr`, the app), then on PATH |

**Token.** Appended as `&token=…`, or with `token-in="header"` sent as
`Authorization: Bearer …`. Never both. `vsn=2.0.0` is always appended to the
URL. It comes from `token-env=` (the variable, read when the source starts)
or `token-file=` (`Endpoint::UrlTokenFile`: the file, read at every connect
by `source::read_token_file`). A token file must be a regular file (a symlink
to one is followed), give group and others no access (0400 or 0600), and
hold one token of letters, digits and `-._~+/=`, the checks agent-desk's
headers helper makes; otherwise the connect fails with `token file PATH: why`
before anything is sent, and is retried with the usual backoff, so a file
that appears or is fixed later is picked up.

When a source answers HTTP 401 or 403 the down reason (`bgr source list`,
the app's Settings row) keeps the source's words and adds why: "the token was
rejected: check $NAME" (or "check the token in PATH" for a `token-file`), or
"$NAME is not set or is empty" when the variable held nothing, or "none is
configured" without `token-env` or `token-file`. One function does
it for every topic (`client::TokenHint`, set by `source::start`), so `bgr` and
the app say the same; it names the variable or the file and never holds the token.

**TLS.** rustls with certificates checked by the operating system's verifier.
There is no option to skip verification. The TLS handshake is done before the
websocket upgrade so a refused certificate gives a readable reason.

**What the client sends:**

| When | Frame | Reply |
|---|---|---|
| On connect | `phx_join` on the topic | `ok` with the snapshot |
| After a `fleet` join | `history` `{"since": now − 7 days}` | `ok` with runs |
| `Source::action` | `action` `{"node", "action", "args"}` | `ok` `{"result": {"status", "message", …}}` |
| `Source::read` | `read` `{"node"}` | `ok` `{"text"}` |
| `Source::run` | `phx_join` on `run:<id>`, then `phx_leave` | `ok` `{"run", "events"}` |

**What the server pushes:** `agent`, `run`, `event`, `run_removed`, `item`,
`target`, `deployment`, `promotion`, `request`, `fence`, `alert`. `phx_error` or
`phx_close` on the topic ends the connection; a `reason` in its payload is
kept in the down reason ("the source closed the channel (phx_error):
<reason>"). Anything else is ignored.

**Snapshot:** `{"source": {"name", "protocol"}, "agents": [], "runs": [],
"items": [], "targets": [], "deployments": [], "promotions": [],
"requests": [], "fenced": bool, "alerts": []}`. Every list is optional.

## Nodes and actions

- The address is `<source>:<path>`, where `<source>` is the config name and
  the path is the record's `id` exactly as the source sent it
  (`agent/o11y-triage`, `run/8c1f…`, `request/staging/<uuid>`). The source
  never learns its Battleground name.
- `bgr` decides an argument is a source node when the text before the first
  `:` is a configured source. Reserved prefixes (`role`, `tag`, `card`,
  `self`, `all`, `local`, `t`) are never sources.
- Each record carries an `actions` list of what it accepts now.

| Source | Node | Actions |
|---|---|---|
| Fleet | agent, run | `run_now`, `enqueue_job` (only on an agent that can be asked), `step_in` |
| Desk | item | `answer`, `reply`, `withdraw` |
| Deploys | target | `request_staging`, `promotion_prepare`, `release_start` |
| Deploys | promotion | `ship` |
| Deploys | deployment | `cancel` |
| SigNoz | alert | none (silencing stays in SigNoz) |

An `enqueue_job` reply may carry a `job_id` (`ActionReply.job_id`). The job's
run carries the same `job_id` (`Run.job_id`), while it is still running too,
and `Run.trigger_kind`; a finished ask run carries `Run.answer` (and
`answer_truncated`), which is text from another machine and is cleaned
before it is printed or drawn. All four are optional and absent from older
sources. `bgr send --wait` follows the run with the reply's job id (any run
in the model, so one that already finished, or got its id in a later update,
counts); a reply without one keeps the old rule, the first run of the agent
that began after the send. `read` text ends with the answer.

A `step_in` reply may carry a **spawn spec** (`host`, `argv`, `cwd`,
`title`). The crate only carries it. The callers turn it into a terminal: on
the named host if it is one of hc's machines; in the app, a host hc doesn't
have (a plain host name) is reached with `ssh -t` from a terminal here
(`ssh_argv` in `src/canvas/fleet.rs`); the agent's command itself on this
computer only with explicit consent (`--allow-local`, or the "Run here"
button).

## Threads

```mermaid
flowchart LR
  A["Caller: gpui (app) or blocking (bgr)"]
  subgraph client["Client"]
    S["Shared: Mutex<Arc<Model>>, status, subscribers"]
    T["thread bg-source-NAME: engine() → session()"]
  end
  W["Ws (tungstenite, blocking) or Stdio_ (child + reader thread)"]
  SRC["The source"]
  A -- "commands (only while Connected)" --> T
  A -- "read model, status" --> S
  T -- "edit model, send Update" --> S
  S -- "channel per subscriber" --> A
  T <--> W <--> SRC
```

- One OS thread per source owns the connection. There is no async runtime in
  this crate; callers wait on channels.
- `engine()` loops: open the wire, run one `session()`, close, mark `Down`,
  back off (250 ms doubling to 30 s), repeat.
- **The model is copy-on-write.** Readers get a cheap shared pointer from
  `model_arc()`. The engine edits through `Arc::make_mut`, which copies the
  whole model first if any reader still holds the old pointer.
- On every (re)join the engine builds a new `Model` from the snapshot and
  carries over history, events, traces and finished records from the old
  one. Active records the new snapshot lacks are dropped.

How the two programs use it:

- **`bgr`** opens a new connection per command and blocks up to 10 s for the
  snapshot. No herdr-core is needed, except for `action --open` and `open`.
  `bgr open` does not touch the source: it writes a request into the
  `bg-view` document and the app reacts.
- **The app** keeps one long-lived client per configured source, drains
  updates in bursts, and recomputes the visuals on change. A per-source
  on/off switch lives in `bg-view` (`sources_off`), not in the config.

## Rules for changing it

1. **The record `id` is the key and the address.** A record without `id`
   fails to parse and is dropped (and counted: see rule 2).
2. **Unknown fields survive; a wrong type does not.** Every record keeps
   unnamed fields in `extra`. But a named field arriving with another type
   fails the whole record, and it is dropped. It is **counted**, with the
   last reason: `Model::parse_failures` and `last_parse_error`, from
   snapshots, pushes and `history` rows, summed over the client's life (a
   rejoin adds to it). `bgr source list` shows them (`--json`:
   `parse_failures`, `last_parse_error`) and so does the source's row in the
   app's Settings. The reason is the source's own text: clean it before
   printing or drawing.
3. **A new field always gets `#[serde(default)]`** (or is an `Option`).
   Without it the field is required, and every record from a source that
   does not send it vanishes.
4. **Times are unix seconds kept as `serde_json::Number`**, so integers
   print back as integers.
5. **`ActionReply.status` must be exactly `"accepted"`** to count as
   success.
6. **A refusal is a reply, not an error.**
7. **Commands are never queued.** While not connected, `action`, `read` and
   `run` fail at once. An action sent after a reconnect would surprise a
   caller who gave up. Do not add a retry queue.
8. **Actions are never retried.** One in flight when the line drops is
   `Error::MayHaveHappened` (exit 75 in `bgr`).
9. **Events are deduplicated per (run, `seq`).**
10. **Event `tokens` and `cost_usd` are running totals**, folded with `max`.
11. **No panicking operations on source data.** The source thread edits the
    model under a mutex. A panic there poisons the lock, and the next reader
    is the UI. No `[..n]` slicing of strings from a source, no `unwrap()` on
    parsed data.
12. **Holding a `model_arc()` for long makes the next edit copy the model.**
13. **Dropping a `Client` does real work**: it stops a thread, may kill a
    child, and can block for up to 2 s.
14. **No tokio here.**

Bounds, per source, in memory: 200 events per run; 256 runs with events and
a trace; 7 days of history, and finished runs by the same cut (`Model::prune_history`:
never a live run, one that ended inside the 7 days, an agent's newest finished run, or one whose trace a `run:<id>` join just kept, which `TRACED_RUNS` bounds); 100 decided items; 100 each of finished
deployments, closed promotions and decided requests; 100 recovered alerts.

The run bound has two edges. It reads the source's own timestamps: a run whose
`ended_at` lies in the future is kept until the local clock reaches it. And
"an agent's newest finished run" is counted per distinct agent name, declared
or not, so a source that invents agent names grows `runs` by one each.

## Adding a source kind or node kind

There is no single registration point. All of these change:

1. `crates/config/src/lib.rs`: `SOURCE_TOPICS` and its error text.
2. `model.rs`: a record type, a map in `Model`, then `from_snapshot`,
   `carry_over`, `to_snapshot`, `node_json`, and a bound for finished
   records.
3. `lib.rs`: an `Update` variant and `StaticSource::apply`.
4. `client.rs`: `push()`.
5. `text.rs`: `node_text`.
6. `crates/cli/src/source.rs`: `list`, the `wait` kind lists, `action_on`,
   `no_node`.
7. `crates/cli/src/terminal.rs` (`bgr open` kinds) and `src/canvas/fleet.rs`.
8. `fake.rs`: `handle` and `FakeFleet::url` (behind the `fake` feature), and
   `bin/fake_source.rs` if the fake should play it.
9. `crates/cli/src/guide.md` and a design note.

And a recording of the fake for it (`crates/source/tests/recordings/`, made
by `record-fakes.sh`, with a test in `tests/replay.rs`), plus, in
`recording.rs`, the kind's field names (`SourceKind`'s key and event lists:
a field not listed is replaced in a recording), its fields the
client branches on in `KEEP` (each at its place, with the fixed set of
values the client matches on), and its people, machines and
times under keys the rules do not know (`docs/testing.md`, "Source
recordings").

## The fakes

The fakes, the recorder and replayer, and `bg-fake-source` are behind the
crate's `fake` feature (off by default), so a shipped `bgr` and the app do
not compile them in. What uses them turns it on in its own manifest: the
crate's own tests (it dev-depends on itself with `fake`), `battleground-cli`'s
dev-dependencies, the app's dev-dependencies and its `screenshot` feature.
`bg-fake-source` has `required-features = ["fake"]`: `cargo test
--workspace` builds it, `cargo build` does not; `cargo build -p
battleground-source --features fake --bin bg-fake-source` or the flake's
`bg-fake-source` package (`nix run .#bg-fake-source -- …`) gives it.

One fake server covers all three topics. `FakeState` is shared state behind
a mutex: a `Model`, the expected token, switches, and a log of what it
received. It is served three ways:

1. **In-process over a websocket**: `FakeFleet::serve("127.0.0.1:0", state)`,
   or `serve_tls`. Used by the crate's tests, the CLI's source tests and the
   app's screenshot scenes.
2. **On stdio**: `bg-fake-source --stdio`, which exercises the command
   transport.
3. **As a demo server**: `bg-fake-source` on `127.0.0.1:4000`.
4. **A recording, replayed**: `bg-fake-source --replay FILE` plays a
   session recorded from a source (the fake's, or later a real service's)
   on stdio; `bg-fake-source --record` makes one. See `docs/testing.md`,
   "Source recordings".

Test hooks: `push_agent`, `push_run`, `push_event`, `remove_run`,
`push_item`, `push_deploy`, `set_fence`, `push_alert`, `close_channel`
(`phx_error` with a reason), `drop_all` (hang up without a close frame),
`set_control`, `set_read`, `set_history`.

Asks: `set_control(Control::Ask)` makes `enqueue_job` accept with a job id
(`jobs()` lists them; any other action is refused, as the helper does),
`set_askable(agent, on)` adds or removes `enqueue_job` from an agent, and
`play_ask_run(state, agent, job_id, outcome, answer, step)` plays a run that
carries the job id from its first push, streams events, and ends with the
answer.

`StaticSource` is a simpler stand-in that never touches the network.

What differs from a real source: the fake accepts any URL path and does not
check `vsn`; its `read` text is Battleground's own fallback text; a run
known only from history gets a made-up timeline. The fake was written from
the services' documents, and it is also what the tests check against, so the
tests cannot catch a misreading of those documents.

Demos:

```sh
# Fleet: three agents, runs played in a loop, token "tok"
cargo run -p battleground-source --features fake --bin bg-fake-source -- --token tok --play
printf 'source "portal" url="ws://127.0.0.1:4000/fleet/socket/websocket" token-env="BG_PORTAL_TOKEN"\n' > /tmp/bg-fleet.kdl
BG_CONFIG=/tmp/bg-fleet.kdl BG_PORTAL_TOKEN=tok bgr source list

# Desk
cargo run -p battleground-source --features fake --bin bg-fake-source -- --desk --play --listen 127.0.0.1:4711
# Deploys
cargo run -p battleground-source --features fake --bin bg-fake-source -- --deploys --play --token dca_test
# SigNoz alerts as bg-signoz sends them (no SigNoz involved)
cargo run -p battleground-source --features fake --bin bg-fake-source -- --signoz --play --listen 127.0.0.1:4712
printf 'source "signoz" url="ws://127.0.0.1:4712/signoz/socket/websocket" topic="signoz"\n' > /tmp/bg-signoz.kdl
BG_CONFIG=/tmp/bg-signoz.kdl bgr source list
```

`bg-fake-source` is the flake's `bg-fake-source` package, apart from `bgr`
and the app: `nix run .#bg-fake-source -- --desk --play`, or `nix profile
install .#bg-fake-source`.

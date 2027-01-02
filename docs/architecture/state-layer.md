# The state layer (`crates/transport`, `crates/hcclient`, `crates/state`)

Battleground keeps no state of its own. Three crates store everything in
herdr-core:

- `transport` starts `hc connect` as a child process and hands back its
  stdin/stdout as a byte stream.
- `hcclient` speaks herdr-core's JSON-RPC over that stream.
- `state` turns documents and labels into a typed API (`State`) that the app
  and `bgr` both use.

`docs/design/state.md` has the full reasoning and the facts measured against
hc 0.1.23. This page is the map.

## herdr-core, as this code sees it

- One server per (machine, session). `hc connect` bridges stdio to its unix
  socket and starts the server if it is stopped.
- **Terminals**: ids that are never reused; a record with `argv`, `cwd`,
  `pid`, `labels`, `status` (reported by the program with OSC 7501),
  `foreground`, `parent`, `turn`, `keep`.
- **Documents**: a name (1–32 of `a-z 0-9 - _ .`), a JSON value up to 1 MiB,
  and a version. `doc.set` succeeds only at the version you read, else
  `conflict`. Writing `null` deletes the value but bumps the version. There
  is no way to list documents, so Battleground keeps an index.
- **Labels**: merged per key, last writer wins, no compare-and-swap. An empty
  value removes the key.
- **Events**: `events.subscribe` with a filter; a `doc` event carries only
  the name and version.
- **Machines**: `machine.add`, `machine.list`, and `on: "box"` forwarding.
- **No permissions**: anything that can reach a core's socket can write any
  document and label on it.

The minimum supported version is `MIN_VERSION` in
`crates/hcclient/src/client.rs` (0.1.23). Method names, error kinds, the 3 s
listing wait and the link-lost banner text are observed behavior of that
version, not a published contract.

## Picture

```mermaid
flowchart TB
  subgraph proc["App process (or one bgr run)"]
    UI["caller: gpui (app) or block_on (bgr)"]
    W["thread bg-state-watch (app only)"]
    ST["State / Inner: cache of documents and terminals"]
    SUP["thread hcclient-supervisor: poll machines, probe, reconnect"]
    CONN["thread hcclient-conn-N: read frames, route, write"]
    TR["threads bg-transport-wait / -err"]
  end
  DOG["sh watchdog: kills the group if we die"]
  HCC["child: hc connect (own session and process group)"]
  LC[("local herdr-core")]
  RC[("box's herdr-core")]
  UI --> ST
  W --> ST
  ST --> CONN
  SUP --> CONN
  CONN <-->|"stdin/stdout, framed"| HCC
  TR -.-> HCC
  DOG -.-> HCC
  HCC <-->|unix socket| LC
  LC <-->|"ssh, owned by hc"| RC
  W -->|Change events| UI
```

## `transport`

It runs `hc connect` on this machine (`Options::local` in the app and
`bgr`); reaching other machines is hc's job. A `Target` may name another
command line in its place, which the tests use to reach an isolated core.
`docs/design/transport.md` says what was removed and why.

The `local` launch decides three things:

1. **The binary**: `$BG_HC`, else `herdr-core` beside our executable or on
   `PATH`, else `hc`.
2. **Environment scrubbing**: variables that describe the terminal we were
   launched from (`HERDR_*`, `GHOSTTY_*`, `KITTY_*`, `TMUX*`, …) are removed,
   because `hc connect` may start the core and its terminals would inherit
   them.
3. **Which core**: if `HC_TERMINAL_SOCKET` is set and `HC_SOCKET` is not,
   it is passed on as `HC_SOCKET`. So a program inside an hc terminal talks
   to the core that owns that terminal. **This beats `HC_SESSION` and
   `XDG_STATE_HOME`**; an `HC_SOCKET` you set by hand beats it, and hc reads
   that one itself (`terminal_core`). See the isolation rule in
   [../development.md](../development.md).

`process::spawn` is the careful part:

- The child runs in its own session and process group.
- A small `sh` **watchdog** holds the read end of a pipe whose write end only
  we hold. If our process dies in any way, even `kill -9`, the pipe closes
  and the watchdog kills the group. Rust cannot run cleanup on SIGKILL; this
  is the only way to guarantee no orphaned `hc connect`.
- Between `fork` and `exec` the code must not allocate memory, which is why a
  pid is formatted by hand there.
- The connection lives while any `Reader`, `Writer` or `Handle` is alive.
  Dropping the last one stops the child.

## `hcclient`

| File | Job |
|---|---|
| `client.rs` | The public `Client` and `Options`: `connect`, `list`, `create`, `kill`, `label`, `read`, `send_text`, `attach`, `put`, `doc_get`, `doc_set`, `subscribe`, `machines`, `exec` |
| `conn.rs` | The connection: shared state behind one `Mutex`, the conn thread, the supervisor, probes |
| `frame.rs` | Framed mode: a 9-byte header `channel u32 LE, kind u8, len u32 LE`; kinds DATA, CREDIT, CLOSE, RESIZE, FACTS |
| `addr.rs` | `Machine` (`Local` or `Named`) and `Addr` (`t7`, `box/t7`) |
| `events.rs`, `sub.rs` | Events, and a subscription's queue with flow-control credit |
| `terminal.rs` | An attached terminal: `recv`, `input`, `resize`; `Output::{Data, Restored, LinkLost, LinkBack, Resize, Ended}` |
| `types.rs`, `error.rs` | Records as hc sends them; typed errors |

How it runs:

- **Handshake**: one JSON line `hello` with `framed: true`. Older cores are
  refused.
- **One multiplexed connection**: channel 0 carries requests and replies;
  each attach and subscription opens another channel.
- **Flow control**: hc sends at most 256 KiB ahead of the credit it got
  back. The client returns credit as the caller takes data, so a slow reader
  slows hc down instead of growing memory.
- **Machine lines**: hc sends no event when its line to another machine
  drops. The supervisor polls `machine.list` every 500 ms and **probes** each
  machine with a `doc.get` of the reserved document `hcclient-probe`. A
  machine hc calls connected that has not answered for 5 s is `Link::Silent`,
  and input to its terminals is refused, because hc would accept the keys and
  drop them.
- **Resync**: `Event::Resync` arrives first on every subscription, when hc
  says `missed`, and after a reconnect. It means "read everything again".
- **Errors**: `MachineUnreachable`, `NotConnected`, `MachineSilent`,
  `MachineTooOld` mean nothing was sent. `ConnectionLost` and `LineLost` mean
  the outcome is unknown.

## `state`

| File | Job |
|---|---|
| `state.rs` | The public `State`: constructors, regions, nodes, cards, mail, status, resume, view |
| `engine.rs` | The cache and the write engine: `gate`, `read`, `update`, `set_at` |
| `ops.rs` | The fixed list of operations, each a pure function from one document to an edit |
| `doc.rs` | The document envelope, limits, read-only typed views |
| `syncstore.rs` | `bg-sync`, the replicated canvas: its envelope, the core's peer id, load and save of a Loro snapshot, status |
| `keys.rs` | `NodeRef`, `RegionKey`, `CardRef`, document names, `Cores` (core id ↔ machine) |
| `rank.rs` | Which of a node's entries in the old region documents shows it (the import, and the canvas built from them when `bg-sync` can't be read) |
| `canvas.rs` | `Canvas`: regions in drawing order, one `NodeView` per node, projects |
| `syncmodel.rs` | The canvas document of the sync engine ([the plan](../plans/sync-engine.md), S1): projects, workspaces, one `place` value per node and layout keys in a Loro document; its operations (every canvas write, since S5), and `canvas()`, today's `Canvas` built from it |
| `import.rs` | The import of the old region documents into `bg-sync` (pure): applied in memory for reads, carried by writes, and frozen and written once per core by the app (S4, S5) |
| `attention.rs` | `attention()`: the pure "needs the user?" function |
| `labels.rs` | The `bg.*` labels |
| `resume.rs`, `watch.rs` | The resume fallback; the watch loop |
| `relay.rs` | The app's relay of `bg-sync` between machines: the pure merge and its thread |
| `trim.rs` | The relay's trim of `bg-sync`'s history and its replay of a copy left behind it (pure), and its record in the envelope |

### Documents

All names start with `bg-`. Each is a JSON object with `"bg"` (its kind) and
`"v"` (schema version, 1).

| Document | On | Holds |
|---|---|---|
| `bg-regions` | every core | The old index of region ids and creation times: only read (imported into `bg-sync`), frozen at `"v": 2` by the app ([below](#writes-s5-the-import-and-the-freeze)) |
| `bg-r-<id>` | every core | One old region: `name`, `color`, `rect`, `meta`, `created`, `nodes`; only read, frozen like the index |
| `bg-cards` | every core | That core's cards |
| `bg-mail-<terminal id>` | every core | One terminal's mailbox |
| `bg-restore` | every core | Resume-fallback claims |
| `bg-view` | local core | Camera, panels, current project, theme, source switches, `open` requests |
| `bg-sync` | every core | The replicated canvas (a Loro snapshot): projects, workspaces, placement and layout. Every canvas write goes to the writer's own core's copy; the app relays and imports; `State::canvas` and `bgr sync status` read it. See [below](#the-replicated-canvas-bg-sync) |

Node keys inside a region's `nodes`:

| Key | Node |
|---|---|
| `t/<core id>/<terminal id>` | A terminal |
| `c/<core id>/<n>` | A free card |
| `s/<source>/<path>` | A source's node |
| anything else | Unknown: kept, drawn as a placeholder |

A source widget's entry (`s/<source>/widget/<id>`, or the older
`s/<source>/fleet`) carries, besides `x`, `y` and `placed`, its frame `w`,
`h`, its `filter` and its pins, `items`: an object keyed by item path
(`agent/x`, `item/7`), each `{x, y, at}`. `x` and `y` are an offset from the
widget's corner, `at` is when it was pinned (ms). Rules:

- A reader keeps at most 200 pins, skips one that is malformed or whose
  path has an empty segment (the entry and its other pins stay usable), and
  clamps positions.
- `LayoutChange::ItemAt { path, at }` pins (`Some`) or unpins (`None`) one
  item; `LayoutChange::ItemsCleared` removes all. They are queued with the
  other layout changes, coalesced per path (a clear replaces every queued
  pin), and **written together in one edit** (`ops::node_items`), so
  arranging several items is one write. The time is read once before the
  edit and passed in, so a retry after a conflict writes the same pin.
- Past 200 pins the oldest by `at` go (ties: by path), never one written in
  that edit. Unknown fields on the entry and inside a pin survive.
- `place` copies the whole entry, so pins survive a move between regions.
- `Layout.items` (`crates/state/src/canvas.rs`) carries them to the app,
  beside `w`, `h` and `filter`. The app reads them into `WidgetCfg::items`
  (`widget_cfg_from`), draws a pinned item at its pin, writes `ItemAt` when
  an item is dropped inside its widget (several in one write for an
  arrangement) and `ItemsCleared` for ⋯ → Reset layout
  ([design/sources.md, Widgets](../design/sources.md#widgets)).

A project is a region with `meta.kind = "project"`; a workspace joins it with
`meta.project`.

Labels on terminals: `bg` (`1` = Battleground made it), `bg.name`, `bg.role`,
`bg.tags`, `bg.hook` (the hook's status report), `bg.turn`, `bg.seen`,
`bg.decl` (`need-user` / `waiting`), `bg.restore`, `bg.offer` (files the
program offers the user: `bgr offer`).

### Three kinds of client

| Constructor | For | At start | Cleans up? |
|---|---|---|---|
| `State::watch` | the app | Subscribes, lists every machine's terminals, reads every machine's documents (all together), starts `bg-state-watch`; mailboxes are counted by the loop after | Yes |
| `State::once` | `bgr` commands that list | One listing of every machine | No |
| `State::bare` | hooks and one-terminal commands | Nothing | No |

`bare` exists because hc's listing waits about 3 s for any machine that does
not answer, which made every hook take 3 s.

**The start-up calls have timeouts.** In order, the app's start
(`src/canvas/hosts.rs`, `start_watch`) makes these calls, each with a bound:

| Call | Bound | When it runs out |
|---|---|---|
| hcclient `Client::connect`: start `hc connect`, `hello` | `hello_timeout` (10 s) | `hc::Error::HelloTimeout` |
| hcclient `Client::connect`: the first `machine.list` | `ping_timeout` (5 s) | `hc::Error::HelloTimeout`; the connection is closed |
| `State::start`: `machine.list` | `Options::call_timeout` (10 s) | `DidNotHappen { silent: true }` |
| `State::watch`: `events.subscribe`, then its first event | `call_timeout` each | `DidNotHappen { silent: true }` |
| `State::watch`: the resync's listing of every machine | `Options::list_timeout` (6 s: hc waits about 3 s for a machine that doesn't answer, so longer means the core itself isn't answering) | skipped, not a failure (below) |
| The resync's document reads, then `view()` and `cards()` | `call_timeout` each | the read failed; the document is read again later |

`DidNotHappen { machine: this machine, silent: true }` is "this machine is
not answering; nothing was changed": every call here is a read (or a
subscribe), so nothing was sent that changes anything (`bgr` exit 1, never
75). `relay::start` starts a thread and makes no call. So neither
`Client::connect` nor `State::watch` hangs on a core that took the
connection and stopped answering: the start fails and the app tries again
3 s later, as after any failed start. Not bounded: the app's early listing
of this machine's terminals (`connected`, hcclient's `list`, no timeout),
which runs beside the start and holds nothing; and, after the start,
hcclient's reconnect, whose re-subscribes and re-attaches have no timeout of
their own (its first `machine.list` has `ping_timeout`, as on the first
connect).

### The write engine

Every document change goes through `Inner::update(machine, name, f)`:

1. **Gate**: refuse at once unless the machine is connected.
2. **Read** the document (cached on the first try, fresh after a failure).
3. **Apply** `f` from `ops.rs`. If nothing changed, stop.
4. **Write** at the version read.
   - Conflict: read and apply again with backoff, for 5 s, then `Busy`.
   - Outcome unknown: wait for the line, read and apply again. A write that
     did go in then changes nothing in step 3. After the pending expiry it
     gives up with `MayNotHaveBeenSaved` (exit 75 in `bgr`).

This works only because every operation is safe to apply twice, with the
same inputs: a token made once per call. A second `bgr` run makes a new
token, so running a command again after a 75 can apply it twice (scan bug
26).

The connection's failures on a write have a failure point and a test
(`crates/state/tests/faults.rs`): the `hc connect` child dying or freezing,
its pipe closed, a request or reply lost, a stale version. A read that fails
has a point (`doc.get`) but only an `#[ignore]`d test (scan bug 28). These
have none: the gate refusing at the start, a write refused after an unknown one, a permanent
refusal, `set_at`'s plain conflict and a remote machine's `LineLost`. The points are
hcclient's `fail` module, compiled only with its `failpoints` feature, which
no shipped build turns on ([testing.md](../testing.md#scale-and-fault-tests)).

### The replicated canvas (`bg-sync`)

Item S2 of [the sync-engine plan](../plans/sync-engine.md); the model is S1,
the relay S3 ([below](#the-relay)), the import and the read switch S4
and the writes S5 ([below](#writes-s5-the-import-and-the-freeze)). One
document per core:

```json
{"bg": "sync", "v": 1, "lib": "loro 1.21.4", "peer": "<16 hex>", "snap": "<base64 Loro snapshot>"}
```

- `lib` must be exactly this client's (`syncstore::LIB`, equal to the pins
  in `crates/state/Cargo.toml`); another is `Error::OtherLib`, never
  decoded. A newer `v` is `ReadOnly` for writes and still decoded for reads.
- `snap` may be trimmed (a Loro shallow snapshot, written by the relay:
  [below](#the-relay)); an edit of a trimmed copy saves it trimmed.
- On the app's own core, `relay` is the relay's record (`{"synced",
  "trimmed"}`, ms). Other clients keep it, like any field they don't know.
- `trim` (`{"at": <ms>, "by": "<peer>", "root": "<trim point>"}`) says which
  trim a trimmed copy holds and when it was made (the trimming relay's
  clock and core); the relay writes it with every snapshot it writes over a
  copy. `dropped` (`{"at": <ms>, "ops": <n>}`) notes the last time the relay
  wrote over this copy and dropped its edits ([below](#the-relay)). Both are
  kept by every other write.
- Every client of a core edits with the same Loro peer id, derived from
  that core's id (`syncstore::peer_of`: the two 64-bit halves XORed). A
  write forwarded to `box` edits as `box`. The compare-and-swap is what
  makes one id per core safe: a writer that loses the race throws its
  bytes away, so no two operations share an id.
- `Inner::update_sync` is `update` with load-apply-save in the middle: load
  the snapshot into a fresh `LoroDoc` as the core's peer, run the caller's
  `FnMut(&LoroDoc)`, and write a new snapshot only if the version vector
  moved. An unknown outcome is decided by content: read again, run the
  closure again; being idempotent, it changes nothing when its edit went
  in. (The version vector can't decide it: another writer on the same core
  may have used the same op ids, docs/design/sync.md §5.)
- Bytes that don't decode, and a panic inside Loro while loading or saving
  (`catch_unwind`), are `Error::Corrupt`; the copy is dropped and nothing
  is written. Loro decodes containers lazily and panics on bad ones, so
  `load` reads every container (`get_deep_value`) inside the guard: a copy
  that loads can be read without a panic. A panic in the caller's own
  closure is `Error::Refused`, not `Corrupt`. A write past 1 MiB is refused
  before it is sent (`Error::Refused`, which counts as
  `did_not_happen()`; `Invalid` does not, as `type_resume` returns it after a write). After an
  unknown outcome, any refusal on the read-again, the copy's or the
  operation's own, is `MayNotHaveBeenSaved` for `bg-sync` ([below](#writes-s5-the-import-and-the-freeze)).
- Public calls: `State::sync_update`, `State::sync_doc` (read-only),
  `State::sync_status` (`bgr sync status`), `State::relay_problems`.
  `battleground_state::loro` is the pinned library for callers.

### The relay

Item S3 of [the sync-engine plan](../plans/sync-engine.md), in `relay.rs`
(S3a: the merge and the write-back) and `trim.rs` (S3b: the trim and the
replay). It keeps every machine's copy of `bg-sync` the same. Only the app
runs it: `Options::relay`, which the app sets and only `State::watch`
reads; `bgr` never relays, trims or replays, and a watch client without
the option doesn't either.

- **Its own thread**, `bg-state-relay`, beside the watch loop's. The watch
  loop wakes it (a bounded channel of one) when it hears a `bg-sync` change
  on any machine, when a machine comes back (after reading that machine's
  copy afresh in `load_machine`, so the round doesn't write at a version
  read before it went away), after a resync, and once at start. A round
  starts 200 ms after the first wake-up, so a burst is one round.
- **A round** reads every usable machine's copy (this one first) from the
  cache and merges them with `relay::merge`, which is pure: copies whose
  cores share a peer id are refused before either is loaded
  (docs/design/sync.md §5); the rest go through `syncstore::load` (the
  guarded load). The merge starts from a copy of the one trimmed last (the
  only one the others' changes can go into; with none trimmed, this
  machine's) and imports the others one by one, in the listing's order. A
  copy Loro refuses (`UsedOpID`: ids already used for other changes) is
  left out, and the merge starts again without it, so **when two copies
  conflict, the one imported later is left out** (fine while every machine
  added is the owner's). Left out means `Error::Unmergeable` (or the load's
  `Corrupt`, `OtherLib`, `Unreadable`; a newer `v` is `ReadOnly` and isn't
  merged either): logged to stderr when it changes, kept for
  `State::relay_problems`, never written over.
- **A copy behind the trim** (below) can't be imported: Loro says its
  changes depend on history the trim dropped
  (`ImportUpdatesThatDependsOnOutdatedVersion`), or would keep them
  waiting. A copy that imports but lacks the history the merge's changes
  start from is behind too. Each is kept aside, and its edits are replayed
  into the merge (`trim::replay`): its version that the merge also has
  (every change of it the merge's version vector counts) is its last sync;
  each key of a root map it changed since (set or removed) is set again as
  a new edit if the merge still holds what it held then, and lost to the
  newer value otherwise. The replay edits with a fresh random peer id, so
  they can't collide with the ids the copy used while away. Values are
  compared, so a key changed and changed back by another machine counts as
  untouched. Several copies behind: in the listing's order, a later one's
  edit to a key an earlier one replayed is lost.
- **Two copies trimmed apart** (two relays cut off from each other for more
  than 7 days, each trimming its own side; or one relay whose trim reached
  one copy and not another, then a second trim): the copy behind is
  trimmed past its own last sync too, so neither copy holds the state at
  their split and what it changed can't be told (`trim::replay` returns
  `None`: its trim point isn't in the version the merge also has). **The
  copy with the most recent trim wins** (decided by the owner): the other
  is written over with it (`Fate::Drop`, compare-and-swap at the version
  read, like `Replace`), its edits since its last sync are dropped, the log
  says how many ops, and its envelope gets `dropped`. "Most recent" is
  `trim::Stamp`, compared as (`at`, `by`, `root`) from the copies' own
  `trim` fields: the trimming relay's clock, then its core's peer id, then
  the trim point. A `trim` field that doesn't name the copy's own trim
  point, or is missing or junk, counts as time 0. Read from the copies
  alone, it is the same on every relay, whichever copy it reads first, and
  the winner's stamp is written with its snapshot, so once one relay has
  written, no relay finds anything to do (no ping-pong). When the copy
  apart wins, the merge starts again from it (each restart from a greater
  stamp, so it ends), and the copies on the losing side are behind it or
  apart from it in turn. Two Macs' clocks are compared as they are, so
  one running ahead wins. Only this case drops edits. A copy merely
  behind the trim (its history reaches its last sync) is still replayed,
  and a copy refused for any other reason (a peer id, bytes that don't
  load, ids the library refuses) is still left out and never written.
- **The trim** (`trim.rs`, decision 6): when the merge would be stored at
  900 KiB or more, or when the relay's record says some machine's copy
  hasn't been merged for more than 7 days and nothing was trimmed since,
  the merge is trimmed at its latest version: a Loro shallow snapshot,
  which drops the history before it. Loro puts the trim point at one head
  (at two, their common ancestor). A trim that drops nothing, or doesn't
  shrink the document, isn't made. The version vector, and so ops per
  peer, stays the same.
- **The relay's record**, `{"synced": <ms>, "trimmed": <ms>}` in the
  `relay` field of this core's own envelope (kept by every write, like any
  field a client doesn't know): `synced`, the last round in which every
  machine added here was read and merged with no problem (written at most
  hourly, and at once when there is none yet); `trimmed`, the last trim.
  "Away more than 7 days" is `now - synced > 7 days` with `trimmed` older
  than `synced`, so an absence is trimmed past once. The clock is
  `Options::relay_clock` in tests.
- **The write-back**, each copy at the version the round read (its fate,
  `relay::Fate`):
  - `Lacks` (its version vector isn't the merge's): the merge's changes
    imported through `Inner::update_sync_from`, which is `update_sync` with
    its first attempt at that version. A write that lost the race reads
    again and imports into the fresh copy, so the racing write survives.
  - `Replace` (the merge is trimmed and this copy isn't, or is trimmed
    elsewhere; or it is behind the trim): the merge's snapshot written over
    it with `Inner::set_at`, compare-and-swap at the version read, so it
    can't drop a change the merge didn't see. One that loses the race is
    read again, and the round runs again 200 ms later: the racing write is
    merged then (or, its copy now behind the trim, replayed).
  - `Drop`: the same write as `Replace`, for a copy trimmed apart whose
    trim lost (above); `dropped` is set in its envelope.
  - `Has`: nothing.

  The relay makes no edits of its own but the replays, and writes nothing
  when every copy has everything. Writes to several machines run together.
- **Errors**: a read or write that may pass without any change to the
  copies (an unknown outcome that stayed unknown past the expiry, `Busy`,
  a failure on the line) is logged, kept, and the round runs again after
  5 s. A refusal that would only repeat (a write past 1 MiB, a copy left
  out, a newer schema) is logged and kept, and waits for the next wake-up:
  a change, or a machine back. After an unknown outcome the write loop
  itself reads again and imports again; an import of changes already there
  records nothing, so it writes nothing. The relay has no caller, so its
  errors are only logged. A panic ends the relay's thread (logged), not the
  app.
- **Cost**, per round: every copy decoded, about three times each held in
  memory (the loaded copy, its export, the merge), one snapshot of the
  merge to measure it, and a whole snapshot per write; each round that
  writes is followed by one that finds nothing to do. Measured in S4 (a
  release build, `import::tests::relay_cost_of_an_imported_canvas`) with an
  imported canvas of 120 regions and 1,100 nodes on two cores (terminals
  with layout fields and labels, 100 widgets with 20 pins each): 240 KiB
  stored (a 180 KiB snapshot), 15 ms for a round whose copies are the
  same, 16 ms for one where a copy lacks one import, 27 ms for the import
  itself. Since the import runs after every change to a region document,
  each such change costs one whole-snapshot write here and one per machine.
- **Nothing is told to the user.** `bgr sync status` runs `relay::merge`
  (without trimming) on the copies it reads, without writing, and calls a
  copy the relay would leave out `unmergeable`, one behind the trim
  `behind`, and one trimmed apart whose trim loses `apart`; each copy's
  `dropped` is shown as read.

### Writes (S5), the import and the freeze

Items S4 and S5 of [the sync-engine plan](../plans/sync-engine.md), in
`state.rs` and `import.rs`.

- **Every canvas write goes to this core's `bg-sync`** (`Inner::write_canvas`,
  through `update_sync` on `Machine::Local`): `create_region`,
  `update_region`, `delete_region`, `place`, `remove_entry`, the layout
  flush, a child placed by its parent (`watch::place_child`) and the
  cleanup of a node proved gone (`syncmodel::forget`). Each is one of
  `syncmodel`'s operations. `bgr` writes its own core's copy and never
  relays or trims; the app's relay carries it to the others. Every
  machine has the same authority over every project and workspace
  (decision 1), so a write is never refused because the machine a region
  was made on, or a node runs on, is away (decision 2); only that
  machine's own documents (cards, mail) are. The `on` of `create_region`
  is kept for callers and not used.
- **One key each.** A move is one write of the node's `place`; a delete is
  one write of the region's `deleted` (its members keep their placement,
  which then reads as the Inbox at the same spot); a frame change that
  keeps the members where they are (`RegionChange::Frame`) is one write of
  the `rect`, which keeps the origin they are measured from (`ox`, `oy`).
  So a crash can't leave a node in two places, and a move racing a delete
  (or replayed after a trim) lands in the Inbox. `rank.rs`, placement
  repair and put-then-drop are no longer used for writes (S7 deletes them).
- **The read view** (`syncmodel::canvas`): every live project and workspace
  in the copy, whatever core made it, keyed as this computer's
  (`RegionKey.machine` is `Local`: it is in every copy) and writable; an
  Inbox (`home`) for this computer and for each machine with a node in it
  (its access is its machine's reach). `State::regions(on)` is every
  project and workspace and `on`'s Inbox. Names can't be kept unique
  across copies edited apart: `find_region` refuses a name two share
  (`Ambiguous`, ids oldest first), and a workspace naming its project by
  name is in the oldest of that name (`Canvas::project_of`).
- **After an unknown outcome** any refusal on `bg-sync`, the copy's
  (`ReadOnly`, `OtherLib`, `Corrupt`, …) or the operation's own (a region
  deleted meanwhile, a name taken meanwhile), is `MayNotHaveBeenSaved`
  (exit 75): the operation sees the copy after its own write may have gone
  in, so it can't say that write didn't. A refusal on the first attempt
  depends only on what was sent before anything was (exit 1).
- **The import** (`import::apply`, pure, safe to apply twice) writes what a
  client read of the old region documents into a copy, **only what the
  copy doesn't have**: a project or workspace not in it (its index time as
  `created`, its core as `core`; a project's nodes made absolute, its
  frame listed); each node's placement, ranked over every document read as
  today's canvas does (`rank.rs`, the importing core as "here"), only on
  its core's first import (no record yet) and only over a placement with
  an older `at` (a node in a `home` gets `h`); layout fields, labels and
  pins where the copy has none. Per core it records, in `imported`, the
  version of each document read, the importing core, that core's `home`
  (color, meta), and `partial` when something couldn't be imported (a
  region id another core has, a region whose kind changed, an unknown kind
  in two regions, a document of a newer schema or not ours). It takes
  nothing out, except a project or workspace an earlier import of its core
  brought in whose own document now reads `null` (version above 0: deleted
  by an older client, read even when the index no longer lists it): marked
  deleted. A listing never deletes (a stale or `null` index leaves regions
  as they are). A region document that is frozen (below) is
  imported like one of ours; one of any other newer schema is not.
- **Reading never writes it.** `State::canvas` is this core's copy with the
  import of every machine still to be imported applied in memory
  (`import::sync_model`, kept per version of the copy and of the documents
  read): a machine read whose old documents were written and whose core has
  no record in the copy, or whose index isn't frozen yet. So `bgr`'s
  read-only commands stay read-only. `load_all` reads every usable
  machine's index, and the rest of its old documents only while it is still
  to be imported. The canvas is built from the old documents only when the
  copy wasn't read or doesn't load (another library, bytes that don't
  decode, a newer `v`).
- **A write carries it** (`import::Carry`): the same import goes into the
  copy in the same save as the write, so what the write acts on is there.
  It freezes nothing.
- **The app freezes, then imports, once per core** (`import::round`, at the
  start of each relay round, for each usable machine still to be
  imported): every listed region document and `home`, then the index at
  the version whose listing it froze, are written with `"v": 2`
  (`doc::FROZEN`, content kept; an absent index or `home` becomes an empty
  frozen one), so a client older than S5 fails loudly (`ReadOnly`) instead
  of writing where nobody reads; then what it froze is imported. A machine
  away is imported when it is back; a core whose old documents were never
  written is left alone. Failures are logged when they change
  (`bg import: …`) and tried again next round.
- **What an older client writes before the freeze** is kept where the
  import's rules allow (a new region; a move, on a core's first import)
  and lost where they don't (a region's fields, or a move, once its core
  was imported). Decision 4 of the plan: every machine is updated together.

### The watch loop

One thread, `bg-state-watch`. On every 100 ms tick or event it handles hc
events (reading a document unless the cache already has that version, which
is how our own writes are skipped; the documents a batch of queued events
names are read together first, `prefetch`), keeps terminal records current, places a
new child terminal in its parent's region, recomputes attention and resume
offers, flushes queued layout, and, once documents have been quiet 500 ms,
cleans up (a node proved gone leaves `bg-sync`).

**It reads together.** The thread runs one future (`block_on`), so "together"
means several requests out on hc's one connection at once, their replies
awaited side by side (`join_all`, `zip`), not more threads. A resync lists
every machine's terminals (inside `list_timeout`), reads this core's
`bg-sync`, then every usable machine's documents at once, and each machine's
documents at once (`load_machine`: index and `home`, then the listed regions;
cards, claims, the view, `bg-sync`). So a slow machine costs one round trip
or one call timeout, not one per document, and machines don't wait for each
other. Measured with two machines behind a line that holds each chunk
0.25 s (`tests/watch.rs`, `documents_are_read_together`): the first full read
went from 12.3 s to 1.5 s, a resync from 12.1 s to 1.3 s, `bgr`'s
`once` + `load_all` from 4.6 s to 1.5 s. Documents whose read failed
(`reread_dirty`) are read again together too.

Only mailboxes have a cap (64 at a time, below). Everything else sends all
its reads at once, so what bounds the requests out together is the number
of documents: at a resync, for each usable machine, index and `home`, then
its regions (those its index lists, and those an earlier import recorded),
then cards, claims, the view and `bg-sync`; after that, the distinct
documents in one batch of events, or those whose read failed. Since the sync
engine (S5) the canvas is one `bg-sync` per core and no new region document
is written, so the region count is what old-format cores already had and
doesn't grow. That is acceptable because a request out costs one small
frame and one future on the watch thread, no thread and no buffer of its
own, and all of them share hc's one connection, so more of them queue on
the line rather than add load. The cost shows on a slow line with many large
documents: each read has the plain `call_timeout` (10 s, not scaled by size
like a write's), so the last replies of a big batch can run out. One from a
batch of events is marked dirty and read again 2 s later, together with the
others; one from a resync stays unread until its document's next change or
the next resync. The canvas draws meanwhile from what came. A cap like
`MAIL_BATCH` would bound it if a machine ever has hundreds of documents.

**Mailboxes are read lazily.** Reading a machine's documents doesn't read its
terminals' mailboxes: it queues them (`Shared::mail_due`), and the loop
counts up to 64 at a time, together, on machines that are usable, after the
start has returned (`read_due_mail`); one whose read fails is tried 2 s
later. A count arrives as `Change::Mailbox`, so an unread badge appears after
the canvas. How long after, measured in `tests/watch.rs`
(`documents_are_read_together`: 3 machines, 2 of them behind a line that
holds each chunk 0.25 s, 6 terminals with mail each): every badge was in
2.1 to 8.2 s after the start began, with the canvas at 1.5 s (eleven runs:
2.1, 2.6, 4.6, 5.1, 5.1, 5.1, 5.1, 6.6, 8.1, 8.2, 8.2 s). One batch of 18 mailboxes takes
about 0.5 s there; the rest is the loop's first pass, which handles the
events queued during the start (the relay's writes among them, one read per
event) before it counts mail. It is one thread, so a busier start, or a
slower line, waits longer. As at start before, counting tells no message as new
(`Change::Mail`): a mailbox whose first read since a resync comes from its
own `doc` event is counted only, too. Mail delivery does not depend on it:
`send_mail` writes the mailbox and types, and the recipient reads it
itself.

**A listing that times out is no listing.** The resync, a machine coming
back and the look each list every machine inside `list_timeout`; one that
runs out is skipped (records kept, nobody asked, nothing cleaned up), never
taken as empty.

**A new core id forgets the old core.** Each machine's core id is kept as
last seen (`Shared::core_ids`, kept when the machine goes). hc refuses a
different core on an existing machine's line ("a different core answers
there"), so this happens when the user removes a machine and adds it again
under the same name (reinstalled, its state lost), or when this process
reconnects to another local core under the same socket. Then everything read
from the old core is forgotten (`Shared::set_machine`, `set_local`:
documents, terminal records, counts, the cached `bg-sync` parse); otherwise
the old core's documents, at higher versions, would beat the new core's in
the cache for ever. This is this client's memory only: nothing is written,
and nothing is cleaned up because of it.

When the new id is noticed matters, because herdr-core's compare-and-swap
compares version numbers only: a write at the old core's cached version
lands on the new core when its document happens to be at that version
(`tests/watch.rs`, `a_write_after_a_new_local_core_…`, shows it without
the guard: the old core's cards went over the new core's). Otherwise it
conflicts, and the next attempt reads again. The local core's id comes from
the connection's `hello`, and `gate` (before every read and write) checks
it, so the old core is forgotten before anything is read from or written
to the new one; the one gap left is a reconnect that lands between `gate`
and the call being sent. A named machine's id comes from hcclient's
`machine.list` poll (every 500 ms, longer on a slow line). A poll that sees
the machine gone makes `gate` refuse it (not added) until a poll sees it
back with its new id, which forgets the old core first. So the window is
open only when the machine is removed and added again between two polls:
until the next poll, reads are answered from the old core's cache, and a
write built from that cache lands on the new core if the versions match
(scan bug 37).

**Its end is told.** The thread ends quietly when the last `State` handle
goes, and after telling `Change::Failed`. Otherwise (it panicked, caught
with `catch_unwind`, or hc's event stream closed without a `Failed`) it
sends `Change::Ended { why }` as its last change, `why` starting
"panicked: " for a panic. The `State` still works after it: its lock
recovers from a panic (`Inner::lock`), and writes go straight to hc, not
through the thread. Only what the thread kept current (documents others
write, terminal records, attention) stops changing. The app keeps its
`State` and asks for a restart ([app.md](app.md#panics)).

**Gone has a strict meaning.** Only `terminal.get` answering `not_found`
while the machine is usable proves a terminal is gone. A `removed` event or a
terminal missing from a listing only says whom to ask, because hc lists a
slow machine as connected with no terminals.

### Attention

A pure function of a terminal's record, its children, its parent and the
time; ten rules, first match wins. `needs_user` is the only thing the badge
and ⌘J count. The rule table is in
[cli-and-harness.md](cli-and-harness.md#attention).

### Mail and typing

`send_mail` writes one mailbox document per recipient, then may type a nudge
or the message into the recipient. Before typing it reads the recipient
again and checks: same live program, not a bare shell, not blocked by any
signal, not a working Claude whose hooks run, and it passes `if: idle` to hc.

## Rules for changing it

### Documents

1. **Collections are objects keyed by id, never arrays**, so two writers
   that touch different entries merge cleanly.
2. **Operations edit the JSON in place and touch only their own fields.**
   The typed structs in `doc.rs` are for reading only. Writing a document by
   serializing a typed struct silently deletes fields a newer client wrote.
3. **Every operation must be pure and safe to apply twice.** The engine
   calls it again after a conflict or an unknown outcome. A new operation
   needs a token or an "already there?" check.
4. **`"v"` rises only when an existing field changes meaning.** A document
   with a higher `v` is read-only for this client. Adding a field needs no
   bump.
5. **Deleted is `null` above version 0; never-written is `null` at 0.**
6. **A new document type needs an entry in `Kind::of_name`**, or it is
   treated as a region.
7. **Key any cache by (machine, document name),** and forget a machine's
   entries when its core id changes (`Shared::set_machine`).

### Machines

8. **Never store an `Addr` or `Machine` in a document.** Store a `NodeRef`.
9. **A region lives for ever on the core it was made on.**
10. **Never clean up because something is missing from a listing.**
11. **Three words for a bad line, kept apart:** *unreachable* (hc says so),
    *silent* (hc says connected, our probe disagrees), *too old*.

### Labels and typing

12. **Labels have no compare-and-swap.** Anything that must happen exactly
    once goes through a version-checked document claim first.
13. **`pid` in `bg.hook`, `bg.decl`, `bg.restore`, `bg.offer` is the terminal's pid as hc
    reports it**, never `getppid()`. A label counts only while its pid is the
    terminal's current pid.
14. **Any new path that types must go through `State::typing_held`** and the
    bare-shell check.
15. **Pass strings from documents, labels and other machines through
    `state::clean`** before printing.

### Concurrency

16. **No tokio.** Code that needs a tokio runtime panics at run time, not at
    compile time.
17. **Lock order in hcclient:** the connection state first, then a
    terminal's or subscription's own lock.
18. **Never hold a lock across `.await`.** Copy what you need out first.
19. **The watch thread is one loop.** Anything slow inside it delays every
    other change: read documents together (`join_all`), not one after
    another, and give every call that can wait on another machine a
    timeout.
20. **Dropping is an action.** Dropping a `Terminal` detaches; a
    `Subscription`, unsubscribes; the last `Client`, kills `hc connect`; the
    last `State`, stops the watch thread. A dropped `doc_set` future may
    still have written.

### Hand-kept lists

- `FORWARDED` and `WAITS` in `hcclient/src/conn.rs` are lists of hc method
  names. A forwarded method missing from `FORWARDED` does not count as
  hearing from that machine.
- The link-lost banner is matched as the literal bytes `[line to NAME lost`.
- `is_bare_shell` knows eight shell names.

## Environment

| Variable | Read by | Meaning |
|---|---|---|
| `HC_TERMINAL_ID` | `bgr` | Set by hc in each terminal: who "self" is |
| `HC_TERMINAL_SOCKET` | transport, `bgr hook`, the screenshot guard | Set by hc in each terminal: the owning core's socket. Passed on as `HC_SOCKET` unless that is set |
| `HC_SOCKET`, `HC_SESSION`, `XDG_STATE_HOME`, `XDG_RUNTIME_DIR` | hc itself | Which core, and where it keeps state |
| `XDG_CONFIG_HOME` | hc, `crates/config` | Config location |
| `BG_HC` | transport | Another hc binary |
| `BGR_TEST_HOLD` | state, cli (debug builds) | A test pause before a write, or after a `bgr wait` read |

An hc terminal exports `HC_TERMINAL_ID`, `HC_TERMINAL_SOCKET`, `HC_SCOPE` and
`OSC7577_TOKEN`. It does not export `HC_SOCKET`.

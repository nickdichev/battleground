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
| `rank.rs` | Which of a node's entries shows it; which hidden entries repair may drop |
| `canvas.rs` | `Canvas`: regions in drawing order, one `NodeView` per node, projects |
| `syncmodel.rs` | The canvas document of the sync engine ([the plan](../plans/sync-engine.md), S1): projects, workspaces, one `place` value per node and layout keys in a Loro document; its operations (not used for writes until S5), and `canvas()`, today's `Canvas` built from it |
| `import.rs` | The app's import of the region documents into `bg-sync` (pure, S4), and the read switch: when `State::canvas` reads `bg-sync` |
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
| `bg-regions` | every core | The index of region ids and creation times |
| `bg-r-<id>` | every core | One region: `name`, `color`, `rect`, `meta`, `created`, `nodes` |
| `bg-cards` | every core | That core's cards |
| `bg-mail-<terminal id>` | every core | One terminal's mailbox |
| `bg-restore` | every core | Resume-fallback claims |
| `bg-view` | local core | Camera, panels, current project, theme, source switches, `open` requests |
| `bg-sync` | every core | The replicated canvas (a Loro snapshot); written by the app's import and relay (and tests), read by `State::canvas` when it holds what the region documents hold, and by `bgr sync status`. See [below](#the-replicated-canvas-bg-sync) |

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

| Constructor | For | At start | Cleans up and repairs? |
|---|---|---|---|
| `State::watch` | the app | Subscribes, reads every machine's documents and terminals, starts `bg-state-watch` | Yes |
| `State::once` | `bgr` commands that list | One listing of every machine | No |
| `State::bare` | hooks and one-terminal commands | Nothing | No |

`bare` exists because hc's listing waits about 3 s for any machine that does
not answer, which made every hook take 3 s.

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
([below](#the-import-and-the-read-switch)); writes move to it in S5. One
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
  unknown outcome, a refusal on the read-again (`ReadOnly`, `Unreadable`,
  `OtherLib`, `Corrupt`, `Refused`) is `MayNotHaveBeenSaved` for `bg-sync`.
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

### The import and the read switch

Item S4 of [the sync-engine plan](../plans/sync-engine.md), in `import.rs`.
Until S5 every write still goes to the region documents, so the import
keeps `bg-sync` up with them, and `State::canvas` reads `bg-sync` only
when it provably holds what they hold.

- **The import** (`import::apply`, pure, safe to apply twice) writes what
  this client read of the region documents into a copy of `bg-sync`: each
  project and workspace with its fields (its index time as `created`, its
  core as `core`; a project's nodes made absolute, its frame dropped), and
  each node once, at the entry today's canvas shows (`rank.rs`, the
  importing core as "here"), with its layout fields, label and pins; a
  node in a `home` gets `h`, the core whose `home` it was. Per core it
  records, in the `imported` root map, the version of every document read
  (`bg-regions`, `home`, each listed region), the importing core, that
  core's `home` (color, meta) if it has one, and `partial` when something
  couldn't be imported (a region id another core has, a region whose kind
  changed, an unknown-kind key in two regions).
- **It never deletes what a listing leaves out.** A core not read keeps
  everything. A node a read document placed, and that no read document
  has any more, is unplaced. A region whose document reads `null` is
  marked deleted; one no longer listed stays, unshown (the switch shows
  only the regions a record names). The region documents are only read.
- **Only the app imports**, like the relay: at the start of each relay
  round, into this core's copy, when what it read isn't what the copy's
  records say (so once per change to a region document; the watch loop
  wakes the relay for those too). A machine not read yet (away when the
  app started) is imported once it is. Failures are logged when they
  change (`bg import: …`) and tried again next round.
- **The read switch** (`import::fresh`): `State::canvas` builds from this
  core's copy (`syncmodel::view`) when, for every machine whose region
  documents this client read, the copy's record names exactly the versions
  read, isn't `partial`, and every document read is of a schema this
  client reads; and every node with entries in the documents read is
  placed where this client's own ranking of those entries puts it
  (`places_agree`: a copy another core imported ranked its own documents,
  which may include a region or a machine this client doesn't have). It
  shows only the cores read. Else it builds from the region documents, as before;
  the unit tests check both give the same `Canvas`. `bgr` reads this core's
  `bg-sync` with the region documents (`load_all`); the watch client
  reads it in `load_machine` and tells `Change::Regions` when it changes.
  The parsed copy is kept per version (`Shared::sync_model`).
- **Where the two can differ**: with two app computers importing the
  same change at once, which of a node's entries on two cores wins can be
  the other app's pick, when this client's ranking agrees with it
  (untested, like every second-app case). A project's frame is copied
  (`projects` `<id>/rect`), so `RegionView.rect` is what the documents
  have; its nodes are still measured from the origin.
- **Not waited for**: quit doesn't wait for an import write (it runs on
  the relay thread, outside the write lanes); the next start imports again
  (idempotent). `bg-sync` is decoded on the calling thread, once per new
  version, so once per saved drag on the app's main thread (about 8 ms for
  120 workspaces).

Moving a node between regions has no transaction: `State::place` writes the
target first with a `placed` stamp, then drops the source entry. A crash in
between leaves two entries. Readers show one, chosen by `rank::compare`, and
the watch client's repair later removes the loser.

### The watch loop

One thread, `bg-state-watch`. On every 100 ms tick or event it handles hc
events (reading a document unless the cache already has that version, which
is how our own writes are skipped), keeps terminal records current, places a
new child terminal in its parent's region, recomputes attention and resume
offers, flushes queued layout, and, once documents have been quiet 500 ms,
repairs and cleans up.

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
7. **Key any cache by (machine, document name).**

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
    other change.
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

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
| `syncmodel.rs` | The canvas document of the sync engine (not used yet; [the plan](../plans/sync-engine.md), S1): projects, workspaces, one `place` value per node and layout keys in a Loro document; its operations, and `canvas()`, today's `Canvas` built from it |
| `attention.rs` | `attention()`: the pure "needs the user?" function |
| `labels.rs` | The `bg.*` labels |
| `resume.rs`, `watch.rs` | The resume fallback; the watch loop |
| `relay.rs` | The app's relay of `bg-sync` between machines: the pure merge and its thread |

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
| `bg-sync` | every core | The replicated canvas (a Loro snapshot); written by nothing yet but tests and the app's relay, read by `bgr sync status`. See [below](#the-replicated-canvas-bg-sync) |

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
the relay S3 ([below](#the-relay)); the switch of reads and writes to it (S4,
S5) comes later, so nothing reads it to draw the canvas yet. One document per core:

```json
{"bg": "sync", "v": 1, "lib": "loro 1.21.4", "peer": "<16 hex>", "snap": "<base64 Loro snapshot>"}
```

- `lib` must be exactly this client's (`syncstore::LIB`, equal to the pins
  in `crates/state/Cargo.toml`); another is `Error::OtherLib`, never
  decoded. A newer `v` is `ReadOnly` for writes and still decoded for reads.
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

Item S3 of [the sync-engine plan](../plans/sync-engine.md) (the trim, S3b,
comes next), in `relay.rs`. It keeps every machine's copy of `bg-sync` the
same. Only the app runs it: `Options::relay`, which the app sets and only
`State::watch` reads; `bgr` never relays, and a watch client without the
option doesn't either.

- **Its own thread**, `bg-state-relay`, beside the watch loop's. The watch
  loop wakes it (a bounded channel of one) when it hears a `bg-sync` change
  on any machine, when a machine comes back (after reading that machine's
  copy afresh in `load_machine`), after a resync, and once at start. A
  round starts 200 ms after the first wake-up, so a burst is one round.
- **A round** reads every usable machine's copy (this one first) from the
  cache and merges them with `relay::merge`, which is pure: copies whose
  cores share a peer id are refused before either is loaded
  (docs/design/sync.md §5); the rest go through `syncstore::load` (the
  guarded load) and are imported one by one into one fresh document. A copy
  Loro refuses (`UsedOpID`: ids already used for other changes; or changes
  left waiting for history the others lack) is left out, and the merge
  starts again without it. Left out means `Error::Unmergeable` (or the
  load's `Corrupt`, `OtherLib`, `Unreadable`; a newer `v` is `ReadOnly`
  and isn't merged either): logged to stderr when it changes, kept for
  `State::relay_problems`, never written over.
- **The write-back**: each copy whose version vector isn't the merge's gets
  the merge imported, through `Inner::update_sync_from`, which is
  `update_sync` with its first attempt at the version the round read. A
  write that lost the race reads again and imports into the fresh copy, so
  the racing write survives. The relay makes no edits of its own (an import
  only), and writes nothing when every copy has everything. Writes to
  several machines run together.
- **Errors**: a read or write that fails (unreachable, `Busy`, an unknown
  outcome that stayed unknown past the expiry) is logged, kept, and the
  round runs again after 5 s. After an unknown outcome the write loop
  itself reads again and imports again; an import of changes already there
  records nothing, so it writes nothing. The relay has no caller, so
  `MayNotHaveBeenSaved` and a refusal after an unknown outcome are only
  logged; the next round re-reads everything. A panic ends the relay's
  thread (logged), not the app.
- **Nothing is told to the user.** `bgr sync status` runs `relay::merge` on
  the copies it reads, without writing, and calls a copy the relay would
  leave out `unmergeable`.
- The trim (S3b) goes between the merge and the write-back.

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

# A sync engine for Battleground: research

> Research notes behind [the sync-engine plan](../plans/sync-engine.md), kept as written on 2027-01-01 (read-only research on `main` at `1c004a1`). The scratch crate it mentions was not kept; spike S0 redoes the measurements in the repo.

Read-only research on `main` at `1c004a1`, 2027-01-01. No repo code was
changed. Web facts come from two research agents (sources in section 1).
Measurements come from a scratch crate I built and ran on this Linux machine:
`/tmp/claude-1000/s/656389429856/scratchpad/crdt-spike` (Loro 1.21.4,
Automerge 0.13.0, Yrs 0.28.2, rustc 1.100.1, release build).

## Summary

- **A CRDT library fits, and the design gets simpler than today's.** One
  replicated "canvas" document holds projects, workspaces and every node's
  placement. Each core keeps a full copy in one herdr-core document. Every
  client reads and writes only its own core's copy; the app merges copies
  between the cores it reaches. A remote `bgr` then sees and edits every
  project with the Mac asleep.
- **We do not need a movable tree.** Store a node's region as a field of the
  node (`place[node] = {r, x, y}`). A move is then one write to one key, so a
  node cannot be in two regions and nothing needs repair. A tree CRDT would
  be worse: tree node ids are made by the creating peer, so two machines
  placing the same terminal would make two nodes. (Neither Automerge nor Yrs
  has a move operation today anyway; only Loro does.)
- **The choice is between Yrs and Loro, and it is not clear-cut.** My lean is
  **Yrs**: it drops overwritten values by itself (5,000 edits grew the
  document 3%), an old copy still merges afterwards, and it adds the least
  code (40 crates, about 0.7 MB). **Loro** has the stronger format promise
  (1.x) and "mergeable" child maps, but its history only shrinks with a
  trim that breaks any copy that has not caught up (I reproduced the
  error), it is developed almost by one person, and it had many panic bugs
  in the last six months. **Automerge** is third: it never drops history and
  has no way to compact, which is a wall under herdr-core's 1 MiB limit.
- **One peer id per core, guarded by the document version.** A random id per
  `bgr` run cost 52 KB of version vector after 5,000 runs in Loro (45 KB in
  Yrs); one id per core cost 7 bytes. herdr-core's compare-and-swap on the
  core's own document is the lock that makes a fixed id safe.
- **What goes away:** `rank.rs` (near/far, `placed` stamps), repair,
  put-then-drop moves, the per-core region index, `project_of`'s three-step
  lookup, "a region lives on the core it was made on", and later the
  `bg.project` fallback. **What stays:** mail, restore claims, labels,
  cards' content, `bg-view`, the attention function, all typing rules.
- **First step is a spike** (plan item S0) that settles Yrs against Loro on
  six named points. Then seven pull requests; five are testable on Linux.
- **Two things the owner must decide early** (section 6): every machine gets
  equal authority over the whole canvas (today a host can only affect its
  own regions), and edits to an unreachable machine's nodes become allowed
  and merge later (today they are refused).

## 0. Constraints, checked in code

| Constraint | Where |
|---|---|
| A document is JSON up to 1 MiB with a version; `doc.set` succeeds only at the version read | `crates/hcclient/src/client.rs:426-465` |
| Writes are read, apply, write at that version, retry on conflict for 5 s; unknown outcomes are re-read | `crates/state/src/engine.rs:267-334` |
| No compare-and-swap across cores; a move writes the target, then drops the source | `crates/state/src/state.rs:714-780` |
| Which entry shows a node: real before automatic, near before far, higher `placed` | `crates/state/src/rank.rs:29-37`; repair in `watch.rs:556-596` |
| `bgr` reads "this core plus the machines it added" | `state.rs:578-584`, `1284-1289` |
| A watch client ignores a document whose name it does not know | `doc.rs:52-61` (`Kind::of_name` gives `None`), `watch.rs:290-330` (`_ => {}`) |
| A document with a higher `"v"` is read-only for an older client | `engine.rs:202-208` |
| `hc` 0.1.23 here has no `doc` subcommand; documents are reached only over the RPC | ran `hc doc --help` |
| PR #63 (https://github.com/nickdichev/battleground/pull/63) is merged: `labels::PROJECT`, `labels::Project` (`labels.rs:20,166`), `label_projects` (`src/canvas/projects.rs:156`), test `a_terminal_knows_its_project_from_its_label` (`crates/cli/tests/cli.rs:1504`) | |

A CRDT snapshot is bytes, so it is stored as a base64 string inside the JSON
document. That leaves about 750 KiB of raw bytes per document.

## 1. Libraries

### What the workload is

A few projects, up to about 100 workspaces, up to a few thousand nodes. The
common edit overwrites one small value (a drag, a resize, a move). Copies can
be apart for days. Every copy must fit one 1 MiB document. Bytes arriving
from another machine are untrusted.

### Measured here

Same workload in each library: 1,000 keys, 21,000 overwrites of a small JSON
string value.

| | Loro 1.21.4 | Automerge 0.13.0 | Yrs 0.28.2 |
|---|---|---|---|
| Full save after 21,000 edits | 317,623 B | 99,604 B | 83,953 B (v2 encoding; 330,405 B in v1) |
| With history trimmed | 20,411 B (shallow snapshot) | not possible | automatic (the figure above) |
| Time for the 21,000 edits | 30 ms | 359 ms | 21 ms |
| Load the result | 0.2 ms | 34 ms | 3.9 ms |
| One edit as a delta | 152 B | 179 B | not measured |
| 5,000 runs of "load, one edit, save", new peer id each run | 24 KB → 377 KB; version vector 52,469 B | 8 KB → 117 KB | 80 KB → 217 KB; state vector 44,677 B |
| Same, one fixed peer id | 24 KB → 154 KB; version vector 7 B | 8 KB → 27 KB | 80 KB → 83 KB; state vector 7 B |
| Time per "load, one edit, save" (fixed id) | 1.3 ms | 3.2 ms | 0.9 ms |
| Crates pulled in (`cargo tree -e normal`) | 132 | 54 | 40 |
| Added to a stripped release binary | about 5.2 MB | about 3.3 MB | about 0.7 MB |
| tokio | only in `Cargo.lock`, through a wasm-only `js-sys`; not built here | none | none |

The starting sizes differ because the three stored the initial values
differently in my test; compare the growth, not the start.

Behavior I checked by running it:

- **Loro, two copies edit the same things at once** (same node moved by
  both, one renames a region while the other resizes it, both create the same
  child map with `ensure_mergeable_map`): both copies end equal, fields
  merged, the node in exactly one region. Importing the same bytes twice
  changes nothing.
- **Loro's winner is by logical clock, not time.** A copy with 101 edits beat
  a later write from a copy with 1 edit.
- **Loro, plain `insert_container` on both sides:** one side's child is
  hidden. `ensure_mergeable_*` avoids it.
- **Loro, deleting a map key while another copy edits the child:** the delete
  wins and the edit is hidden.
- **Loro trim, the bad case:** a copy trimmed past what another copy has seen
  cannot take that copy's edits, and the other cannot load the trimmed
  snapshot. Both fail with `ImportUpdatesThatDependsOnOutdatedVersion`; the
  stale copy's later imports sit "pending" for ever.
- **Loro trim, the good case:** trimming at a version both copies already
  have keeps them syncing, also when both are trimmed.
- **Automerge keeps both values of a conflict** (`get_all`), so our own code
  could pick by a timestamp. A child object made on both sides gives two
  objects, one hidden.
- **Yrs, an old copy meets one that has dropped 10,000 overwritten values:**
  they merge and end equal.

### From the web (2027-01-01)

**Loro** (MIT)
- 1.21.4 on 2026-12-29; 1.x since 2024-10-23. About 20 releases in 12
  months, 11 since 2026-10-22. https://crates.io/crates/loro/versions
- "Loro 1.0 has stabilized the data format and will not have any breaking
  changes." Old binaries can fail on newer data
  (`IncompatibleFutureEncodingError`). https://loro.dev/docs/tutorial/encoding ,
  https://docs.rs/loro/1.21.4/loro/enum.LoroError.html
- One main developer: 69 of the last 100 commits, most of the rest bots.
  https://github.com/loro-dev/loro/graphs/contributors
- Mergeable child containers arrived in 1.13 (merged 2026-05-30), with about
  a dozen follow-up fixes since. https://github.com/loro-dev/loro/pull/991 ,
  https://loro.dev/blog/mergeable-containers
- Shallow snapshots: "Peers can only sync if they have versions after the
  shallow snapshot point." No other garbage collection.
  https://loro.dev/docs/concepts/shallow_snapshots
- Peer ids: the docs say never reuse one across concurrent writers, and allow
  a fixed id only under a lock with load-before-edit. A collision now returns
  `UsedOpID`; before 2026-09-25 it panicked.
  https://loro.dev/docs/concepts/peerid_management ,
  https://github.com/loro-dev/loro/issues/1118
- Recent panics and divergence, mostly fixed in days: #1215, #1382, #1449,
  #1446, #1262 (a 94-byte update made import allocate 34 GB). Open: #1487
  (import panics on 1.21.4), #1469. https://github.com/loro-dev/loro/issues
- Movable tree: Kleppmann's algorithm, moves ordered by (logical clock, peer),
  cycles ignored. No move between two documents.
  https://loro.dev/blog/movable-tree (2024-07-18)
- No sync protocol in the core. The websocket crates need tokio.
  https://crates.io/crates/loro-websocket-server

**Automerge** (MIT)
- 0.13.0 on 2026-12-18; eight releases in 12 months; still 0.x. Two full-time
  maintainers. https://crates.io/crates/automerge ,
  https://github.com/automerge/automerge
- File format unchanged from Automerge 2 to 3; no written guarantee.
  https://automerge.org/blog/automerge-3/
- "The serialized form of a document contains complete history." No
  compaction. https://automerge.org/automerge-binary-format-spec/
- No move: issue #352 open since 2022; draft PR #706
  (https://github.com/automerge/automerge/pull/706) closed 2026-09-08, "it'll
  need to be a reimplementation".
- `with_actor`/`set_actor` are deprecated since 0.13.0 (my build warned).
- Its repo/sync crates (`samod`, `automerge_repo`) are async and call
  themselves experimental. https://github.com/alexjg/samod
- `autosurgeon` 0.14.0 (2026-09-17) is maintained, but it writes whole typed
  structs, which is the thing our "edit only your own fields" rule forbids.

**Yrs** (MIT)
- 0.28.2 on 2026-11-19; still 0.x, with breaking releases (0.28 changed the
  subscription API). Two maintainers. https://crates.io/crates/yrs
- Garbage collection is on by default: deleted content is dropped, a small
  marker stays. https://raw.githubusercontent.com/yjs/yjs/main/INTERNALS.md
- Map conflicts are decided by client id, not time; the loser is discarded.
  https://docs.rs/yrs/latest/yrs/types/map/struct.MapRef.html
- Array move was removed in 0.27 (PR #617,
  https://github.com/y-crdt/y-crdt/pull/617, merged 2026-05-20). Never a tree.
- Two live writers with one client id corrupt the document.
  https://docs.yjs.dev/api/faq
- Not verified: a written format-stability promise for Yrs. (My belief: the
  Yjs update format v1 has been unchanged for years. The spike must test it.)

**Ruled out**

| Library | Why |
|---|---|
| cr-sqlite | Last release 2024-01-17; needs SQLite, which item 1.2 of `docs/plan.md` just removed. https://github.com/vlcn-io/cr-sqlite |
| diamond-types | Text only. https://github.com/josephg/diamond-types |
| `crdts` | Building blocks only; last release 2023-08-08. https://crates.io/crates/crdts |
| p2panda, iroh-docs | tokio is mandatory. https://crates.io/crates/p2panda , https://crates.io/crates/iroh-docs |
| Keyhive / Subduction | "Early release preview", unstable API. https://github.com/inkandswitch/subduction |
| Electric, PowerSync, Ditto, Jazz, json-joy | Need a server, or are not Rust (from memory, not fetched) |

**No ready-made sync engine fits** "one relay that can only read and write
blobs on each machine, no async runtime". All three core libraries support
the pattern we need with a few lines: exchange versions, ship what is
missing, import. Published benchmarks are text-heavy, pre-date Automerge 3
and come from interested parties (https://github.com/dmonad/crdt-benchmarks,
https://github.com/zxch3n/crdt-benchmarks); I trust the table above more for
our workload.

### Verdict

| | Yrs | Loro | Automerge |
|---|---|---|---|
| Stays small without coordination | **yes** | no: trim only at a version every copy has | no: never shrinks |
| A long-offline copy can always merge | yes (tested) | only if never trimmed past it | yes |
| Format promise | 0.x, unverified | **1.x, stated** | 0.x, stable in practice |
| Children made on two sides merge | no: use flat keys | **yes** (`ensure_mergeable_*`, 7 months old) | no: use flat keys |
| Robustness record | not researched | many recent panics | not researched |
| Footprint | **smallest** | largest | middle |

Lean: **Yrs**, with Loro as the fallback. The spike (S0) decides.

## 2. Mapping our data

### What becomes replicated

One document, the **canvas**, the same on every core:

```
projects   <id>            → name, created ms, deleted ms
regions    <id>            → name, color, rect, project id, meta, created, deleted ms
place      <node key>      → { r: <region id> | <project id> | absent (Inbox), x, y }   one value
layout     <node key>/<f>  → cols, rows, min, min_workers, lock_workers, font, label
```

- **`place` is one value per node**, so region and position change together.
  That matters because `x`, `y` are relative to the region.
- **`layout` and region fields are separate keys**, so a resize on one
  machine and a drag on another both survive. In Yrs these are flat keys in
  one map (`<node key>/cols`); in Loro, mergeable child maps.
- **One Inbox.** Today each machine has a `home` region. A node with no
  region is in the Inbox; nothing else is needed.
- **Deletes are a `deleted` field, not a removed key.** A removed key loses a
  concurrent edit (tested in Loro), and our rule is never to clean up
  something because it is missing.
- **A reference that names nothing is resolved on read**: a workspace whose
  project is deleted shows in the Inbox, a node whose region is deleted shows
  in that region's project. This is today's rule for `meta.project`.
- Node keys stay as they are (`t/<core id>/<terminal id>`, `c/<core>/<n>`,
  `s/<source>/<path>`). Unknown keys and fields are kept, as now.

### What stays plain per-core JSON

| Thing | Why it stays |
|---|---|
| `bg-mail-<id>` | A queue for one terminal on one core; nothing to merge |
| `bg-restore` | An exactly-once claim; it needs compare-and-swap, which a CRDT does not give |
| Labels (`bg.hook`, `bg.turn`, `bg.seen`, `bg.decl`, …) | Status of one terminal, on its core, read by everyone who lists it |
| `bg-cards` | A card lives with its core; where a free card sits moves into `place` |
| `bg-view` | This computer's camera and panels. Two laptops want different ones |

### Storage in herdr-core

One document per core, name `bg-sync` (it must not start with `bg-r-` or
`bg-mail-`, or old clients would parse it):

```json
{ "bg": "sync", "v": 1, "lib": "yrs", "peer": 4412385, "snap": "<base64>" }
```

- **A write** is today's engine with a different middle: read the document,
  load the snapshot with this core's peer id, apply one operation, save,
  `doc.set` at the version read. On a conflict, throw the loaded copy away
  and start again from a fresh read. Cost measured: 1 to 3 ms.
- **The peer id is the core's** (bits of its core id). It is safe because
  every edit under that id is made from the core's stored copy and published
  only by a version-checked write to that same document. A writer that loses
  the race has shown its edit to nobody. This is the "strict single
  ownership" both libraries ask for.
- **An unknown outcome** (exit 75 today) gets easier: read again; if the
  copy's version already covers our edit, it went in.
- **Size.** State for 1,000 nodes and 100 regions is 24 to 80 KB. A whole
  snapshot is rewritten on every write. If that is too slow over ssh, add a
  second document of small appended updates that the app folds into the
  snapshot (plan item S8). I would not build that first.

### The relay

Only a watch client (the app) relays. On a `doc` event for `bg-sync` on any
machine, when a machine comes back, and at start:

1. Read the local copy and that machine's copy (the cache has them by
   version).
2. Load both into one document. If neither adds anything, stop.
3. Write the merged snapshot to each side that lacked something, at the
   version read. A conflict means someone wrote meanwhile: go to 1.

There is no separate "exchange version vectors" call, because herdr-core can
only hand over the whole document. The relay creates no edits of its own, so
peer ids are not involved. It runs on its own named thread, because the
watch loop must stay fast. It never types into a terminal.

An unreachable machine is skipped; nothing is queued for it and nothing is
lost, because the local copy holds everything and the next relay sends it.

### Two app computers

Each laptop relays with the machines it has added. A machine both have added
(`box`) carries changes between them: A to `box`, then `box` to B. Two
laptops that share no machine do not sync. Conflicts between them are
resolved by the library's rule, the same as any other pair.

## 3. What this replaces

| Today | After |
|---|---|
| `crates/state/src/rank.rs`: near/far, `placed` stamps, four-level order | Deleted. A node has one `place` value |
| Repair in `watch.rs:556-596` | Deleted. There are no duplicate entries |
| `State::place`: write target, then drop source; `ops::node_put`, `node_drop`, `node_put_if_absent` | One write to `place` |
| `bg-regions` index and one `bg-r-<id>` per region, per core | One map in the canvas document |
| `Canvas::project_of` looking on the workspace's core, then local, then anywhere, then by name (`canvas.rs:163-181`) | `regions[id].project`, one lookup |
| "A region lives for ever on the core it was made on"; `RegionKey { machine, id }` (143 uses in 25 files) | A region is just an id. `RegionKey` can keep its shape with `machine = Local` until the last step |
| A region dimmed or read-only because its host is unreachable (`Access`) | Regions are always editable; only the terminals of that host are dimmed |
| `bg.project` label as the remote's only knowledge of its project | Not needed once `bgr` reads the local copy. Keep it until old `bgr`s are gone |
| The "annex" idea from the earlier investigation | Not needed |
| `ops.rs` rule "safe to apply twice" for region and node operations | Given by the library for merges; the engine's retry re-applies to a fresh read as now |

What stays unchanged: the write engine's gate and retry loop, `hcclient` and
`transport`, attention, mail and typing rules, resume, labels, sources, the
strict meaning of "gone" (a terminal's `place` and `layout` keys are removed
only after `not_found` from a reachable machine, and only by a watch
client), `state::clean` on every string read from the canvas document.

## 4. Migration and old versions

- **Import, per core, by the app.** The app already builds one `Canvas` from
  every core's region documents, with one winning entry per node. It writes
  that into the canvas document: projects, workspaces (with the project the
  app resolved), each node's winning placement and layout. Keys are the
  existing ids, so running it twice writes the same values.
- **A core that is offline at that moment** is imported when the app next
  reaches it. Each core's `bg-sync` records that its old documents were
  imported.
- **Every machine's `home` becomes the Inbox.** Positions there are already
  absolute.
- **Old documents are kept, not deleted,** and marked `"v": 2`. An old `bgr`
  or app on that core then gets `ReadOnly` on a write (`engine.rs:202-208`)
  and fails loudly, where otherwise it would write into documents nobody
  reads. An old app still draws the frozen layout.
- **Old clients ignore `bg-sync`** (checked: `Kind::of_name` gives `None`,
  the watch loop's match does nothing).
- **A remote with an old `bgr`:** `whoami` keeps working through the
  `bg.project` label; `region create` fails with `ReadOnly` until `bgr` is
  updated there. Since the machines are the owner's and installed with Nix,
  I would update them all in one go and not build two-way compatibility.
- **The library's own version** becomes a wire format shared between
  machines. Pin it exactly in `Cargo.toml`, record `lib` in the document, and
  treat an upgrade like a schema change: update every machine before any
  machine writes the new format. (Whether old reads new is spike point 4.)
- **Rollback:** the old documents are intact; clearing their `"v": 2` and
  removing `bg-sync` returns to today's state, minus edits made since.

## 5. Plan

In the style of `docs/plan.md`: each item is one pull request from its own
worktree, in this order. "Linux" means `just lint` plus the named tests run
on the Linux machine; "Mac" means it also needs `just check` and a manual
run on the Mac.

| # | Item | Notes and checks |
|---|---|---|
| S0 | **Spike: Yrs against Loro** in `spikes/sync-engine/` (outside the workspace) | Implements the data model of section 2 in both. Must prove, with numbers written to `docs/design/sync.md`: (1) random interleavings of the model's operations on three copies, with duplicated and reordered delivery, always converge (`proptest`); (2) 100,000 realistic edits with one copy offline throughout, then merged, stay under 512 KiB of base64; for Loro that includes the trim rule and what happens to a copy left behind; (3) truncated, corrupted and hostile bytes never panic, or the panic is contained and the document reloads; (4) bytes written by the previous library release load in the current one, and the reverse; (5) the fixed peer id: a writer that loses the version race leaks nothing, and a deliberate id collision is an error, not corruption; (6) it builds in the flake for x86_64-linux and aarch64-darwin, `cargo tree` shows no tokio in a built target, and the size added to `bgr`. Linux, plus one Mac build |
| S1 | **The canvas document**, pure: a module or crate with the model, its operations and a read view that produces today's `Canvas` | No herdr-core. Unit and property tests ("every node in at most one region", "applied twice equals once", unknown fields survive). Linux |
| S2 | **Storage and writes:** `Kind::Sync`, the `bg-sync` envelope, the per-core peer id, load-apply-save inside `Inner::update`; `bgr sync status` (read-only: sizes, versions, what each machine lacks) | Tests against one isolated core: racing writers, unknown outcome, a newer `"v"` is read-only. `guide.md` gains the command. Linux |
| S3 | **The relay** in the watch client, on its own thread | Two-core tests with `a` having added `b`: both edit while apart, then merge; a machine that returns; a write that races the relay. Linux |
| S4 | **Import and read switch:** the app imports old documents per core; `State::canvas()` is built from the canvas document when a core has one | `bgr` and the app above `Canvas` are unchanged. Tests: import twice gives the same document; a core imported later. Linux for state and CLI; Mac for a screenshot scene of an imported layout. After S3 |
| S5 | **Write switch:** `create_region`, `update_region`, `delete_region`, `place`, `set_layout` and child placement write the canvas document; old documents get `"v": 2` | The test that matters, on Linux: project made on `a`, terminal on `b`, `a` stopped; on `b`, `bgr whoami`, `region list`, `region create --project alpha`, `region move` into a workspace made on `a` all work, and show on `a` when it returns. `bgr`'s JSON changes (`machine` of a region) are listed in the PR and `guide.md`. After S4 |
| S6 | **The app:** projects, workspaces and drops use the new calls; regions are no longer dimmed with a host; edits to an unreachable machine's nodes are allowed (if the owner says yes, question 2) | Mac only: `just check`, scenes, and a manual run with one remote: sleep the Mac, let a remote agent create a workspace and move workers, wake, watch them appear. After S5 |
| S7 | **Delete the old way:** `rank.rs`, repair, the node put/drop operations, the index, `RegionKey.machine`, the importer once every core is imported, the `bg.project` fallback; rewrite `docs/architecture/state-layer.md` and `docs/design/state.md` | `just test` on Linux, `just check` on the Mac. After S6 has been in use for a while |
| S8 | **Only if measured to be needed:** an update-log document so a write sends a few hundred bytes; for Loro, trimming at a version every machine has | Linux |

S1 and S2 can run in parallel after S0. Nothing before S5 changes what a
user or an agent sees.

## 6. Questions for the owner

| # | Question | Options | Recommendation |
|---|---|---|---|
| 1 | **Authority.** Today a host's documents hold only layout of its own regions, and near-beats-far stops a host from pulling another machine's node out of a region saved on the Mac. With one replicated document, any program on any machine can rename or delete any project and move any node | (a) Accept it. (b) Keep projects (create, rename, delete) owned by the core that made them, checked by the reader | **(a).** herdr-core has no permissions, all machines are yours, and (b) is the hand-written rule this work is meant to remove |
| 2 | **Edits while a machine is unreachable.** Today they are refused, because "a drag replayed minutes later surprises more than a refused one" (`docs/design/state.md:101-103`) | (a) Allow and merge later. (b) Keep refusing for that machine's nodes | **(a).** It is the point of a sync engine, and the edit is visible at once on the computer that made it |
| 3 | **Who wins when two machines move the same node at the same time.** The library decides: Loro by logical clock, Yrs by peer id. Neither is "the later one by the clock on the wall", which is today's rule | (a) The library's rule. (b) Keep today's rule: each core writes its own slot with a time stamp and the reader takes the newest, about ten lines in any library | **(a) first.** Real overlap is rare, because a sleeping Mac makes no edits. (b) can be added later without a migration |
| 4 | **Library**, after S0 | Yrs; Loro | **Yrs** unless S0 finds panics on bad input or a format break between releases |
| 5 | **Rollout** | (a) Update every machine together; old `bgr`s fail loudly. (b) Read and write both formats for a while | **(a)** |
| 6 | **Cards' text and `bg-view`** in the replicated document? | (a) No. (b) Cards too (a second laptop sees the Mac's free cards). (c) Both | **(a)** for now; (b) is a clean follow-up if two laptops become real |
| 7 | **Mail from a remote worker to a parent on the Mac** cannot be sent today. It is not a merge problem | (a) Leave it. (b) An outbox document on each core that the app delivers | **(b), as its own item after S5.** Not part of the sync engine |
| 8 | **Is a second app computer a real case?** | Yes; not yet | If not yet, S3 tests it with two cores but nobody tests it by hand |

## Where I am guessing

- **Yrs's robustness and format stability** were not researched as deeply as
  Loro's. Loro's bug list is long partly because I looked. S0 points 3 and 4
  exist for this.
- **My size numbers are one synthetic workload.** Real edits have larger
  values (labels, rects) and far fewer of them.
- **The fixed-peer-id argument is mine**, not something either project
  documents for this exact setup. Both warn against fixed ids in general.
- **"Old app ignores `bg-sync`"** is read from the code, not run.
- **The app side (S6)** is estimated from reading `src/canvas/projects.rs`
  and the 143 uses of `RegionKey`; I could not build the app here.
- One bug outside this task, still not in `docs/scan-2026-12-31.md` because
  this work was read-only: `bgr open` on a remote prints success and does
  nothing, because it writes the remote's `bg-view` and the app watches only
  its own.

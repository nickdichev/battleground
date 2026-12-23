# State

Where Battleground keeps regions, layout, cards, mail and session status on
herdr-core, and how writers that race each other stay correct. Code (later):
`crates/state`, on `crates/hcclient`. Status: T4 design of
`plan-state-layer.md`, for review before the crate is built. Written
2026-12-23 and checked against hc 0.1.23 (see [Facts](#facts-checked-against-hc-0123)).

## Decisions in one screen

1. **Everything lives on a core, never in an app file.** A region is one
   document on one core, its **home**. Each core has an index of its regions.
2. **A region's home is where its things are.** A region made by an agent
   lives on that agent's machine. A region the user makes for terminals of one
   machine lives on that machine. A region with terminals of several machines,
   or none, lives on the local core. The local core's regions are private to
   this computer; every other region is shared by everyone who has added that
   machine.
3. **A region homed on another machine shows only that machine's terminals and
   cards.** Only regions on the viewer's own core can mix machines. A remote
   host therefore can't pull this machine's terminals into its regions.
4. **Nodes name terminals by core id, never by alias**: `t/<core id>/t7`. Each
   laptop may call the same host by a different name; the core id is the same
   everywhere and survives restarts.
5. **Layout is in region documents, status is in labels.** Positions, sizes and
   flags go into the region document. Hook status and "seen" are labels on the
   terminal (`bg.hook`, `bg.seen`), like name, role and tags, so they stay
   with the terminal on its own machine.
6. **Cards stay one document per core (`bg-cards`); mail is split into one
   mailbox per recipient (`bg-mail-t7`).**
7. **Every write is an idempotent operation applied to a fresh read.** A
   conflict, or a write that "may have happened", is handled the same way:
   read again and apply the operation again. If nothing changes, nothing is
   written.
8. **Moving a node between two documents writes the target first, then
   removes it from the source.** Each entry carries a `placed` stamp, and
   readers show only the newest entry. A crash between the two writes loses
   nothing and shows nothing twice.
9. **Unknown fields survive every write; unknown kinds are kept and drawn as
   placeholders.** Each document has `"v"`. A client opens a document with a
   higher `v` than it knows read-only.
10. **The importer runs once and is safe to run twice.** It reads
    `canvas.json`, the daemon's SQLite (cards only) and old translator labels.
    It never changes or deletes them, and leaves a marker document when it is
    done.

## Which core holds what

This is the main decision. Under option B (`transport.md`) the app talks only
to the local core, and reaches every other machine's documents with `on`. So
the choice is about **who can see a region and who can change it**.

| Thing | Lives on | Seen by |
|---|---|---|
| Region an agent made (`bgr region create` on `box`) | `box` | every computer that added `box`, and agents on `box` |
| Region the user made for `box`'s terminals | `box` | same |
| Region mixing machines, or empty | the local core | this computer only |
| `home` region of a machine (where its unplaced terminals show) | that machine | everyone who added it |
| Card pinned to a terminal | the terminal's machine | everyone who added it, and agents there |
| Free card | its region's home | as its region |
| Mailbox of a terminal | the terminal's machine | everyone who added it, and agents there |
| Hook status, seen, name, role, tags | labels on the terminal | everyone who can list it |
| Camera, minimap, sidebar | local core, `bg-view` | this computer |

**Why the host, not the local core only.** Agents run on hosts, and their
hooks and `bgr` talk to **their own** core (`transport.md`, "Hooks on the
remote"). An orchestrator on `box` that runs `bgr region create run-42` and
moves its workers in can only do that on `box`'s core. If regions lived only
on the laptop, `bgr region` on a host would write documents nobody reads, and
the later steps (agents create and address regions, `region:` mail, run
sub-regions) would be blocked. Keeping a machine's things on that machine also
means they share its fate. When the machine is unreachable they are all
unreachable together, and when its terminals come back after a restart, their
placement comes back too.

**Why mixed regions still exist.** Today a workspace is a rectangle that holds
nodes from any host, and the user's own grouping ("project X: my shell and the
agent on box") should keep working. Such a region can only live on the local
core, because no host can reach the other hosts. So it is private to this
computer, which matches what it is: one person's arrangement.

**Two laptops on the same hosts:**
- they see the same `box` regions, positions and cards, and changes appear on
  the other laptop as they happen. A drag is the last writer's, per node (see
  [Racing writers](#racing-writers));
- each sees only its own local regions. A `box` terminal that laptop A put in
  one of A's local regions shows for laptop B wherever `box`'s own documents
  place it, or unplaced in `box`'s home region;
- both share `seen`: looking at a finished agent on one laptop clears it on
  the other.

Overlaps can happen: laptop B's local regions can sit where `box`'s regions
are. Each laptop places new regions in free space on its own canvas, but
nothing stops a shared region from being moved on top of a private one
elsewhere. The user moves one; no data is affected.

**A host that is unreachable** (line down, silent, too old):
- its documents can't be read or written. The app keeps the last copy it read
  in this run and draws those regions and nodes dimmed, labelled `box ·
  unreachable`, with input gated by hcclient;
- edits to them are refused before they are sent
  (`Error::MachineUnreachable`, "did not happen"). The app moves the node
  back and says why. Nothing is queued: a queued drag replayed minutes later
  would surprise the user more than a refused one;
- on its next `Resync` everything is read again (hcclient drops no document
  changes, but hc doesn't replay them either);
- after an app restart while the host is down, its regions aren't known at
  all. Nodes in local regions that refer to its terminals are drawn at their
  saved place as `box/t7 · unreachable`.

**A host that is removed** (`hc machine rm`): its regions, cards and mailboxes
disappear from the canvas, but nothing is deleted. Nodes in local regions that
refer to it become placeholders (`machine not added`) and are kept until the
user removes them. Adding it again, under any name, brings everything back,
because references use the core id. A machine whose state was wiped has a new
core id, so its old references stay placeholders.

## Documents

**Name rules (hc 0.1.23):** 1–32 characters of `a-z 0-9 - _ .`, starting with
a letter or digit, and not shaped like an id (`t7` is refused). Every name
starts with `bg-`. Values are at most 1 MiB of serialized JSON (1 048 576
bytes is accepted; 10 bytes more is refused). `hcclient-probe` is reserved.

| Name | On | Holds |
|---|---|---|
| `bg-regions` | every core | index of that core's regions |
| `bg-r-<id>` | every core | one region: properties and its nodes. `<id>` is `home` or 8 random `[a-z0-9]` |
| `bg-cards` | every core | that core's cards |
| `bg-mail-<addr>` | every core | one terminal's mailbox (`bg-mail-t7`) |
| `bg-view` | local core | this computer's view preferences |
| `bg-import` | local core (and any core imported into) | what the importer did |

The state layer subscribes with `Filter::docs(["bg-*"])`, which hears these
documents on every machine.

### Common shape

Every document is a JSON object with:
- `"bg"`: its kind (`"region"`, `"regions"`, `"cards"`, `"mail"`, `"view"`,
  `"import"`), so a stray document with the same name from another program is
  noticed and refused instead of overwritten;
- `"v"`: its schema version, `1` for everything here. See
  [Versions](#versions-and-content-a-client-doesnt-understand);
- collections as **objects keyed by id**, never arrays, so two writers
  touching different entries merge, and an entry's unknown fields stay with
  it.

Times are Unix ms. Positions are canvas world units (floats; the app rounds
to whole units when writing). Colors are `"#rrggbb"`.

### `bg-regions`

```json
{
  "bg": "regions", "v": 1,
  "regions": {
    "home":     { "ms": 1766491200000 },
    "k3f9x2qa": { "ms": 1766491260000 }
  }
}
```

Only ids, plus when each was created (this gives the list order). Names and
everything else are in the region documents. Copying them here would let the
two drift. `home` is listed once something has been written to it.

### `bg-r-<id>`: a region

```json
{
  "bg": "region", "v": 1,
  "name": "run 42",
  "color": "#a6e3a1",
  "rect": { "x": 2600, "y": 40, "w": 1400, "h": 900 },
  "meta": { "project": "battleground", "run": "42" },
  "created": { "ms": 1766491260000, "by": "t3" },
  "nodes": {
    "t/d5ed6e020b4584cf9a14f0c64bea0665/t7": {
      "x": 40, "y": 60, "cols": 120, "rows": 36,
      "min": false, "min_workers": true, "lock_workers": true,
      "placed": 1766491290000
    },
    "c/d5ed6e020b4584cf9a14f0c64bea0665/3": { "x": 900, "y": 60, "placed": 1766491300000 }
  }
}
```

- `rect` is absolute. **Node `x`, `y` are relative to `rect`'s corner**, so
  moving a region is one small write, and its nodes come along without being
  rewritten.
- Membership is explicit, not geometric. A node belongs to the region whose
  document lists it, wherever it is drawn. The app moves a node into a region
  when it is dropped inside that region's rect, and into its machine's `home`
  when it is dropped on empty canvas.
- `cols`/`rows` are the size the app last gave the terminal. hc runs an
  unwatched terminal at its headless size (200×120), so this is how a node
  comes back at its size (it replaces the `bg.size` label).
- `meta` is free string-to-string metadata for `bgr region set k=v`. It
  replaces nothing today, and is meant for projects and runs later.
- `created.by` is the creating terminal's address on the home core, or absent
  for the user.
- `home` has the same shape. Its `name` defaults to the machine's own name,
  and the first client that writes to it creates it, choosing a free `rect`
  (version 0; a conflict means someone else did it first).
- A deleted region is a tombstone: `{"bg": "region", "v": 1, "deleted": 1766…}`
  (see [Regions](#regions-create-delete)).

Node keys are the reference itself (see [Node references](#node-references)):

| Key | Node |
|---|---|
| `t/<core>/<addr>` | a terminal (browser nodes too: they are terminals with tag `browser`) |
| `c/<core>/<n>` | a free card (pinned cards follow their terminal and aren't listed) |
| anything else | a kind this client doesn't know: kept, drawn as a placeholder at `x`, `y` |

### `bg-cards`

```json
{
  "bg": "cards", "v": 1,
  "next": 4,
  "cards": {
    "3": {
      "text": "[ ] wire the index\n[x] name rules", "color": "blue",
      "author": "t9", "w": 260, "h": 160, "min": false, "archived": false,
      "pin": { "t": "t7", "dx": 420, "dy": -172 },
      "op": "q8m2kd0x", "ms": 1766491300000
    }
  }
}
```

- Ids stay small numbers per core (`bgr card rm 3`), handed out from `next` in
  the same write that adds the card, so they can't collide.
- `pin` refers to a terminal **on the same core**, with the card's offset from
  it. A card pinned to `box/t7` lives in `box`'s `bg-cards`, so an agent on
  `box` can list and remove it. A free card has no `pin`, and its position is
  a node in a region. A free card that is in no region is shown unplaced in
  its core's `home`.
- `op` is the random token of the operation that made it (see
  [Racing writers](#racing-writers)).
- **Why one document:** cards are few and change at human speed. Even with
  agents adding them, 1 MiB holds a few thousand. Splitting them per region
  would put cards pinned to a host's terminal in a laptop's local region,
  where the host's agents can't see them. Archived cards past the newest 500
  are dropped when a write would cross 768 KiB.

### `bg-mail-<addr>`: one mailbox

```json
{
  "bg": "mail", "v": 1,
  "next": 13,
  "mail": {
    "12": {
      "id": "x7d2m9pq", "from": "t3", "from_name": "orch", "address": "role:worker",
      "body": "rebase on state-layer", "sent_ms": 1766491400000,
      "delivery": "auto", "read": false
    }
  }
}
```

- **Why split by recipient:** today's `bg-mail` holds every message on a core
  in one document. Every send and every read by every worker races on it.
  Unread mail is never pruned, so a burst to a stuck worker can reach 1 MiB
  and then **no** mail on that core can be sent. One mailbox per recipient
  limits both to that recipient. Sending to `role:worker` with ten workers
  costs ten small writes, and those are not atomic together. If the sender
  dies halfway, some workers have the message and the others don't, and
  `bgr mail send` reports who got it.
- Limits: a body is at most 64 KiB. Read mail beyond the newest 50 is pruned on
  every write. A send that would take the mailbox past 768 KiB fails with
  "mailbox full" for that recipient.
- `n` (the key) is the number `bgr mail read` shows. `id` is the operation's
  token, so a retried send can't deliver twice.
- When its terminal is removed, its mailbox is set to `null` by whichever
  client removes the terminal or sees it go (hc keeps the version; see
  [Facts](#facts-checked-against-hc-0123)).
- Mail stays within one core: a recipient is a terminal on the core the mail is
  written to. Mail from an agent on `box` to an agent on the laptop isn't
  possible, because `box` can't reach the laptop. The app can send to any
  machine it reaches.

### `bg-view`

```json
{ "bg": "view", "v": 1, "minimap": true, "sidebar": true, "camera": { "x": 0, "y": 0, "zoom": 1.0 } }
```

This holds the two preferences `canvas.json` had, plus the camera (which isn't
saved today). It is written at most once a second, and on quit.

### `bg-import`

```json
{
  "bg": "import", "v": 1,
  "canvas_json": { "path": "/Users/nick/.local/state/battleground/canvas.json", "sha256": "…", "ms": 1766491500000, "regions": ["w4k2c8sa"] },
  "daemon_db":  { "path": "…/daemon.db", "ms": 1766491500000, "cards": 7, "mail_left": 3 },
  "labels":     { "ms": 1766491500000, "placed": 2 }
}
```

### Labels on terminals

These are written with `terminal.label` on the terminal's own core.

| Label | Value | Written by |
|---|---|---|
| `bg` | `1`: Battleground made it (the app lists and cleans up only these) | creator |
| `bg.name`, `bg.role`, `bg.tags` | as today (`tags` comma-separated) | creator, `bgr set` |
| `bg.hook` | `{"v":1,"state":"blocked","kind":"permission","msg":"Bash curl","ms":1766…,"pid":48213}` | `bgr hook`, `bgr status` |
| `bg.seen` | ms the user last looked while it was done | the app |

Labels kept from the translator: `bg`, `bg.name`, `bg.role`, `bg.tags`.
Replaced: `bg.meta` (by region documents; the importer reads it once),
`bg.size` (by node `cols`/`rows`), and `bg.state`/`kind`/`msg`/`since`/`pid`
(by one `bg.hook`, so a report is read whole and never half-updated).
`bg.restore*` belongs to the harness's OSC 7577 fallback (harness OQ2, T5),
not to this layer.

## Versions and content a client doesn't understand

- **Additive changes don't bump `v`:** a new optional field, a new node kind or
  a new `meta` key. Older clients carry them through.
- **`v` goes up only when an existing field changes meaning.** A client that
  finds `v` higher than it knows **reads what it can and writes nothing**: the
  region is drawn, it can't be edited, and the reason is `made by a newer
  Battleground; update`. This includes cleanup writes.
- **A lower `v`** is upgraded in memory when it is read, and written back as
  the new `v` only when the client writes it anyway.
- **Unknown fields survive.** The crate's typed structs carry
  `#[serde(flatten)] extra: Map<String, Value>` at every level (document,
  region, node, card, mail). An operation changes only the fields it owns, and
  writes back the rest exactly as it read them. One test reads a document
  that is full of unknown fields at every level, applies each operation, and
  compares the result.
- **Wrong kind** (`"bg"` isn't the expected kind, or the value isn't an
  object): the document is shown as unreadable and never written. The crate
  never "repairs" a document it can't parse.
- **Limits on reading:** at most 5 000 nodes per region, 10 000 cards and 1 000
  messages per mailbox are used. Beyond that the extra entries are ignored but
  kept, and a warning is logged. A remote host's documents are as untrusted as
  its labels ([Exposure](#exposure)).

## Racing writers

**Every change is an operation**: a pure function from a fresh copy of the
document to a new one. Examples are "set node N to (x, y)", "add card with token
T", "mark mail 12 read" and "set region name". Writing works like this:

1. Read the document (from the cache, if its version is current).
2. Apply the operation. If the result equals what was read, stop: nothing to
   write.
3. `doc_set` at the version read.
   - `Ok(v)`: done; the cache takes the result at `v`, and the event hc sends
     for our own write (seen on 0.1.23) is recognised by its version and
     skipped.
   - `Conflict`: read again, apply again (at most 20 times, with 10–50 ms
     jitter after the third).
   - **May have happened** (`ConnectionLost`, `LineLost`): keep the operation
     pending. Once the line is back (`Event::Machine` connected, or
     `Resync`), read again and apply again. Because operations are
     idempotent, applying one that already went in changes nothing (step 2),
     and nothing is written.
   - `MachineUnreachable`/`MachineSilent`/`NotConnected`: it did not happen.
     Return the error. The app undoes the change on screen.

This needs no version arithmetic: the "at `version + 1`" check in hcclient's
docs isn't used. Idempotence comes from keys. Entries are keyed by id or by
reference, a new card or mail carries its random `op` token, and creating a
region uses a fresh random id. Re-applying an add finds the token and does
nothing.

**What merges:** changes to different nodes, different cards, different
messages, or different fields of a region. **What the user can lose:** when
two writers change **the same field of the same entry** (two laptops drag the
same node, or two people edit the same card's text), the later write wins and
the earlier one is gone. The node jumps to the other position on both
screens. Ticking a todo item is applied to the fresh text by the item's text,
not its index, so a tick survives someone else adding an item.

**Drag traffic:**
- nothing is written while dragging. On drop, one operation per moved node,
  batched into **one write per affected document**;
- moving a region is one write (its `rect`), whatever it holds;
- at most one write is in flight per document. Operations that arrive
  meanwhile are queued and applied together in the next read-modify-write;
- repeated keyboard nudges and resizes are debounced (300 ms after the last
  one), and `bg-view` is written at most once a second;
- reads are coalesced: several `Event::Doc` for one document queued behind
  each other cause one `doc_get`. An event at or below the cached version
  causes none.

**Short-lived processes** (`bgr`): every operation is awaited before the
command exits. A "may have happened" there waits up to 10 s for the line, then
re-reads and applies again once. If the line is still down, the command fails
with `may not have been saved: …` and exit code 75.

## Moving a node between regions

hc has no write across two documents. A move from region S to region T (on the
same core or on two cores):

1. Read S. Its entry for the node has stamp `placed = s`.
2. Write T (an operation): put the node there with
   `placed = max(now_ms, s + 1)` and its new position. If T already has the
   node with a stamp ≥ ours, someone moved it later, so stop.
3. Write S (an operation): remove the entry **if its stamp is still `s`**. If
   it was moved again in the meantime it now has a newer stamp, and is left
   alone.

**Readers show each node once**: among every region document they have read,
the entry with the highest `placed` wins. A tie goes to the document whose
name sorts first. The losing entries are hidden.

- A crash after 1: nothing changed.
- A crash after 2: both list it, and T's entry is newer, so it is shown in T
  only. **Nothing is lost and nothing is shown twice.**
- **Repair:** any client that writes S later, or that sees a hidden loser in a
  document it can write, removes the loser with the step 3 operation (and its
  stamp condition). That makes repair safe to run concurrently and twice.
- `s + 1` makes the move win even when the mover's clock is behind the one
  that placed it in S. Two people moving the same node to two places at the
  same moment end with the higher stamp's choice. That is the same "later
  write wins" as a drag.
- If S is unreachable, step 3 waits and its operation stays pending. The node
  is already shown in T, because the newer entry wins.
- A move "out of a region" is a move into its machine's `home`.

A terminal that is in no region (just created, or created outside Battleground
with label `bg`) is **unplaced**. It is drawn in its machine's `home` with
automatic layout (a child near its parent, as today), and nothing is written
until the user moves it. `bgr spawn --region R --at X,Y` writes the node
directly. A new child whose parent is placed is placed in the parent's region
by the app, if that region may hold it (rule 3); otherwise it goes to its own
machine's `home`.

### Regions: create, delete

- **Create:** write `bg-r-<new id>` at version 0 (a conflict means the id is
  taken, so pick another), then add the id to the index. A crash in between
  leaves an unlisted document that nobody can see. That is a few bytes of
  garbage, and nothing references it.
- **Delete:** move its nodes to their machines' `home` at their current
  absolute positions, then write the tombstone, then remove it from the index.
  A crash leaves either a region still listed (delete it again) or a listed
  tombstone (readers skip it, and the next index write drops it). The
  tombstone also stops a writer with an old copy from bringing the region
  back: its operation sees `deleted`, fails with `region deleted`, and the app
  moves the node to `home`. A node still listed in a tombstone loses to any
  other entry for it, and is otherwise unplaced.
- **Names** are unique per core for `bgr region` addressing. A create with a
  name already on that core is refused. Two racing creates can still both win,
  and `bgr` then asks for the id.

## Status and attention

| Comes from | What | Where it's kept |
|---|---|---|
| hc, OSC 7501 | `Terminal.status` (`state`, `kind`, `msg`, `title`), `status_ms`; subagent records are kept apart by hc | hc's terminal record (`status` events) |
| hooks (`bgr hook claude`, `bgr status`) | `on_hook().status` from `crates/harness` | label `bg.hook`, with the terminal's `pid` at report time |
| the user looking | the time | label `bg.seen` |

The crate computes the attention as a pure function of the terminal record, so
`bgr list` and the app always agree:

1. Terminal not live: `unknown`.
2. The hook report counts only while `bg.hook.pid` equals the terminal's
   current `pid`. A shell that hc started in its place hasn't said anything.
3. `harness::pick(hook, program)`: the newer report wins, and a tie goes to the
   hook. Both clocks are the same machine's, because the hook writes to its own
   core.
4. `done` with `bg.seen >= since` becomes `idle`. **Only an explicit `done`
   counts.** The old daemon's "idle after working means done" rule is dropped,
   because Claude's Stop hook and 7501 both say `done` themselves.
5. Result: `Attention { state, kind, message, source, since_ms }`. `source`
   (hook or program) is what the nudge rule needs.

**"Seen" is per user, not per client.** It is a label on the terminal, so
looking on one laptop clears the ⌘J entry on the other. There is one user
today. Several users later would use `bg.seen.<user>`, which is an additive
label, so nothing here blocks that. The app writes it when the user focuses a
node whose attention is `done`, the same as today's `MarkSeen`.

Unread counts come from the mailboxes.

## Node references

- **Terminal:** `t/<core id>/<addr>`, where `<addr>` is the terminal's address
  on its own core (`t7`). The crate maps the core id to an hcclient `Addr`
  through `machine.list` (each machine's `id`) and the local `hello` (`core.id`).
  hc never reuses an address on a core, not even after `rm` or a restart
  ([Facts](#facts-checked-against-hc-0123)), so a reference never points at
  the wrong terminal.
- **hc recreates a kept terminal:** same address, so the node stays as it is.
  The stream ends on loss, and the app reattaches on `Restarted`.
- **A terminal that finished** stays a node marked `exited` while hc still
  lists it (for a day, unless removed).
- **A terminal that is gone** (`Removed`, or missing from a full `list_all` of
  its connected, compatible machine): any client that can write the region
  removes the node (an operation, so racing removals are fine), sets its
  mailbox to null, and removes the cards pinned to it. **It is never
  removed** because a machine is unreachable, unknown or too old: those show
  a placeholder.
- **Unknown core id** (machine not added here): placeholder, kept.
- **Browser nodes** are terminals on the local core (tag `browser`), whose
  traffic may go through a host (`--ssh box`). They follow rule 3. When the
  user opens one beside a `box` node in a `box` region, it goes into the local
  `home` at that position: drawn over the `box` region, but not a member.
- **Cards:** `c/<core id>/<n>` for free cards in regions. A pinned card is
  found from its `pin`.

## `crates/state` API (outline)

`State` wraps an `Arc<hcclient::Client>`. It is async with no runtime of its
own, like hcclient, and works on gpui's executor and under `block_on`.

```rust
pub struct State { /* client, cache by (core id, doc name), pending ops */ }

impl State {
    /// For the app: reads every index, region, card list and mailbox on every
    /// usable machine, then follows `bg-*` and terminal events.
    pub async fn watch(client: Arc<Client>) -> Result<(State, Events), Error>;
    /// For `bgr`: no subscription, reads on demand.
    pub async fn once(client: Arc<Client>) -> Result<State, Error>;

    pub fn canvas(&self) -> Canvas;                      // merged, deduplicated snapshot (app)

    // regions
    pub async fn regions(&self, on: &Machine) -> Result<Vec<Region>, Error>;
    pub async fn create_region(&self, on: &Machine, new: NewRegion) -> Result<RegionKey, Error>;
    pub async fn update_region(&self, r: &RegionKey, change: RegionChange) -> Result<(), Error>; // name, color, rect, meta
    pub async fn delete_region(&self, r: &RegionKey) -> Result<(), Error>;
    pub async fn place(&self, node: &NodeRef, into: &RegionKey, at: Point) -> Result<(), Error>; // move in, out (= into home), or within

    // layout: queued and coalesced, one write per document in flight
    pub fn set_layout(&self, node: &NodeRef, layout: NodeLayout);   // x, y, cols, rows, flags
    pub async fn flush(&self) -> Result<(), Error>;                 // `bgr` before exit; app on quit

    // cards
    pub async fn cards(&self, on: &Machine) -> Result<Vec<Card>, Error>;
    pub async fn add_card(&self, on: &Machine, new: NewCard) -> Result<CardRef, Error>; // pinned or placed
    pub async fn update_card(&self, c: &CardRef, change: CardChange) -> Result<(), Error>; // text, tick, color, archive
    pub async fn remove_card(&self, c: &CardRef) -> Result<(), Error>;

    // mail
    pub async fn send_mail(&self, on: &Machine, from: Option<&Addr>, to: &Address, body: &str, delivery: Delivery) -> Result<Vec<Sent>, Error>;
    pub async fn read_mail(&self, me: &Addr, all: bool, mark_read: bool) -> Result<Vec<Mail>, Error>;
    pub async fn unread(&self, t: &Addr) -> u32;

    // status
    pub fn attention(&self, t: &TerminalInfo) -> Attention;           // pure; same rules for app and `bgr`
    pub async fn report_hook(&self, t: &Addr, status: Option<harness::Status>) -> Result<(), Error>;
    pub async fn mark_seen(&self, t: &Addr) -> Result<(), Error>;

    // import
    pub async fn import(&self, sources: ImportSources) -> Result<ImportReport, Error>;
}
```

`send_mail` writes the mailboxes, then does the delivery the harness asks for:
a typed nudge or an injection with `terminal.send`, using
`harness::MailPolicy` and `attention().source`. Today the translator does this
inside `send_mail`. This way `bgr` and the app can't disagree.

**Events** (`Events`, a stream). They name what changed. The app then reads
`canvas()`, which has already been updated.

```rust
pub enum Change {
    Regions { machine: Machine },          // index of that machine changed
    Region { key: RegionKey },             // properties or nodes (after dedup)
    Cards { machine: Machine },
    Mailbox { terminal: Addr, unread: u32 },
    Attention { terminal: Addr, attention: Attention }, // only when the computed value changes
    Terminal { addr: Addr, change: hcclient::Change },  // passed through (created, size, exit, …)
    Machine { name: String, link: Option<Link> },       // None: removed
    WriteFailed { what: String, error: Error },         // a queued layout write that was refused or gave up
    Resynced,                                           // everything was read again; redraw all
}
```

What T5 needs: `once`, `regions`/`create_region`/`update_region`/`place` for
`bgr region create|list|set|move`, `add_card`/`update_card`/`remove_card`,
`send_mail`/`read_mail`, `report_hook`, `mark_seen`, `attention` for `bgr list`
and `bgr wait`. `bgr wait` uses `watch` with a terminal filter.

What T6 needs: `watch`, `canvas`, `set_layout`/`flush`, `place`, everything
above, and the events.

## Import

`State::import`, run by the app on first start, and by `bgr state import`
(T5) on any machine for its own core.

- **`canvas.json`** (`$BG_CANVAS_FILE`, else the default path): each workspace
  becomes a region on the local core with its label, rect and color. The region
  id is **derived from the workspace** (the first 8 base32 characters of
  `sha256(label|x|y|w|h|color)`), so a second run writes version 0 to an
  existing document, gets a conflict and skips it. `minimap` and `sidebar` go
  into `bg-view` if it doesn't exist yet.
- **Daemon SQLite** (`daemon.db` beside the daemon's socket), opened
  **read-only** (`mode=ro`):
  - Cards are copied into the local `bg-cards`, with token `op =
    "import-<daemon id>"` so a second run adds nothing. Pins are dropped,
    because daemon sessions don't exist on hc. A free card goes to the region
    containing its saved `x,y,flags,w,h` position, else the local `home`. A
    pinned card goes next to `home`'s corner. Archived cards stay archived.
  - Sessions and mail are **not** imported: the daemon's terminals don't move
    to hc, so their layout and mailboxes have nothing to attach to. The report
    says how many unread messages were left behind.
- **Translator labels:** a live local terminal with `bg` and a decodable
  `bg.meta` that is in no region is placed in the local region containing that
  point, else `home`. The label is left alone.
- **Never** writes, renames or deletes `canvas.json`, `daemon.db` or labels.
  `bg-import` is written last. With it present and the same `sha256`, a later
  start does nothing. If the hash differs, the app offers to import the
  changed file (that should not happen, because the new app never writes
  `canvas.json`). A crash halfway is completed by the next run, because every
  step skips what exists.
- A remote host's `daemon.db` is imported by running `bgr state import` there.

## Exposure

hc has no per-client permissions (Decisions, 2026-12-22: capability tokens are
advisory). So:

- **Anything that can reach a core's socket can write any document and any
  label on it.** That includes every program in every terminal there
  (`HC_TERMINAL_SOCKET`) and every process of the user. Through the local core
  that also covers every added machine, using `on`. A program in a laptop
  terminal can rearrange or delete `box`'s regions, cards and mail.
- **A remote host, or a program in one of its terminals, can write only that
  host's core.** hc refused every call from a hostile core toward the local
  one (`transport.md`). What it can do to this laptop's view:
  - forge, move or delete its own regions, cards and mailboxes, and its own
    terminals' labels. That includes `bg.hook` (making a terminal look
    blocked) and `bg.seen`;
  - **not** pull this laptop's terminals into its regions (rule 3: nodes in a
    remote-homed region that name another core are ignored, though kept);
  - write mail whose `from` and `from_name` are whatever it likes. Mail has no
    sender authentication. This is what the harness's trust line (harness
    OQ1) has to live with: any process that can write a mailbox can speak as
    anyone;
  - send oversized content: documents up to 1 MiB, labels up to 1 MiB each
    (hc 0.1.23 accepted a 1 MiB label value and 300 labels). The reading
    limits above cap what is used. Labels are only read from terminal records
    that hc already sends.
- **Strings from documents and labels are untrusted:** names, card text, mail
  bodies, `meta`, messages. `bgr` strips control characters before printing
  to a terminal (as hcclient warns for labels), and the app draws them as
  text only.
- The importer reads only local files given by path or default.

## Rejected

- **All canvas documents on the local core only.** It is simpler and works
  offline, but `bgr region` on a host would be blind, agents couldn't share
  regions or cards with the user, and two laptops would never see the same
  layout. It blocks the later steps (agents create and address regions).
- **Placement as a label on each terminal** (`bg.region`, `bg.pos`: an
  atomic move per node). Labels have no version check, cards and later unit
  nodes would need a second mechanism, a region's layout would need a read of
  every terminal, and the decision of 2026-12-22 asked for region documents.
- **One placement document per core holding every node** (an atomic move
  within a core). This was the strongest alternative. It is a hot document
  per core that every drag and every spawn writes, and it is re-read whole on
  each change. It also departs from "one document per region", while the
  stamps above already make moves safe. If moves turn out to be frequent and
  racy in practice, this is the fallback, and the node entries keep the same
  shape.
- **Mirroring remote regions into the local core** to show them while their
  host is down after a restart. That is extra writes and a second copy to
  reconcile, for a layout of terminals that can't be used anyway. It can be
  added later as `bg-mirror-<core>` without changing the documents above.
- **Cards inside region documents.** A card pinned to a host's terminal could
  then end up in a laptop-only region, where the host's agents can't see it.
- **Keeping one `bg-mail` per core.** It is contended and can fill up (see
  above).
- **Arrays of nodes or cards.** Two writers would conflict on every change,
  and positional merges lose unknown fields.
- **Loro or CRDTs now:** parked until two GUIs must edit one canvas at once
  (Decisions). Keyed objects and idempotent operations would map onto a Loro
  map later.

## Where a choice here could block later goals

- **Run sub-regions:** an optional `parent` (a region id on the same core),
  with `rect` relative to the parent. This is additive and needs no `v` bump.
- **`region:`/`project:` addressing:** a region's nodes are in one document,
  so resolving one costs a single read. `meta` holds project and run keys.
  Mixed (local) regions can't be addressed from hosts. That is a consequence
  of rule 2, which keeps the default rule simple.
- **Unit nodes, question cards, declared agents:** new node kinds and card
  fields, both additive. Older clients keep and show placeholders.
- **JSON Canvas export:** nodes have positions. Terminal width and height
  come from `cols`/`rows` times the app's cell size. Edges (parent and child)
  come from hc's `parent`.
- **Sync, phone, time machine:** parked. hc keeps only the latest version of a
  document, so a time machine would need its own history.

## Facts checked against hc 0.1.23

On two isolated cores (own state, config, session and socket, joined with
`machine.add --via`), 2026-12-23:

| Fact | Result |
|---|---|
| Document names | 1–32 of `a-z 0-9 - _ .`, starting with a letter or digit, not id-shaped: `t7`, `BG`, `-x`, `a/b`, and 33 characters are refused with `invalid_params`; `bg.regions`, `1abc` and 32 characters are accepted |
| Size | 1 048 576 bytes of serialized JSON accepted; 1 048 586 refused (`document exceeds 1 MiB of JSON`) |
| Writing the same value | bumps the version and sends an event |
| `null` | keeps the version (`version` 3, `value` null); writing at version 0 after it is a `conflict` |
| Events | one `doc` event per write, in order, with `name` and `version`; `machine` set for other machines (T1). Own writes are heard on a framed client (hcclient) |
| Core ids | `hello.core.id` is 32 hex characters, and `machine.list[].id` of a machine equals that machine's own `hello.core.id` |
| Addresses | not reused: `t1` removed, the next run is `t2`; after `server.stop` and a restart the next run was `t4` after `t3` |
| Labels | any key (spaces, `/`, `.`); a 1 MiB value and 300 labels in one call were accepted; a `labels` event carries the whole set |
| Listing documents | no method for it (`doc.get`/`doc.set` only), so the index is needed |

## Open questions for Nick

1. **Where does a region the user makes live by default?**
   - (a) Rule 2: on the machine of its terminals, else local.
   - (b) Always local (private), with "share to box" as an explicit action.
   - (c) Always ask.

   *Recommendation:* (a). Selecting `box`'s agents and grouping them is what
   an orchestrator on `box` would do too, and it makes the region visible to
   `bgr` there.
2. **Accept rule 3** (remote-homed regions hold only their own machine's
   nodes)? It costs the case "a region on `box` that also shows my local
   browser", which falls back to drawing the browser over the region without
   it being a member. *Recommendation:* yes. Without it, any host can rearrange
   this laptop's terminals.
3. **Mail split per recipient** instead of the plan's `bg-mail`? It costs ten
   writes for a ten-recipient send, and the fan-out isn't atomic. *Recommendation:* yes.
   The single document can fill up and stop all mail on that core.
4. **Old daemon mail at import:** drop it with a count, or turn unread mail
   into yellow cards so it isn't lost? *Recommendation:* drop it with a count.
   Its recipients don't exist on hc.
5. **"Seen" shared across laptops** (per user)? *Recommendation:* yes.
6. **Drop "idle after working means done"**, so that only an explicit `done`
   needs the user? *Recommendation:* yes, since Claude says `done` itself. If
   Codex or Pi turn out to report only `idle`, their harness can map it,
   without changing this layer.

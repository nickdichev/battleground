# State

Where Battleground keeps regions, layout, cards, mail and session status on
herdr-core, and how racing writers stay correct. Code: `crates/state`, on
`crates/hcclient`. T4 of `docs/archive/plan-state-layer.md`, revised after three reviews
and Nick's answers; checked against hc 0.1.23 on 2026-12-23
([Facts](#facts-checked-against-hc-0123)).

## Decisions in one screen

1. **Everything lives on a core, never in an app file.** A region is one
   document on one core. Each core has an index of its regions and a
   frameless `home` region for nodes in no other region.
2. **A region is saved on the core it was made on, for ever.** The user's
   regions are saved on this computer (the local core); an agent's
   (`bgr region create` on `box`) on its host `box`.
3. **A region holds nodes from any machine.** A member moves with its region
   and is dimmed with it, and stays live: its input goes to its own machine.
   Everyone who can see the region sees its entry. A node's entry in a
   **near** document (on this computer's core or on the node's own machine)
   beats a **far** one, unless it is only an automatic placement. So no host
   can take *another machine's* node out of a region saved on this computer,
   or out of that machine's regions, once a move put it there; a host can
   always move its own terminals, as it can kill them. **Layout is all a
   host's documents get.**
4. **Nodes name terminals by core id** (`t/<core id>/t7`). **Layout is in
   region documents, status in labels** (`bg.hook`, `bg.turn`, `bg.seen`, and
   `bg.decl`: an agent's "I need the user" or "I am waiting on X").
5. **Cards: one document per core. Mail: one mailbox per recipient.**
6. **Every write is one operation from [a fixed list](#operations), safe to
   re-apply**, applied to a fresh read; conflicts and "may have happened" are
   retried by reading again; every call has a 10 s timeout.
7. **A move writes the target, then removes the source.** Entries carry a
   `placed` stamp fixed when the move is made, and readers show one
   [winning](#which-entry-shows-a-node) entry per node. A crash halfway loses
   nothing and shows nothing twice.
8. **Unknown fields and kinds survive**; a newer `"v"` is read-only; an
   operation that can't write every document it needs is refused first.
9. **Attention means "needs the user".** Counted: a blocked prompt, an
   agent's `bgr need-user`, and a `done` with nobody else to report to. A
   worker's `done` goes to its live parent agent; an agent whose workers, or
   a wait it declared, still run shows **waiting**.
10. **Resume fallback:** label `bg.restore`, typed only on a click (per
    terminal, or "resume all" per machine), once, and only into a bare shell.
11. **No client types into a terminal because of a document it read.** The
    importer runs once, is safe to run twice, and never changes its sources.

## Decided by Nick, 2026-12-23

1. A region the user makes is saved on this computer.
2. **Regions hold nodes from any machine:** rule 3 ("a host's region holds
   only its own nodes") is rejected. **Share and make private: dropped.** A
   region never changes core; to move one, draw a new region and drag the
   nodes.
3. One mailbox per recipient.
4. Old daemon mail is dropped at import, with a count.
5. "Seen" is shared across laptops.
6. Only an explicit `done` counts.
7. The resume fallback never types by itself: a button, plus "resume all"
   per machine.

## Which core holds what

Under option B (`transport.md`) the app talks only to the local core and
reaches every other machine's documents with `on`.

| Thing | Lives on | Seen by |
|---|---|---|
| Region an agent made | its host, `box` | every computer that added `box`, and agents on `box` |
| Region the user made | the local core | this computer only |
| A region's member entries, from any machine | the region's document | whoever sees the region |
| `home` region of a machine | that machine | everyone who added it |
| Card pinned to a terminal; mailbox; restore claims | the terminal's machine | everyone who added it, and agents there |
| Free card | the core of the region it was made in | everyone who added that core |
| Hook status, turn start, seen, declaration, name, role, tags, restore | labels on the terminal | everyone who can list it |
| Camera, minimap, sidebar | the local core, `bg-view` | this computer |

An agent's `bgr` talks to its own core (`transport.md`), so its regions must
live there. A machine's things also share its fate: unreachable together.

**A member a viewer can't reach** (machine not added there, unreachable, too
old) is a placeholder showing the entry's `label` ("orch · laptop · not
added here"), never a broken node. `bgr` on `box` lists such members of
`box`'s regions by key and label, and can move them between `box`'s regions
or remove their entries; it can't attach, send or mail to them. A free
laptop card dropped into a `box` region stays on the laptop: agents on `box`
see only such a placeholder.

**Two laptops** see the same `box` regions, positions and cards, live (a
drag is the last writer's, per node), and share `seen`; each sees only the
regions saved on it. A `box` terminal in a region saved on A shows for B
where `box`'s documents place it, else unplaced. If B moves it into a `box`
region, that newer near entry takes it out of A's region too. Into a third
host's region, it stays in A's region for A (near beats far). **Skew:** a
drag loses to an entry stamped by a faster clock, and that clock's owner's
repair then removes the drag's entry (the same family as "a drag is the last
writer's").

**A host that is unreachable** (down, silent, or too old) is drawn from the
last copy read in this run, dimmed, `box · unreachable`. hcclient gates
input to its terminals; local members of its regions stay live. Edits are
refused before anything is sent, never queued (a drag replayed minutes later
surprises more than a refused one), except a drag out into a near document,
which wins at once. When `box` is back, repair removes a `box` terminal's old
entry; a local member's stays in `box`'s region, where viewers that can't
read the new one still show it (Notes, "Never cleaned"). After an app
restart while it is down, its regions aren't known: its terminals in local
regions show `box/t7 · unreachable`, local members of its regions unplaced.
**A removed host** (`hc machine rm`) leaves the canvas, nothing deleted: its
terminals in local regions become `machine not added` placeholders, kept
until the user removes them. Adding it again brings everything back.

## Documents

**Name rules (hc 0.1.23):** 1–32 characters of `a-z 0-9 - _ .`, starting with
a letter or digit, not shaped like an id (`t7` is refused). Values are at
most 1 MiB of serialized JSON. Every name here starts with `bg-`.

| Name | On | Holds |
|---|---|---|
| `bg-regions` | every core | index of that core's regions |
| `bg-r-<id>` | every core | one region. `<id>` is `home` or 8 characters of `[a-z0-9]` |
| `bg-cards` | every core | that core's cards |
| `bg-mail-<addr>` | every core | one terminal's mailbox (`bg-mail-t7`) |
| `bg-restore` | every core | resume-fallback claims |
| `bg-view` | local core | this computer's view preferences |
| `bg-import` | the core imported into | what the importer did |

**Common shape.** A JSON object with `"bg"` (its kind: `region`, `regions`,
`cards`, `mail`, `restore`, `view`, `import`, so a stray document from
another program is noticed, not overwritten), `"v"` (schema version, `1`
here), and collections as **objects keyed by id, never arrays**, so writers
touching different entries merge. **A deleted document is `null`.** hc bumps
the version on a `null` write, so a writer with an old copy gets a conflict
and then reads `null`. Times are Unix ms, positions canvas world units,
colors `"#rrggbb"`. `Filter::docs(["bg-*"])` hears them on every machine.

### `bg-regions`

```json
{ "bg": "regions", "v": 1,
  "regions": { "home": { "ms": 1766491200000 }, "k3f9x2qa": { "ms": 1766491260000 } } }
```

Ids, plus when each was created, which gives the list and drawing order.
Names live only in the region documents, so the two can't drift.

### `bg-r-<id>`: a region

```json
{ "bg": "region", "v": 1, "name": "run 42", "color": "#a6e3a1",
  "rect": { "x": 2600, "y": 40, "w": 1400, "h": 900 },
  "meta": { "project": "battleground", "run": "42" },
  "created": { "ms": 1766491260000, "by": "t3", "op": "q8m2kd0x" },
  "nodes": {
    "t/d5ed6e020b4584cf9a14f0c64bea0665/t7": { "x": 40, "y": 60, "cols": 120, "rows": 36, "min_workers": true, "placed": 1766491290000, "label": "orch · box" },
    "t/47b52af051e11a495527da3f5ffac89c/t2": { "x": 40, "y": 900, "placed": 1766491295000, "label": "zsh · laptop" },
    "c/d5ed6e020b4584cf9a14f0c64bea0665/3": { "x": 900, "y": 60, "placed": 0 } } }
```

- `rect` is absolute; **node `x`, `y` are relative to its corner**, so moving
  a region is one write. They come as a pair: **both absent means automatic
  placement inside `rect`**; only one of them makes the entry unusable.
- **Membership is explicit:** a node belongs to the region whose document
  lists it, wherever it is drawn and whatever machine it is on.
- `cols`/`rows`: the size the app last gave the terminal (hc runs an
  unwatched one at 200×120).
- `min`, `min_workers`, `lock_workers` are optional. **Absent means "apply
  the first-layout defaults"** (the parent's minimize-workers setting, the
  orchestrator's auto-lock), so `bgr spawn --at` keeps them.
- `font`: a terminal's own text size in points (4–72, from ⌘= ⌘− in the
  app); absent means the viewer's configured size. `cols`/`rows` are the
  grid at that size.
- `placed` is required; `0` marks an automatic entry. `label`: `bg.name` if
  set, else the program's basename, then " · machine" ("browser · laptop",
  "card · laptop"). It never carries arguments, URLs or card text; at most 64
  characters; shown only for a member the viewer can't reach.
- `meta`: free strings for `bgr region set k=v`. `created.by`: the creating
  terminal (absent for the user). `created.op`: the creating operation's
  token, so a retried create can tell its own document from a taken id.
- `home` has the same shape with `rect` fixed at `(0, 0, 1, 1)`, so its
  entries' `x`, `y` are absolute (absent: the unplaced layout). No frame or
  name, never a drop target, can't be renamed, moved or deleted. The first
  writer creates it at version 0; a `null` `home` is written over at its
  version (stale writers conflict anyway).

| Node key | Node |
|---|---|
| `t/<core>/<addr>` | a terminal (browser nodes are terminals with tag `browser`) |
| `c/<core>/<n>` | a free card (pinned cards follow their terminal and aren't listed) |
| `s/<source>/<path>` | a source's node: an agent, or `s/portal/fleet` its whole fleet ([sources.md](sources.md#layout)); near only on this computer's core |
| anything else | an unknown kind: kept, drawn as a placeholder at `x`, `y` (or the corner) |

### `bg-cards`

```json
{ "bg": "cards", "v": 1, "next": 4,
  "cards": { "3": {
    "text": "[ ] wire the index\n[x] name rules", "color": "blue",
    "author": "t9", "w": 260, "h": 160, "font": 15, "min": false, "archived": false,
    "pin": { "t": "t7", "dx": 420, "dy": -172 },
    "op": "q8m2kd0x", "ms": 1766491300000, "ops": { "h2k9x0qa": 1766491310000 } } } }
```

- Ids are small numbers per core (`bgr card rm 3`), taken from `next` in the
  write that adds the card. `op` is the add's token; `ops` the last 16
  `add_item` tokens.
- `font` is the card's text size, 4 to 72 (clamped on write and on read).
  Absent means the configured `font` size (13 unless set); resetting it
  (⌘0) takes the field out. `w` and `h` are the size the user gave the
  card, not the height it grew to fit its text.
- `pin` names a terminal **on the same core**, so agents there see the card.
  A free card has no `pin`; its position is a node in a region on any core,
  else it is unplaced in its core's `home`.
- **One document**: cards change at human speed and 1 MiB holds thousands.
  Archived cards past the newest 500 are dropped when a write would cross
  768 KiB.

### `bg-mail-<addr>`: one mailbox

```json
{ "bg": "mail", "v": 1, "next": 13,
  "mail": { "12": { "id": "x7d2m9pq", "from": "t3", "from_name": "orch", "address": "role:worker",
    "body": "rebase on state-layer", "sent_ms": 1766491400000, "delivery": "auto", "read": false } } }
```

- **Per recipient**, because in one `bg-mail` every send and read on a core
  race, and a burst to one stuck worker can fill 1 MiB and stop all mail
  there. A send to ten workers is ten writes; one failing partway reports
  who got it.
- Bodies are at most 64 KiB. Read mail beyond the newest 50 is pruned on
  every write; a send past 768 KiB fails, `mailbox full`. The key is the
  number `bgr mail read` shows; `id` is the send's token. A removed
  terminal's mailbox is set to `null`.
- A recipient is a terminal on the core the mail is written to: an agent on
  `box` can't mail the laptop. The app can send to any machine it reaches.

### `bg-restore`, `bg-view` and `bg-import`

```json
{ "bg": "restore", "v": 1, "claims": { "t7": { "pid": 48990, "by": "c4n8w2re", "ms": 1766491600000 } } }
{ "bg": "view", "v": 1, "minimap": true, "sidebar": true, "camera": { "x": 0, "y": 0, "zoom": 1.0 } }
{ "bg": "import", "v": 1,
  "canvas_json": { "path": "…/canvas.json", "sha256": "…", "ms": 1766491500000, "regions": ["w4k2c8sa"] },
  "daemon_db":   { "path": "…/daemon.db", "ms": 1766491500000, "cards": 7, "mail_left": 3 } }
```

`bg-view` holds `canvas.json`'s two preferences plus the camera, written at
most once a second and on quit; F1–F4 slots stay in memory. With
[projects](#projects), also `"project"` (the one on screen: its id, or
`machine/id`; absent or `null`: the Inbox) and `"cameras"` (each canvas's
last camera, keyed the same way, the Inbox as `"inbox"`); `camera` is
always the camera of the project on screen.

### Labels on terminals

Written with `terminal.label` on the terminal's own core: merged per key,
last writer wins, no compare-and-swap; `key=` removes a key.

| Label | Value | Written by |
|---|---|---|
| `bg` | `1`: Battleground made it (the app lists and cleans up only these) | creator |
| `bg.name`, `bg.role`, `bg.tags` | as today (`tags` comma-separated) | creator, `bgr set` |
| `bg.hook` | `{"v":1,"state":"blocked","kind":"permission","msg":"Bash curl","ms":1766…,"pid":48213}` | `bgr hook`, `bgr status` |
| `bg.turn` | host ms when T's current turn began | `bgr hook`, `bgr status` |
| `bg.seen` | the `since_ms` of the `done` the user saw | the app, `bgr seen` |
| `bg.decl` | `{"v":1,"want":"wait","msg":"CI run 123","ms":1766…,"until_ms":1766…,"pid":48213,"turn":1}` | `bgr need-user`, `bgr waiting` |
| `bg.restore` | `{"v":1,"argv":["claude","--resume","…"],"cwd":"/src/x","pid":48213}` | `bgr hook` (fallback only), `bgr on-restart` |
| `bg.project` | `{"v":1,"id":"ab12cd34","core":"<core id>","name":"alpha"}`: the project whose canvas shows T, stored on core `core`; absent in the Inbox. Only the app on that core writes or clears it. `bgr whoami` and `region create` use it when the project's core can't be read (a remote machine); `bgr spawn` copies the caller's to a worker going where it is | the app (kept to where T's node is), `bgr spawn` |

- `bg.hook.ms` is **when (state, kind, msg) last changed**, like hc's
  `status_ms`. `report_hook` reads the terminal first and writes nothing when
  that triple and the pid are unchanged; otherwise every tool call would
  rewrite the label set and reset `since`. A turn start always writes
  `bg.turn`, even when the triple is unchanged.
- `pid` in `bg.hook` and `bg.decl` is `Terminal.pid` of `$HC_TERMINAL_ID`,
  read from hc, never `getppid()`. `bg.decl.turn` is hc's `Terminal.turn`
  when written, plus 1 if hc's status was `working` then: the `turn` after
  which it stops counting.
- `report_hook` writes `bg.turn` when a turn begins: Claude's
  `UserPromptSubmit`, a `Stop` that hands over mail, or `bgr status working`
  after a state other than `working` or `blocked`. It is its own key, so
  racing `bg.hook` writes can't lower it.
- Replaced translator labels: `bg.meta`, `bg.size`, `bg.state`/`kind`/`msg`/
  `since`/`pid`, `bg.restore_cwd`/`_pid`/`bg.restored`.

## Versions and content a client doesn't understand

- **`v` goes up only when an existing field changes meaning.** A client that
  finds a higher `v` reads what it can and writes nothing there, cleanup
  included; a lower `v` is upgraded when the client writes anyway.
- **An operation checks every document it would write before its first
  write**: `Connected`, not read-only, not unreadable (`DidNotHappen`,
  `ReadOnly`, `Unreadable`). The one exception is a drag out of an
  unreachable source into a near document.
- **Unknown fields survive:** an operation edits the document's JSON in
  place and changes only the fields it owns; typed views are for reading
  only. A move copies the entry whole and changes only `x`, `y`, `placed`,
  `label`. A delete moves unknown kinds, whole (a numeric `x`, `y` made
  absolute), into the same core's `home`. Tests: unknown fields through
  every operation.
- **Entries are parsed one by one.** One that fails (a known field of the
  wrong type, a non-finite number) is kept verbatim and is not usable. Only
  a wrong `bg`, a non-number `v`, or a non-object makes a document
  unreadable; an unreadable one is shown, never written. So one bad card
  can't brick `bg-cards`.
- **Limits on use** ([Exposure](#exposure)): 1 000 regions per index, 5 000
  nodes per region, 10 000 cards, 1 000 messages per mailbox; the rest is
  ignored, kept, and logged. Numbers are clamped when used: `cols` 2–1000,
  `rows` 2–500, positions and `rect` corners ±10⁷, `rect` sizes 1–10⁶, card
  `w`/`h` 40–4 000.

### Which entry shows a node

An entry is **usable** when it parsed, its kind is known (`t/…`, `c/…`), it
has both `x` and `y` or neither, and `placed` is an integer in [0, 2⁵³]
(stamps saturate there; a bound relative to now would make entries turn
usable over time).

For a client on core L (the app: the local core; `bgr`: its own core), an
entry in a document on core C for a node on core N is **near** if C = L or
C = N, else **far**. Only this computer (or programs on this core), or the
machine that owns the node and can kill or type into it anyway, writes a
near document.

**Each node is shown by one entry**, the first of its usable entries, in
every region document read, by:
1. real (`placed > 0`) before automatic (`placed = 0`);
2. near before far;
3. higher `placed`;
4. a region other than `home`, then the lower (core id, document name).

Clients whose own core no other client reads (the app on a laptop) rank
shared documents the same way; `bgr` on a host, or an app on a machine
others added, may rank an entry on its own core higher. A node's other
entries are **hidden**. An unusable known-kind entry is never drawn: its
node shows where its winner says, else unplaced. An unknown kind is a
placeholder. Both are kept until their region is deleted.

## Racing writers

Every change is one [operation](#operations), a pure function from a fresh
copy of a document to a new one:

1. **Gate.** Unless the machine's `Link` is `Connected`, refuse at once:
   `DidNotHappen`, "not answering" for `Silent`, else "unreachable".
   (hcclient gates only input on `Silent`; a document call would hang.)
2. Read the document (from the cache, if its version is current).
3. Apply the operation. If the result equals what was read, stop.
4. `doc_set` at the version read, **inside a timeout** (10 s, a setting).
   - `Ok(v)`: the cache takes the result at `v`; hc's event for our own
     write is recognised by its version and skipped.
   - `Conflict`: read and apply again, backing off exponentially with jitter
     (5 ms doubling, capped at 200 ms) within a 5 s budget, then `Busy`. A
     time budget covers 30–50 workers mailing one orchestrator at once.
   - **May have happened** (`ConnectionLost`, `LineLost`, the timeout): keep
     the operation pending; when the line is back (`Event::Machine`,
     `Resync`), or at once after a timeout with `Link` still `Connected`,
     read and apply again. One that went in changes nothing in step 3. After
     30 s it expires into `Change::WriteFailed`.
   - `MachineUnreachable`, `NotConnected`, `MachineTooOld`: it did not
     happen; the app undoes the change on screen.

**Merges:** changes to different nodes, cards, messages or region fields.
**Lost:** the earlier of two writes to the same field of one entry (two
laptops drag one node). **Drag traffic:** nothing is written while dragging;
on drop, one write per document, at most one in flight per document; nudges
and resizes are debounced (300 ms). **`bgr`** awaits every operation; a "may
have happened" waits 10 s for the line, applies once more, else exits 75.
**One rare double:** a send whose first attempt went in and was pruned
(beyond the newest 50 read) before the retry is delivered twice.

## Operations

"Refused" means did-not-happen, read-only or unreadable; "unknown", that the
outcome stayed unknown after retries.

| Operation | Changes | Re-applying is safe because | Refused / unknown |
|---|---|---|---|
| `region.create(id, props, op)` | writes `bg-r-<id>` at version 0 | at 0 it can't overwrite, `null` included. On a conflict, a live region with our `created.op` is ours: go on; `null` or another `op`: id taken, try a fresh id (the importer's derived ids: stop) | refused: nothing made. Unknown: `MayNotHaveBeenSaved`; a stray unlisted document is harmless |
| `index.add(id)` / `index.remove(id)` | one key of `bg-regions` (`ms` = now) | keyed set or removal | unlisted, or listed and `null` (skipped, dropped by the next index write) |
| `region.set(field)`: name, color, rect, one `meta` key | that field | sets a value | `null`: `RegionDeleted`, the app reverts. `home`'s name and rect: refused |
| `region.set(frame)`: a new rect whose members stay put (every entry with numeric `x`, `y` shifts by how far the corner moved; the app grows a workspace around what is in it) | `rect` and those `x`, `y` | sets values | as `region.set(rect)` |
| `node.put(N, T, entry, stamp)` (move, step 2) | adds N to T: the source entry, whole, with new `x`, `y`, `label`, `placed = stamp` | the stamp is fixed when the move is made; if T has a usable entry for N with `placed ≥ stamp`, stop | refused: no move, the app moves the node back. Unknown: step 3 isn't run |
| `node.drop(N, S, s)` (move, step 3; repair) | removes N from S **if** its `placed == s` | conditional on the stamp | stays pending; repair finishes it |
| `node.layout(N, R, fields)` | `x`, `y`, `cols`, `rows`, flags, `label` | sets values; **N absent from R: no-op** | the app reverts, or the next read shows the truth |
| `node.put_if_absent(N, R, entry)` | adds N with `placed: 0` if R has no entry for N | absent check | the node keeps automatic layout |
| `node.remove(N, R)` (cleanup) | removes N's entry | absent is done | retried on the next look |
| `region.delete(R)` | R's nodes into its core's `home`, `null` at the version read, index removal | keyed sets; a conflict on `null` goes back to the nodes found | stops at the failing step. `home`: refused |
| `card.add(token, fields)` | adds card `next`, bumps `next` | token found: returns that id | refused: none. Unknown: exit 75. Into a region: then `node.put`; a crash between leaves it unplaced |
| `card.set(id, field)`: text, color, `w`/`h`, `min`, `archived`, `pin.dx/dy` | that field | sets a value | gone: `NotFound` |
| `card.tick(id, text, k, done)` | the box of the k-th line with that text | a set, never a toggle | no such line: `ItemGone` |
| `card.add_item(id, text, token)` | appends `[ ] text`, token into `ops` | token found: nothing | as `card.set` |
| `card.remove(id)` | removes the card | absent is done | — (its node entry goes by cleanup) |
| `mail.add(token, msg)` per mailbox | message `next`, prunes read past 50; creates an absent mailbox | `id` found: nothing | `null` mailbox: `NotFound`; `MailboxFull`; reported per recipient |
| `mail.mark_read(ns)` | `read: true` on exactly those keys | a set | they stay unread; shown again |
| `mailbox.clear` | `null` (terminal removed) | addresses are never reused | retried on the next look |
| `restore.claim(addr, pid, token)` | `claims[addr] = {pid, by: token}` unless it names this pid | our token: we won; another: we lost | unknown: don't type |
| `restore.unclaim(addr)` | removes the claim (terminal gone) | absent is done | retried on the next look |
| `view.set(field)` / `view.init(fields)` | a field / the whole document if absent | a set / absent check | written again next second / skipped |
| `import.record(fields)` | the whole `bg-import` | sets a value | the next start imports again, skipping what exists |

Labels (`report_hook`, `mark_seen`, `declare`, `set_restore`) are plain
per-key sets. Two changes from today:
- **Tick by text and occurrence**, not index. The caller turns "item 3" into
  (text without the box marker, k = which line with that text), so a
  re-apply finds the same line, a tick survives someone adding an item, and
  an edited or removed line fails visibly instead of hitting another.
- **Mark read marks exactly the messages returned**, and `read_mail` returns
  them **also when `mark_read` fails** (at least once). `bgr mail read`
  prints them, then exits 75; the hook still hands them over.

## Moving a node between regions

hc has no write across two documents. A move of node N from S to T:

1. Read S; N's entry has `placed = s`. **Fix the stamp:** `stamp =
   max(now_ms, s + 1)`, kept for every retry, so a move held through an
   outage can't beat a later one, and a mover's slow clock still wins.
2. `node.put(N, T, entry, stamp)`.
3. `node.drop(N, S, s)`.

Both documents pass the check before step 2, except that an unreachable S
is allowed when T is near. An unplaced node has `s = 0` and no step 3.

- **A crash after step 2:** if T's entry ranks first (same nearness, or T
  near), N shows in T. If S is near and T far (a local node into a host's
  region), N stays in S: the move is undone, with a hidden entry left in T.
- **Repair:** a `watch` client that sees a hidden usable entry in a document
  it can write drops it (`node.drop` with its stamp) **if it is older than
  the shown entry, unless it is far and on another core than the shown
  entry**: another viewer may be showing it. Nothing else repairs. Racing
  repairs are safe; two racing moves end with the higher stamp's.
- A move "out of a region" is a move into the node's machine's `home`.

**Unplaced nodes.** A terminal in no region (just created, or made outside
Battleground with label `bg`) is drawn outside every region, a child near
its parent. Nothing is written until something must be kept; then it gets an
**automatic entry** (`node.put_if_absent`, `placed: 0`), which any real move
beats. The app places a child whose `Created` event it receives in its
parent's region, else in its machine's `home`; a child found later stays
unplaced (placing on sight would fight a laptop whose region others can't
see). A nudge of an unplaced node writes it into its `home`.

`bgr spawn --region R [--at X,Y]` writes a real entry (`--at` is absolute);
without `--region`, into the machine's `home`.

**Where a drop lands.** Regions are drawn in index `ms` order, oldest at the
bottom, across all cores. A drop goes into the topmost region under it, else
the node's machine's `home`.

### Regions: create, delete, names

- **Create:** `region.create` with a fresh id and op token, then
  `index.add`. A crash between leaves an unlisted document, which is
  harmless; `bgr` retries with the same id and token.
- **Delete** R (never `home`): check R and R's own core's `home`. Every node
  R shows goes there, whatever machine it is on, so a delete needs no other
  machine and an agent can delete its regions.
  1. One write to `home`: each node R shows at its absolute position (absent
     `x`, `y` stay absent), with the move's stamp per node, fixed for the
     run, and each unknown kind, whole.
  2. `null` at the version of R read in step 1. On a conflict, back to step
     1 for the nodes now found. Already `null`: done.
  3. `index.remove`.

  A crash after step 1 leaves R listed and empty (`home`'s entries are newer
  on the same core); deleting again finishes. Hidden and unusable entries go
  with the `null`. A writer with an old copy conflicts, reads `null`, and
  gets `RegionDeleted`. Two deleters write the same nodes; the second finds
  `null`.
- **Names** are unique per core for `bgr region` addressing: a taken name is
  refused (`NameTaken`). Two racing creates can both win; `bgr` then lists
  both ids (`Ambiguous`).

### Projects

A project is a canvas of its own: its nodes and workspaces, its camera.
**No new documents and no new operations:** a project is a region.

- **A project** is a region with `meta.kind = "project"`, made on this
  computer (`region.create`, `rect` `(0, 0, 1, 1)` like `home`, so its
  entries' `x`, `y` are absolute). It is never drawn as a box and never a
  drop target: it is its canvas's `home`. Its `name` is the project's name
  (unique per core, like any region's).
- **A workspace in a project** carries `meta.project` = the project's id
  (looked up on the workspace's own core, then this computer's, then
  anywhere), else its name if only one project has it, so `bgr region set
  project=alpha` moves an agent's region there. A value naming no project
  leaves the workspace in the Inbox.
- **The Inbox** is everything else: every machine's `home`, every workspace
  in no project, unplaced nodes, and the fleet's nodes. A layout from
  before projects shows there unchanged.
- **A node is in the project of the region whose entry shows it**
  ([which entry](#which-entry-shows-a-node)); an unplaced node takes its
  parent's, a pinned card its terminal's.
- **Moving a node to a project** is a [move](#moving-a-node-between-regions)
  into the project (or one of its workspaces); to the Inbox, into its
  machine's `home`. A drop off every workspace lands in the project on
  screen, not in `home`; a terminal made while a project is on screen is
  placed there, and a child goes into its parent's region as before.
- **Deleting a workspace** in a project first moves its nodes into the
  project, then deletes it. **Deleting a project** (`region.delete`) sends
  its nodes to this computer's `home` (the Inbox), and its workspaces,
  whose `meta.project` now names nothing, to the Inbox with them.
- Which project is on screen, and each one's camera, are `bg-view`
  preferences (above). Older clients draw a project as a 1×1 region at the
  origin.

## Status and attention

| Comes from | What | Where it's kept |
|---|---|---|
| hc, OSC 7501 | `status` (`state`, `kind`, `msg`, `title`), `status_ms`, `turn`, `reported` | hc's terminal record |
| hc, at start | `parent`, `die_with_parent` | hc's terminal record |
| hooks (`bgr hook claude`, `bgr status`) | `on_hook().status` from `crates/harness` | label `bg.hook` |
| the agent (`bgr need-user`, `bgr waiting`) | "I need the user", "I am waiting on X" | label `bg.decl` |
| the user looking | the `since` that was seen | label `bg.seen` |

**Parents** ([checked](#facts-checked-against-hc-0123)): hc sets `parent`
once, at start, from the `caller` (`$HC_TERMINAL_ID`) or `--parent`; the
app's own runs and `--no-parent` have none, and labels can't change it. hc
shows it relative to the reader: `t3`, `box/t3`, or `<core id>/t3`. When a
parent's program ends, its children end too, unless `--outlive-parent`
(measured: a normal exit or a kill ends even kept children; recovering a
kept parent doesn't). `bgr spawn` passes `--outlive-parent` unless asked not
to. hc types a note into a parent agent only when a child blocks, errors or
exits, never for a child's `done`.

**Declarations.** `bgr need-user "<why>"`: I need the user, even while my
workers run or I keep working. `bgr waiting "<what>" [--for 30m]`: my turn
ends, but I'm not done; without `--for`, 24 h, and the cap is 24 h, so
`until_ms` is always written. `--clear` removes either. Both write
`bg.decl` on `$HC_TERMINAL_ID`, the newest replacing the last. A declaration
**counts** while its `pid` is the terminal's, for a wait `now < until_ms`,
and no turn has begun since: **it ends when `bg.turn > decl.ms`**, or, for a
program that reports by OSC 7501, when hc's `turn > decl.turn` or hc's
status is `working` with `status_ms > decl.ms`. Each is read from T's own
record, so every reader agrees and nobody clears the label. Approving a
prompt doesn't end it (for a 7501 program, a later approval in the same turn
does). A wait is declared as the last action of a turn. The user can dismiss
a `need-user` from the node.

**Terms**, for terminal T:
- *T's report*: `harness::pick(hook, program)` as today: the hook counts
  only while `bg.hook.pid` is the current `pid`, the newer report wins, a tie
  goes to the hook; both times are the host's. It gives `state`, `kind`,
  `msg`, `since`, `source`.
- *P is a live agent*: P's record is visible here (machine added and
  `Connected`), it is live, it has a report, and its foreground is not a
  bare shell (the [Resume fallback](#resume-fallback) test), which catches
  an agent that exited inside a shell.
- *C holds T*: C's `parent` is T, C's machine is `Connected`, and C's
  attention is `working`, `waiting` or `blocked`; or C is live, has never
  reported, and its `created_ms` is less than `grace` ago (60 s, a setting:
  an agent still starting; a dev server stops holding after that; a recovery
  doesn't change `created_ms`, so a recovered worker that hasn't reported
  doesn't hold); or C ended (`done`, `error`, finished) at `e > T.since` and
  this client first saw it end less than `grace` ago (a `once` client uses
  `e`; its news is on its way to T).

**`attention(T, now)`** is a pure function of T's record, its children's and
its parent's records, when this client first saw each child end, and `now`;
children use the same rules, at most 16
levels deep. The first match wins:

1. T is not live: `unknown`.
2. A `need-user` declaration counts: `blocked`, kind `user`, its message,
   `since` = its `ms`. **Counted.**
3. T's report is `blocked`, kind other than `error`: `blocked`. **Counted**,
   whoever the parent: a parent agent can't approve a prompt on T's screen.
4. T's report is `working`: `working`.
5. T's report isn't an error and children hold T: `waiting` on them; recheck
   at the earliest `+ grace`.
6. A `wait` declaration counts: `waiting` on its message until `until_ms`.
7. T's report is `idle`, or there is none: `idle` / `unknown`. But an
   `idle` T with a child that ended at `e > since` goes on like a `done` to
   rules 9 and 10 (not 8): rule 8 sent that child's `done` to T, and a
   program that reports `idle` by OSC 7501 (Claude Code's 7501 can: hc
   mentions `done` followed by `idle`) would otherwise leave it with
   nobody, for as long as T stays idle.
8. (`done`, or `blocked` kind `error`.) T's parent is a live agent: `done` /
   `error`, **reports to** the parent, shown `done · t3 has it`.
9. `done` (or rule 7's `idle`) with `bg.seen ≥ d`: `idle`. `d` is the later
   of `since` and the last end `e` of a child of T after `since`, so a child
   that ends later counts T again, and seeing it clears that.
10. Otherwise `done` / `error`, with `since_ms = d`. **Counted.** A wait that
    ran out keeps its message ("waited 30 min on CI run 123").

`Attention { state, kind, message, source, since_ms, needs_user, reports_to,
waiting_on, recheck_ms }`. **The badge, ⌘J and the attention list count only
`needs_user`.** A change to T, its parent or a child recomputes T, and so
does `recheck_ms`. `mark_seen(t)` writes `bg.seen = since_ms` when t is a
counted `done`, else nothing; the app calls it when the user focuses a node.
As a label, seeing on one laptop clears ⌘J on the other.

| Case | Result |
|---|---|
| Worker done, orchestrator alive | `done · t3 has it`, not counted. The orchestrator hears of it through the worker's `hc send` or its own `hc wait --children`; otherwise its own `done` is counted after `grace` |
| Orchestrator's turn ends while workers work | `waiting` on them |
| Parent exited or killed | `bgr spawn` workers outlive it: their `done` is counted; `--die-with-parent` helpers ended with it |
| Workers with no hc parent (`--no-parent`, another launcher, the app) | their `done` is counted; the orchestrator must `bgr waiting` to show waiting |
| Parent on a machine this viewer can't see | counted: when in doubt, tell the user |
| Worker blocked on an approval | the worker is counted; the orchestrator waits on it |
| All workers finished | orchestrator `waiting` until its next turn (≤ 60 s); that `done` counts |
| Waiting on a script | `bgr waiting "CI run 123" --for 20m`: until its next turn or 20 min |
| Needs the user while workers run | `bgr need-user "pick a schema"`: counted at once |
| A declared wait never ends | after `until_ms`, counted, with the wait's message |
| Parent's program reports `idle` (OSC 7501), a worker finished after that | the worker's `done` is the parent's; the parent is `done` after `grace`, counted until seen (a program that reports `idle` by OSC 7501; Claude Code's 7501 can: hc mentions `done` followed by `idle`) |

Rule 5's `e > T.since` compares two hosts' clocks when parent and child are
on different machines: skew can hide or show a `done` by up to the skew.
`grace` itself runs on this client's clock, from when it first saw the child
end.

## Resume fallback

For when OSC 7577 can't be sent (harness.md OQ2: no terminal device of the
herdr terminal's own to write to, as under tmux or screen; `encode` fails;
or no `OSC7577_TOKEN`).

- **The hook** gets `Resume::Set { argv, cwd }`. If `osc7577::send_in`
  (into the terminal of hc's root process only) succeeds, it removes `bg.restore`; if not, it tries a 7577 `Clear` (so an
  older registration doesn't recover the terminal too) and writes
  `bg.restore` with `pid = Terminal.pid`. Under tmux or screen that `Clear`
  fails the same check, so nothing reaches hc: an older registration can't
  be cleared from inside a nested terminal. `Resume::Clear` removes it.
- **Offered** when a live terminal's `bg.restore.pid` isn't its current
  `pid`, no claim names that pid, and its foreground is a **bare shell**:
  `foreground.pid == pid`; `foreground.argv` equals the terminal's own
  `argv` (hc's 7577 launcher is also a root zsh with that pid, until it
  `exec`s; only its arguments `-lic … __resume …` differ), or, for a
  terminal the app started as `LOGIN_SHELL` (`/bin/sh -c 'exec
  "${SHELL:-/bin/sh}" -l'`), is `<shell> -l`, what that `exec`s; and
  `foreground.name` is `sh`, `bash`, `zsh`, `fish`, `dash`, `ksh`, `csh` or
  `tcsh`, after a leading `-`. Anything else means the text would land in a
  program, so nothing is offered.
- **Only on a click.** A `watch` client emits `Change::ResumeOffered`; the
  app shows a button on the node and **"resume all"** per machine, until
  `Change::ResumeWithdrawn` (claimed here or by another client, no longer a
  bare shell, or gone).
  `resume(t, go)` types, or dismisses (claims, types nothing);
  `resume_all(machine)` resumes each offered terminal there. Nothing types
  by itself, after a recovery or a reboot alike. `bgr` never claims.
- **Exactly once:** labels have no compare-and-swap, so the client first
  runs `restore.claim(addr, pid, token)` on that core's `bg-restore`,
  version-checked; one client wins, and our own token on re-apply says we
  won. The token is fresh per `resume` call, so two laptops clicking, or one
  app clicking twice (a double click, a click while "resume all" runs),
  type once.
- **The winner** waits for output to settle (`terminal.wait`, 5 s), reads the
  terminal again, and only if it is still the same bare shell types `cd
  <cwd> && <argv, shell-quoted>` with `terminal.send`, without `force` (hc's
  own check stays on, for a dialog program started while it waits for
  quiet), then emits `Change::Restored`. If it dies, loses the line, or the
  check fails: a shell in the last folder. An unknown claim types nothing.
  A click on a terminal any signal calls blocked (`State::typing_held`) is
  refused **before** the claim, so the resume stays offered.

## Node references

- **Terminal:** `t/<core id>/<addr>`, mapped to an hcclient `Addr` through
  `machine.list` ids and the local `hello` `core.id`. hc never reuses an
  address on a core, so a reference never points at the wrong terminal.
- **Core ids must be unique**, because near and far depend on them. A machine
  whose id equals the local `core.id` or another machine's is unusable:
  everything on it is `Unreadable`, with a placeholder saying why. Otherwise
  a host could make its entries for this laptop's nodes near. (Unit test.)
- **A kept terminal hc recreates** keeps its address and node (reattach on
  `Restarted`); **a finished one** stays, marked `exited`, while hc lists it.
- **A terminal that is gone**: only `terminal.get` answering `not_found`,
  while its machine is usable (the effective link, hcclient's `Silent`
  verdict included), proves it. A `Removed` event, or a terminal missing
  from a listing, only says whom to ask: hc lists a machine that doesn't
  answer within ~3 s as connected, without its terminals
  ([checked](#facts-checked-against-hc-0123)), so a listing can't be known
  to be complete. Until a `get` confirms, the terminal's record is kept.
  Then a `watch` client removes its usable entries, clears its mailbox and
  claim, and removes the cards pinned to it. A gone free card loses its
  entries the same way, but only when a fresh read of its `bg-cards`, of our
  schema, lacks it (card numbers are never reused); the cached copy can be
  older than the entry, and one of a newer `v`, or not ours, says nothing
  about which cards are gone. `once` clients never clean up, and nothing is removed because a
  machine is unreachable, not added, too old, or didn't answer the `get`.
- **Browser nodes** are local terminals (tag `browser`). **Free cards** are
  `c/<core id>/<n>`; pinned ones are found from their `pin`. The hard-coded
  "Todo" and "Sticky" demo cards are dropped.

## `crates/state` API (outline)

`State` wraps an `Arc<hcclient::Client>`, async with no runtime of its own.

```rust
pub struct Options { call_timeout /*10 s*/, conflict_budget /*5 s*/, pending_expiry /*30 s*/, grace /*60 s*/: Duration }

impl State {
    pub async fn watch(client: Arc<Client>, o: Options) -> Result<(State, Events), Error>; // app: events, cleanup, repair
    pub async fn once(client: Arc<Client>, o: Options) -> Result<State, Error>;           // `bgr`: reads on demand, never cleans up
    pub async fn bare(client: Arc<Client>, o: Options) -> Result<State, Error>;           // like once, reads no terminals: a call about one terminal (a hook, `bgr status`)
    pub async fn refresh(&self) -> Result<(), Error>;                                      // read the terminals and machines again
    pub async fn load_all(&self);                                                           // read every machine's regions and cards (before a move or a listing)
    pub fn canvas(&self) -> Canvas;                                                        // one entry per node

    pub async fn regions(&self, on: &Machine) -> Result<Vec<RegionView>, Error>;
    pub async fn find_region(&self, on: &Machine, name_or_id: &str) -> Result<RegionKey, Error>;
    pub async fn create_region(&self, on: &Machine, new: NewRegion) -> Result<RegionKey, Error>;
    pub async fn update_region(&self, r: &RegionKey, c: RegionChange) -> Result<(), Error>; // Name, Color, Rect, Meta(k, Option<v>)
    pub async fn delete_region(&self, r: &RegionKey) -> Result<(), Error>;
    pub async fn place(&self, n: &NodeRef, into: &RegionKey, at: Option<Point>) -> Result<(), Error>; // absolute; None: automatic
    pub async fn remove_entry(&self, n: &NodeRef, from: &RegionKey) -> Result<(), Error>;        // `bgr region` on a member it can't reach
    pub fn set_layout(&self, n: &NodeRef, c: LayoutChange);  // queued, coalesced: Pos, Size, Min, MinWorkers, LockWorkers
    pub async fn flush(&self) -> Result<(), Error>;          // `bgr` before exit; the app on quit

    pub async fn cards(&self, on: &Machine, archived: bool) -> Result<Vec<CardView>, Error>;
    pub async fn add_card(&self, on: &Machine, new: NewCard) -> Result<CardRef, Error>; // pinned, or into a region
    pub async fn update_card(&self, c: &CardRef, ch: CardChange) -> Result<(), Error>;  // Text, Color, Size, Min, Archived, PinOffset, Tick{text,k,done}, AddItem
    pub async fn remove_card(&self, c: &CardRef) -> Result<(), Error>;

    pub async fn send_mail(&self, on: &Machine, from: Option<&Addr>, to: &Address, body: &str, d: Delivery) -> Result<Vec<Sent>, Error>;
    pub async fn read_mail(&self, me: &Addr, all: bool, mark_read: bool) -> Result<MailRead, Error>; // { mail, marked: Result<(), Error> }
    pub async fn mark_read(&self, me: &Addr, ns: &[u64]) -> Result<(), Error>;           // mark those messages read
    pub fn unread(&self, t: &Addr) -> u32;

    pub fn attention(&self, t: &Addr, now_ms: u64) -> Attention;  // pure over the terminals read
    pub fn typing_held(&self, t: &TerminalInfo) -> Option<String>;  // why nothing may be typed into t now (any signal says blocked), or None
    pub async fn report_hook(&self, t: &Addr, s: Option<harness::Status>, new_turn: bool) -> Result<(), Error>; // new_turn: UserPromptSubmit, a Stop handing over mail
    pub async fn declare(&self, t: &Addr, d: Option<Declaration>) -> Result<(), Error>; // NeedUser{why}, Waiting{what, until_ms}
    pub async fn mark_seen(&self, t: &Addr) -> Result<(), Error>;
    pub async fn set_restore(&self, t: &Addr, r: Option<Restore>) -> Result<(), Error>;
    pub async fn resume(&self, t: &Addr, go: bool) -> Result<(), Error>;  // a click: type, or dismiss
    pub async fn resume_all(&self, on: &Machine) -> Result<Vec<(Addr, Result<(), Error>)>, Error>;
    pub async fn wait(&self, t: &Addr, until: &[Shown], timeout: Duration) -> Result<Attention, Error>; // `bgr wait`
    pub async fn view(&self) -> Result<Value, Error>;                      // this computer's `bg-view`: minimap, sidebar, camera, `open`
    pub async fn set_view(&self, key: &str, v: Value) -> Result<(), Error>; // one field
}

pub struct Canvas { regions: Vec<RegionView> /* draw order */, unplaced: Vec<NodeView>, pinned: Vec<CardView> }
pub struct RegionView { key, home: bool, name, color, rect, meta, access: Access, nodes: Vec<NodeView> }
pub enum Access { Write, Dimmed(Why), ReadOnly(Why) }
pub struct NodeView { r: NodeRef, region, pos: Option<(f64, f64)> /* absolute; None: automatic */, layout, label: Option<String>, placed, what: NodeWhat } // Terminal | Card | Placeholder(Why)
pub enum Why { Unreachable { silent: bool }, TooOld, MachineNotAdded, Newer, Unreadable, UnknownKind, DuplicateCoreId }
pub enum Shown { Unknown, Working, Waiting, Blocked, Done, Idle } // an error is `Blocked` with kind `error`, as in harness
pub struct Attention { state: Shown, kind, message, source, since_ms, needs_user: bool, reports_to: Option<Addr>,
                       waiting_on: Option<WaitingOn> /* Children(Vec<Addr>) | Declared{what, until_ms} */, recheck_ms: Option<u64> }

pub enum Change {
    Regions { machine }, Region { key }, Cards { machine },
    Mail { to, from: Option<Addr>, n },   // a new message (the app's envelope); not on start or resync
    Mailbox { terminal, unread },
    Attention { terminal, attention },    // only when the computed value changes
    ResumeOffered { terminal }, ResumeWithdrawn { terminal }, Restored { terminal, result },
    Terminal { addr, change: hcclient::Change }, Machine { name, link: Option<Link> /* None: removed */ },
    WriteFailed { what, error },          // a queued write refused, out of budget, or expired
    Resynced,
    View { value },                       // this computer's `bg-view` changed (`bgr open` asks the app to show a node)
    Failed { why },                       // hcclient gave up; nothing follows
    Ended { why },                        // the watch thread ended by itself (a panic, or hc's stream closed); nothing follows
}

pub enum Error {
    DidNotHappen { machine, silent }, MayNotHaveBeenSaved { what } /* bgr: exit 75 */,
    RegionDeleted, ReadOnly { doc, v }, Unreadable { doc }, NotFound { what }, NameTaken, Ambiguous { ids },
    ItemGone, MailboxFull { to }, Busy, Invalid(String) /* home's name, a 64 KiB body */, Client(hcclient::Error),
}
```

`send_mail` writes the mailboxes, then does the delivery `harness::MailPolicy`
and `attention().source` ask for (a nudge or an injection). Before typing it
reads the recipient again and types only into the same live program, never
into a bare shell, and **never into a terminal that any signal calls
blocked**: its attention, hc's OSC 7501 status (`blocked`, `error`), or its
hook's report for the program running now (`State::typing_held`,
`attention::blocked_signal`), any one of them, even when a newer signal
says otherwise. The typed Enter would answer
the dialog (on ExitPlanMode it approves the plan), and a hook-only block
(AskUserQuestion, elicitation) isn't in hc's status. The mail waits in the
inbox. That hold covers every signal **at the check**; hc types later, once
the program is quiet (up to ~60 s for a person's draft), and then re-checks
only its own 7501 status. So two more rules cover a dialog that opens in that
wait: a `working` Claude whose hooks run (its hook's report is for the
program running now, in any state: `attention::hook_live`), at the listing
or on the record read again just before typing, gets neither a
nudge nor an injection, whichever of its hook and its 7501 status is newer
(the two come within ~0.1 s of each other at a turn's start, and a hook-only
dialog leaves 7501 at `working`); its next PostToolUse or Stop hook hands
the mail over, sooner than typing would. And where the recipient's 7501
status is `idle`, that goes to hc as `terminal.send`'s `if`
(`send_text_if`, `state::typing_if`): hc types only if it still says `idle`
when it types, else nothing (`status_mismatch`, so `typed: false`). `if` is
passed for `idle` only: hc refuses a 7501 block itself, and a `working`
Claude without our hooks (started by hand) is typed into once it is quiet
(its turn ended) or hc's wait for that ends (Claude queues it), where `if:
working` had a turn that ends in that wait get nothing, and no hook would
ever hand it the mail. Its hook-only dialogs (AskUserQuestion, ExitPlanMode)
show in no signal, so if hc's wait ends in one, the text answers it; nothing
can tell. `spawn
--type` does the same, and refuses (the id printed) a `working` program
whose hooks run. Each `Sent` says what happened:
`typed` (the whole message, taken by hc, then marked read) or not (it waits in
the inbox: a plain program, a blocked one, or one hc found never quiet), and
`nudged`; `bgr mail send` prints `"delivery": "typed" | "inbox"`. Nothing
types a waiting message later, so nothing arrives twice; a Claude's next
PostToolUse, UserPromptSubmit or Stop hook hands it over. The blocked rule
holds for every path that types: `resume` (the click), `bgr spawn --type`
(refused, with the id printed), and `bgr type`, which types anyway because
the caller asked, but says the terminal is blocked. A body typed in whole loses its control characters but
newline and tab (escape sequences, `^C`, carriage returns, a paste's start or
end), so it arrives as text even in a program that doesn't honour bracketed
paste; the sender's name is cleaned the same way. Reading never types. `bgr region move` is `place(…, None)`; `need-user` and `waiting` are
`declare`; every other command maps as before.

## Import

`State::import`, run by the app on first start and by `bgr state import` on
any machine for its own core, **never** changes `canvas.json` or `daemon.db`.

- **`canvas.json`** (`$BG_CANVAS_FILE`, else the default path): each
  workspace becomes a region saved on this computer with its label, rect and
  color. Its id is the first 8 characters of lowercase unpadded base32 (`a-z2-7`) of
  `sha256` of `serde_json::to_string` of `[i,label,x,y,w,h,color]`: `i` is
  the workspace's index in the file, `x..h` integers from `f32::round` (half
  away from zero), `color` the `u32`. Its `created.op` is `import-<id>`. On a
  conflict at version 0, a live region with that `op` is ours: make sure it
  is in the index, then skip. `null` means the user deleted it:
  skip. The name is cut to 256 characters and the rect clamped (a float
  past `f32`, such as `1e39`, reads as infinite). A workspace that can't be
  stored (its document refused, or something not ours holding its id) goes
  into the report's problems and the rest go on; one that may yet work
  (unreachable, unknown outcome, busy) fails the import, so nothing is
  recorded and the next start tries again. `minimap` and `sidebar` go into
  `bg-view` if absent (`view.init`).
- **Daemon SQLite** (`daemon.db` beside the daemon's socket), copied with
  its `-wal` into a fresh temporary folder that only this user can enter
  (mode 0700) and the copy read (a WAL
  database can't be opened read-only without writing its `-shm`): cards are copied into the local `bg-cards` with token
  `import-<daemon id>`, unplaced in the local `home`, archived ones still
  archived. Pins and positions are dropped (daemon sessions don't exist on
  hc). Sessions and mail are not imported; the report counts the cards made
  (not those already there) and the unread messages left behind. Copying a
  live database and its `-wal` isn't atomic: the copy may miss the newest
  frames (the sources stay untouched).
- `bg-import` is written last; with the same `sha256` a later start does
  nothing, a changed one makes the app offer again. Every step skips what
  exists. A host's `daemon.db` is imported by `bgr state import` there;
  translator labels are not imported.

## Exposure

hc has no per-client permissions (Decisions, 2026-12-22). So:

- **Anything that can reach a core's socket can write any document and label
  on it**: every program in its terminals and every process of the user;
  through the local core (`on`), every added machine. **A remote host, or a
  program on it, can write only that host's core** (`transport.md`).
- **Anyone who can write a region's core can move, resize or remove its
  members' entries**, including this laptop's terminals in a host's
  region, and can delete the region; removed members show unplaced. **Layout
  is all they get:**
  - a document never gives access to a terminal: attach, input and mail go
    to the terminal's own machine, and drawing a node sends its host nothing;
  - a document never causes typing (below);
  - a host's document can't take a node away from a real near entry (one a
    move put in a region on this computer or on the node's own machine),
    whatever its stamp (except the host's own terminals, whose own core is
    near). That is how a client tells: by which core holds the entry. It
    **can** claim a node with no real near entry: an unplaced one,
    one only placed automatically (a new child in its parent's region), or a
    member of another host's region, because among far entries the newest
    wins and a client can't tell that claim from a real move. **Worst
    case:** all such nodes drawn in its regions. **Undo:** drag the node
    into one of your own regions, or remove the machine. Repair keeps the
    other far entry, so the node goes back where it was; only an automatic
    placement is lost.
- **A host can also** forge, move or delete its own regions, cards,
  mailboxes and claims (or keep a region undeletable with a newer `home`),
  and its terminals' labels: `bg.hook`, `bg.turn`, `bg.decl`, `bg.seen`,
  `bg.restore` (typed only into that terminal, on a click). It can give its terminals any
  `parent`, including this laptop's orchestrator: a forged `working` child
  keeps it `waiting`, shown as waiting on `box/t9`, and a forged parent hides
  that host's own `done`s. It can't hide this laptop's `blocked` or
  `need-user` (rules 2–3). It can write mail with any `from` (harness OQ1's
  trust line lives with that), and absurd content: the limits and clamps cap
  what is used, and per-entry parsing stops one bad entry bricking a
  document.
- **No client types into a terminal because of a document it read.**
  Delivery happens only inside the sender's `send_mail`. The resume types a
  terminal's own label into it, only on the user's click and while a bare
  shell is its root and foreground; anything able to write the label could
  already `terminal.send`. So a hostile mailbox can't become injection.
- **Strings are untrusted** (names, `label`, messages, declarations, and
  terminal ids from another machine's core): `bgr` strips control characters
  and invisible format characters (`invisible`: bidi overrides and isolates,
  zero-width ones, U+2028/2029); the app draws them as text only. **What a host
  learns** from a region document on its core is each member's `label`
  (name or program basename and machine; no arguments, URLs or card text).

## Rejected

- **Everything on the local core only:** `bgr` on a host would be blind, and
  agents and laptops could never share a layout.
- **Rule 3** (Nick): near before far keeps the protection that mattered.
- **Membership authority in a label on the node:** it would tell a move from
  a claim even between far cores, but it is a second mechanism, a third
  write per move, and labels have no compare-and-swap.
- **Moving a region between cores** (Nick): draw a new region and drag the
  nodes. **Typing the resume by itself** (Nick).
- **Placement labels**, **one placement document per core** (a hot document;
  the fallback if moves prove racy), **local mirrors of remote regions**
  (later, `bg-mirror-<core>`), **cards inside regions**, **one `bg-mail`**,
  **arrays**, **tombstones**, **Loro now**.

## Where a choice here could block later goals

Nothing found: sub-regions, unit nodes and question cards are new fields
and kinds; a time machine would need its own history (hc keeps one version).

## Facts checked against hc 0.1.23

On isolated cores (own state, config, session and socket; two joined with
`machine.add --via`), 2026-12-23:

**Asserted, one test per row, by `crates/hcclient/tests/hc_facts.rs`** (it prints the
hc version and fails naming the row and the version; a row and a test without the other fail
`the_table_and_the_tests_agree`; `the_hc_version_is_the_one_the_table_names` fails when
`hc --version` is not the version of this heading, so an upgrade where every fact still
holds asks for the heading to be changed). Re-checked against 0.1.23 on 2027-01-01: all hold.

| Fact | Result |
|---|---|
| Document names | 1–32 of `a-z 0-9 - _ .`, starting with a letter or digit, not id-shaped: `t7`, `BG`, `-x`, `a/b` and 33 characters are refused; `bg.regions`, `1abc` and 32 characters are accepted |
| Size | 1 048 576 bytes of serialized JSON accepted; 1 048 586 refused |
| Writing the same value | bumps the version and sends an event |
| `null` | bumps the version (1 → 2) and reads back `null` at it; `doc.set` at 0 or at the old version is a `conflict`; at the current version it writes |
| Events | one `doc` event per write, in order, with `name`, `version`, and `machine` for other machines. Own writes are heard on the same client; nothing is replayed after a line drop |
| Core ids | `hello.core.id` is 32 hex characters, equals `machine.list[].id` on other cores, and survives `server stop`/`start` |
| Addresses | never reused: not after `rm`, `server stop`/`start`, or a failed spawn (hc refuses that with `spawn_failed` and gives no address, so the next one is new) |
| `Terminal.pid` | a kept terminal recovered after a restart has a new pid; a finished one keeps its old pid |
| Labels | any key; a 1 MiB value and 300 labels in one call accepted; merged per key, `key=` removes one; same-key races: last writer wins; a `labels` event carries the whole set |
| `parent` | from `HC_TERMINAL_ID` or `--parent`; `null` with `--no-parent`; a label `parent=…` doesn't change it. Killing the parent kills its children (`reason: killed`) except `--outlive-parent` ones, whose `parent` still names the finished, or removed (`not_found`), terminal |
| `parent` across machines | `run --on box` from laptop `t1`: `box` stores `<laptop core id>/t1`, read from the laptop as `t1`; killing laptop `t1` kills it. `--parent` with `--on` is resolved on `box` |
| Children and parents | a child ends when its parent's program exits normally or is killed, kept children too, and stays listed `finished`, so cleanup doesn't remove its card or mail at once; `--outlive-parent` ones live on. A kept parent recovered after its root was killed keeps its children (they die if the user then exits that shell) and has `reported: false` |
| `turn` | goes up each time the 7501 root status leaves `working`, a permission prompt included; labels and hooks don't move it |
| Notes into a parent | hc types one only into an agent, when a child blocks, errors or exits; none for a child's `done`, none into a plain shell |
| `MachineSilent` | hcclient returns it only for terminal input; a document call to a silent line is sent and waits |
| Listing documents | no method for it, so the index is needed |
| `machine.rm` | the local core sends `removed` for each of that machine's terminals (hence the `terminal.get` check before cleaning up) |
| `terminal.list` and a machine that doesn't answer | lists a machine that doesn't answer within ~3 s as connected, without its terminals (a `--via` line stopped with SIGSTOP: `0 terminals, b: connected` after 3.0 s). Hence nothing is cleaned up for missing from a listing |
| OSC 7577 recovery | A terminal with a resume record (its program sent an OSC 7577 frame) is recovered by hc's own launcher as the root: `/bin/zsh -lic 'exec "$1" __resume …'`. Until that `exec`s the terminal has no `foreground` (or `zsh` with `foreground.pid == pid`); the pid doesn't change across the `exec`, and `foreground.pid == pid` whenever there is a foreground. A recovered plain shell has no launcher: its root is the terminal's own argv. herdr-core gives a terminal an `OSC7577_TOKEN` (so a frame can be signed) on a core that made its own identity, started by `connect` with no `XDG_RUNTIME_DIR` (as the app and `bgr` start it), and gives none on a core started from a hand-seeded `core.json` (`id` and `name` only, as the tests' `Core::new` writes). `XDG_RUNTIME_DIR` makes no difference (also with `hc run`, seen by hand) |

## Notes for the builder

- 10 s for a 768 KiB `bg-cards` on a ~100 KB/s line is tight; scale the
  timeout with the payload.
- Resume: a window remains between the second read and `terminal.send`;
  test with a multi-line, control-character `--append-system-prompt`. A
  fixed `bgr resume` that `exec`s `bg.restore` would avoid quoting. Login
  shells show as `-zsh`; Linux cuts `comm` at 15 characters.
- Ties: two laptops auto-placing one child can make one lose its entry on
  this computer (the child moves, it isn't lost); far entries at 2⁵³ tie, and
  so does a host's own terminal stamped 2⁵³: a drag back can't beat it.
- Never cleaned, gone with their region (log counts): unusable known-kind
  entries, a far entry hidden by an entry on another core, and the far
  entry an interrupted near-to-far move leaves, which is where the node is
  for a viewer that can't read the near one. An interrupted delete leaves an
  empty region.
- Tests: a far entry at 2⁵³ against a near one; two viewers, one showing an
  entry the other hides (repair must keep it); a forged `parent`; a
  duplicate core id; a counted late child is cleared by seeing it (rule 9's
  `d`); approving the `bgr need-user` call itself doesn't end the
  declaration.

## What T5 and T6 must do

**T5 (`bgr`, hooks):** `bgr need-user`, `bgr waiting [--for]`, `--clear`
(`declare` with the terminal's `pid` and the `turn` bound; `until_ms` always
written); `report_hook` writes `bg.turn` when a turn begins; `bgr spawn`
passes `caller = $HC_TERMINAL_ID` and **`--outlive-parent` by default**, so
closing, restarting or losing an orchestrator never kills its workers (as
today); `bgr spawn --die-with-parent` leaves the flag off, for helpers such
as a dev server; `--no-parent` is passed through. `bgr list` shows
`waiting`, `done · t3 has it` and what is counted, and `bgr wait` treats
`waiting` as not done; `bgr region` lists foreign members by key and label
and moves or removes their entries; the agent instructions say when to
declare (a wait as the last action of a turn) and tell workers to `hc send`
their parent when done (`bgr mail send` when hc refuses because the parent is
blocked). A hook, and a command about one terminal by
address (`status`, `need-user`, `waiting`, `on-restart`, `mail read`,
`type`, `read`, `kill`), starts with `State::bare`: no listing of every
machine, which hc holds ~3 s for one that doesn't answer (a hook took 3.07 s
with another machine frozen, 0.07 s now). `bgr --host NAME` first checks NAME (added,
new enough, its line up, one forwarded `doc.get` answered within 5 s), so
a silent or unreachable machine is one line in seconds (with `hc machine
update NAME` when hc isn't installed there), never an empty listing. A
machine that answers, but after hc's ~3 s wait, passes that check and is
still listed as connected with no terminals (`terminal.list` takes no `on`,
and says nothing of who answered). So `State::refresh` times the listing:
when it took 2.5 s or more, each connected machine it shows without
terminals is given a forwarded `doc.get`, all at once, and each that takes
2 s or more is `unlisted` (`State::unlisted`; it may also just have none,
which can't be told apart then; one that answers sooner has none).
Nothing acts on an unlisted machine's absent terminals: `--host NAME list`, a name, a role or `all` there is
`Error::Unlisted` (exit 1, one line: address its terminals by id); by id,
`send_mail`, `mark_seen` and `wait` read the record itself (mail to an id
that isn't there is `NotFound`, as on a listed machine); `wait` doesn't
take a `done` or `idle` of any terminal while any machine is unlisted (a
child it didn't see may hold it, and hc keeps a parent on another machine,
so a child can be on any), and at its timeout says why ("b answered too
slowly to be listed, so a child of t3 there can't be seen; t3 itself is
done"); `resume_all` there refuses; and `list` or a printed
terminal says on stderr that a parent or child on an unlisted machine isn't
counted. Region members aren't affected: a node of a usable machine is
drawn as its terminal whether listed or not. The real fix is hc's (a
`terminal.list` with `on`, or a per-machine "answered" flag). A
write whose line goes while it is out exits 75, a read exits 1. hcclient now types `parent`, `die_with_parent`,
`turn`, `reported`, and `Spec::parent` (`Parent::Caller`/`Of`) with
`outlive_parent` (T4).

**T6 (app):** count only `needs_user`; draw `waiting` and `done · t3 has it`
apart from `done`, recompute at `recheck_ms`, dismiss a `need-user`; a resume
button per terminal and "resume all" per machine; placeholders with `label`;
local members of a dimmed region stay live, and can be dragged into a near
region.

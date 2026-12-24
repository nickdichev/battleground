# State

Where Battleground keeps regions, layout, cards, mail and session status on
herdr-core, and how racing writers stay correct. Code: `crates/state`, on
`crates/hcclient`. T4 of `plan-state-layer.md`, revised after two reviews;
checked against hc 0.1.23 on 2026-12-23 ([Facts](#facts-checked-against-hc-0123)).

## Decisions in one screen

1. **Everything lives on a core, never in an app file.** A region is one
   document on one core, its **home**. Each core has an index of its regions,
   and a frameless `home` region that shows its nodes in no other region.
2. **A region's home is fixed when it is made.** A region an agent makes
   (`bgr region create` on `box`) lives on `box`. A region the user makes
   lives on the local core and is private to this computer, like today's
   workspaces, and can hold anything. An explicit **"share to box"** moves it
   to `box`, one way. *Cost:* by default `bgr` on `box`, and other laptops,
   can't see the user's regions. (OQ1.)
3. **A region on another machine holds only that machine's terminals and
   cards** (rule 3). *Cost:* a local terminal dropped on a shared or agent
   region isn't a member. It is drawn over the region, stays behind when the
   region moves, isn't dimmed with it, and other laptops don't see it there.
   *Gain:* no host can pull this computer's nodes into its regions, or out of
   local ones. (OQ2.)
4. **Nodes name terminals by core id, never by alias** (`t/<core id>/t7`).
   The core id is the same on every laptop and survives restarts.
5. **Layout is in region documents, status in labels.** `bg.hook` is the
   hook's report; its `ms` changes only when the reported state does.
   `bg.seen` stores the `since` of the `done` the user saw, so only the
   host's clock is ever compared.
6. **Cards: one document per core. Mail: one mailbox per recipient.** (OQ3.)
7. **Every write is one operation from [a fixed list](#operations), each safe
   to re-apply**, applied to a fresh read. A conflict and a "may have
   happened" are both retried by reading again. Every call has a 10 s timeout.
8. **A move between documents writes the target, then removes the source.**
   Entries carry a `placed` stamp, fixed when the move is made. Readers show
   the newest [usable](#usable-entries) entry. A crash halfway loses nothing
   and shows nothing twice.
9. **Unknown fields and kinds survive.** Moves copy entries whole, and
   entries are parsed one by one. A document with a newer `"v"` is
   read-only. An operation that can't write every document it needs (not
   `Connected`, newer, unreadable) is refused before its first write.
10. **Resume fallback** (harness OQ2, kept): label `bg.restore`, typed once
    per recovery by the client that wins a claim in `bg-restore`, and only
    into a bare shell. *Cost:* it needs a running app. Typed by itself only
    just after the app sees the recovery; later, the app offers a click.
11. **No client types into a terminal because of a document it read.**
    Typing happens only in the sender's own `send_mail`, and in the resume
    fallback (a terminal's own label, into its own fresh shell).
12. **The importer runs once and is safe to run twice.** It reads
    `canvas.json` and the daemon's cards, and never changes them.

## Open questions for Nick

1. **Where does a region the user makes live?**
   - **(b) Local and private, with an explicit "share to box".** Recommended.
     This is today's behaviour: a workspace holds any node, and dragging it
     carries everything inside. Rule 3 then constrains only agent regions
     and shared ones, which hold their own machine's workers anyway. *Lost by
     default:* `bgr` on `box` can't list, address or move into a private
     region, and a second laptop doesn't see it. Sharing fixes both, one
     region at a time. Nodes that `box` can't hold (local terminals, other
     machines' terminals and cards) leave the region on share: they stay
     where they are drawn, outside any region. The share dialog names them
     first ([Share](#share-to-a-host)). **Sharing is one way**: to take a
     region back, the user makes a private one and drags its nodes in.
     Wiping the local core loses every private region; today `canvas.json`
     survives an hc reset.
   - (a) On the machine of its terminals, else local. `bgr` and other
     laptops see the user's regions without sharing. *Cost:* rule 3 applies
     to most regions the user makes: one made from `box` terminals can never
     take a laptop terminal or browser, and decision 3 hits the main daily
     action. A mixed region stays local even once only `box` terminals are
     left.
   - Either can be switched later: it changes no schema.
2. **Accept rule 3?** Its cost is decision 3, for every node not on the
   region's machine. *Recommendation:* yes. Without it, any host could
   rearrange this laptop's terminals, and a hostile one could pull them into
   its own layout.
3. **Mail split per recipient**, not the plan's single `bg-mail`? It costs ten
   writes for a ten-recipient send, and the fan-out isn't atomic.
   *Recommendation:* yes. A single document can fill up and stop all mail on
   that core.
4. **Old daemon mail at import:** drop it with a count, or turn unread mail
   into cards? *Recommendation:* drop it; its recipients don't exist on hc.
5. **"Seen" shared across laptops** (per user)? *Recommendation:* yes. Clock
   skew doesn't matter, because `bg.seen` holds a host time (decision 5).
6. **Drop "idle after working means done"?** *Recommendation:* yes, since
   Claude says `done` itself. A harness that reports only `idle` can map it
   without changing this layer.

7. **Should the resume fallback ever type by itself?** It covers only agents
   whose resume command hc can't hold (long multi-line prompts). As written,
   it types by itself within 60 s of a recovery the app saw. After a host
   reboot the app sees no such event, so those need a click anyway.
   *Recommendation:* no, always a button, plus one "resume all" per machine.
   Typing into a terminal unasked is the riskiest thing in this design, and
   the automatic case is rare.

## Which core holds what

Under option B (`transport.md`) the app talks only to the local core and
reaches every other machine's documents with `on`. So this choice decides
who can see a region and who can change it.

| Thing | Lives on | Seen by |
|---|---|---|
| Region an agent made (`bgr region create` on `box`) | `box` | every computer that added `box`, and agents on `box` |
| Region the user made | the local core | this computer only |
| Region the user shared to `box` | `box` | as an agent's |
| `home` region of a machine (nodes in no region) | that machine | everyone who added it |
| Card pinned to a terminal | the terminal's machine | everyone who added it, and agents there |
| Free card | the core of the region it was made in | everyone who added that core |
| Mailbox, restore claims | the terminal's machine | everyone who added it, and agents there |
| Hook status, seen, name, role, tags, restore | labels on the terminal | everyone who can list it |
| Camera, minimap, sidebar | the local core, `bg-view` | this computer |

**Why agent regions live on the host:** an agent's `bgr` talks to its own
core (`transport.md`), so it can only write `box`. A machine's things also
share its fate: unreachable together, back together.

**Two laptops on the same hosts** see the same `box` regions, positions and
cards, live (a drag is the last writer's, per node), and share `seen`. Each
sees only its own private regions. A `box` terminal that laptop A put in a
private region shows for B where `box`'s documents place it, else unplaced.
If B **moves it into a region**, that newer stamp takes it out of A's private
region too. If B only nudges it, that writes an automatic entry (`placed:
0`), which loses to A's placement, and A's repair removes it.

**A host that is unreachable** (hc says down, the probe says silent, or it is
too old):
- the app draws the last copy it read in this run dimmed, labelled `box ·
  unreachable` (or `not answering` for `Silent`), with input gated by
  hcclient;
- edits are refused before anything is sent; the app moves the node back and
  says why. Nothing is queued: a drag replayed minutes later would surprise
  more than a refused one;
- on `Resync` everything on it is read again. After an app restart while it
  is down, its regions aren't known; local regions' nodes for its terminals
  show at their saved place as `box/t7 · unreachable`.

**A host that is removed** (`hc machine rm`): its regions, cards and mailboxes
disappear from the canvas, but nothing is deleted. Nodes in local regions for
it become `machine not added` placeholders, kept until the user removes them
("remove all for this machine"). Adding it again under any name brings
everything back (references use the core id); a wiped machine has a new id.

## Documents

**Name rules (hc 0.1.23):** 1–32 characters of `a-z 0-9 - _ .`, starting with
a letter or digit, not shaped like an id (`t7` is refused). Values are at
most 1 MiB of serialized JSON. Every name here starts with `bg-`.

| Name | On | Holds |
|---|---|---|
| `bg-regions` | every core | index of that core's regions |
| `bg-r-<id>` | every core | one region: properties and nodes. `<id>` is `home` or 8 characters of `[a-z0-9]` |
| `bg-cards` | every core | that core's cards |
| `bg-mail-<addr>` | every core | one terminal's mailbox (`bg-mail-t7`) |
| `bg-restore` | every core | resume-fallback claims |
| `bg-view` | local core | this computer's view preferences |
| `bg-import` | the core imported into | what the importer did |

The state layer subscribes with `Filter::docs(["bg-*"])`, which hears these
documents on every machine.

**Common shape.** Every document is a JSON object with `"bg"` (its kind:
`region`, `regions`, `cards`, `mail`, `restore`, `view`, `import`, so a
stray document from another program is noticed, not overwritten), `"v"`
(schema version, `1` for everything here), and collections as **objects
keyed by id, never arrays**, so writers touching different entries merge.
**A deleted document is `null`.** hc bumps the version on a `null` write, so
a writer with an old copy gets a conflict and then reads `null`. Times are
Unix ms. Positions are canvas world units. Colors are `"#rrggbb"`.

### `bg-regions`

```json
{ "bg": "regions", "v": 1,
  "regions": { "home": { "ms": 1766491200000 }, "k3f9x2qa": { "ms": 1766491260000 } } }
```

Ids, plus when each was created, which gives the list and drawing order.
Names live only in the region documents, so the two can't drift. `home` is
listed once something has been written to it.

### `bg-r-<id>`: a region

```json
{ "bg": "region", "v": 1, "name": "run 42", "color": "#a6e3a1",
  "rect": { "x": 2600, "y": 40, "w": 1400, "h": 900 },
  "meta": { "project": "battleground", "run": "42" },
  "created": { "ms": 1766491260000, "by": "t3", "op": "q8m2kd0x" },
  "nodes": {
    "t/d5ed6e020b4584cf9a14f0c64bea0665/t7": { "x": 40, "y": 60, "cols": 120, "rows": 36, "min_workers": true, "placed": 1766491290000 },
    "c/d5ed6e020b4584cf9a14f0c64bea0665/3": { "x": 900, "y": 60, "placed": 0 } } }
```

- `rect` is absolute. **Node `x`, `y` are relative to `rect`'s corner**, so
  moving a region is one write. They are optional: **absent means automatic
  placement inside `rect`** (`place(…, None)`); an app may write a position
  later with `node.layout`.
- **Membership is explicit:** a node belongs to the region whose document
  lists it, wherever it is drawn.
- `cols`/`rows`: the size the app last gave the terminal, so a node comes
  back at its size (hc runs an unwatched terminal at 200×120).
- `min`, `min_workers`, `lock_workers` are optional. **Absent means "apply
  the first-layout defaults"**: the parent's minimize-workers setting, and the
  orchestrator's auto-lock (today's `from_app = false` path). So `bgr spawn
  --at` keeps them.
- `placed`: see [Moving a node](#moving-a-node-between-regions). `0` marks an
  automatic entry.
- `meta`: free string-to-string metadata for `bgr region set k=v`.
- `created.by`: the creating terminal's address on the home core (absent for
  the user, and dropped by a share). `created.op`: the creating operation's
  token (`import-…` for the importer), so a retried create can tell its own
  document from a taken id.
- `moving`: present only while a share is under way
  ([Share](#share-to-a-host)).
- `home` has the same shape, with `rect` fixed at `(0, 0)`: its entries'
  `x`, `y` are absolute, and absent ones mean the unplaced layout. It has no
  frame or name, is never a drop target, and can't be renamed, moved or
  deleted. The first writer creates it at version 0.

| Node key | Node |
|---|---|
| `t/<core>/<addr>` | a terminal (browser nodes are terminals with tag `browser`) |
| `c/<core>/<n>` | a free card (pinned cards follow their terminal and aren't listed) |
| anything else | a kind this client doesn't know: kept, drawn as a placeholder at `x`, `y` (or the corner) |

### `bg-cards`

```json
{ "bg": "cards", "v": 1, "next": 4,
  "cards": { "3": {
    "text": "[ ] wire the index\n[x] name rules", "color": "blue",
    "author": "t9", "w": 260, "h": 160, "min": false, "archived": false,
    "pin": { "t": "t7", "dx": 420, "dy": -172 },
    "op": "q8m2kd0x", "ms": 1766491300000, "ops": { "h2k9x0qa": 1766491310000 } } } }
```

- Ids are small numbers per core (`bgr card rm 3`), taken from `next` in the
  same write that adds the card.
- `pin` names a terminal **on the same core**, with the offset. A card pinned
  to `box/t7` lives in `box`'s `bg-cards`, so agents there see it. A free card
  has no `pin`; its position is a node in a region, else it is unplaced in its
  core's `home`.
- `op` is the add's token; `ops` the last 16 `add_item` tokens.
- **One document**: cards change at human speed and 1 MiB holds thousands.
  Archived cards past the newest 500 are dropped when a write would cross
  768 KiB.

### `bg-mail-<addr>`: one mailbox

```json
{ "bg": "mail", "v": 1, "next": 13,
  "mail": { "12": { "id": "x7d2m9pq", "from": "t3", "from_name": "orch", "address": "role:worker",
    "body": "rebase on state-layer", "sent_ms": 1766491400000, "delivery": "auto", "read": false } } }
```

- **Why per recipient** (OQ3): in one `bg-mail`, every send and read on a
  core race, and a burst to one stuck worker can fill 1 MiB and stop **all**
  mail there. A send to ten workers is ten writes; one that fails partway
  reports who got it.
- A body is at most 64 KiB. Read mail beyond the newest 50 is pruned on every
  write; a send that would take a mailbox past 768 KiB fails, `mailbox full`.
- The key is the number `bgr mail read` shows; `id` is the send's token.
  When its terminal is removed, the mailbox is set to `null`.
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

`bg-restore`: see [Resume fallback](#resume-fallback). `bg-view` holds
`canvas.json`'s two preferences plus the camera (not saved today), written at
most once a second and on quit; F1–F4 slots stay in memory.

### Labels on terminals

Written with `terminal.label` on the terminal's own core. hc merges labels
per key, last writer wins, with no compare-and-swap. `key=` removes a key, and
an empty value can't be stored.

| Label | Value | Written by |
|---|---|---|
| `bg` | `1`: Battleground made it (the app lists and cleans up only these) | creator |
| `bg.name`, `bg.role`, `bg.tags` | as today (`tags` comma-separated) | creator, `bgr set` |
| `bg.hook` | `{"v":1,"state":"blocked","kind":"permission","msg":"Bash curl","ms":1766…,"pid":48213}` | `bgr hook`, `bgr status` |
| `bg.seen` | the `since_ms` of the `done` the user saw | the app, `bgr seen` |
| `bg.restore` | `{"v":1,"argv":["claude","--resume","…"],"cwd":"/src/x","pid":48213}` | `bgr hook` (fallback only), `bgr on-restart` |

- `bg.hook.ms` is **when (state, kind, msg) last changed**, the same meaning
  as hc's `status_ms`. `report_hook` reads the terminal (one local
  `terminal.get`) and writes nothing when that triple and the pid are
  unchanged. Otherwise every tool call of every agent would send the whole
  label set to every subscriber twice, and `since` would reset each time.
- `bg.hook.pid` is `Terminal.pid` of `$HC_TERMINAL_ID`, read from hc, never
  `getppid()`, which may be a shell between Claude and the hook.
- Replaced translator labels: `bg.meta`, `bg.size`, `bg.state`/`kind`/`msg`/
  `since`/`pid`, `bg.restore_cwd`/`_pid`/`bg.restored`.

## Versions and content a client doesn't understand

- **`v` goes up only when an existing field changes meaning**; new fields,
  node kinds and `meta` keys don't bump it. A client that finds a higher `v`
  reads what it can and writes nothing to that document, cleanup included
  (`made by a newer Battleground; update`). Bumps should be rare.
- **An operation checks every document it would write before its first
  write**: on a `Connected` machine, not read-only, not unreadable
  (`Error::DidNotHappen`, `ReadOnly`, `Unreadable`). So a move out of a newer
  region, into one, or a delete or share whose targets can't all be written,
  does nothing at all.
- **A lower `v`** is upgraded in memory, and written as the new `v` only when
  the client writes anyway.
- **Unknown fields survive.** Typed structs carry `#[serde(flatten)] extra`
  at every level, and an operation changes only the fields it owns. **A move
  copies the source entry whole** and changes only `x`, `y` and `placed`. A
  delete or share moves unknown-kind entries, whole, into the **same core's**
  `home`. Tests: unknown fields at every level, through every operation.
- **Entries are parsed one by one.** An entry that fails to parse (a known
  field of the wrong type, a non-finite number) is kept verbatim and is not
  [usable](#usable-entries). Only a document-level mismatch makes the document
  unreadable: `bg` is not the expected kind, `v` is not a number, or the
  value is not an object. An unreadable document is shown, never written or
  "repaired". So one bad card can't brick a core's `bg-cards`.
- **Limits on use** ([Exposure](#exposure)): at most 1 000 regions per
  index, 5 000 nodes per region, 10 000 cards, 1 000 messages per mailbox. The
  rest is ignored, kept, and logged. Numbers are clamped when used, not when
  stored: `cols` 2–1000, `rows` 2–500, positions and `rect` corners within
  ±10⁷, `rect` sizes 1–10⁶, card `w`/`h` 40–4 000.

### Usable entries

A node entry in region document D, on core C, is **usable** when all hold:
- it parsed, and its key is a kind this client knows (`t/…`, `c/…`);
- rule 3 allows it: D is on the local core, or the node is C's own;
- `placed` is an integer in [0, 2⁵³]; stamps saturate there. (A bound
  relative to now would make entries turn usable as time passes.)

**Only usable entries are drawn as members, take part in
[newest-wins](#moving-a-node-between-regions), and are ever removed by
repair or cleanup.** An unusable entry of a known kind is never drawn: its
node shows where its usable entries say, else unplaced, so nothing is drawn
twice. An unknown kind is drawn as a placeholder. Both are kept until their
region is deleted (unknown kinds then go to `home`, above).

## Racing writers

Every change is one [operation](#operations), a pure function from a fresh
copy of a document to a new one. A write goes like this:

1. **Gate.** Unless the machine's `Link` (`client.machine(name)`) is
   `Connected`, refuse at once: `Error::DidNotHappen`, "not answering" for
   `Silent`, else "unreachable". (hcclient gates only input on `Silent`; a
   document call to a silent line would hang.)
2. Read the document (from the cache, if its version is current).
3. Apply the operation. If the result equals what was read, stop.
4. `doc_set` at the version read, **inside a timeout** (10 s, a setting).
   - `Ok(v)`: the cache takes the result at `v`, and the event hc sends for
     our own write is recognised by its version and skipped.
   - `Conflict`: read again, apply again. Back off exponentially with jitter
     from the first conflict (5 ms doubling, capped at 200 ms), within a 5 s
     budget, then `Error::Busy`. A budget measured in time, not attempts,
     covers 30–50 workers mailing one orchestrator at once.
   - **May have happened** (`ConnectionLost`, `LineLost`, or the timeout;
     the call may still happen): keep the operation pending. When the line is
     back (`Event::Machine` connected, or `Resync`), read and apply again;
     after a timeout with `Link` still `Connected`, at once. One that already
     went in changes nothing in step 3. After 30 s it expires into
     `Change::WriteFailed` ("may not have been saved").
   - `MachineUnreachable`, `NotConnected`, `MachineTooOld`: it did not
     happen. Return the error. The app undoes the change on screen.

**What merges:** changes to different nodes, cards, messages, or fields of a
region. **What the user can lose:** when two writers change the same field
of the same entry (two laptops drag the same node; two edits of one card's
text), the later write wins, and the earlier one is gone on both screens.

**Drag traffic:** nothing is written while dragging; on drop, one operation
per moved node, batched into one write per document. At most one write is in
flight per document; operations arriving meanwhile go in the next round.
Nudges and resizes are debounced (300 ms). An `Event::Doc` at or below the
cached version causes no read, and several queued ones cause one.

**`bgr`** awaits every operation before exit. A "may have happened" waits up
to 10 s for the line, then re-reads and applies once more; still unknown, it
fails with `may not have been saved: …`, exit code 75.

**One rare double:** a send whose first attempt went in, was read, and was
pruned (beyond the newest 50 read) before the retry is delivered twice.

## Operations

Every write is one of these. "Refused" means did-not-happen, read-only or
unreadable; "unknown", that the outcome stayed unknown after retries.

| Operation | Changes | Re-applying is safe because | Refused / unknown |
|---|---|---|---|
| `region.create(id, props, op)` | writes `bg-r-<id>` at version 0 | at 0 it can't overwrite, `null` included. On a conflict, a live region with our `created.op` is ours: go on; `null` or another `op`: id taken, and `create_region` tries a fresh id | refused: nothing made. Unknown: `MayNotHaveBeenSaved`; a stray unlisted document is harmless |
| `index.add(id, ms)` / `index.remove(id)` | one key of `bg-regions` | keyed set or removal | the region stays unlisted, or listed and `null` (readers skip it, and the next index write drops it) |
| `region.set(field)`: name, color, rect, one `meta` key | that field | it sets a value; no deltas | `null` found: `RegionDeleted`. The app reverts. Name and rect of `home`, or R with `moving`: refused |
| `region.start_move(R, to)` | sets `moving = {core, id, op}`, fresh id and token, **unless R has `moving`** | an existing `moving` is kept and used | refused: no share |
| `region.end_move(R, m)` | removes `moving` if it equals `m` | conditional | a later share finds it and stops on the target |
| `node.put(N, T, entry, stamp)` (move, step 2) | adds N to T: S's entry, whole, with new `x`, `y`, `placed = stamp` | the stamp is fixed when the move is made. If T has a usable entry for N with `placed ≥ stamp`, stop | refused (also when T has `moving`): no move, S untouched, the app moves the node back. Unknown: step 3 isn't run |
| `node.drop(N, S, s)` (move, step 3; repair) | removes N from S **if** its `placed == s` | conditional on the stamp | stays pending; T's newer entry already wins |
| `node.layout(N, R, fields)` | `x`, `y`, `cols`, `rows`, flags of N's entry in R | sets values. **N absent from R: no-op** (never re-adds it) | the app reverts it, or the next read shows the truth |
| `node.put_if_absent(N, R, entry)` | adds N with `placed: 0` if R has no entry for N | absent check | unplaced node keeps automatic layout |
| `node.remove(N, R)` (cleanup) | removes N's entry | absent is done | retried on the next look |
| `region.delete(R)` | puts R's nodes into `home`, writes `null` at the version read, removes from index | each step is a keyed set; a conflict on `null` goes back to the nodes found | stops at the failing step; see [Regions](#regions-create-delete-names). `home`: refused |
| `card.add(token, fields)` | adds card `next`, bumps `next` | the token is found: no second card; returns the id found | refused: none. Unknown: exit 75. A free card into a region: then `node.put`; a crash between leaves it unplaced |
| `card.set(id, field)`: text, color, `w`/`h`, `min`, `archived`, `pin.dx/dy` | that field | sets a value | gone: `NotFound` |
| `card.tick(id, text, k, done)` | sets the box of the k-th line with that text to `done` | a set, never a toggle | no such line: `ItemGone` |
| `card.add_item(id, text, token)` | appends `[ ] text`; records the token in `ops` | token found: nothing | as `card.set` |
| `card.remove(id)` | removes the card | absent is done | — (its node entry goes by cleanup) |
| `mail.add(token, msg)` per mailbox | message `next`, prunes read past 50; an absent mailbox is created | `id` found: nothing | `null` mailbox: `NotFound`. `MailboxFull`; unknown: reported per recipient |
| `mail.mark_read(ns)` | `read: true` on exactly those keys | a set | the messages stay unread; shown again next time |
| `mailbox.clear` | `null` (terminal removed) | addresses are never reused | retried on the next look |
| `restore.claim(addr, pid, token)` | sets `claims[addr] = {pid, by: token}` unless it already names this pid | our token found: we won; another token: we lost | unknown: don't type (at most once beats twice) |
| `restore.unclaim(addr)` | removes the claim (terminal gone) | absent is done | retried on the next look |
| `view.set(field)` / `view.init(fields)` | a field of `bg-view` / the whole document if absent | a set / absent check | dropped; written again next second / skipped |
| `import.record(fields)` | the whole `bg-import` | sets a value | the next start imports again, skipping what exists |

Labels (`report_hook`, `mark_seen`, `set_restore`) are plain per-key sets,
safe to repeat.

Two cases that change today's behaviour:
- **Tick by text and occurrence**, not by index (`bgr card check ID N` and
  the app tick by index today). The caller turns "item 3" into (text, k) from
  the copy it shows: `text` without the `[ ]`/`[x]` marker, and `k` counts
  lines with that text whatever their box, so a re-apply after the tick went
  in finds the same line. A tick survives someone else adding an item. If the
  line is gone or edited, the tick fails visibly instead of hitting another
  line.
- **Mark read marks exactly the messages returned.** `read_mail(mark_read)`
  is a read, then `mark_read` of the keys it returned, and the result is the
  first read's messages, **also when `mark_read` fails or is unknown** (they
  show again next time: at least once). `bgr mail read` prints them, then
  exits 75; the hook still hands them over. So the hook never swallows mail.

## Moving a node between regions

hc has no write across two documents. A move of node N from region S to T,
on the same core or two:

1. Read S. N's entry has `placed = s`. **Fix the stamp now:** `stamp =
   max(now_ms, s + 1)`, kept for every retry. A move held through an outage
   can't then beat a later move by someone else.
2. `node.put(N, T, entry, stamp)`.
3. `node.drop(N, S, s)`.

Before step 2, both documents pass the [check](#versions-and-content-a-client-doesnt-understand),
or nothing is done. An unplaced node has no S: `s = 0`, and no step 3.

**Readers show each node once:** among every region document they have read,
the [usable](#usable-entries) entry with the highest `placed` wins. A tie
goes to a region other than `home`, then to the lower (core id, document
name). Every client orders the same way. The other entries are hidden.

- A crash after step 1 changes nothing. After step 2, both list N, T's entry
  is newer, so it shows in T only.
- **Repair:** a `watch` client that sees a hidden usable entry in a document
  it can write removes it with `node.drop` and that entry's stamp. Nothing
  else causes a repair. Racing or repeated repairs are safe.
- `s + 1` makes a move win even when the mover's clock is behind. Two people
  moving one node at the same moment end with the higher stamp's choice.
- If S is unreachable, step 3 stays pending; N already shows in T.
- A move "out of a region" is a move into its machine's `home`.

**Unplaced nodes.** A terminal in no region (just created, or made outside
Battleground with label `bg`) is unplaced: drawn outside every region with
automatic layout (a child near its parent). Nothing is written until
something must be kept. Then it gets an **automatic entry**
(`node.put_if_absent`, `placed: 0`), which any real move beats:
- the app places a child whose `Created` event it receives in its parent's
  region if that may hold it (rule 3), else in its own `home`; a second
  laptop finds the entry, or the tie order decides. A child found later
  (spawned while no app watched) stays unplaced, drawn near its parent:
  placing on sight would fight a laptop whose private placement others can't
  see;
- a nudge or resize of an unplaced node writes its entry in `home`.

`bgr spawn --region R [--at X,Y]` writes a real entry (no `x`, `y` without
`--at`, which stays absolute); without `--region`, into the machine's `home`.

**Where a drop lands.** Regions are drawn in index `ms` order, oldest at the
bottom, across all cores. A node dropped on several regions goes into the
topmost one that may hold it (rule 3), else its machine's `home`.

### Regions: create, delete, names

- **Create:** `region.create` with a fresh random id and op token, then
  `index.add`. A crash in between leaves an unlisted document, which is
  harmless; `bgr` retries with the same id and token, so it finishes.
- **Delete** R (never `home`): first check R and **R's own core's `home`**.
  Every node R shows goes there, whatever machine it is on: a local `home`
  holds anything, and a host's region holds only that host's nodes. So a
  delete needs no other machine, and a `machine not added` placeholder moves
  like any node.
  1. One write to `home`: `node.put` of each node R shows, at its absolute
     position (absent `x`, `y` stay absent), and each unknown kind, whole.
  2. `null` at the version of R read in step 1. On a conflict, go back to
     step 1 for the nodes now found. Already `null`: done.
  3. `index.remove`.

  A crash after step 1 leaves R listed and empty (`home`'s entries are
  newer); deleting again finishes. Hidden entries and unusable known kinds
  go with the `null`: their nodes show where their winning entries say. A
  writer with an old copy gets a conflict, reads `null`, and fails with
  `RegionDeleted`; the app moves its node home. Two clients deleting at once
  write the same positions, and the second finds `null`.
- **Names** are unique per core for `bgr region` addressing: a create with a
  taken name is refused. Two racing creates can both win, and `bgr` then
  lists both ids (`Error::Ambiguous`).

### Share to a host

`move_region(R, to: M)` shares a private region R to host M. Only that
direction exists: a move out of a host's document would let the host steer
this laptop's writes through `moving`, and two laptops could each take the
region. So there is no "make private" (OQ1).

1. Check M (`Connected`, its `bg-regions` writable), R and the local `home`.
   The app names the nodes M can't hold first: "2 terminals stay on your
   canvas, outside the region: they aren't on `box`".
2. `region.start_move(R, M)`. From here on R's `moving` (core, id, op) *is*
   the share, whichever process runs it.
3. `region.create` on M with `moving.id` and `moving.op`, R's properties
   (unknown fields too; `created.by` and `moving` left out), then
   `index.add` on M with R's index `ms`, so the drawing order stays.
4. One write to the new region: every node R shows that M can hold (rule 3),
   same relative position, each with a fresh stamp. One write to the local
   `home`: the others, at their absolute position.
5. Delete R (above): only unknown kinds are left to move.

A new id, because a create never overwrites `null` (that would revive a
region stale writers still hold), and two laptops importing one `canvas.json`
derive the same ids. **Interrupted:** both regions show, each node in one
of them. A `watch` client finishes the shares it finds in local regions, on
start and on M's `Resync`; step 3's conflict finds our `op` and goes on. If the target is `null`, has another `op`, or is newer or
unreadable, the share stops with `region.end_move`: what moved stays moved,
and a new share picks a fresh id. Two clients at once get the same `moving`
from step 2; the rest are keyed sets.

## Status and attention

| Comes from | What | Where it's kept |
|---|---|---|
| hc, OSC 7501 | `Terminal.status` (`state`, `kind`, `msg`, `title`), `status_ms` | hc's terminal record |
| hooks (`bgr hook claude`, `bgr status`) | `on_hook().status` from `crates/harness` | label `bg.hook` |
| the user looking | the `since` that was seen | label `bg.seen` |

Attention is a pure function of the terminal record (`bgr list` and the app agree):

1. Terminal not live: `unknown`.
2. The hook report counts only while `bg.hook.pid` equals the terminal's
   current `pid`. A shell hc started in its place has said nothing (a kept
   terminal recovered after a restart has a new pid).
3. `harness::pick(hook, program)`: the newer report wins; a tie goes to the
   hook. Both times are the host's, because the hook writes to its own core
   (`bgr status --on box/t7` stamps the caller's clock, for this order only).
4. `done` with `bg.seen >= since` becomes `idle`; both are host times. **Only
   an explicit `done` counts** (OQ6).
5. Result: `Attention { state, kind, message, source, since_ms }`. `source`
   (hook or program) is what the nudge rule needs.

`mark_seen(t)` writes `bg.seen = since_ms` when t's attention is `done`, and
does nothing otherwise (today's `MarkSeen`). The app calls it when the user
focuses a node. Being a label, looking on one laptop clears ⌘J on the other
(later, per user: `bg.seen.<user>`). Unread counts come from the mailboxes.

## Resume fallback

For when OSC 7577 can't be sent (harness.md OQ2: no `/dev/tty`, `encode`
fails, or no `OSC7577_TOKEN`).

- **The hook** (`bgr hook`, T5) gets `Resume::Set { argv, cwd }` from the
  harness. If `osc7577::send` succeeds, it **removes** `bg.restore`. If it
  fails, it also tries a 7577 `Clear` (a small frame that always encodes),
  so an older registration doesn't recover the terminal as well, then writes
  `bg.restore` with `pid = Terminal.pid`. `Resume::Clear` (a deliberate quit)
  removes it. `bgr on-restart` writes it directly.
- **Offered** when a live terminal's `bg.restore.pid` differs from its
  current `pid`, no claim in `bg-restore` names that pid, and its foreground
  is a **bare shell**, which means all three of:
  - `foreground.pid == pid` (it is the root process);
  - `foreground.argv` equals the terminal's own `argv`. hc's OSC 7577
    launcher is also a zsh at the root with the same pid, until it `exec`s
    the resumed program; only its arguments (`-lic … __resume …`) differ;
  - `foreground.name` is a shell (`sh`, `bash`, `zsh`, `fish`, `dash`, `ksh`,
    `csh`, `tcsh`, after a leading `-`).

  Anything else in the foreground (a program someone started since, or the
  old command hc ran from an earlier OSC 7577) means nothing is offered: the
  text would land in that program.
- **When it types.** A `watch` client that receives `Restarted` for the
  terminal types by itself if it becomes offered within 60 s (a setting) of
  that event. Found on start, on `Resync`, or later, it is only offered:
  `Change::ResumeOffered`, a button on the node, and `resume(t, go)` types
  on a click or dismisses (claims and types nothing). **It needs a running
  app:** a host restarted while no app watches gives a shell in the last
  folder, and the app offers the resume when it connects. `once` clients
  (`bgr`) never claim.
- **Exactly once:** labels have no compare-and-swap (same-key races are
  last-writer-wins), so the client first runs `restore.claim(addr, pid,
  token)` on `bg-restore` on the terminal's core, version-checked: one client
  wins, and re-applying with our own token tells us we won. The token is
  fresh for each app run.
- **The winner** waits for output to settle (`terminal.wait`, 5 s), reads the
  terminal again, and only if it is still the same bare shell (same pid, and
  all three tests above) types `cd
  <cwd> && <argv, shell-quoted>` with `terminal.send` and `force`, as the
  translator does. Then it emits `Change::Restored { terminal, result }`.
- **Lost** when the winner dies or loses the line after the claim, or the
  second check fails: a shell in the last folder, as with no fallback. An
  unknown claim outcome types nothing. Claims of removed terminals go with
  their mailbox (`restore.unclaim`).

## Node references

- **Terminal:** `t/<core id>/<addr>`, with `<addr>` on its own core (`t7`).
  The core id maps to an hcclient `Addr` through `machine.list` (each
  machine's `id`) and the local `hello` (`core.id`). hc never reuses an
  address on a core, so a reference never points at the wrong terminal.
- **A kept terminal hc recreates** keeps its address and node; the app
  reattaches on `Restarted`. **A finished one** stays a node marked `exited`
  while hc lists it.
- **A terminal that is gone** (`Removed`, or missing from a full `list_all` of
  its connected, compatible machine): a `watch` client removes its usable
  node entries, clears its mailbox and claim, and removes the cards pinned to
  it; a gone free card loses its node entries the same way. `once` clients
  never clean up. **Nothing is removed** because a machine is unreachable,
  not added or too old: those show a placeholder, kept.
- **Browser nodes** are terminals on the local core (tag `browser`), whose
  traffic may go through a host (`--ssh box`). Rule 3 treats them as local.
- **Cards:** `c/<core id>/<n>` for free cards; a pinned card is found from
  its `pin`. The app's hard-coded "Todo" and "Sticky" demo cards
  (`canvas.rs:261-278`, never saved) are dropped.

## `crates/state` API (outline)

`State` wraps an `Arc<hcclient::Client>`, async with no runtime of its own
(gpui's executor, or `block_on`). Every command and app action maps to a call.

```rust
pub struct Options { call_timeout: Duration /*10 s*/, conflict_budget: Duration /*5 s*/, pending_expiry: Duration /*30 s*/ }

impl State {
    /// The app: reads everything on every usable machine, follows events; cleanup, repair, resume.
    pub async fn watch(client: Arc<Client>, o: Options) -> Result<(State, Events), Error>;
    /// `bgr`: no subscription, reads on demand, never cleans up.
    pub async fn once(client: Arc<Client>, o: Options) -> Result<State, Error>;
    pub fn canvas(&self) -> Canvas;                                    // merged, deduplicated (app)

    // regions
    pub async fn regions(&self, on: &Machine) -> Result<Vec<Region>, Error>;
    pub async fn find_region(&self, on: &Machine, name_or_id: &str) -> Result<RegionKey, Error>;
    pub async fn create_region(&self, on: &Machine, new: NewRegion) -> Result<RegionKey, Error>;
    pub async fn update_region(&self, r: &RegionKey, c: RegionChange) -> Result<(), Error>; // Name, Color, Rect, Meta(k, Option<v>)
    pub async fn delete_region(&self, r: &RegionKey) -> Result<(), Error>;
    pub async fn move_region(&self, r: &RegionKey, to: &Machine) -> Result<LeftOut, Error>; // share, local to host
    pub async fn place(&self, n: &NodeRef, into: &RegionKey, at: Option<Point>) -> Result<(), Error>; // absolute; None: automatic

    // layout: queued and coalesced
    pub fn set_layout(&self, n: &NodeRef, c: LayoutChange);           // Pos, Size{cols,rows}, Min, MinWorkers, LockWorkers
    pub async fn flush(&self) -> Result<(), Error>;                   // `bgr` before exit; the app on quit

    // cards
    pub async fn cards(&self, on: &Machine, archived: bool) -> Result<Vec<Card>, Error>;
    pub async fn add_card(&self, on: &Machine, new: NewCard) -> Result<CardRef, Error>; // pinned, or into a region
    pub async fn update_card(&self, c: &CardRef, ch: CardChange) -> Result<(), Error>;
    // CardChange: Text, Color, Size{w,h}, Min(bool), Archived(bool) (archive/restore),
    //             PinOffset{dx,dy}, Tick{text, k, done}, AddItem(text)
    pub async fn remove_card(&self, c: &CardRef) -> Result<(), Error>;

    // mail
    pub async fn send_mail(&self, on: &Machine, from: Option<&Addr>, to: &Address, body: &str, d: Delivery) -> Result<Vec<Sent>, Error>;
    pub async fn read_mail(&self, me: &Addr, all: bool, mark_read: bool) -> Result<Vec<Mail>, Error>;
    pub fn unread(&self, t: &Addr) -> u32;

    // status
    pub fn attention(&self, t: &TerminalInfo) -> Attention;          // pure
    pub async fn report_hook(&self, t: &Addr, s: Option<harness::Status>) -> Result<(), Error>;
    pub async fn mark_seen(&self, t: &Addr) -> Result<(), Error>;
    pub async fn set_restore(&self, t: &Addr, r: Option<Restore>) -> Result<(), Error>;
    pub async fn resume(&self, t: &Addr, go: bool) -> Result<(), Error>; // a click: type, or dismiss
    /// `bgr wait`: subscribes to that terminal only (`Filter { terminal }`), not to `bg-*`.
    pub async fn wait(&self, t: &Addr, until: &[AgentState], timeout: Duration) -> Result<Attention, Error>;

    pub async fn import(&self, sources: ImportSources) -> Result<ImportReport, Error>;
}

pub struct Canvas { regions: Vec<RegionView> /* draw order */, unplaced: Vec<NodeView>, pinned: Vec<CardView> }
pub struct RegionView { key: RegionKey, home: bool, name, color, rect, meta, access: Access, nodes: Vec<NodeView> }
pub enum Access { Write, Dimmed(Why), ReadOnly(Why) }
pub struct NodeView { r: NodeRef, rect: Rect /* absolute */, layout: NodeLayout, what: NodeWhat }
pub enum NodeWhat { Terminal(TerminalInfo), Card(Card), Placeholder(Why) }
pub enum Why { Unreachable { silent: bool }, MachineNotAdded, Newer, Unreadable, UnknownKind, NotOnThisMachine /* rule 3 */ }

pub enum Change {
    Regions { machine: Machine },                      // an index changed
    Region { key: RegionKey },                         // properties or nodes (after dedup)
    Cards { machine: Machine },
    Mail { to: Addr, from: Option<Addr>, n: u64 },     // a new message (the app's envelope); not on start or resync
    Mailbox { terminal: Addr, unread: u32 },
    Attention { terminal: Addr, attention: Attention },// only when the computed value changes
    ResumeOffered { terminal: Addr },                  // show a button; see Resume fallback
    Restored { terminal: Addr, result: Result<(), Error> },
    Terminal { addr: Addr, change: hcclient::Change }, // passed through
    Machine { name: String, link: Option<Link> },      // None: removed
    WriteFailed { what: String, error: Error },        // a queued write refused, out of budget, or expired
    Resynced,                                          // everything read again; redraw
}

pub enum Error {
    DidNotHappen { machine: String, silent: bool },    // refused before sending
    MayNotHaveBeenSaved { what: String },              // `bgr`: exit 75
    RegionDeleted, ReadOnly { doc: String, v: u64 }, Unreadable { doc: String },
    NotFound { what: String }, NameTaken, Ambiguous { ids: Vec<String> }, ItemGone,
    MailboxFull { to: Addr }, NotOnThisMachine /* rule 3 */, Busy /* conflict budget spent */,
    Client(hcclient::Error),
}
```

`send_mail` writes the mailboxes, then does the delivery `harness::MailPolicy`
and `attention().source` ask for (a nudge or an injection). Reading never types.

| Today | Call |
|---|---|
| `bgr region create\|list\|set\|move NAME` | `create_region`, `regions`, `find_region` + `update_region`, `find_region` + `place(…, None)` |
| `bgr spawn --region R [--at X,Y]` | hcclient run, then `place(…, None \| Some(p))` |
| `bgr card add\|list\|check\|add-item\|archive\|restore\|rm` | `add_card`, `cards`, `update_card` (`Tick`, `AddItem`, `Archived`), `remove_card` |
| `bgr mail send\|read`, hook mail hand-over | `send_mail`, `read_mail` |
| `bgr status`, `bgr hook`, `bgr seen`, `bgr on-restart`, `bgr wait`, `bgr list` | `report_hook`, `mark_seen`, `set_restore`, `wait`, `attention` |
| app: drag, resize, minimize, lock, card resize/minimize/pin drag, share, resume click | `place`, `set_layout`, `update_card`, `move_region`, `resume` |

## Import

`State::import`, run by the app on first start, and by `bgr state import`
(T5) on any machine for its own core. It **never** writes, renames or
deletes `canvas.json` or `daemon.db`.

- **`canvas.json`** (`$BG_CANVAS_FILE`, else the default path): each
  workspace becomes a private region with its label, rect and color. Its id is
  derived: the first 8 characters of lowercase unpadded base32 (`a-z2-7`) of
  `sha256` of `serde_json::to_string` of `[i,label,x,y,w,h,color]`, where
  `i` is the workspace's index in the file, `x..h` are integers from
  `f32::round` (half away from zero), and `color` is the `u32`. Its
  `created.op` is `import-<id>`. On a conflict at version 0, a live region
  with that `op` is ours from an earlier run: make sure it is in the index,
  then skip. `null` means the user deleted or shared it: skip. So a crash
  between the document and the index is completed by the next run.
  `minimap` and `sidebar` go into `bg-view` if it doesn't exist yet
  (`view.init`).
- **Daemon SQLite** (`daemon.db` beside the daemon's socket), opened
  read-only (`mode=ro`): cards are copied into the local `bg-cards` with
  token `import-<daemon id>`, unplaced in the local `home`, archived ones
  still archived. Pins and saved positions are dropped, because daemon
  sessions don't exist on hc. Sessions and mail are not imported; the report
  counts the unread messages left behind (OQ4).
- `bg-import` is written last (`import.record`). With it present and the
  same `sha256`, a later start does nothing. If the hash differs, the app
  offers to import the changed file. Every step skips what exists, so a crash
  halfway is finished by the next run.
- A remote host's `daemon.db` is imported by running `bgr state import`
  there. Old translator labels (`bg.meta`) are not imported: the translator
  was a spike (§18).

## Exposure

hc has no per-client permissions (Decisions, 2026-12-22: capability tokens are
advisory). So:

- **Anything that can reach a core's socket can write any document and label
  on it**: every program in every terminal there, and every process of the
  user. Through the local core (`on`) that covers every added machine.
- **A remote host, or a program in one of its terminals, can write only that
  host's core** (hc refused every call from a hostile core toward the local
  one, `transport.md`). What it can do to this laptop's view:
  - forge, move or delete its own regions, cards, mailboxes and claims (or
    keep its regions from being deleted, with a newer `home`), and
    its terminals' labels, including `bg.hook` (look blocked), `bg.seen` and
    `bg.restore` (which is typed only into that same terminal, which the host
    controls anyway);
  - **not** pull this laptop's terminals or cards into its regions, or evict
    them from local ones: an entry a host writes for a node that isn't its
    own is [unusable](#usable-entries), so it is never drawn, compared or
    repaired against. It can move its *own* terminals out of this laptop's
    private regions with a newer stamp, as any move does;
  - write mail with any `from` and `from_name`. Mail has no sender
    authentication; harness OQ1's trust line has to live with that;
  - send absurd content (1 MiB documents and labels, a 100 000-region index,
    `cols: 65535`): the [limits and clamps](#versions-and-content-a-client-doesnt-understand)
    cap what is used, and per-entry parsing stops one bad entry bricking a
    document.
- **No client types into a terminal because of a document it read.**
  Delivery happens only inside the sender's `send_mail`. The resume fallback
  types a terminal's own label into that terminal, only while a bare shell
  is its root and foreground; anything able to write the label could already
  do that with `terminal.send`. So a hostile mailbox can't become injection.
- **A host's `moving` steers nothing:** shares go only from local regions,
  which hosts can't write.
- **Strings are untrusted:** `bgr` strips control characters before printing;
  the app draws them as text only. The importer reads only local files.

## Rejected

- **Everything on the local core only:** `bgr region` on a host would be
  blind, and agents and two laptops could never share a layout.
- **Placement as a label per terminal:** no version check, and a second
  mechanism for cards.
- **One placement document per core** (atomic moves): a hot document every
  drag rewrites. It stays the fallback if moves prove racy, same entries.
- **Mirroring remote regions locally** for a host down after a restart: a
  second copy to reconcile. Addable later as `bg-mirror-<core>`.
- **Cards inside region documents:** a card pinned to a host's terminal could
  land in a private region its agents can't see.
- **"Make private"** (a move from a host to the local core): see
  [Share](#share-to-a-host).
- **One `bg-mail` per core**, **arrays**, **a tombstone shape** (`null` does
  it), and **Loro now** (keyed objects map onto a Loro map later).

## Where a choice here could block later goals

Nothing found. Sub-regions are an optional `parent`; unit nodes, question
cards and declared agents are new kinds and fields (older clients show
placeholders). Private regions can't be addressed from hosts until shared
(OQ1). A time machine would need its own history: hc keeps one version.

## Facts checked against hc 0.1.23

On isolated cores (own state, config, session and socket; two joined with
`machine.add --via`), 2026-12-23:

| Fact | Result |
|---|---|
| Document names | 1–32 of `a-z 0-9 - _ .`, starting with a letter or digit, not id-shaped: `t7`, `BG`, `-x`, `a/b` and 33 characters are refused; `bg.regions`, `1abc` and 32 characters are accepted |
| Size | 1 048 576 bytes of serialized JSON accepted; 1 048 586 refused |
| Writing the same value | bumps the version and sends an event |
| `null` | bumps the version (1 → 2) and reads back `null` at it; `doc.set` at 0 or at the old version is a `conflict`; at the current version it writes |
| Events | one `doc` event per write, in order, with `name`, `version`, and `machine` for other machines. Own writes are heard on the same client; nothing is replayed after a line drop |
| Core ids | `hello.core.id` is 32 hex characters, equals `machine.list[].id` on other cores, and survives `server stop`/`start` |
| Addresses | never reused: not after `rm`, `server stop`/`start`, or a failed spawn |
| `Terminal.pid` | a kept terminal recovered after a restart has a new pid; a finished one keeps its old pid |
| Labels | any key; a 1 MiB value and 300 labels in one call accepted; merged per key, `key=` removes one; same-key races: last writer wins; a `labels` event carries the whole set |
| `MachineSilent` | hcclient returns it only for terminal input; a document call to a silent line is sent and waits ("calls have no timeout of their own") |
| Listing documents | no method for it, so the index is needed |
| OSC 7577 recovery | hc first runs its own launcher as the root: `/bin/zsh -lic 'exec "$1" __resume …'`. Until that `exec`s, the foreground is `zsh` with `foreground.pid == pid`; the pid doesn't change across the `exec`. A recovered plain shell shows the terminal's own argv |

## Notes for the builder

- **Timeout and size:** 10 s for a 768 KiB `bg-cards` on a ~100 KB/s line is
  tight; consider scaling the timeout with the payload.
- **Resume typing:** a small window remains between the second read and
  `terminal.send`. T6's test should use a multi-line, control-character
  `--append-system-prompt` (`hc send` pastes). Typing a fixed `bgr resume`
  that reads `bg.restore` and `exec`s it would avoid quoting.
- **Shell names:** login shells show as `-zsh`; Linux cuts `comm` at 15
  characters. Check `foreground.name` on both.
- **Ties at `placed: 0`:** two laptops auto-placing one child can make one
  lose its private entry to the global tie order. Rare; the child moves, it
  isn't lost. A host can also stamp its own nodes at 2⁵³, so moves tie.
- **Unusable known-kind entries** are never cleaned up, only dropped with
  their region; log their count.
- **An interrupted delete** leaves an empty, listed region until deleted
  again. Recording it in R first (like `moving`) would let the app finish it.

### From the last design review

Line numbers refer to this document at 8f9dcef.

- **b1. Share to a host where the name is taken.**
  - If `region.create` on M applies "a create with a taken name is refused" (511-513), step 3 fails for ever. The finisher retries on every start, and R stays frozen: `region.set` is refused while `moving`, so the user can't even rename it to fix the clash.
  - Check the name on M in step 1, and if step 3 is refused with `NameTaken`, `end_move` and tell the user.
- **b2. A share whose host is removed** (`hc machine rm`) leaves R with `moving` for ever: frozen, not renamable, closed to new nodes. Deleting it still works.
  - Run `end_move` when M is removed (or "not added", 134-138), or offer "cancel share".
- **b3. Which stamp delete and share use for `node.put`.** Delete step 1 and share step 4 say "a fresh stamp" or nothing.
  - Use the move rule, `max(now_ms, s + 1)` per node (445-447), fixed for that run.
  - "A crash after step 1 leaves R … empty (`home`'s entries are newer)" depends on it. With a copied `s`, the tie order gives the node to R, not to `home`, and the delete is still finished by running it again.
- **b4. Layout edits during a share are lost.** `node.layout` on R isn't refused while `moving`, but step 4 has already copied the entry.
  - Refuse `node.layout` on R with `moving` too, like `put` and `region.set`, or re-read R after step 4 and copy over the changes.
- **b5. A local `bg-r-home` that is `null`.** A stray `hc doc set bg-r-home null` (or an old tool) makes "the first writer creates it at version 0" conflict for ever. Delete, share and nudging unplaced nodes then stop working on that core.
  - For `home` only, a `null` is written over at its version: there is no stale-revival problem, because stale writers conflict anyway.
- **b6. Core ids must be unique.** Rule 3 ("the node is C's own") and node references assume no added machine reports the local core's id or another machine's id.
  - Nothing in hc or `transport.md` was found to guarantee that.
  - Treat a machine whose `machine.list` id equals the local `core.id` or a second machine's id as unusable: everything on it is `Unreadable`, and a placeholder says why. Otherwise a hostile host could make its entries for this laptop's nodes usable, which is item 3 again.
  - Add a unit test.
- **b7. Host reboots never type by themselves.**
  - A reboot or `hc server restart` drops the line, so `Restarted` isn't heard; it comes back as `Resync`. So the "within 60 s of `Restarted`" auto-type fires only when a terminal is lost while its core stays up (signal, holder gone).
  - Every reboot needs a click per terminal. `created_ms` isn't changed by a restart, so it can't stand in for the restart time.
  - That is safe, but it is a parity change from the translator. Say it in decision 10, so Nick sees it, or decide that a `Resync` within 60 s of the line coming back may type too, behind blocking item 1's guard.
- **b8. `x`/`y` both or neither.** Say that an entry with only one of them is unusable (or automatic), so two builders don't diverge.
  - Also say what `home`'s `rect` `w`/`h` are (the clamp is 1–10⁶, so for example `1`), and that `placed` is required: absent means not an integer, so unusable. Every v1 writer writes it.
- **b9. `move_region` arguments.** Say that `to` = local, or an R that isn't on the local core, is refused (`NotOnThisMachine`, or a new `Error::NotPrivate`).
- **b10. Decision 1 wording.** "`home` region that shows its nodes in no other region": a local `home` now also holds other machines' nodes (from a delete or a share). The text says so at 494-498; decision 1 could add "the local `home` also holds anything a deleted private region held".
- **b11. Repair during share step 4** drops R's hidden entries while the share is still running. That is fine, as walked above. Keep it in the test list: crash after step 4, then the target is nulled by the host, and the nodes are in the host's `home`, not lost.

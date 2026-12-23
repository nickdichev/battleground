# State

Where Battleground keeps regions, layout, cards, mail and session status on
herdr-core, and how racing writers stay correct. Code (later): `crates/state`,
on `crates/hcclient`. Status: T4 design of `plan-state-layer.md`, revised
after review. Written 2026-12-23 and checked against hc 0.1.23 (see
[Facts](#facts-checked-against-hc-0123)).

## Decisions in one screen

1. **Everything lives on a core, never in an app file.** A region is one
   document on one core, its **home**. Each core has an index of its regions,
   and a `home` region per machine holds its unplaced things.
2. **A region's home is fixed when it is made.** A region an agent makes
   (`bgr region create` on `box`) lives on `box`. A region the user makes
   lives on the local core and is private to this computer, like today's
   workspaces, and can hold anything. An explicit **"share to box"** moves it
   to `box`. *Cost:* by default `bgr` on `box`, and other laptops, can't see
   the user's regions. (OQ1.)
3. **A region on another machine holds only that machine's terminals and
   cards** (rule 3). *Cost:* a local terminal dropped on a shared or agent
   region isn't a member. It is drawn over the region, stays behind when the
   region moves, isn't dimmed with it, and other laptops don't see it there.
   *Gain:* no host can pull this computer's terminals into its regions. (OQ2.)
4. **Nodes name terminals by core id, never by alias** (`t/<core id>/t7`).
   The core id is the same on every laptop and survives restarts.
5. **Layout is in region documents, status in labels.** `bg.hook` is the
   hook's report; its `ms` changes only when the reported state does.
   `bg.seen` stores the `since` of the `done` the user saw, so only the
   host's clock is ever compared.
6. **Cards: one document per core. Mail: one mailbox per recipient.** (OQ3.)
7. **Every write is one operation from [a fixed list](#operations), each safe
   to re-apply**, applied to a fresh read. A conflict and a "may have
   happened" are both retried by reading again. A machine that isn't
   `Connected` is refused before anything is sent, and every call has a 10 s
   timeout.
8. **A move between documents writes the target, then removes the source.**
   Entries carry a `placed` stamp, fixed when the move is made. Readers show
   the newest entry. A crash halfway loses nothing and shows nothing twice.
9. **Unknown fields and kinds survive.** Moves copy entries whole, and
   entries are parsed one by one. A document with a newer `"v"` is
   read-only, and an operation that would touch one is refused before its
   first write.
10. **Resume fallback** (harness OQ2, kept): label `bg.restore`, typed once
    per recovery by the client that wins a claim in `bg-restore`.
11. **No client types into a terminal because of a document it read.**
    Typing happens only in the sender's own `send_mail`, and in the resume
    fallback (a terminal's own label, into itself).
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
     where they are drawn, in their own machine's `home`. The share dialog
     names them first ([Share](#share-and-make-private)). Wiping the local
     core loses every private region; today `canvas.json` survives an hc
     reset.
   - (a) On the machine of its terminals, else local. `bgr` and other
     laptops see the user's regions without sharing. *Cost:* rule 3 applies
     to most regions the user makes. A region made from `box` terminals can
     never take a laptop terminal or browser, and the drop-over effects of
     decision 3 hit the main daily action. And because the home is fixed,
     a mixed region whose laptop terminals are later moved out stays local
     and invisible to `box`, although only `box` terminals are left.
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
   into yellow cards? *Recommendation:* drop it with a count. Its recipients
   don't exist on hc.
5. **"Seen" shared across laptops** (per user)? *Recommendation:* yes. Clock
   skew doesn't matter, because `bg.seen` holds a host time (decision 5).
6. **Drop "idle after working means done"?** *Recommendation:* yes, since
   Claude says `done` itself. A harness that reports only `idle` can map it
   without changing this layer.

## Which core holds what

Under option B (`transport.md`) the app talks only to the local core and
reaches every other machine's documents with `on`. So this choice decides
who can see a region and who can change it.

| Thing | Lives on | Seen by |
|---|---|---|
| Region an agent made (`bgr region create` on `box`) | `box` | every computer that added `box`, and agents on `box` |
| Region the user made | the local core | this computer only |
| Region the user shared to `box` | `box` | as an agent's |
| `home` region of a machine (its unplaced things) | that machine | everyone who added it |
| Card pinned to a terminal | the terminal's machine | everyone who added it, and agents there |
| Free card | the core of the region it was made in | as that region |
| Mailbox, restore claims | the terminal's machine | everyone who added it, and agents there |
| Hook status, seen, name, role, tags, restore | labels on the terminal | everyone who can list it |
| Camera, minimap, sidebar | the local core, `bg-view` | this computer |

**Why agent regions live on the host:** an agent's `bgr` talks to its own
core (`transport.md`), so `bgr region create run-42` on `box` can only write
`box`. A machine's things also share its fate: unreachable together, back
together.

**Two laptops on the same hosts:**
- they see the same `box` regions, positions and cards, live. A drag is the
  last writer's, per node;
- each sees only its own private regions. A `box` terminal that laptop A
  put in a private region shows for laptop B where `box`'s documents place
  it, or unplaced in `box`'s `home`. If B **moves it into a region**, that
  is a newer stamp, and it leaves A's private region on A's screen too. If B
  only nudges it where B sees it unplaced, that writes an automatic entry
  (`placed: 0`), which loses to A's placement, and A's repair removes it;
- both share `seen`.

**A host that is unreachable** (hc says down, the probe says silent, or it is
too old):
- the app keeps the last copy it read in this run and draws those regions
  and nodes dimmed, labelled `box · unreachable` (or `not answering` when
  hcclient says `Silent`), with input gated by hcclient;
- edits are refused before anything is sent ([Racing
  writers](#racing-writers)). The app moves the node back and says why.
  Nothing is queued: a drag replayed minutes later would surprise the user
  more than a refused one;
- when its line comes back (`Resync`), everything on it is read again;
- after an app restart while it is down, its regions aren't known at all.
  Nodes in local regions that refer to its terminals are drawn at their saved
  place as `box/t7 · unreachable`.

**A host that is removed** (`hc machine rm`): its regions, cards and mailboxes
disappear from the canvas, but nothing is deleted. Nodes in local regions that
refer to it become placeholders (`machine not added`) and are kept until the
user removes them (the app offers "remove all for this machine"). Adding it
again under any name brings everything back, because references use the core
id. A wiped machine has a new core id, so its old references stay
placeholders.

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
{
  "bg": "region", "v": 1,
  "name": "run 42", "color": "#a6e3a1",
  "rect": { "x": 2600, "y": 40, "w": 1400, "h": 900 },
  "meta": { "project": "battleground", "run": "42" },
  "created": { "ms": 1766491260000, "by": "t3", "op": "q8m2kd0x" },
  "nodes": {
    "t/d5ed6e020b4584cf9a14f0c64bea0665/t7": {
      "x": 40, "y": 60, "cols": 120, "rows": 36, "min_workers": true, "placed": 1766491290000
    },
    "c/d5ed6e020b4584cf9a14f0c64bea0665/3": { "x": 900, "y": 60, "placed": 0 }
  }
}
```

- `rect` is absolute. **Node `x`, `y` are relative to `rect`'s corner**, so
  moving a region is one small write.
- **Membership is explicit:** a node belongs to the region whose document
  lists it, wherever it is drawn.
- `cols`/`rows`: the size the app last gave the terminal, so a node comes
  back at its size (hc runs an unwatched terminal at 200×120). It replaces the
  `bg.size` label.
- `min`, `min_workers`, `lock_workers` are optional. **Absent means "apply
  the first-layout defaults"**: the parent's minimize-workers setting, and the
  orchestrator's auto-lock (today's `from_app = false` path). So `bgr spawn
  --at` keeps them.
- `placed`: see [Moving a node](#moving-a-node-between-regions). `0` marks an
  automatic entry.
- `meta`: free string-to-string metadata for `bgr region set k=v`.
- `created.by`: the creating terminal's address on the home core (absent for
  the user). `created.op`: the creating operation's token (`import-…` for the
  importer), so a retried create can tell its own document from a taken id.
- `home` has the same shape. Its `name` defaults to the machine's own name.
  The first client that writes it creates it at version 0 in free space; a
  conflict means someone else did it first.

| Node key | Node |
|---|---|
| `t/<core>/<addr>` | a terminal (browser nodes are terminals with tag `browser`) |
| `c/<core>/<n>` | a free card (pinned cards follow their terminal and aren't listed) |
| anything else | a kind this client doesn't know: kept, drawn as a placeholder at `x`, `y` |

### `bg-cards`

```json
{
  "bg": "cards", "v": 1, "next": 4,
  "cards": {
    "3": {
      "text": "[ ] wire the index\n[x] name rules", "color": "blue",
      "author": "t9", "w": 260, "h": 160, "min": false, "archived": false,
      "pin": { "t": "t7", "dx": 420, "dy": -172 },
      "op": "q8m2kd0x", "ms": 1766491300000, "ops": { "h2k9x0qa": 1766491310000 }
    }
  }
}
```

- Ids are small numbers per core (`bgr card rm 3`), taken from `next` in the
  same write that adds the card.
- `pin` names a terminal **on the same core**, with the offset. A card pinned
  to `box/t7` lives in `box`'s `bg-cards`, so agents there see it. A free card
  has no `pin`; its position is a node in a region, else it is unplaced in its
  core's `home`.
- `op` is the token of the add. `ops` holds the tokens of the last 16 item
  additions, so a retried `add_item` adds nothing.
- **One document**, because cards change at human speed and 1 MiB holds
  thousands. Archived cards past the newest 500 are dropped when a write
  would cross 768 KiB.

### `bg-mail-<addr>`: one mailbox

```json
{
  "bg": "mail", "v": 1, "next": 13,
  "mail": {
    "12": { "id": "x7d2m9pq", "from": "t3", "from_name": "orch", "address": "role:worker",
            "body": "rebase on state-layer", "sent_ms": 1766491400000, "delivery": "auto", "read": false }
  }
}
```

- **Why per recipient:** in today's single `bg-mail`, every send and read on
  a core race on one document. Unread mail is never pruned, so a burst to one
  stuck worker can fill 1 MiB and stop **all** mail on that core. A send to
  `role:worker` with ten workers is ten small writes, not atomic together. If
  the sender dies halfway, some workers have it and the others don't; a send
  that fails partway reports who got it.
- Limits: a body is at most 64 KiB. Read mail beyond the newest 50 is pruned on
  every write. A send that would take a mailbox past 768 KiB fails with
  `mailbox full` for that recipient.
- The key is the number `bgr mail read` shows; `id` is the send's token.
- When its terminal is removed, the mailbox is set to `null`.
- A recipient is a terminal on the core the mail is written to. An agent on
  `box` can't mail the laptop, because `box` can't reach it. The app can send
  to any machine it reaches.

### `bg-restore`

```json
{ "bg": "restore", "v": 1, "claims": { "t7": { "pid": 48990, "by": "c4n8w2re", "ms": 1766491600000 } } }
```

See [Resume fallback](#resume-fallback).

### `bg-view` and `bg-import`

```json
{ "bg": "view", "v": 1, "minimap": true, "sidebar": true, "camera": { "x": 0, "y": 0, "zoom": 1.0 } }
{ "bg": "import", "v": 1,
  "canvas_json": { "path": "…/canvas.json", "sha256": "…", "ms": 1766491500000, "regions": ["w4k2c8sa"] },
  "daemon_db":   { "path": "…/daemon.db", "ms": 1766491500000, "cards": 7, "mail_left": 3 } }
```

`bg-view` holds `canvas.json`'s two preferences plus the camera (not saved
today), written at most once a second and on quit. F1–F4 camera slots stay
in memory, as today.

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
- Replaced translator labels: `bg.meta` (by region documents), `bg.size` (by
  `cols`/`rows`), `bg.state`/`kind`/`msg`/`since`/`pid` (by one `bg.hook`, read
  whole), `bg.restore_cwd`/`bg.restore_pid`/`bg.restored` (by `bg.restore` and
  the claim).

## Versions and content a client doesn't understand

- **`v` goes up only when an existing field changes meaning**; new fields,
  node kinds and `meta` keys don't bump it. A client that finds a higher `v`
  reads what it can and writes nothing to that document, cleanup included
  (`made by a newer Battleground; update`). So it can't create regions, add
  cards or send mail on a core whose `bg-regions`, `bg-cards` or mailbox is
  newer; acceptable, since bumps should be rare.
- **An operation that would write any read-only or unreadable document is
  refused before its first write** (`Error::ReadOnly`, `Error::Unreadable`).
  A move out of a newer region, into one, or a delete that would move nodes
  into a newer `home`, does nothing at all.
- **A lower `v`** is upgraded in memory, and written as the new `v` only when
  the client writes anyway.
- **Unknown fields survive.** Typed structs carry `#[serde(flatten)] extra`
  at every level. An operation changes only the fields it owns. **A move
  copies the source entry whole** and changes only `x`, `y` and `placed`. A
  delete or share moves unknown-kind entries, whole, into the **same core's**
  `home`. Tests: a document full of unknown fields at every level, through
  every operation, and through a move between two documents.
- **Entries are parsed one by one.** An entry that fails to parse (a known
  field of the wrong type, a non-finite number) is kept verbatim and treated
  like an unknown kind. Only a document-level mismatch makes the document
  unreadable: `bg` is not the expected kind, `v` is not a number, or the
  value is not an object. An unreadable document is shown, never written or
  "repaired". So one bad card can't brick a core's `bg-cards`.
- **Limits on use** ([Exposure](#exposure)): at most 1 000 regions per
  index, 5 000 nodes per region, 10 000 cards, 1 000 messages per mailbox. The
  rest is ignored, kept, and logged. Numbers are clamped when used, not when
  stored: `cols` 2–1000, `rows` 2–500, positions and `rect` corners within
  ±10⁷, `rect` sizes 1–10⁶, card `w`/`h` 40–4 000.

## Racing writers

Every change is one [operation](#operations), a pure function from a fresh
copy of a document to a new one. A write goes like this:

1. **Gate.** Check the machine's `Link` in hcclient (`client.machine(name)`).
   Unless it is `Connected`, refuse at once: `Error::DidNotHappen`, worded
   "not answering" for `Silent` and "unreachable" for hc's own down. (hcclient
   gates only terminal input on `Silent`, and a document call to a silent
   line would hang.)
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
     dropping the call's future is safe, but the call may still happen): keep
     the operation pending. When the line is back (`Event::Machine`
     connected, or `Resync`), read again and apply again. An operation that
     already went in changes nothing in step 3. A pending operation expires
     after 30 s into `Change::WriteFailed` ("may not have been saved"), and
     the canvas shows whatever the next read says.
   - `MachineUnreachable`, `NotConnected`, `MachineTooOld`: it did not
     happen. Return the error. The app undoes the change on screen.

**What merges:** changes to different nodes, cards, messages, or fields of a
region. **What the user can lose:** when two writers change the same field
of the same entry (two laptops drag the same node; two edits of one card's
text), the later write wins, and the earlier one is gone on both screens.

**Drag traffic:**
- nothing is written while dragging. On drop, one operation per moved node,
  batched into one write per affected document. Moving a region is one write;
- at most one write is in flight per document (bounded by the timeout).
  Operations that arrive meanwhile are applied together in the next round;
- keyboard nudges and resizes are debounced (300 ms after the last one);
- reads are coalesced: an `Event::Doc` at or below the cached version causes
  no read, and several queued ones cause one.

**Short-lived processes** (`bgr`): every operation is awaited before exit. A
"may have happened" waits up to 10 s for the line, then re-reads and applies
once more. If the outcome is still unknown, the command fails with `may not
have been saved: …` and exit code 75.

**One rare double:** a send whose first attempt went in, was read, and was
pruned (beyond the newest 50 read) before the retry is delivered twice.

## Operations

Every write is one of these. "Re-apply" is what step 3 does on a retry.
"Refused" means did-not-happen, read-only or unreadable, unless the row says
otherwise. "Unknown" means the outcome stayed unknown after retries or
expiry.

| Operation | Changes | Re-applying is safe because | Refused / unknown |
|---|---|---|---|
| `region.create(id, props, op)` | writes `bg-r-<id>` at version 0 | at 0 it can't overwrite. On a conflict, a live region with our `created.op` is ours: go on; `null` or another `op`: id taken | refused: nothing made. Unknown: `MayNotHaveBeenSaved`; a stray unlisted document is harmless |
| `index.add(id, ms)` / `index.remove(id)` | one key of `bg-regions` | keyed set or removal | the region stays unlisted, or listed and `null` (readers skip it, and the next index write drops it) |
| `region.set(field)`: name, color, rect, one `meta` key | that field | it sets a value; no deltas | `null` found: `RegionDeleted`. The app reverts |
| `node.put(N, T, entry, stamp)` (move, step 2) | adds N to T: S's entry, whole, with new `x`, `y`, `placed = stamp` | the stamp is fixed when the move is made. If T has N with `placed ≥ stamp`, stop | refused: no move, S untouched, the app moves the node back. Unknown: step 3 isn't run |
| `node.drop(N, S, s)` (move, step 3; repair) | removes N from S **if** its `placed == s` | conditional on the stamp | stays pending; T's newer entry already wins |
| `node.layout(N, R, fields)` | `x`, `y`, `cols`, `rows`, flags of N's entry in R | sets values. **N absent from R: no-op** (never re-adds it) | the app reverts it, or the next read shows the truth |
| `node.put_if_absent(N, R, entry)` | adds N with `placed: 0` if R has no entry for N | absent check | unplaced node keeps automatic layout |
| `node.remove(N, R)` (cleanup) | removes N's entry | absent is done | retried on the next look |
| `region.delete(R)` | moves R's nodes (`put` + `drop`), writes `null`, removes from index | each step is one of the above | stops at the failing step; see [Regions](#regions-create-delete-names) |
| `card.add(token, fields)` | adds card `next`, bumps `next` | the token is found: no second card; returns the id found | refused: none. Unknown: exit 75 |
| `card.set(id, field)`: text, color, `w`/`h`, `min`, `archived`, `pin.dx/dy` | that field | sets a value | gone: `NotFound` |
| `card.tick(id, text, k, done)` | sets the box of the k-th line with that text to `done` | a set, never a toggle | no such line: `ItemGone` |
| `card.add_item(id, text, token)` | appends `[ ] text`; records the token in `ops` | token found: nothing | as `card.set` |
| `card.remove(id)` | removes the card | absent is done | — |
| `mail.add(token, msg)` per mailbox | message `next`, prunes read past 50 | `id` found: nothing | `MailboxFull`; unknown: reported per recipient |
| `mail.mark_read(ns)` | `read: true` on exactly those keys | a set | the messages stay unread; shown again next time |
| `mailbox.clear` | `null` (terminal removed) | addresses are never reused | retried on the next look |
| `restore.claim(addr, pid, token)` | sets `claims[addr] = {pid, by: token}` unless it already names this pid | our token found: we won; another token: we lost | unknown: don't type (at most once beats twice) |
| `view.set(field)` | that field of `bg-view` | sets a value | dropped; written again next second |

Labels (`report_hook`, `mark_seen`, `set_restore`) are plain per-key sets,
safe to repeat.

Two cases that change today's behaviour:
- **Tick by text and occurrence**, not by index (`bgr card check ID N` and
  the app tick by index today). The caller turns "item 3" into (text, k) from
  the copy it shows, so a tick survives someone else adding an item. If the
  line is gone or edited, the tick fails visibly instead of hitting another
  line.
- **Mark read marks exactly the messages returned.** `read_mail(mark_read)`
  is a read, then `mark_read` of the keys it returned, and the result is the
  first read's messages. A retry can't return "no new messages" for mail it
  marked, so the Claude hook never swallows mail.

## Moving a node between regions

hc has no write across two documents. A move of node N from region S to T,
on the same core or two:

1. Read S. N's entry has `placed = s`. **Fix the stamp now:** `stamp =
   max(now_ms, s + 1)`, kept for every retry. A move held through an outage
   can't then beat a later move by someone else.
2. `node.put(N, T, entry, stamp)`.
3. `node.drop(N, S, s)`.

Before step 2, both documents must be writable (not read-only, unreadable or
`null`), or nothing is done.

**Readers show each node once:** among every region document they have read,
the entry with the highest `placed` wins. A tie goes to the document whose
name sorts first. The other entries are hidden.

- A crash after step 1 changes nothing. After step 2, both list N, T's entry
  is newer, so it shows in T only.
- **Repair:** a `watch` client that sees a hidden entry in a document it can
  write removes it with `node.drop` and that entry's stamp. Racing or
  repeated repairs are safe.
- `s + 1` makes a move win even when the mover's clock is behind. Two people
  moving one node at the same moment end with the higher stamp's choice.
- If S is unreachable, step 3 stays pending; N already shows in T.
- A move "out of a region" is a move into its machine's `home`.

**Unplaced nodes.** A terminal in no region (just created, or made outside
Battleground with label `bg`) is unplaced: drawn in its machine's `home` with
automatic layout (a child near its parent). Nothing is written until
something must be kept. Then it gets an **automatic entry**
(`node.put_if_absent`, `placed: 0`), which any real move beats:
- the app places a new child in its parent's region, if that region may hold
  it (rule 3), else in its own `home`. Two laptops doing this don't fight:
  the second finds the entry;
- a nudge or resize of an unplaced node writes its entry in `home`, so its
  size survives a restart.

`bgr spawn --region R --at X,Y` writes a real entry. `--at` stays absolute
canvas coordinates; without `--region` it goes into the machine's `home`.

**Where a drop lands.** Regions are drawn in index `ms` order, oldest at the
bottom, across all cores. A node dropped on several regions goes into the
topmost one that may hold it (rule 3), else its machine's `home`.

### Regions: create, delete, names

- **Create:** `region.create` with a fresh random id and op token, then
  `index.add`. A crash in between leaves an unlisted document, which is
  harmless; `bgr` retries with the same id and token, so it finishes.
- **Delete:** move each node (`put` + `drop`) to its own machine's `home` at
  its absolute position (unknown kinds to this core's `home`), write `null`,
  then `index.remove`. A writer with an old copy gets a conflict, reads
  `null`, and fails with `RegionDeleted`; the app moves its node home. A node
  placed into R between the moves and the `null` loses its entry and shows
  unplaced. That is acceptable.
- **Names** are unique per core for `bgr region` addressing: a create with a
  taken name is refused. Two racing creates can both win, and `bgr` then
  lists both ids (`Error::Ambiguous`).

### Share and make private

`move_region(R, to: M)` shares a private region to `box`, or makes a region
private (`M` = local):

1. `region.create` on M with **R's id**, R's properties, and R's token, so a
   retry finds its own document. (If M has another region with that id, the
   share is refused.)
2. Move every node M can hold to the new region (ordinary moves, same
   relative positions).
3. Move every node M can't hold (rule 3: another machine's terminal or card)
   to its own machine's `home` at the same absolute position. The app names
   them first: "2 terminals stay on your canvas, outside the region: they
   aren't on `box`".
4. Delete R (`null`, index).

A crash halfway leaves both regions, with every node in exactly one of them.
Running it again finishes. Making an agent's region private hides it from
the agents on `box`; the app asks first.

## Status and attention

| Comes from | What | Where it's kept |
|---|---|---|
| hc, OSC 7501 | `Terminal.status` (`state`, `kind`, `msg`, `title`), `status_ms` | hc's terminal record |
| hooks (`bgr hook claude`, `bgr status`) | `on_hook().status` from `crates/harness` | label `bg.hook` |
| the user looking | the `since` that was seen | label `bg.seen` |

Attention is a pure function of the terminal record, so `bgr list` and the
app agree:

1. Terminal not live: `unknown`.
2. The hook report counts only while `bg.hook.pid` equals the terminal's
   current `pid`. A shell hc started in its place has said nothing (a kept
   terminal recovered after a restart has a new pid).
3. `harness::pick(hook, program)`: the newer report wins; a tie goes to the
   hook. Both times are the host's, because the hook writes to its own core.
   (`bgr status --on box/t7` from another machine stamps that machine's
   clock; it only affects this ordering.)
4. `done` with `bg.seen >= since` becomes `idle`. `bg.seen` holds a `since`
   value copied from the host, so no other clock is involved. **Only an
   explicit `done` counts**: "idle after working means done" is dropped
   (OQ6).
5. Result: `Attention { state, kind, message, source, since_ms }`. `source`
   (hook or program) is what the nudge rule needs.

`mark_seen(t)` writes `bg.seen = since_ms` when t's attention is `done`, and
does nothing otherwise (today's `MarkSeen`). Because it is a label, looking on
one laptop clears ⌘J on the other. Several users later would use
`bg.seen.<user>`, with the same value. Unread counts come from the mailboxes.

## Resume fallback

harness.md OQ2 keeps a fallback for when OSC 7577 can't be sent (no
`/dev/tty`, `encode` fails, or no `OSC7577_TOKEN`). This layer owns it.

- **The hook** (`bgr hook`, T5) gets `Resume::Set { argv, cwd }` from the
  harness. If `osc7577::send` succeeds, it **removes** `bg.restore`, so the
  two never both fire. If it fails, it writes `bg.restore` with `pid =
  Terminal.pid`. `Resume::Clear` (a deliberate quit) removes it. `bgr
  on-restart` writes it directly.
- **Trigger:** a live terminal whose `bg.restore.pid` differs from its
  current `pid`, which means hc recovered it as a fresh shell. It is checked
  on `Restarted`, and on every start and `Resync`, since hc restarts parked
  terminals when it starts, maybe before anyone listens.
- **Exactly once:** labels have no compare-and-swap. Two apps would both type
  (measured: same-key label races are last-writer-wins). So a `watch` client
  first runs `restore.claim(addr, pid, token)` on `bg-restore` on the
  terminal's core. A document write is version-checked, so one client wins.
  Re-applying with our own token is a no-op that tells us we won. The token
  is fresh for each app run, and the client remembers which (terminal, pid)
  it typed for, so a later `Resync` doesn't type again.
- **The winner types** `cd <cwd> && <argv, shell-quoted>`, as the translator
  does: `terminal.wait` (5 s), then `terminal.send` with `force`. Then it
  emits `Change::Restored { terminal, result }`.
- **Lost** only when the winner dies or loses the line between the claim and
  the typing: the user gets a shell in the last folder, as with no fallback.
  An unknown claim outcome types nothing.
- `once` clients (`bgr`) never claim. Claims of removed terminals are dropped
  with their mailbox.

## Node references

- **Terminal:** `t/<core id>/<addr>`, with `<addr>` on its own core (`t7`).
  The crate maps the core id to an hcclient `Addr` through `machine.list`
  (each machine's `id`) and the local `hello` (`core.id`). hc never reuses an
  address on a core, not after `rm`, a restart, or a failed spawn, so a
  reference never points at the wrong terminal.
- **hc recreates a kept terminal:** same address; the node stays. The app
  reattaches on `Restarted`.
- **A finished terminal** stays a node marked `exited` while hc lists it.
- **A terminal that is gone** (`Removed`, or missing from a full `list_all` of
  its connected, compatible machine): a `watch` client removes its node
  entries, clears its mailbox and claim, and removes the cards pinned to it.
  `once` clients (`bgr`) never clean up. **It is never removed** because a
  machine is unreachable, unknown or too old: those show a placeholder.
- **Unknown core id** (machine not added here): placeholder, kept.
- **Browser nodes** are terminals on the local core (tag `browser`), whose
  traffic may go through a host (`--ssh box`). In a private region they are
  members like anything else. On a `box` region, rule 3 applies.
- **Cards:** `c/<core id>/<n>` for free cards. A pinned card is found from its
  `pin`.
- The app's hard-coded "Todo" and "Sticky" demo cards (`canvas.rs:261-278`,
  never saved) are dropped.

## `crates/state` API (outline)

`State` wraps an `Arc<hcclient::Client>`. It is async with no runtime of its
own, like hcclient, and works on gpui's executor and under `block_on`. Every
command and app action maps to a call here.

```rust
pub struct Options { call_timeout: Duration /*10 s*/, conflict_budget: Duration /*5 s*/, pending_expiry: Duration /*30 s*/ }

impl State {
    /// The app: reads every index, region, card list and mailbox on every usable machine,
    /// follows `bg-*` and terminal events, and does cleanup, repair and resume.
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
    pub async fn move_region(&self, r: &RegionKey, to: &Machine) -> Result<LeftOut, Error>; // share / make private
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

`send_mail` writes the mailboxes, then does the delivery the harness asks
for: a typed nudge or an injection with `terminal.send`, from
`harness::MailPolicy` and `attention().source`. Reading a mailbox never
types anything.

| Today | Call |
|---|---|
| `bgr region create\|list\|set\|move NAME` | `create_region`, `regions`, `find_region` + `update_region`, `find_region` + `place(…, None)` |
| `bgr spawn --region R --at X,Y` | hcclient run, then `place(…, Some(p))` |
| `bgr card add\|list\|check\|add-item\|archive\|restore\|rm` | `add_card`, `cards`, `update_card` (`Tick`, `AddItem`, `Archived`), `remove_card` |
| `bgr mail send\|read`, hook mail hand-over | `send_mail`, `read_mail` |
| `bgr status`, `bgr hook`, `bgr seen`, `bgr on-restart`, `bgr wait`, `bgr list` | `report_hook`, `mark_seen`, `set_restore`, `wait`, `attention` |
| app: drag, resize, minimize, lock, card resize/minimize/pin drag, share | `place`, `set_layout`, `update_card`, `move_region` |

## Import

`State::import`, run by the app on first start, and by `bgr state import`
(T5) on any machine for its own core. It **never** writes, renames or
deletes `canvas.json` or `daemon.db`.

- **`canvas.json`** (`$BG_CANVAS_FILE`, else the default path): each
  workspace becomes a private region with its label, rect and color. Its id is
  derived: the first 8 characters of lowercase unpadded base32 (`a-z2-7`) of
  `sha256` of the JSON text `[i,label,x,y,w,h,color]`, where `i` is the
  workspace's index in the file, `x..h` are rounded to integers, and `color`
  is the `u32`. Its `created.op` is `import-<id>`. On a conflict at version
  0, a live region with that `op` is ours from an earlier run: make sure it is
  in the index, then skip. `null` means the user deleted it: skip. So a crash
  between the document and the index is completed by the next run.
  `minimap` and `sidebar` go into `bg-view` if it doesn't exist yet.
- **Daemon SQLite** (`daemon.db` beside the daemon's socket), opened
  read-only (`mode=ro`): cards are copied into the local `bg-cards` with
  token `import-<daemon id>`, unplaced in the local `home`, archived ones
  still archived. Pins and saved positions are dropped, because daemon
  sessions don't exist on hc. Sessions and mail are not imported; the report
  counts the unread messages left behind (OQ4).
- `bg-import` is written last. With it present and the same `sha256`, a later
  start does nothing. If the hash differs, the app offers to import the
  changed file. Every step skips what exists, so a crash halfway is finished
  by the next run.
- A remote host's `daemon.db` is imported by running `bgr state import`
  there. Old translator labels (`bg.meta`) are not imported: the translator
  was a spike (§18).

## Exposure

hc has no per-client permissions (Decisions, 2026-12-22: capability tokens are
advisory). So:

- **Anything that can reach a core's socket can write any document and label
  on it**: every program in every terminal there, and every process of the
  user. Through the local core that covers every added machine (`on`). A
  program in a laptop terminal can rearrange or delete `box`'s regions,
  cards and mail.
- **A remote host, or a program in one of its terminals, can write only that
  host's core** (hc refused every call from a hostile core toward the local
  one, `transport.md`). What it can do to this laptop's view:
  - forge, move or delete its own regions, cards, mailboxes and claims, and
    its terminals' labels, including `bg.hook` (look blocked), `bg.seen` and
    `bg.restore` (which is typed only into that same terminal, which the host
    controls anyway);
  - **not** pull this laptop's terminals into its regions (rule 3: such
    nodes are ignored, though kept);
  - write mail with any `from` and `from_name`. Mail has no sender
    authentication; harness OQ1's trust line has to live with that;
  - send oversized or absurd content: documents up to 1 MiB, labels up to 1
    MiB each, a 100 000-region index, `cols: 65535` (which would allocate the
    laptop's VT grid). The [limits and clamps](#versions-and-content-a-client-doesnt-understand)
    cap what is used, and per-entry parsing stops one bad entry from bricking
    a document.
- **No client types into a terminal because of a document it read.**
  Delivery happens only inside the sender's `send_mail`. The resume fallback
  types a terminal's own label into that terminal, which anything able to
  write the label could already do with `terminal.send`. So a hostile
  mailbox can't become injection.
- **Strings are untrusted:** names, card text, mail bodies, `meta`, messages.
  `bgr` strips control characters before printing, and the app draws them as
  text only.
- The importer reads only local files given by path or default.

## Rejected

- **Everything on the local core only:** `bgr region` on a host would be
  blind, and agents and two laptops could never share a layout.
- **Placement as a label per terminal:** no version check, a second
  mechanism for cards, and a read of every terminal per region.
- **One placement document per core** (atomic moves within a core): a hot
  document every drag and spawn rewrites. The stamps make moves safe without
  it; it stays the fallback if moves prove racy, with the same node entries.
- **Mirroring remote regions locally** for a host that is down after a
  restart: a second copy to reconcile. Addable later as `bg-mirror-<core>`.
- **Cards inside region documents:** a card pinned to a host's terminal could
  land in a private region its agents can't see.
- **One `bg-mail` per core**, **arrays** of nodes or cards, **an explicit
  tombstone shape** (`null` does it): see above.
- **Loro or CRDTs now:** parked until two GUIs edit one canvas at once; keyed
  objects and idempotent operations map onto a Loro map later.

## Where a choice here could block later goals

Nothing found. Run sub-regions are an optional `parent` (additive). `region:`
addressing costs one read, but private regions can't be addressed from hosts
until shared (OQ1). Unit nodes, question cards and declared agents are new
kinds and fields (additive; older clients show placeholders). JSON Canvas
export has positions, `cols`/`rows` and hc's `parent`. A time machine would
need its own history, since hc keeps only a document's latest version.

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

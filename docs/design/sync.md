# Sync engine: Yrs against Loro (spike S0)

Item S0 of [the sync-engine plan](../plans/sync-engine.md), 2027-01-01, on
`main` at `089aad9`. It settles decision 6 with numbers. The code is
[`spikes/sync-engine/`](../../spikes/sync-engine) (its own Cargo workspace,
outside the repo's); every number below comes from a test or script there,
run on this Linux machine (x86-64, rustc 1.100.1, release build). The
research behind the plan is [sync-research.md](sync-research.md).

Versions, pinned exactly: **yrs 0.28.2** (the current release) and **loro
1.21.4** (the current release), with `loro-internal 1.21.4`, `loro-common
1.21.2` and `loro-kv-store 1.21.2` (see point 4 for why those must be pinned
too). The previous releases tested: yrs 0.28.1 and 0.27.4, loro 1.21.3 and
1.20.0.

## Summary

**Recommendation for decision 6: Loro**, on condition that the owner picks
trim option (b) or (c) below. The plan's default was Yrs "unless S0 finds
panics on bad input or a format break between releases". S0 found no format
break in either library. It found two hostile-input faults in Yrs: a
deeply nested value **aborts the process** (a stack overflow cannot be
caught), and a few corrupted updates are accepted without an error and then
make the next save panic or lose a key. Both are a cost of Yrs, not the
deciding reason: each has a cheap guard (a big-stack decode thread with a
depth check; refusing pending data), and the "hostile peer" here is one of
the owner's own cores, so corruption is likelier than malice. What decides
it is size, trim and id collisions. The reason for preferring Yrs, "it
drops overwritten values by itself", holds only for the values: every
overwrite and every terminal that came and went leaves metadata that Yrs
can never drop, so a Yrs document passes herdr-core's 1 MiB limit and
cannot come back without our own epoch scheme, whose failure mode is
silent. Loro can trim, and refuses an id collision itself (Yrs merges it
silently). Limits of that: trimming bounds history, not keys (a trimmed
Loro still keeps about 35 B per forgotten terminal for ever, so it too
needs an epoch or rebuild one day, about 6× later than Yrs); without
trimming Loro grows faster than Yrs; and Loro's advantage needs option (b)
or (c): under (a), "never trim past a known machine", Yrs is smaller. Loro
costs 5.3 MB more in `bgr` and about 70 more crates.

Neither library meets point 2 as written: with a copy offline throughout
100,000 edits, no document stays under 512 KiB, because the only version
every copy has is the one before the edits. Trimming (the plan's parked S8)
is therefore required, not optional, and it needs a rule for a copy left
behind. That is a new question for the owner ("Question for the owner",
below).

| Point | Yrs 0.28.2 | Loro 1.21.4 |
|---|---|---|
| 1. Three copies, random interleavings, duplicated and reordered delivery | converge (5,000 random cases each, v1 and v2) | converge (5,000 random cases) |
| 2. 100,000 edits, one copy offline throughout | **1.6 MiB** of base64 (v2), over the 1 MiB hard limit; passes 512 KiB after about 21,000 edits; cannot be trimmed; every terminal that ever existed costs 202 B for ever | **5.5 MiB** untrimmed through the real write loop (passes 512 KiB after 7,450 edits); **348 KiB** trimmed, but only by leaving the offline copy behind, which then fails to merge with an error both ways; under trim option (a) (never trim past a known machine) it is bigger than Yrs; keeps about 35 B per dead terminal even trimmed |
| 3. Truncated, corrupted, hostile bytes | **a deeply nested value aborts the process** (uncatchable stack overflow, about 40 to 100 KB of input), guardable by decoding on a big-stack thread with a depth check; and a few corrupted blobs are **accepted, then the next save panics or silently loses a key** (3 in 26,000 for v1; v2 1 panic and 2 lost keys in 110,207 at 30,000 cases), guardable by refusing pending data | no panic and no bad round trip in about 53,000 blobs (with and without a valid checksum, but snapshot mutants mostly stop at Loro's inner block checksums, so its snapshot decoder was barely reached; deltas were fuzzed for real); the deep value is accepted and round-trips. One known open panic (#1487) needs a subscription, which the design does not use; it is catchable |
| 4. Previous release's bytes load, and the reverse | yes, 0.28.1 and 0.27.4, both encodings, both directions, including merges | yes, 1.21.3 and 1.20.0, both directions, including merges |
| 5. Fixed peer id under compare-and-swap | a lost writer leaves nothing; **a real collision merges silently and diverges** (caught only by our own two-way check) | a lost writer leaves nothing; **a real collision is an import error** (`UsedOpID`), both ways |
| 6. Builds, tokio, size | Nix sandbox build and tests pass (x86_64-linux); compiles for aarch64-darwin; no tokio; **+0.54 MB** stripped `bgr`, 34 crates | same; no tokio; **+5.31 MB** stripped `bgr`, 103 crates |

## The model as built

Four root maps with flat keys, the same in both libraries (`src/lib.rs`):

```
projects  <pid>/name | <pid>/created | <pid>/deleted
regions   <rid>/name | <rid>/color | <rid>/rect | <rid>/project | <rid>/created | <rid>/deleted
place     <node>      -> {r?, x, y}   one value per node: a move is one write
layout    <node>/<f>  -> value        cols, rows, min, min_workers, lock_workers, font, label
```

- Deleting a project or a workspace sets `deleted`; only a terminal proved
  gone (`Forget`) removes keys.
- Values are plain values, never nested shared containers, so `place` is
  replaced whole.
- Flat keys in Loro too, so both libraries merge the same way. Loro's
  mergeable child maps (one map per node for `layout`) measured only 10%
  smaller (`examples/nested.rs`: 1,000 nodes × 7 fields, 104 KB against
  116 KB of state), so they are not worth depending on yet.
- The workload (`src/workload.rs`) uses the real key shapes read from
  `bgr region list` on this machine: node keys `t/<32-hex core id>/t<id>`,
  8-character region ids. Its edits: 55% drags, 12% moves to another
  workspace or the Inbox, 15% layout changes (mostly cols and rows), 7%
  workspace edits, 10% terminals ending and starting, 1% workspace and
  project creation, deletion and moves. `uniform` picks the terminal at
  random; `hot` prefers the 50 newest terminals and edits one in bursts.
- `src/store.rs` stands in for herdr-core: a core's `bg-sync` is bytes with
  a version, written only by compare-and-swap. On top of it: the write loop
  (read, load with the core's peer id, apply, save, swap; on a conflict,
  start again from a fresh read) and the relay (load both copies, merge,
  write back where something was missing, each at the version it read).

## 1. Convergence

`tests/converge.rs`, with `proptest`. Three copies start from a shared
setup. Each case is up to 300 random actions: an edit on one copy; a
message from one copy to another holding what it has since one of its own
past versions (so it may depend on things the receiver lacks and wait as
pending); a whole snapshot (what the relay sends); delivery of a queued
message in any order, kept in the queue or not (duplicates). At the end the
rest is delivered, every pair catches up the way the relay does, and then
every message is delivered again in reverse order.

Checked: all three copies have the same content and the same version, none
waits for missing changes, the duplicates change nothing, and a reload of
the saved snapshot is the same document. 512 cases per library by default
(`CONVERGE_CASES`); I also ran 5,000 per library (18 s, all pass). The test
does fail when it should: with the final catch-up removed, all three
libraries fail at once.

Also checked (`concurrent_edits_merge_*`): the same node moved by two
copies at once ends in one place, and a rename on one copy and a color
change on another both survive.

## 2. Size

`tests/size.rs` (`cargo test --release --test size -- --nocapture
--test-threads 1`). 1,000 terminals in 100 workspaces of 8 projects. Copy A
(the Mac) makes 60% of the edits, B (a box) 35%, and they sync every 50
edits; C makes 5% and stays offline throughout. Then C is merged in.
Figures are base64 unless marked raw.

| | Yrs v2 | Yrs v1 | Loro |
|---|---|---|---|
| Setup (1,000 terminals) | 186 KiB raw | 196 KiB raw | 90 KiB raw |
| After 100,000 uniform edits, merged with C | **1,628 KiB** (1,221 raw) | 1,955 KiB | **2,883 KiB** (2,162 raw) |
| After 100,000 hot edits, merged with C | 1,380 KiB | 1,595 KiB | 2,555 KiB |
| Passed 512 KiB after (uniform / hot) | 21,000 / 24,000 edits | 17,000 / 21,000 | 16,000 / 18,000 |
| Trimmed at the latest version (one head) | cannot trim | cannot trim | **333 KiB** / 288 KiB |
| Trimmed at the version every copy has (the setup, because of C) | | | 2,765 KiB: no gain |
| Load / save the merged document | 40 to 90 ms / 4 ms | 45 to 60 ms / 4 ms | 1.2 to 1.6 ms / 0.3 to 0.6 ms |

What stays behind, measured separately:

- **An overwritten value.** Yrs drops the value but keeps the item that
  held it: about 10 to 14 bytes per overwrite, for ever. Loro keeps whole
  history (about 27 bytes per edit in memory) until trimmed.
- **The real write loop** (load, one edit, save) is what `bgr` will do.
  For Yrs it gives exactly the same document as edits in memory (237 KiB
  raw after 5,000 either way). For Loro it grows 1.7× faster (323 against
  187 KiB after 5,000), because each load starts a new change that is not
  merged with the previous one. Through the write loop for all 100,000
  edits (`loro_100k_through_the_write_loop`, ignored by default, 24
  minutes): 5,548 KiB after 100,000 edits, 5,682 KiB merged with C,
  **348 KiB trimmed**, and it passed 512 KiB after only **7,450 edits**.
  Trimming makes this irrelevant only if the owner allows trimming past a
  copy that has not caught up (option (b) or (c) below); without trimming
  Loro fails far sooner than Yrs, so under option (a) Yrs is the smaller.
- **A terminal that came and went** (`dead_terminals`: 10,000 terminals each
  placed, given two layout fields, then forgotten): Yrs keeps **202 bytes
  per terminal** (its key strings stay in the deleted items), 1,975 KiB for
  10,000, with nothing left on the canvas. Loro keeps 35 bytes per terminal
  after a trim (347 KiB for 10,000). Every agent spawn is a new terminal, so
  with Yrs this alone reaches the 1 MiB limit after about 5,000 terminals;
  trimmed Loro gets there after about 25,000. A trim bounds history, not
  keys: those 35 B stay for ever, so Loro needs an epoch or rebuild
  eventually too, about 6× later.
- **The live values alone** take much of the budget. In Loro, 1,000
  terminals with all seven layout fields are 116 KB of state
  (`examples/nested.rs`); Yrs's document rebuilt from A's live values after
  100,000 edits is 544 KiB (the compaction test below). Key strings
  dominate: each layout key repeats the 38-character node key.

**Trimming Loro** (`ExportMode::ShallowSnapshot`): history before the trim
point is dropped; a copy at or after that point keeps merging both ways (B,
caught up, was checked). Two things the Loro documentation does not say:

- The trim point must be **one head**. At a version with two concurrent
  heads (right after a merge) Loro keeps history back to their common
  ancestor: trimming right after a merge gave 2,765 KiB, trimming after one
  more local edit gave 333 KiB.
- **A copy left behind the trim point** (C) cannot take the trimmed copy,
  and the trimmed copy cannot take C: both fail with
  `ImportUpdatesThatDependsOnOutdatedVersion`. An error, not corruption; but
  C's offline edits then reach nobody unless something replays them.

**Yrs has no trim.** Its only compaction would be a new document built from
the live values (new ids), which every copy must adopt. Built from A's
values after 100,000 edits it is 544 KiB, still over the budget. Merging a
copy left behind into it is silently wrong: C's copy brought back **2,488
forgotten keys** (`yrs_epoch_reset_against_a_copy_left_behind`). So a Yrs
compaction needs our own epoch field in the envelope, refusal across
epochs, and a replay of the old copy's edits by hand.

Point 2 as written (under 512 KiB with a copy offline throughout 100,000
edits) fails for both. With Loro it holds whenever every copy has caught up
to a recent version; the remaining question is what to do about a copy
that has not.

## 3. Truncated, corrupted and hostile bytes

`tests/hostile.rs`. Each case loads a good stored copy, imports the bad
bytes into it (and, for snapshots, also loads them alone), and records Ok,
an error or a caught panic. After Ok the document must save and reload to
the same content. After a panic the stored copy must reload. Blobs: every
prefix of a snapshot and of a delta (sampled past 3,000), random byte
changes, single bit flips, runs of `0xff` (huge lengths), insertions and
deletions, and random bytes.

| | Blobs | Ok | Error | Panic | Accepted, then lost a key | Slowest blob |
|---|---|---|---|---|---|---|
| Yrs v1 | 26,396 | 4,973 | 34,427 | none in import; **1 on the next save** | **2** | 0.76 s |
| Yrs v2 | 26,207 | 5,893 | 33,301 | none | none | 0.53 s |
| Loro, checksum kept | 26,374 | 31 | 39,300 | none | none | 2.2 ms |
| Loro, checksum fixed | 26,382 | 1,829 | 37,518 | none | none | 2.0 ms |

(Ok plus Error is more than the blobs: a snapshot blob is tried twice, into
a copy and alone. `HOSTILE_CASES` is 6,000, the default. Counts move by a
few between runs because Yrs iterates hash maps in random order.) A few
Yrs blobs of 28 KB take most of a second to reject; none of Loro's takes
more than 3 ms.

Loro checks a 32-bit checksum of every blob, so most corruption stops
there; a hostile peer recomputes it, so the "checksum fixed" row, where
every mutated blob carries a valid checksum, is the one that matters. Yrs
has no checksum: every byte reaches its decoder.

**But the Loro snapshot fuzz barely reaches Loro's decoder.** "Checksum
fixed" repairs only the outer checksum. A Loro snapshot also carries a
checksum on every inner block (`loro-kv-store`, `sstable.rs`/`block.rs`).
In a review probe of 3,000 snapshot mutants with the outer checksum fixed,
2,793 stopped at an inner checksum, 200 were Ok and only about 7 reached the
decoder. Deltas have no inner checksum and were fuzzed for real (2,333
rejected by the value decoder). The relay imports snapshots, and a hostile
peer recomputes every checksum, so Loro's snapshot decoder is essentially
unfuzzed here. The hand-made cases below also have no Loro counterparts.
No panic was found, but weigh that against Loro's panic-fix history, and
keep the guards (`catch_unwind`, a fresh load per write, depth caps).

**Accepted, then broken (Yrs v1).** In every full run about 3 of the
26,000 Yrs v1 blobs were accepted with no error, leaving data that Yrs
keeps as "pending" (waiting for something missing). Then either the next
save panics (`merge_pending_v1(…).unwrap()` on `EndOfBuffer`,
`yrs/src/transaction.rs:390`), or the save succeeds and the reloaded copy
lacks a key that was there (a terminal's `font`, a workspace's `name`). No
step returns an error. In the write loop the first would fail every later
write on that core until its stored copy is replaced; the second silently
drops a value. The three blobs are in `fixtures/hostile/`,
`yrs_v1_accepts_blobs_that_break_the_next_save` pins the behavior, and
`examples/yrsbad.rs` replays one. **v2 has it too, only rarer.** At the
default 6,000 cases v2 showed neither, but a 30,000-case run
(`HOSTILE_CASES=30000 cargo test --release yrs_v2_hostile`, 110,207 blobs)
found **1 save panic** (`merge_pending_v2`, `transaction.rs:408`, the same
`unwrap`) and **2 lost keys**. The bad state is in Yrs's memory, not in one
byte format: saving the same accepted state as v1 or v2 panics or loses the
key either way. Two guards contain all three fixtures (each checked against
them in review, not built in the spike): (a) refuse any import that leaves
`has_pending()`: O(1), and valid here because the relay only imports whole
snapshots, and a good snapshot never leaves anything pending; or (b) after
the import, save, reload and compare the view inside `catch_unwind` (the
panic unwinds; the lost key shows in the comparison), at one save and one
load per import, about 30 to 90 ms for a large Yrs document. Loro showed
neither problem in its runs, with or without a valid checksum (but see the
limit on its snapshot fuzz below).

Hand-made hostile updates, each in a child process with 2 GiB of address
space (so an abort is seen, not suffered), `hostile_cases_in_a_child_process`:

| Case | Yrs | Loro |
|---|---|---|
| A value nested 200,000 deep (about 400 KB) | **process aborted: stack overflow** (v1 and v2) | accepted, reads, saves, reloads, drops fine, even on a 2 MiB thread |
| The same bytes decoded on a thread with a 1 GiB stack | accepted, round-trips | |
| An array, a string or a value count claiming 2^32 to 2^40 items; 2^40 clients | error | |
| An item whose clock passes `u32::MAX`; a delete range past it; a 2^31-long GC range | accepted, round-trips | |
| A client id above 53 bits | accepted (Yrs masks it, so it may alias another id) | |

The other hand-made cases are in Yrs's update format; Loro's equivalents are
covered by the fuzz with a valid checksum.

`examples/deep.rs` narrows the Yrs case down: the v2 decoder overflows the
8 MiB main-thread stack between 20,000 and 50,000 levels, that is between 40
and 100 KB of input, well under herdr-core's 1 MiB. A Rust stack overflow
aborts the process; `catch_unwind` cannot contain it. Containing it means
decoding, reading and dropping every Yrs value on a thread with a stack
large enough for the largest possible input (8 MiB over 20,000 to 50,000
levels is roughly 170 to 420 bytes per level, so hundreds of MB reserved
for a 1 MiB document). That is address space, not memory: a thread stack
is used only as deep as the input goes. Review measured it: 400,000 levels
(800 KB, more than a 1 MiB base64 document holds) decode, apply, re-encode
and drop on a 128 MiB stack (it overflows at 64 MiB, about 320 bytes per
level), so a 256 MiB stack covers the largest input. Yrs has no depth
option in `Any::decode` (`any.rs:39`), so the guard is a decode thread with
that stack plus an iterative depth check (the model never nests past 2) that
refuses anything deeper on the same thread: about 30 to 50 lines. Its cost
is an invariant: every future path that decodes foreign bytes must go
through it, or the app aborts. Note too that a spawned `std::thread` gets
2 MiB by default, so on an ordinary worker thread the limit is about 4×
lower (roughly 10,000 to 25,000 levels). Yrs's own `Any::to_json` and
the drop of a nested `Any` are recursive too, so it is not only the
decoder. (The spike's own JSON conversion is depth-capped for the same
reason; S1 must do that for every untrusted value in either library.)

Loro's known open panic, #1487 (import of a tree move of a node nobody
created, 1.21.4 and main), needs a `subscribe_root` subscription; without
one the update imports with Ok. The relay and the write loop do not
subscribe. If it did fire, it is an ordinary panic: caught, the copy is
poisoned and thrown away, and the stored copy reloads, which is what the
write loop does anyway. Loro's recent history of panic bugs (the research
note lists them) is real; this spike found none in the paths we use.

## 4. Releases

`compat/run.sh` builds `src/bin/compat.rs` against the current release and
each previous one (`compat/<release>/`, each its own workspace), writes the
same fixture document (three peers, 600 edits) with each, and exchanges
bytes both ways: the old snapshot read by the current release, the current
snapshot read by the old one, each release editing the other's copy and the
result read back by the other (as a snapshot and as a delta merged into its
own copy). It compares canonical JSON.

| Old release | Against | Result |
|---|---|---|
| yrs 0.28.1 | 0.28.2, v1 and v2 | all seven checks pass |
| yrs 0.27.4 | 0.28.2, v1 and v2 | all seven checks pass (0.27 stores integers differently in memory; the content is the same) |
| loro 1.21.3 | 1.21.4 | all seven checks pass |
| loro 1.20.0 | 1.21.4 | all seven checks pass |

The old releases' snapshots are kept in `fixtures/`; `tests/compat.rs`
loads them without building anything. `compat/run.sh` no longer rewrites
them (their bytes differ on every run) unless `REFRESH_FIXTURES=1`.

Limits of this evidence: the 1.20.0 build resolves `loro-delta 1.21.0`
(not pinned); the fixture holds only map values, which is all the model
uses; and only two earlier releases of each library were tested.

Found on the way:

- **`loro = "=1.20.0"` alone does not build today.** Loro depends on its
  own crates with caret versions, so `loro-internal` resolved to 1.21.x and
  failed to compile. Pinning Loro means pinning `loro`, `loro-internal`,
  `loro-common` and `loro-kv-store` (the Cargo.lock does this in practice;
  the manifest should say it).
- **Neither library writes the same bytes twice.** Two runs of the same
  release with the same edits give different bytes (map entries in hash
  order). The relay must compare versions, never bytes, to decide whether
  something changed; `store::relay` does.
- Loro's written promise ("1.0 stabilized the data format") held here.
  Yrs makes no written promise and breaks its API in minor releases, but its
  bytes held across 0.27 to 0.28.

## 5. One peer id per core

`tests/peer.rs`. Peer id `0x12345678` for one core; writers race on its
`bg-sync` through `store.rs`.

- **A writer that loses the swap leaks nothing**, in both: two writers
  read the same version, the second's swap fails, it starts again from a
  fresh read, and the stored document has exactly the content and the ids
  of the two edits made one after the other. With five writers interleaved
  at random, 300 commits and 443 lost swaps, the stored document equals the
  serial order, ids included. Another core relaying with it converges with
  no collision.
- **If a lost attempt's bytes escaped anyway** (a bug that publishes before
  the swap), they hold different content under ids the winner also used.
  Loro refuses them: `Every op id should be unique. ID 50@305419896 has
  been used`. Yrs merges them without an error, and the two merge orders
  disagree: silent divergence.
- **A deliberate collision** (two cores with one peer id, 20 edits each
  apart, then merged): Loro refuses both ways with the same error; Yrs says
  Ok both ways and the copies differ. An edit afterwards goes through in
  both. The relay in `store.rs` refuses two cores with the same id before
  loading anything, and `merge_checked` (merge both ways, compare) turns a
  collision into an error for both libraries. With Yrs that check is the
  only protection; with Loro it is a second one.
- **The unknown outcome** (exit 75): the research note proposed "read
  again; if the copy's version covers our edit, it went in". With one id
  per core that is ambiguous in both libraries: a racing writer on the same
  core takes the same id, so the stored version covers "my" id although
  the stored content is the other writer's (`unknown_outcome_*`). S2 must
  decide by content instead: re-read, and re-apply the edit if the keys do
  not hold its values (applying a set twice is harmless).
- The peer tests cover Yrs v2 only, not v1.
- Yrs takes only 53-bit client ids and silently masks larger ones; derive
  the peer id from the core id with that in mind. Loro takes 64 bits.

## 6. Builds, tokio, size

**Nix, x86_64-linux.** `spikes/sync-engine/flake-check.nix` builds the
spike the way the repo's flake builds `bgr`: crane, Rust 1.100.1 from the
flake's pins (`builtins.getFlake` on the repo, so the same `flake.lock`),
crates vendored from `Cargo.lock`, in the Nix sandbox, and runs its tests
there:

```sh
nix build --impure -L -f spikes/sync-engine/flake-check.nix --argstr system x86_64-linux
```

It built and all tests passed in the sandbox, the hostile child processes
included. Neither library has a C dependency or a build script that needs
the network.

**aarch64-darwin.** Not buildable here. `nix eval --impure --raw -f
spikes/sync-engine/flake-check.nix --argstr system aarch64-darwin drvPath`
evaluates, and with the flake's Rust plus the `aarch64-apple-darwin`
standard library, `cargo build --release --locked --lib --target
aarch64-apple-darwin` compiles yrs, all of loro and the spike's library
(only linking the test binaries fails, for want of a macOS linker). Still
needed on the Mac: the `nix build` above with `--argstr system
aarch64-darwin`, which also runs the tests there.

**tokio.** None in any target we build. `cargo tree -e normal --target
x86_64-unknown-linux-gnu -i tokio` and the same for
`aarch64-apple-darwin` print nothing, for both libraries. With `--target
all` tokio appears under `js-sys`, pulled by `getrandom` only for
`wasm32`/`wasm64`:

```
tokio v1.55.1
└── js-sys v0.3.109
    ├── getrandom v0.2.17        (loro-internal, rand)
    └── getrandom v0.4.4         (ahash for loro-kv-store; fastrand for yrs)
```

**Size added to `bgr`.** A scratch copy of the repo (the worktree's crates
untouched), release build of `battleground-cli` with cargo's release profile (as the
flake's), with
a small function that loads a snapshot, makes one write and saves (and for
Loro also trims), so the library code is really linked:

| | `bgr` | stripped | added, stripped | crates (`cargo tree -e normal`, Linux) |
|---|---|---|---|---|
| as today | 9,443,808 B | 7,322,904 B | | |
| with yrs 0.28.2 | 10,189,112 B | 7,867,416 B | **+544,512 B** | 34 |
| with loro 1.21.4 | 16,479,432 B | 12,629,528 B | **+5,306,624 B** | 103 |

## What this changes in the plan

- **Trimming moves from "parked" (S8) into the relay (S3).** Without it the
  document passes 512 KiB after 7,450 edits through the write loop. The
  rule that works: after a relay round in which every
  machine's copy has the same version, trim at the latest one-headed
  version they all have (after the next edit if the merge left two heads).
  S2's envelope should record the trim point.
- **A copy left behind needs a rule** (question below). Loro makes it an
  error, so nothing is corrupted; but someone has to decide what happens to
  that machine's offline edits.
- **The unknown-outcome check in S2 must compare content, not ids** (point
  5).
- **Every untrusted value read out is depth-capped** (point 3), in either
  library.
- **Pin all four Loro crates** exactly, and record `lib` and its version in
  the envelope as the plan says.
- The plan's size estimate ("about 24–80 KB for 1,000 nodes") was low: with
  real key lengths, 1,000 fully laid-out terminals are about 116 KB of
  state in Loro before any history, and every terminal that ever existed
  adds to it (35 B each in trimmed Loro).

## Question for the owner (new)

**What happens to a machine's copy that is left behind a trim?** (A
machine that stays unreachable while the others keep editing and trim.)

| Option | Effect |
|---|---|
| (a) Never trim past a known machine; warn when the document passes a size | Nothing is ever lost; one long-absent machine grows the document until writes fail at 1 MiB |
| (b) Trim past a machine unreachable for longer than N days (or when the document passes 512 KiB); when it returns, the relay replaces its copy and **replays its own edits since its last sync as new edits** (they win over anything older) | Bounded size; the offline machine's edits survive, with "the latest replay wins" for the keys it touched. About a hundred lines in the relay, tested in S3 |
| (c) As (b), but drop the offline machine's edits and replace its copy | Simplest; a remote agent's work while the Mac slept and then stayed away for N days is lost |

My recommendation is **(b) with N = 7 days and the 512 KiB trigger**: the
goal of the plan is that a remote agent's edits while the Mac is away are
not lost, and (b) keeps that promise for any realistic absence.

## Where I am guessing, and what was not tested

- The workload is synthetic. The real number of edits per day, and of
  terminals per day, decides how soon the limits above are reached; I did
  not measure them.
- The Loro write-loop measurement ran once (24 minutes).
- The Mac build and tests have not run (point 6).
- Loro's robustness beyond these paths: this spike fuzzed `import` and
  `from_snapshot` with map content only. Open issue #1487 (a panic) needs
  tree operations and a subscription; a peer can still send tree
  operations, which is why the write loop must keep loading a fresh copy
  for every write and throw away a copy that panicked. Open issue #1469 (a
  small import can take time proportional to the whole history, plain map
  operations included once a branch passes 8,192 operations) is a speed
  problem that trimming bounds; I did not measure it.
- I did not try to fix the Yrs recursion or report it upstream.

## Recommendation for decision 6: Loro

Pin `loro = "=1.21.4"` with `loro-internal = "=1.21.4"`, `loro-common =
"=1.21.2"` and `loro-kv-store = "=1.21.2"`.

Why, against the plan's default of Yrs:

- **Yrs's size advantage does not survive real use, given trim option (b)
  or (c).** It cannot drop what overwrites and ended terminals leave
  behind: 10,000 terminals that came and went already pass herdr-core's
  1 MiB. Its only way back is a compaction we would build ourselves, whose
  failure mode is silent (a copy left behind brought back 2,488 forgotten
  keys). Loro's trim is built in, keeps ids, and fails loudly for a copy
  left behind. Under (a) this reverses: untrimmed Loro grows faster than
  Yrs (512 KiB after 7,450 edits through the write loop, against 21,000),
  and Yrs is smaller.
- **Loro refuses an id collision itself**; Yrs merges it silently.
- **Hostile input is a cost of Yrs, not the deciding reason.** Yrs aborts
  on a deeply nested value and accepts some corrupted updates that then
  make the next save panic or lose a key (v1 and, rarer, v2). Both have
  cheap guards (see point 3). Loro showed neither, but its snapshot fuzz
  barely reached the decoder (point 3), so keep the guards for Loro too.
- Both converge, both read the previous releases' bytes and the reverse,
  neither brings tokio.

What Loro costs:

- 5.3 MB more in `bgr` (7.3 to 12.6 MB stripped) and 103 crates against
  34.
- Trimming becomes part of the relay (S3), and the owner decides what
  happens to a copy left behind (the question above).
- A trim bounds history, not keys: every forgotten terminal still costs
  about 35 B for ever (roughly 25,000 terminal lifetimes to reach 1 MiB,
  against 202 B and about 5,000 for Yrs). Loro will also need a
  live-values rebuild (an epoch) eventually, just about 6× later.
- One main developer and a steady stream of panic fixes. Keep the write
  loop's fresh load for every write, `catch_unwind` around every import and
  export, throw away a copy that panicked, cap the depth of every value read
  out, and never subscribe in the relay.
- An upgrade is a schema change: all four crates together, every machine
  first, after `spikes/sync-engine/compat/run.sh` passes against the new
  release.

If the owner prefers Yrs anyway (or picks option (a), where Yrs is
smaller), S2 must first add: decoding, reading and dropping every Yrs value
on a thread with a very large stack (256 MiB) plus a depth check; refusing
any import that leaves pending data, or save, reload and compare under
`catch_unwind`; the two-way collision check on every
relay; and, before the document nears 1 MiB, our own compaction with an
epoch in the envelope, refusal across epochs and a replay of a left-behind
copy's edits.

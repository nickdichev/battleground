# Plan: one canvas on every machine (a sync engine)

Checked against `main` at `1c004a1` (after #63), hc 0.1.23. **Status:
approved on agent-desk 2027-01-01 (desk:item/742e73fc-8bd1-4360-bcd7-4f47c0950422);
the run is started with `/battleground-orchestrator`.** The research behind it, with measurements and sources, is
[docs/design/sync-research.md](../design/sync-research.md).

## Goal

Projects, workspaces and where every node sits are the same on every
machine. An agent on a remote machine can see every project, create
workspaces in any of them and move its workers, while the Mac is asleep, and
the Mac shows it all when it wakes. Nothing needs a remote machine to reach
the Mac.

## Why now

Today the layout of a project lives only on the app computer's core
(`src/canvas/projects.rs`), and `bgr` reads only its own core and the
machines that core added. The Mac adds the remote machines; they never add
the Mac. So an orchestrator on a remote, headless machine could not find
its project and put its whole run in the Inbox. #63
(https://github.com/nickdichev/battleground/pull/63) patched that case with
a `bg.project` label on each terminal, but a remote agent still cannot list
projects, name another one, see the user's workspaces or move into them.
The earlier investigation (four designs, from a label to one server) is
summarised in the research note; this plan is its design (c), built on a
CRDT library instead of hand-written conflict rules.

## The idea

- **One replicated document, the canvas**: projects, workspaces (with their
  project), each node's placement as one value (`place[node] = {r, x, y}`),
  and each node's layout fields as separate keys. A move is one write to
  one key, so a node is never in two regions and nothing needs repair.
- **Every core keeps a full copy** in one herdr-core document, `bg-sync`
  (the library's snapshot, base64, about 24–80 KB for 1,000 nodes). Every
  client (`bgr`, the app) reads and writes only its own core's copy, with
  today's version-checked write loop. The core's own id is the library's
  peer id; the version check is what makes a fixed id safe.
- **The app relays.** When it hears a change on any machine, or a machine
  comes back, it loads that copy and its own, merges them and writes the
  result back where something was missing. Only the app relays; it makes no
  edits of its own while relaying.
- **What does not move:** mail, restore claims, labels, cards' text and
  `bg-view` stay plain per-core documents.
- **What goes away** at the end: `rank.rs` (near/far, `placed` stamps),
  placement repair, put-then-drop moves, the per-core region index,
  `project_of`'s three-step lookup, "a region lives on the core it was made
  on", and the `bg.project` fallback once no old `bgr` is left.

```
 remote box (Mac asleep)             Mac (app)
 ┌───────────────────────┐          ┌────────────────────────────┐
 │ bgr ──read/write──►   │          │ app ──read/write──►        │
 │        bg-sync (copy) │◄─relay──►│        bg-sync (copy)      │
 └───────────────────────┘  (app,   └────────────────────────────┘
                             over ssh, when reachable)
```

## Decisions

The first five were answered by the owner on agent-desk on 2027-01-01, each
with the recommended option; the sixth after S0
([docs/design/sync.md](../design/sync.md)), also with the recommended option.

| # | Question | Decided | Where |
|---|---|---|---|
| 1 | Every machine gets equal authority over the whole canvas (any machine can rename or delete any project, move any node) | Yes: herdr-core has no permissions and every machine is the owner's; keeping per-core ownership is the hand-written rule this removes | answered, desk:item/4898467c-afba-412c-8c7b-784f19833b1a |
| 2 | Edits to an unreachable machine's nodes | Allow them and merge later (today they are refused) | answered, desk:item/da4ee9a5-df6e-425d-bf62-295fd12fd80f |
| 3 | Who wins when two machines move the same node at the same moment | The library's rule first; a wall-clock rule can be added later without a migration | answered, desk:item/4e301235-55c9-4e72-b6ae-1df14afc1eb4 |
| 4 | Rollout | Update every machine together; an old `bgr` fails loudly (`ReadOnly`) instead of writing where nobody reads | answered, desk:item/f20536a0-5f81-4870-9caf-59d2263fb688 |
| 5 | Scope | Projects, workspaces and placement only. Cards' text and `bg-view` stay per core; remote mail to the Mac is a separate follow-up (M1); a second app computer is tested with two cores but not by hand | answered, desk:item/4d538c30-d683-448c-a9cc-9fbf34020327 |
| 6 | Library: Yrs or Loro | **Loro**, pinned exactly: `loro = "=1.21.4"`, `loro-internal = "=1.21.4"`, `loro-common = "=1.21.2"`, `loro-kv-store = "=1.21.2"` (all four, or a release mismatch breaks the build). S0 found Yrs cannot trim, keeps about 200 B for every terminal that ever existed (past 1 MiB after about 5,000) and merges a peer-id collision silently; Loro trims and refuses a collision. A copy left behind a trim is S3's (below) | answered, desk:item/e3d83376-c2c2-4b6d-a8ba-f15e910bf0ec |

## Order, and why

1. **Spike first** (S0): the library choice is close, and it is a wire format
   shared by every machine, so it is settled with numbers before anything
   depends on it.
2. **Model, storage, relay** (S1–S3) add the new document beside today's.
   Nothing a user or agent sees changes.
3. **Switch reads, then writes** (S4–S5). After S5 the remote case works
   end to end from `bgr`.
4. **The app** (S6) follows, then the old way is deleted (S7) once S6 has
   been used for a while.

Each item is one pull request from its own worktree. S1 and S2 can run in
parallel after S0; everything else is in order. "Linux" means `just lint`
plus the named tests run on the Linux machine; "Mac" means it also needs
`just check` and a manual run on the Mac, which the orchestrator asks the
owner for.

## Items

| # | Item | Notes and checks |
|---|---|---|
| S0 | **Spike: Yrs against Loro** in `spikes/sync-engine/` (outside the workspace) | The data model above in both libraries. Must prove, with numbers written to `docs/design/sync.md`: (1) random interleavings of the model's operations on three copies, with duplicated and reordered delivery, always converge (`proptest`); (2) 100,000 realistic edits with one copy offline throughout, then merged, stay under 512 KiB of base64 (for Loro, with its trim rule, and what happens to a copy left behind); (3) truncated, corrupted and hostile bytes never panic, or the panic is contained and the document reloads; (4) bytes from the previous library release load in the current one, and the reverse; (5) with the fixed peer id, a writer that loses the version race leaks nothing, and a deliberate id collision is an error, not corruption; (6) it builds in the flake for x86_64-linux and aarch64-darwin, no tokio in a built target, and the size added to `bgr`. Ends with a recommendation; the orchestrator files decision 6. Linux, plus one Mac build |
| S1 | **The canvas model**, pure: a module (or crate) with the model, its operations and a read view that produces today's `Canvas` | No herdr-core. Unit and property tests: every node in at most one region; applying twice equals once; unknown keys and fields survive; a reference to a deleted project or region resolves as today. Linux |
| S2 | **Storage and writes**: `Kind::Sync`, the `bg-sync` envelope (`{"bg":"sync","v":1,"lib":…,"peer":…,"snap":…}`), the per-core peer id, load-apply-save inside `Inner::update`; `bgr sync status` (read-only: sizes, versions, what each machine lacks) | Tests against one isolated core: racing writers, an unknown outcome, a newer `"v"` is read-only. `guide.md` gains the command. Linux |
| S3 | **The relay** in the watch client, on its own named thread, **and the trim** (decision 6): trim the document's history when it nears ~900 KiB or a machine has been away more than 7 days, at a one-headed version; a machine that returns behind the trim gets the trimmed copy and replays only its edits to keys nobody else changed since its last sync | Two-core tests with `a` having added `b`: both edit while apart, then merge; a machine that comes back; a write that races the relay; a trim, and a machine left behind it that returns (its edits to untouched keys kept, the rest lost to the newer ones). Linux |
| S4 | **Import and read switch**: the app imports the old documents per core (idempotent; a core offline now is imported when it returns); `State::canvas()` is built from the canvas document when a core has one | `bgr` and the app above `Canvas` unchanged. Tests: importing twice gives the same document; a core imported later. Linux for state and CLI; Mac for a screenshot scene of an imported layout |
| S5 | **Write switch**: `create_region`, `update_region`, `delete_region`, `place`, `set_layout` and child placement write the canvas document; old documents get `"v": 2` so an old client fails loudly | The test that matters, on Linux: project made on `a`, terminal on `b`, `a` stopped; on `b`, `bgr whoami`, `region list`, `region create --project alpha`, `region move` into a workspace made on `a` all work, and show on `a` when it returns. `bgr`'s JSON changes (a region's `machine`) listed in the PR and `guide.md` |
| S6 | **The app**: projects, workspaces and drops use the new calls; regions are no longer dimmed with their host; edits to an unreachable machine's nodes are allowed (decision 2) | Mac only: `just check`, scenes, and a manual run with one remote: sleep the Mac, let a remote agent create a workspace and move workers, wake it, watch them appear |
| S7 | **Delete the old way**: `rank.rs`, repair, the node put/drop operations, the region index, `RegionKey.machine`, the importer once every core is imported, the `bg.project` fallback; rewrite `docs/architecture/state-layer.md` and `docs/design/state.md` | `just test` on Linux, `just check` on the Mac. Only after S6 has been in use for a while: the orchestrator stops before this item and asks |

## Not planned (parked)

| # | Item | When |
|---|---|---|
| S8 | An update-log document so a write sends a few hundred bytes instead of a whole snapshot (trimming moved to S3) | Only if S2–S6 measure whole-snapshot writes as too slow over ssh |
| M1 | Mail from a remote worker to a parent on the Mac: an outbox document on each core that the app delivers | Its own plan after S5 (decision 5) |
| — | Cards' text and `bg-view` in the replicated document | If a second app computer becomes a real case |

## How it is run

`/battleground-orchestrator docs/plans/sync-engine.md`, in its own
Battleground terminal on the Linux machine (desk:item/26d7b417-82c3-4ac5-8567-048e41447325). Workers build and test on Linux; every item marked Mac becomes
a desk item asking the owner for the Mac build and the manual check before
its PR merges. The orchestrator stops before S7.

## Risks

- **The library is a wire format.** Pin it exactly, record `lib` in the
  document, and treat an upgrade like a schema change (every machine first).
  S0 point 4 checks release-to-release compatibility.
- **Untrusted bytes from other machines** reach the library's decoder.
  S0 point 3; every string read out still goes through `state::clean`.
- **The 1 MiB document limit.** S0 point 2 measures it; S8 exists if it
  bites.
- **The app part (S6) can't be built on Linux.** It is the riskiest item and
  gets a manual run on the Mac before merging.

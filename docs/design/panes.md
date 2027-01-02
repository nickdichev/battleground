# Panes: from two swapped splits to N panes

> A proposal for plan item 6.4 ([plan.md](../plan.md), phase 6), 2027-01-02, line numbers as on
> `main` at `83b471e`, except the ones into the old `src/canvas.rs`, which follow the 6.2 split. Docs only. The owner answered on agent-desk: **more than two panes are
> likely**, so this is designed for N. Items 6.2 and 6.3 move the code of `src/canvas.rs` and
> `src/canvas/hosts.rs` into `model.rs`, `render.rs`, `input_*.rs` and four hosts files first.

## 1. Today

A pane (the code says "split") is one canvas in the window. **Shared** by the window: nodes,
terminals, keyboard focus, drags, menus, the palette, the per-canvas camera memory (`cameras`).
**Per pane**, the 18 fields of `PaneState` (`src/canvas/splits.rs:57`): `camera`, `flight`,
`project`, `project_set_at`, `show_sidebar`, `show_minimap`, `maximized`, `minimap_xf`,
`last_viewport`, `regions`, `selected`, `selected_regions`, `glides`, `view_saved`,
`camera_pending`, `pane_origin`, `hud_rect` (lives in `fleet`, `src/canvas/fleet.rs:215`) and
`board_open` (lives in `board`, `src/canvas/machines.rs:343`).

**How it works:** the view's own fields are the pane being drawn or handling an event. The other
pane's copies wait in `Split::other`; `swap_pane` (`splits.rs:185`) exchanges all 18 by hand. To
act on a given pane, `on_pane(second, f)` (`splits.rs:212`) swaps, runs `f`, swaps back. A new
per-pane field must go in `CanvasView`, `PaneState` and `swap_pane`, and forgetting one puts state
in the wrong pane (scan R6: six such fixes in two days).

**Every place that assumes exactly two** (files are in `src/canvas/`; after 6.2 the
view is `model.rs`, `render.rs`, `input_mouse.rs` and `input_keys.rs`, and `canvas.rs` is the module list):

| What | Where |
|---|---|
| `Split { dir, ratio, other, second_active, keyboard_second }`: one other pane, two booleans | `splits.rs:105`, held at `model.rs:400`; `pane_inactive` `model.rs:404` |
| "Is the view's own pane the second / the keyboard's?" | `second_active` `splits.rs:167`, `has_keyboard` `splits.rs:173`; callers `model.rs:815`, `hosts_create.rs:211`, `projects.rs:226`, `sync.rs:311` |
| Loading: pane 1 from `bg-view`'s top level, then pane 2 from `split` | `apply_view` `hosts.rs:274`, `:305`; `apply_split_view` `splits.rs:399` |
| Saving routes on "first or second": pane 1 to the top level, pane 2 to `split` | `hosts.rs:318`, `:333`, `:357`, `:367`; `projects.rs:270`, `:284`, `:332`; `split_json` `splits.rs:361`; `save_split` marks pane 2 saved `splits.rs:388` |
| Loops written as "first, then second" | `sync.rs:295-302` (regions), `sync.rs:358` (glides), `projects.rs:104-105` (project gone), `hosts.rs:404-405` (quit), `hosts_attach.rs:214-216` (output needs a frame) |
| Layout: two rectangles and one divider | `layout` `splits.rs:134`, `split_rects` `:228`, `divider_rect` `:239`, `drag_divider` `:348`, `render_divider` `:419`; a window too small: `MIN_SPLIT` `:28`, `clamp_ratio` `:156` |
| Divider drags | `Drag::Divider` `model.rs:210`; in `input_mouse.rs`: move `:198-199`, release `:250`, `:383-385` (`save_split`) |
| Drawing: the other pane, then this one; ids `split-1`/`split-2` | `render.rs:449-461`, the divider `:482`, the other pane's status line `:557` (`inactive_status` `splits.rs:448`), ids `render.rs:562` |
| Mouse: "over the other split" | `over_other_split` `splits.rs:250`; `input_mouse.rs:11` (a click there: `activate_other_split` at `:21`), `:435`, `:472`; `transfer.rs:207` |
| Keys ⌘D ⌘⇧D ⌘⇧W ⌘[ ⌘] | `hosts_keys.rs:126-130`, `passes_board` `machines.rs:458` (they pass an open machine canvas), help `windows.rs:82` |
| Opening, closing, moving the keyboard | `activate_other_split` `splits.rs:259`, `focus_split` `:278`, `open_split` `:288`, `close_split` `:312` |
| Palette: "Go to the other split" | `palette.rs:100`, `palette.rs:559-564` (no side or node menu rows) |
| Tests and scenes | `tests/panes.rs:28-56` (the `Split { first, second, keyboard_second }` helper); in `the_splits_scene` (`:84-186`) `keyboard_second` is asserted 8 times and `on_pane(true, …)` called at `:163`; `scenes/panes.rs:13-29` (the `splits race:` steps: `focus_split(false/true)`, `on_pane(false, …)`), `:54-59` |

## 2. Target model

**Where panes live.** (A) **The pane in hand:** `CanvasView` gets `pane: PaneState` (the
keyboard's pane, or the one being drawn or handling an event) and `others: Vec<PaneState>`;
`on_pane(id, f)` swaps the whole struct in, runs `f`, swaps it back: one `std::mem::swap`, so no
field can be forgotten. (B) **A list and an index:** `panes: Vec<PaneState>`, `cur: usize`.
**Recommend (A).** (B) works (`self.panes[self.cur].camera` next to `self.nodes[i]` compiles:
separate fields), but every use carries an index, and the tidy form, a method like
`self.pane_mut()`, borrows the *whole* view in Rust and is refused next to `self.nodes[i]`. (A)
reads `self.pane.camera` and keeps today's proven routing. **"Functions take a pane"** (the plan's
words) then means: a function works on the pane in hand and its caller picks it with
`on_pane(id, …)`, not a `&mut PaneState` argument (the same borrow problem). `others` is read
with `get_mut`, never `[k]`.

**Pane identity.** Each `PaneState` gets `id: PaneId`, a counter never reused (like node ids);
`second_active` becomes `self.pane.id`, `keyboard_second` becomes `keyboard: PaneId`.
`on_pane(id, …)` returns `None` when that pane has closed, as `on_pane(true, …)` does today with
no split, so a timer or write that captured a pane (`hosts.rs:318`, `projects.rs:332`) still
lands right.

**Layout.** (T) **A split tree:** each split is `{ dir, ratio, a, b }`, `a`/`b` a pane or another
split; ⌘D splits the keyboard's pane, as in iTerm or VS Code; any mix (2×2, one big plus two
stacked). (F) **One row or one column** of N panes. **Recommend (T).** Today's two panes *are* a
tree with one split, so the stored shape maps over unchanged (section 3), and ⌘D/⌘⇧D keep
meaning "split this pane this way" for any N; (F) needs a new rule for ⌘⇧D on a row of three.
The extra code, a recursive `layout` and "which divider is dragged", is pure and unit-tested.

**What replaces what.** `swap_pane` → one swap in `on_pane`; `on_pane(bool)` → `on_pane(PaneId)`;
"first, then second" loops → a loop over `pane_ids()`; `over_other_split` → `pane_at(point)`;
`split_rects` → a rectangle per pane; drawing → every other pane, then the keyboard's last.

**Should 6.4 show a third pane?** (a) The model becomes N-capable and the UI still opens at most
two; (b) ⌘D also splits again. **Recommend (a):** each step is checked by step 1's tests and the
existing ones, and the keys for three panes are the owner's call (question 2).

**Decided here** (routine; none shows before step 6):

- After ⌘⇧W the keyboard goes to the closed pane's sibling, which grows into its space: today's
  behavior with two. When the sibling is itself a split, the whole split grows, and the keyboard
  goes to the pane in it that had the keyboard last (so each pane remembers when it last had it).
- When the window is already split, ⌘D in a pane shorter than 2 × `MIN_SPLIT` (480 px,
  `splits.rs:28`) that way is refused with a status line: a narrower pane is not usable. That is
  the only limit on N; the window sets it. The first ⌘D is not refused: as today, a window under
  480 px splits in halves (`clamp_ratio`, `splits.rs:156`), so two panes do not change.
- The palette's "Go to the other split" becomes "Go to the next pane", wrapping, since one entry
  must reach every pane; the help line "First · second split" becomes "Previous · next pane".
- No side-menu or node-menu row, as today: splitting acts on the window, which neither menu is for.
- Element ids use the `PaneId` (`pane-7`), not the position (`split-1`/`split-2`), so a pane keeps
  its sidebar scroll when an earlier pane closes.

## 3. Saved state and wire formats

No label, hook, OSC 7577 frame or `bgr` output knows about panes. The only stored state is the
`bg-view` document, this computer's only, written one top-level key at a time (`ops::view_set`):
pane 1 is `camera`, `project`, `sidebar`, `minimap` at the top level (as with no split); everything
else is the `split` key: `{dir, ratio, second, project, camera, sidebar, minimap}`, or `null`.
`cameras`, `fleet_hud` and the rest are per canvas, not per pane, and do not change.

**The shape for N**, written only when there are more than two panes:

```jsonc
"split": {
  "dir": "row", "ratio": 0.5, "second": true,          // the root split and pane 2, as today
  "project": "r-…", "camera": {…}, "sidebar": true, "minimap": true,
  "tree": { "dir": "row", "ratio": 0.5, "a": "1", "b": { "dir": "column", "ratio": 0.5, "a": "2", "b": "3" } },
  "panes": { "3": { "project": "r-…", "camera": {…}, "sidebar": true, "minimap": false } },
  "keyboard": "3"
}
```

Stored pane names are positions in layout order ("1" is the top level, "2" is `split`'s own
fields; `second` now means "the keyboard is not in pane 1"); runtime `PaneId`s are not stored.
Today already renumbers this way: closing the first pane writes the one left to the top level
(`splits.rs:328-335`). `panes` is an object keyed by pane name, never an array, per the rule.
**Old data keeps loading:** a `split` with no `tree` is read as a tree of panes 1 and 2 with its
`dir` and `ratio`, exactly today's meaning; with one or two panes the app writes byte-for-byte
today's `split`, so nothing is migrated.

**An older app erases panes 3 and up.** It shows panes 1 and 2, but its `split_json`
(`src/canvas/splits.rs:361-375`) builds `split` fresh from its seven keys for every write of
`split`. `save_split` (`splits.rs:377`) writes one on any move of the keyboard to the other pane
(⌘[, ⌘], a click or a drop there, `splits.rs:274`), a divider drag (`input_mouse.rs:385`), ⌘D/⌘⇧D
turning the split (`splits.rs:295`) and ⌘⇧W (`:337`); from pane 2 only, on a camera save
(`hosts.rs:334`), ⌘\ or the palette's sidebar and minimap toggles (`save_prefs`, `hosts.rs:368`)
and a project switch (`projects.rs:291`). Quit writes one only if pane 2's camera moved
(`hosts.rs:405`). Each write deletes `tree`, `panes` and `keyboard`: what the rule "never write
a document by serializing a struct" warns of, and new, since nothing newer writes inside `split`
today. `bg-view` belongs to the computer, not to a build, so going back to an older release, or
a lagging app from a Nix profile, does it. Only the extra panes are lost (question 4). Either way, when `tree`'s root
`dir` or `ratio` disagrees with `split`'s own, `split` wins and `tree` is dropped.

## 4. Steps

Each is one pull request (step 2 several) with no behavior change for two panes; each runs
`just lint` and `cargo test -p battleground`, and `just shot splits` must print the same
`splits race:` line.

1. **Teach the harness the view writes, then pin today's routing.** The harness has no `State`
   (`src/canvas/harness.rs:24-31`): `save_camera_soon` and `write_camera` return at once
   (`hosts.rs:312`, `:342`), `on_quit` writes nothing, `create_project` stops before the callback
   that picks its pane (`projects.rs:317-323`, `:332-339`), and there is no scroll, pinch or drop
   helper. So first, under `cfg(test)`: record camera and quit writes as `Unsent::View` (as
   `save_split` and `save_prefs` do); start the camera timer and let a test advance the clock;
   answer `create_project` as the core would; add scroll, pinch and drop helpers (gpui's
   `simulate_event`). Then tests in `tests/panes.rs`: scroll and pinch over the other pane move
   its camera and not the keyboard; a drop there moves the keyboard; output seen only there asks for a frame; a camera
   timer or new project started in one pane lands there after the keyboard moves; a project
   deleted while shown in both; glides in the other pane survive a sync; closing pane 1 writes the top-level
   keys; quit writes each moved camera. **Proves:** which pane each route acts on and which
   `bg-view` key it would write. **Not:** that the core accepts the write, or quit's timing under
   gpui's quit timeout; those stay unproved by step 1 and are checked by use (the `splits` scene
   never quits and does not report a refused write).
2. **Hold `PaneState` for real, one field group per pull request.** Moving a field into
   `self.pane` breaks all its uses at once (about 680 in about 50 files for all 18), so it cannot
   go file by file: add `pane: PaneState` with one group (say `camera`, `flight`), move its uses,
   drop its lines from `swap_pane`, then the next group (project; panels; regions and selection;
   glides and save marks; `hud_rect`; `board.open`). The last makes `swap_pane` one swap, changes
   rule 7 of [app.md](../architecture/app.md) and the per-pane rule in [AGENTS.md](../../AGENTS.md)
   to "if it can differ per pane, it goes in `PaneState`", and deletes item 6.1's test
   ([#107](https://github.com/nickdichev/battleground/pull/107)), which guards scan R6 until then.
   Proof: all of `src/canvas/tests/` (dashboard too, for the HUD and the machine canvas).
3. **Pane ids and a list:** `others: Vec<PaneState>`, `keyboard: PaneId`, `on_pane(PaneId)`, the
   "first, then second" loops as loops; `second_active`/`keyboard_second` gone. Proof: tests as
   above, plus `on_pane` on a closed pane is `None`; `tests/panes.rs` reads panes by position
   (its `split()` helper and the eight `keyboard_second` checks), as does `scenes/panes.rs`.
4. **The layout tree:** `Split { dir, ratio }` becomes the tree; `layout`, `pane_at`, drawing
   and divider drags go through it. Proof: the two unit tests in `splits.rs` pass unchanged,
   because `layout(dir, ratio, size)` stays as the helper the tree calls for each split; new unit
   tests for a three-pane tree (rectangles tile the window, minimum size).
5. **Save and load N:** section 3's shape. Proof: a harness test starting from a three-pane
   `bg-view` (`Scene::view`) gets three panes and writes the same view back
   (`Harness::written_view`); the `splits2` part of `the_splits_scene` passes on today's shape.
6. **Turn it on** (after question 2): the keys, palette, help and the decisions above, a test for
   three. The only step that changes what the user sees.

## 5. Questions for the owner

1. **Which layouts?** (a) any mix, a split tree; (b) one row or one column of panes.
   **Recommend (a)**: no later migration, and ⌘D keeps one meaning.
2. **What do ⌘D / ⌘⇧D do when already split?** (a) Split the keyboard's pane again, that way.
   This changes today's two panes: ⌘⇧D no longer turns a side-by-side split to stacked
   (`tests/panes.rs:119-123` checks that it does, and changes); close and split the other way
   instead. (b) Keep today's turn, and add a new key to split again. Either way ⌘[ ⌘] become
   previous/next pane, without wrapping (as today). **Recommend (a)**: one rule, no new chrome.
3. **Sidebar and minimap with three or four panes:** (a) each pane keeps its own, as today;
   (b) one sidebar for the window, acting on the keyboard's pane. **Recommend (a) for now**: it is
   today's behavior and each can already be hidden (⌘\); revisit once three panes are in use.
4. **An older app on the same computer erases panes 3 and up** (section 3). (a) Accept it: the
   window comes back with two panes, and every computer is updated together from one Nix pin;
   (b) keep panes 3+ in a new top-level `bg-view` key that older apps never write, used only while
   its copy of the root `dir`/`ratio` and of pane 2 still matches `split`. **Recommend (a)**: cheap
   and honest; (b) adds a consistency check for a case that should be rare.

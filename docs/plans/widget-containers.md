# Plan: widgets as containers

Checked against `main` at `089aad9`. **Status: built.** All four steps
are built: 1 (the frame is the node), 2 (`items` in the state crate), 3
(pins in the app) and 4 (loose decisions and deploy targets, which the
owner chose to build). The design and its reasons are in
[design/sources.md, "Widgets as containers"](../design/sources.md#widgets-as-containers);
this is the order of work.

## Goal

A source widget and the things in it are moved, selected, lassoed,
arranged and resized with the same gestures and the same code as
terminals, cards and workspaces.

## The idea

A widget is a workspace whose members come from a filter. Its node is
its whole frame. Its items are automatic until the user moves one; then
that item keeps its place.

## Decisions already made

| Question | Decision |
|---|---|
| What is the widget's node? | Its whole frame, not its header strip |
| How is a widget grabbed and selected? | By its header strip, as a workspace is by its label. Its body is canvas |
| May an item keep a place inside its widget? | Yes, every kind: dropped inside the frame, it is pinned there |
| An item dropped outside the frame | Placed on its own, as an agent already was. Decisions and deploy targets got this in step 4 (before it, they went back to their slot); a deployment still goes back beside its target |
| Where is a pin stored? | In `items` on the widget's entry, keyed by the item's path, as an offset from the widget's corner |
| How many pins? | At most 200 per widget; the oldest is dropped |
| A pin whose thing is not listed | Kept, not drawn |
| Runs | Never saved, as now |

## Decisions that were open

The owner answered the first three as proposed (2027-01-02), and step 3
built them so. The owner then chose to build the last (step 4).

| Question | Proposal | Needed by |
|---|---|---|
| Does the flow route around pinned items? | No. A pinned item leaves the flow and the rest close the gap. Later, if it hurts | 3 |
| May a frame be shorter than its lowest pin? | No: the minimum height covers the flow and every pin | 3 |
| Does a pinned agent stretch its cluster's box? | No: it is left out of the box | 3 |
| Should "loose" decisions and deploy targets exist at all? | Yes, but last, and only if steps 1 to 3 leave the owner wanting it | 4 |

## What is there to build on

| Piece | Fact |
|---|---|
| The drag path | Source nodes already go through `Drag::Node` and `Drag::Group`; only the drop differs (`save_layout` → `fleet_save`) |
| Offsets | Items are already placed as offsets from the widget's corner (`fleet.item_offsets`, `size_fleet_nodes`), so a moving widget carries them with no new code |
| `Node::auto`, `auto_at`, `hold_until` | "Placed automatically until moved" and "my write is in flight" exist for terminals |
| `State::place` | Copies the whole entry, so a new field on a widget's entry survives a move, also one made by an older client |
| `LayoutChange::Extent`, `Filter` | The pattern for a widget-only layout change (`crates/state/src/state.rs`) |
| The frame's drawing | Drawn under the nodes from `widget_rect` (`fleetviz.rs`), so changing what the node's size means does not move pixels by itself |
| Tests | There is no headless harness for the app (`docs/testing.md`, item 4). Each step therefore puts its rule in a pure function with unit tests, and proves the gesture in a scene |

## Steps

Each step is one pull request from its own worktree, in this order.

### 1. The frame is the node (built)

No format change. No behavior the documents can see.

- `layout_widgets` sets the header node's `size` to the frame. `Inst.size`
  goes; `widget_rect` reads the node.
- `zone()`: on a widget, the strip is `Header`, the corner (`CORNER`) is
  `Grip`. `node_at` does not hit a widget's body, so a click there pans,
  starts the wand or starts a lasso, as it does today.
- `Drag::Resize` on a widget reflows it while dragging (what
  `resize_widget_to` does) and mouse-up writes `Extent` (`save_widget_size`),
  only if the corner moved. The size asked for lives in the drag
  (`Resize { asked }`), not in `Node::user_sized`.
  `Drag::WidgetResize`, `widget_grip_at`, `save_widget_extent` and
  `fleet.resizing` are deleted.
- `select_in_lasso` and the wand test a widget by its strip, not its
  frame (the rule workspaces have). Arrange, `selection_bounds`,
  `fit_after_drop` and workspace fitting use the frame, which is now
  simply the node's size.
- Clicking a widget's header brings its items to the front with it.
- Anything that reads a widget node's height as `LABEL_H` (the sidebar,
  ⌘K "Go to widget", `free_widget_spot`, the camera flight) is checked.

Tests: unit tests for the strip-or-frame rule as a pure function. Harness
tests (`src/canvas/tests/widgets.rs`): two widgets arranged in a row or a
column do not overlap; a workspace with a widget dropped in grows to the
frame; a resize from the corner keeps the selection; a click on the
corner writes nothing; a resize dropped midway leaves the next move a
move; a node drawn over the corner wins the click.

### 2. `items` in the state crate (built)

After nothing; can run beside step 1.

- `Entry::parse` reads `items`: an object of `{x, y, at}`, positions
  clamped, a malformed pin skipped (not the whole entry), at most 200.
- `LayoutChange::ItemAt { path, at: Option<(f64, f64)> }` and
  `LayoutChange::ItemsCleared`, edited in place and safe to apply twice.
  `ItemAt` refuses a path with an empty segment, and drops the oldest pin
  by `at` when it would pass 200.
- `Layout` (`crates/state/src/canvas.rs`) carries the pins to the app,
  beside `w`, `h` and `filter`.

Tests: unit tests beside the other layout changes (twice-applied, the
cap, a malformed pin, fields of a newer client kept). In
`crates/state/tests/local.rs`: a pin survives `place` to another region.

### 3. Pins in the app (built)

After 1 and 2. Built as below, with one change: the gestures are proved
by harness tests (`src/canvas/tests/pins.rs`), not a `widget-pins`
scene. The harness pins an agent, a decision and a deploy card, opens
the canvas again from documents holding those pins, drags the widget,
lassoes three items and arranges them in a row, and resets; the round
trip of the pins through a real core is already `crates/state/tests/local.rs`.
`drop_rule` takes where the item landed as `Landed` (inside its frame,
on another widget of its source, elsewhere) rather than a bool, so an
item dropped on a sibling widget goes back to its slot.

- One pure function decides a drop, with the table from the design note
  as its unit tests:
  `drop_rule(what, in_widget, inside_its_frame, loose, widget_moving) -> Drop`.
  `fleet_save` becomes: ask it, then do the one write it names.
- `layout_widgets` gives a pinned item its pin instead of a slot and
  leaves it out of the flow (`lay_fleet`, `lay_desk`, `lay_deploys` take
  the pinned paths as they take `placed` today).
- `selection_movers` leaves out an item whose widget is selected.
  Arranging items pins each, as one write of several `ItemAt`.
- ⋯ on a widget: "Reset layout". ⋯ on a pinned item: "Back to its slot".
- A pin is held (`hold_until`) until its write lands, and it places a
  stand-in first, as a resize does (`write_widget`).
- The open decisions above (frame height, cluster boxes) are built as
  answered.

Tests: `drop_rule` unit tests; flow tests that a pinned path is left out.
A new scene, `widget-pins`: pin an agent, a decision and a deploy card;
restart against the same core and they are where they were; drag the
widget and they follow; lasso three items and arrange them in a row;
Reset layout puts all back.

### 4. Loose decisions and deploy targets (built)

After 3; the owner chose to build it. Built as below, with two choices
made on the way: a **deployment** dragged out still goes back beside its
target (`Why::Deployment`: it is shown only while it runs, like a run,
so an entry of its own would outlive it), and dropped on **another**
widget of its source an item still goes back to its slot
(`Landed::OnAnother`, as step 3 built it; a loose item dropped on any
widget of its source rejoins). No `widget-pins` scene: harness tests, as
in step 3.

- The app draws an `item/…` and a `target/…` entry outside a widget, at
  its corner, with the size, body, title and colour it has in a widget
  (`widgets::loose_size`, `look_of_loose_cards`); kept, as a loose agent
  is, when its source stops listing it.
- The widgets of that source leave it out (`lay_desk`, `lay_deploys`
  take `fleet.placed`, as `lay_fleet` does; a loose target's deployments
  stay in its row); dropping it on one removes the entry. `drop_rule`
  loses its "goes back to its slot" arm for decisions and targets
  (`What::Deploy` is split into `Target` and `Deployment`).
- `bgr` is not changed: it addresses source nodes, not where they are
  drawn. No state-crate format change: the entry is the one an agent
  placed on its own already had.

Tests: `drop_rule`'s table; a flow test that a loose decision leaves the
desk flow and its count; harness tests in `src/canvas/tests/pins.rs`: a
decision and a deploy target each dragged out (placed, left out of their
widget, the same after opening again from the documents) and back (entry
removed, back in the flow); a pinned decision dragged out loses its pin;
a deployment dragged out goes back.

### 5. Docs

In each pull request, not at the end: `docs/design/sources.md` (move
what was built from "Widgets as containers" into "Widgets", mark the
rest), `docs/architecture/app.md` (the drag kinds, where a drop is
decided), `docs/architecture/state-layer.md` (`items`).

## Checks for every step

`just lint`; `cargo test -p battleground-state` (steps 2 and 3);
`cargo test -p battleground` and `just shot widgets` (steps 1, 3, 4;
on the Mac); `just shot widget-pins` (steps 3, 4; not made: both steps
proved it by harness tests instead). Each pull request says
what was run and what it printed, and that no test printed `skipped:`.

## Risks

- **Step 1 touches hit-testing**, which every gesture goes through. It is
  kept free of format and drop changes so it can be reverted alone.
- **The app cannot be built or run on the Linux machine** this plan was
  written on (`cargo build` for the app needs aarch64-darwin). Steps 1, 3
  and 4 must be built and their scenes run on the Mac.
- **Pins and a changing fleet.** A pin is by path, so an agent that is
  renamed at its source loses its pin (it is a different node). Accepted.
- **Two nodes for one thing.** A thing in two widgets has two nodes and
  may be pinned in each; the pins are per widget, so they do not fight.

## Later

- A flow that routes around pins.
- A widget inside a widget's frame, or a terminal pinned into a widget:
  not planned. A widget holds only things its source sent.

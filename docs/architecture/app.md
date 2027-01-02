# The app (`src/`)

A single-window macOS program. It draws the canvas with gpui (Zed's GPU UI
library) and emulates each terminal with libghostty-vt (Ghostty's VT core).
Terminals do not run inside the app: they run in herdr-core, and the app
attaches to them.

## Files

| File | Job |
|---|---|
| `src/main.rs` | Starts gpui, opens one window holding one `CanvasView`, binds ⌘Q, hosts the screenshot runners |
| `src/isolation.rs` | The screenshot build's guard: whether the environment names an isolated core and config (built for tests and the `screenshot` feature) |
| `src/canvas.rs` | The module list and the imports the view files share (`use super::*`); nothing else |
| `src/canvas/model.rs` | The view's data: `Node`, `NodeKind`, `Key`, `Saved`, `Region`, `Drag`, the `CanvasView` struct, its constructors and lookups (`node_at`, `zone`, `typing_terminal`) |
| `src/canvas/render.rs` | Drawing: the `Render` impl, `render_pane`, `render_node`, `render_region`, envelopes, links, the dot grid |
| `src/canvas/input_mouse.rs` | Mouse, scroll and pinch: `on_mouse_down`, `on_mouse_move`, `on_mouse_up`, `on_scroll` |
| `src/canvas/input_keys.rs` | Keyboard and IME: `on_key_down`, camera and clipboard hotkeys, `TerminalInput` |
| `src/canvas/scenes.rs`, `src/canvas/scenes/` | The screenshot scenes (`screenshot` feature only): `scene_step` picks the family file that runs the scene |
| `src/canvas/*.rs` | the feature files, each an `impl CanvasView` block for one feature (table below), and `harness.rs`, `scenes.rs`, `tests.rs` |
| `src/terminal.rs` | One terminal: libghostty-vt state, key/mouse/paste encoding, selection, building a `TermFrame`, painting it |
| `src/terminal/golden.rs` | Tests only: the frame goldens. `dump(frame)` prints a `TermFrame` as text; `insta` snapshots of offline terminals are in `src/terminal/snapshots/`, the raw byte streams they replay in `src/terminal/recordings/` |
| `src/kitty.rs` | Kitty graphics protocol images to gpui images |
| `src/camera.rs` | World ↔ screen maths, animated jumps. `screen = (world − pos) × zoom`, zoom 0.1–4.0 |
| `src/remote.rs` | Config hosts to hc machines (`HostPlan`), `HcPty` (an hc terminal seen as a PTY), `clean` for untrusted text |
| `src/pty.rs` | `PtyBackend` trait; `Offline` (no program behind the terminal: `TerminalSession::offline`, for `BG_STRESS` and unit tests) |
| `src/theme.rs` | The color scheme as a global swapped at runtime (`theme::t()`); a test can pin the built-in default for its own thread (`pin_default_for_test`) |
| `src/ui/` | Small pieces shared by menus and lists. `confirm.rs`: the one confirm rule (`needs_confirm`) and the armed-action type (`Confirm`) |
| `src/settings.rs` | Loads `config.kdl` once into a static; under `cfg(test)` each test thread has its own settings, every one its default unless the test writes a file of its own (`write_file_for_test`), whoever runs the tests |
| `nix/launcher.c` | The `.app` bundle's executable: adds Nix profile dirs to `PATH`, then `execv`s the real binary |

`src/canvas/` by feature:

| Module | Job |
|---|---|
| `hosts.rs`, `hosts_attach.rs`, `hosts_create.rs`, `hosts_keys.rs` | Plan item 6.3: `hosts.rs` is the connection to herdr-core, the change-event loop, machines, the camera and prefs writes, and the small lookups and pure decision functions other files use; `hosts_attach.rs` attaches terminals and handles their output; `hosts_create.rs` makes terminals, agents, browsers and cards; `hosts_keys.rs` has the ⌘ hotkeys and what they do to a terminal (seen, dismiss, resume, close) |
| `transfer.rs` | ⌘V of an image or copied files: sends them beside the terminal (`terminal.put`) and pastes their paths |
| `sync.rs` | Rebuilds nodes and regions from `State::canvas()`; writes moves and resizes back |
| `writes.rs` | Ordered write lanes, in-flight counting, quit-waits-for-writes |
| `panics.rs` | The "something broke, restart" note after a panic |
| `splits.rs` | Two canvases in one window |
| `projects.rs`, `workspaces.rs` | Projects (one canvas each) and regions |
| `fleet.rs`, `fleetviz.rs` | Sources: connect, follow updates, place widgets; drawing of agents, runs, HUD, toasts |
| `desk.rs`, `deploys.rs`, `deploys_act.rs` | agent-desk decision cards; deploy-control cards and their press-twice buttons |
| `machines.rs` | The per-machine board and CPU/memory sampling |
| `panels.rs`, `sidefold.rs`, `sidemenu.rs`, `sideorder.rs` | Sidebar and minimap |
| `palette.rs`, `nodemenu.rs` | ⌘K palette; a node's ⋯ menu |
| `choose.rs` | Lists opened from ⌘K or a menu: Add widget… (a source, then "Everything", the filters its widgets already show, or "Type a filter…") and Start agent… / Start orchestrator… (the machines, then the prompt). One `Chooser` holds the lists opened, Esc going back one; a choice that needs text opens the palette's ask line with the `Pick` so far (`Palette::then`), and Enter hands both to `chosen_with_text` |
| `ask.rs` | ⌘K → "Ask agent…": rows of askable agents per connected fleet source (`<agent> · <machine>`), the ask line, `enqueue_job`, and following the reply's `job_id` to its run (opened pinned, flown to once; forgotten after 15 min or on refusal). Pending asks live in `Fleet::asks` (the view's, not a pane's). The run node (`fleetviz.rs`) draws the run's `answer` under the trace, cleaned per line |
| `cards.rs`, `cardedit.rs` | Cards |
| `arrange.rs`, `sizes.rs`, `nav.rs` | Multi-select and snapping; sizing; ⌥hjkl and ⌘1–9 |
| `attention.rs` | The "needs you" queue and ⌘J |
| `windows.rs`, `settings.rs`, `appearance.rs` | Minimize/maximize/text size, the ⌘, overlay, scheme picker |
| `harness.rs`, `tests.rs`, `tests/` | Tests only: the headless harness (`CanvasView::for_test`: the view in gpui's test platform with no core) and the tests on it, one file per feature ([../testing.md](../testing.md#writing-a-harness-test)) |

## Threads and flow

```mermaid
flowchart LR
  subgraph main["gpui main thread (all of CanvasView)"]
    IN[mouse / key / IME] --> CV[CanvasView]
    CV --> R[render]
    CV --> TS["TerminalSession (libghostty, main thread only)"]
    TS --> F[TermFrame: plain data] --> R
  end
  subgraph bg["gpui background executor"]
    RUN["run / run_write futures"]
  end
  WT["write_thread: an OS thread per layout write"]
  HC[(herdr-core)]
  SRC[(sources)]
  CV -- spawn --> RUN -- callback --> CV
  CV --> WT -- refusals --> CV
  RUN <--> HC
  WT <--> HC
  HC -- "Change events, terminal output" --> CV
  TS -- "HcPty write / resize" --> HC
  SRC -- updates --> CV
  CV -- actions --> SRC
```

### Start-up

1. `main` opens the window and creates `CanvasView::new`.
2. `new` builds the view with nothing started (`bare`: every field at its
   start value; the headless tests build on it, `for_test`), then `start`
   shows the config's first problem and calls `init_hosts`, `init_fleet`
   and the watchers.
3. `connect` opens the one connection to this machine's core and retries
   every 3 s on failure.
4. `connected` lists this machine's terminals (so they can be shown before
   the documents are read), adds configured hosts as hc machines, starts
   resource sampling and starts `State::watch` with the relay on
   (`Options::relay`: the app is the one client that keeps every machine's
   `bg-sync` the same; [state-layer.md](state-layer.md#the-relay)).
   On a core that took the connection but stops answering, `State::watch`
   fails within its timeouts instead of hanging, and is tried again every
   3 s ([state-layer.md](state-layer.md#three-kinds-of-client)).
5. `watching` stores the `State`, spawns the change-event loop, reads the
   `bg-view` document (camera, panels, theme, sources switched off).
6. Sources start after `bg-view` is read, or after 3 s without it.

### How a terminal gets its bytes and draws

1. `sync_canvas` creates a `Placeholder` node for each terminal entry;
   `attach_missing` calls `attach` for every live one not yet attached.
2. `attach` runs `Client::attach(addr, cols, rows)` in the background.
3. `attached` wraps the hc terminal in `HcPty` and builds a
   `TerminalSession` with `answer_queries = false` (herdr-core's own emulator
   answers VT queries; answering here too would double the replies).
4. A foreground task loops on `term.recv()`, batches up to 256 outputs and
   calls `on_output`, which feeds libghostty and handles `Restored`,
   `LinkLost`/`LinkBack`, `Resize` and `Ended`, then asks for a redraw. It asks
   for none when the batch was only data, the terminal's title did not change
   and its body is drawn in neither split (off screen, minimized, behind a
   maximized node, under a machine canvas, or on another project:
   `output_needs_frame`). A terminal that comes back into view is drawn from
   its current state: its `dirty` flag stays set until `frame()` runs.
5. On the next frame `render_node` calls `frame()`. If the session is dirty,
   `build_frame` walks libghostty's render state into a `TermFrame`: text
   segments, runs (color and attributes: bold, italic, faint, underline
   style, strikethrough, invisible), background spans, cursor, images, and
   no libghostty handles.
6. The frame moves into a gpui paint closure that calls
   `terminal::paint_frame`. Bold and italic pick the face, faint dims the
   text color, invisible text is shaped but not drawn. `paint_frame` draws
   every underline and strikethrough itself, as bars (gpui's wave for a
   curly one), worked out in device pixels so each stays inside its row and
   its run at any cell size (`run_style`, `drawn_lines`, `run_lines`).
   Below a 6 px on-screen font it paints one colored block per word instead
   of glyphs.

   Sessions live in `CanvasView::terminals` (`src/canvas/sessions.rs`), keyed
   by node id; `remove_node` drops a node's session with it, and attaching
   again replaces it. Dropping a session drops its Kitty images, and gpui
   (0.3.0) frees the atlas tiles of an image whose last `Arc` is gone by
   itself, after every effect flush (`reap_dropped_images`).

### Input

- Handlers are registered on the root element in `render`: key down, a
  capture-phase mouse down (to hand the keyboard to the other split first),
  mouse down/move/up, scroll, pinch.
- `on_key_down` is a priority chain: palette, project naming, sidebar
  rename, sidebar menu, card edit, node menu, machine board filter, ⌘L,
  overlays, camera keys, ⌘ shortcuts, navigation, desk card keys, and last
  the terminal.
- Keys reach a terminal two ways. Non-text keys go through
  `TerminalSession::key_down` and libghostty's encoder. Plain printable keys
  are declined there on purpose and arrive a moment later through gpui's text
  input handler as `commit_text`. That detour is what makes dead keys and IME
  composition work.
- Mouse positions go screen → split-local → world → grid-local before they
  reach a terminal.
- **Hit-testing** (`src/canvas/model.rs`): `node_at` finds the topmost shown node
  under a point (the end of `self.nodes` is the top), and `zone` says
  which part of it was hit: `Header` (grab, ⇧-click, right-click for its
  menu), `Grip` (the bottom-right corner of a terminal, a card or a
  source widget) or `Body`. A source widget's node is its whole frame,
  but only its header strip (`Header`) and its corner (`Grip`) are it:
  its body is canvas, so `node_at` passes through it to the items in it
  or to empty canvas (`widgets::part_at`, a pure function with unit
  tests). Its corner grip is drawn under every node, so any other node
  over it (a terminal, a card, an item) wins the click whatever the node
  order; its strip hits in node order. A click that hits no node tries a workspace's label or corner
  (`region_handle_at`), then starts a lasso (⌥), the wand or a pan.
  Clicking a node brings it to the front; a widget brings its items with
  it. The lasso and the wand test a workspace and a widget by their
  strips (`pick_size`), everything else by its whole size; arrange,
  `selection_bounds` and workspace fitting use the whole size.
- **Drag kinds** (`Drag`, set on mouse-down, moved on mouse-move, saved
  on mouse-up): `Node` (a header; a locked orchestrator's workers ride
  along), `Group` (the selection, and what is in selected workspaces),
  `Resize` (a `Grip`: a terminal reflows to a grid, a card takes any
  size, a source widget reflows its contents to the frame: the size its
  corner asks for is kept in the drag, `Resize { asked }`, set only once
  it moves, and mouse-up passes it to `save_widget_size`, which writes
  `Extent`, the height as asked so the frame can shrink back; a click on
  the corner, or a drag dropped midway, writes nothing), `Region` and `RegionResize` (a workspace's label and corner),
  `Lasso`, `Wand`, `Pan`, `Terminal` (a button held in a terminal's
  grid), `Minimap` and `Divider`. Dropped nodes are saved by
  `save_layout` (several at once, a group's drop or an arrangement's
  landing, by `save_layouts`), and `fit_after_drop` grows the workspace
  each lands in. `Group` and an arrangement leave out an item whose
  widget moves with it (`riding_items`): it rides on its widget.
- **Where a source node's drop is decided:** `save_layout` hands a source
  node to `fleet_save` (`src/canvas/fleet.rs`), which asks one pure
  function, `widgets::drop_rule(what, in_widget, landed, loose,
  widget_moving) -> Drop`, and makes the one write it names: a widget's
  place; an item dropped inside its widget's frame pinned there
  (`ItemAt` on the widget's entry, by `write_pins`, one write per widget
  for all the pins `save_layouts` gathered); an agent, a decision or a
  deploy target dragged out placed on its own (`State::place` of its own
  entry, `s/<source>/<path>`, at an agent's middle or a card's corner,
  in the workspace its middle is in; its pin taken out), or one placed on
  its own dropped back on a widget of its source unplaced (`unplace`,
  which ⋯ → Back in its widgets and its ⌘K entry also call, through
  `back_in_widgets`; inside
  `save_layouts`, the source nodes are rebuilt once after the last node,
  so the ones not saved yet are not put back in their slots first);
  nothing for a run, an item its widget carries, or a deployment dragged
  out or any item dropped on another widget of its source (back to its
  slot, said on the status line). The table is
  [design/sources.md, "What `fleet_save` does"](../design/sources.md#what-fleet_save-does).
  `layout_widgets` gives a pinned item its pin instead of a slot
  (`pin_drawn`), and keeps a held item's offset while its pin is on its
  way. The flows (`lay_fleet`, `lay_desk`, `lay_deploys`) leave out what
  is placed on its own (`fleet.placed`); `sync_fleet_nodes` keeps a node
  for each such entry, drawn by the same body as in a widget, with the
  size (`widgets::loose_size`), title and colour (`look_of_loose_cards`)
  it has there; a decision decided while on its own is faint, with its
  state in its title (`desk::decided_word`) and in its body
  (`desk::decided_text`).
- The clipboard belongs to this Mac. ⌘C copies the selection and ⌘V pastes
  text. ⌘V of an image, or of files copied in Finder, sends them beside the
  terminal on its machine (`Client::put`, at most 8 MB each) and pastes
  the paths that come back, if the terminal still has the keyboard by
  then (`src/canvas/transfer.rs`); files pasted into a terminal on this
  computer are only named. Files dropped from Finder on a terminal give
  it the keyboard and are pasted the same way (`on_file_drop`). The
  `clipboard` scene checks all of this in the running app. A program copies with OSC 52 (or iTerm2's OSC 1337 Copy, Kitty's
  OSC 5522), which arrives in the terminal's output from any machine:
  libghostty hands it to `OnClipboardWrite` in `src/terminal.rs`, and
  `on_output` writes the clipboard from `take_copy`. Only the terminal with
  keyboard focus may copy; another one's attempt is dropped and named in
  the status line. A program can never read or clear the clipboard.
- Files come the other way on an offer. `bgr offer` writes the label
  `bg.offer` on its own terminal; while that program runs, the header
  shows a chip (`↓ name · size`). Its click (`fetch_offer` in
  `src/canvas/transfer.rs`) reads each file through `machine.exec` in 4 MB
  pieces (`Client::file_piece`) into a hidden file in `~/Downloads`,
  checks it against the machine's own `cksum`, gives it its name without
  ever replacing a file, and clears the label. The label is only data:
  nothing is read before the click. The `offer` scene checks this in the
  running app. The decisions behind all of this are in
  [../plans/clipboard-and-files.md](../plans/clipboard-and-files.md).

### Writing changes back

- A user edit changes the `Node` at once. `save_layout` then diffs each node
  against `Node.saved` (what the documents last said) and sends only what
  differs.
- Every write goes through a **lane**, a string key per node, card, region,
  terminal or the view (`n:<key>`, `c:<machine>:<n>`, `r:<machine>:<id>`,
  `t:<addr>`, `view`, `layout-flush`). A write starts only when earlier
  writes on its lanes have finished, so a resize cannot overtake the move
  before it.
- While a write is out, the node is held for 3 s so the documents do not
  snap it back. If the write is refused, the hold is released and the
  documents win. A widget's frame, filter and pins are also drawn from
  what was written (`fleet.cfg_pending`) until the read says it or the
  entry expires (6 s after a pin); a refused layout write of a widget (`Change::WriteFailed`)
  drops that entry and lays the widgets out again.
- The state layer's own debounce is switched off; the app flushes queued
  layout itself after 300 ms of quiet, so every write is counted and quit can
  wait for it.

### Quit

⌘Q and the close button flush layout and camera and wait until no writes are
in flight (a second ⌘Q quits at once). The Dock's Quit and logout bypass this:
gpui gives about 200 ms. For that case the app writes an `unsaved_at_quit`
note into `bg-view` and shows it at the next start.

### Panics

`main` installs the panic log first (`config::panics`; the file and its
format are in [cli-and-harness.md](cli-and-harness.md#panics)). Every
second `panics.rs` compares `panics::count()` with the panics already told
and, for new ones, adds a line to the note box above the status bar:
"Something broke inside Battleground (…, logged in <path>). It keeps running
but may misbehave: restart it when you can." No new chrome: it is the box
the unsaved-at-quit line uses, dismissed with OK.

When the watch thread ends by itself (`Change::Ended`, after a panic there or
when hc's event stream closes), the app says "The canvas stopped updating
(<why>); restart Battleground" in the status bar and the note, and keeps
its `State`: the `State`'s lock recovers from a panic, and writes don't go
through the watch thread, so edits, the camera and quit's flush and wait
keep working (and fail visibly as `WriteFailed` if hc is gone too).
Terminals stay attached. What others change stops showing up. It does not
read the documents again by itself: a retry could hit the same panic.

What a panic still takes down: one on the main thread (render, input,
change handling), or in a task on gpui's executor (`run`, `run_write`, the
`State` and `Client` calls they make), aborts the app, because gpui runs
those from `extern "C"` callbacks that cannot unwind. The log still gets
the entry first. A panic on a named `std::thread` (the watch thread,
hcclient's and the transport's threads, sources) ends only that thread; but
if it held a lock, the next `.lock().unwrap()` on it, anywhere, panics too,
which on the main thread or a gpui task ends the app. hcclient's locks
(its core lock in `conn.rs` among them) are taken that way; the `State`'s
one lock is not, it recovers.

## Things to know before changing it

1. **libghostty objects stay on the main thread.** They are `!Send`: the
   compiler refuses to move them to another thread. Background work hands
   results back with `this.update(cx, …)`. This is why `HcPty` uses
   `Rc`/`RefCell` and not `Arc`/`Mutex`.
2. **`TermFrame` is plain data.** Never put a libghostty handle in it.
3. **Pick the right runner.** `run` does work off the main thread and calls
   back. Anything that changes documents must use `run_write` or
   `write_thread` with the right lanes, or quit will not wait for it and
   ordering is lost.
4. **Submodules reach every field.** `canvas/*.rs` are child modules of
   `canvas.rs`. `CanvasView`'s fields and the methods called across siblings
   are `pub(super)`, which is the whole `canvas` module tree and nothing wider. Nothing but care keeps features apart.
5. **A new user-editable property goes in three places:** `Saved`,
   `sync_node` (respecting the hold) and `save_layout`; for cards,
   `card_from_data` (free and pinned cards alike) and `card_changes`.
6. **`render` has side effects.** It syncs state, moves pinned cards, starts
   camera-save timers and records hit rectangles that input handlers read on
   the next event. The other split is drawn first on purpose, so those
   leftovers belong to the active split.
7. **Splits work by swapping fields.** With a split open, `CanvasView`'s own
   `camera`, `project`, `regions`, `selected`… belong to the active split and
   the other split's copies live in `Split::other`. `swap_pane` exchanges
   them by hand. **A new per-pane field must be added to `CanvasView`,
   `PaneState` and `swap_pane`** (the compiler refuses a `PaneState` field `swap_pane` does not name, and a test checks each pair). Use `on_pane(second, |v| …)` to act on a
   given split.
8. **Two identities.** Node **id** (a stable counter, never reused; also the
   key of its terminal session in `terminals`) and node **index** into
   `self.nodes` (changes: clicking a node moves it to the end, which is also
   the z-order). `Drag` variants hold indices;
   `selected`, pins and glides hold ids.
9. **Set `canvas_dirty`** when records, cards, machines or documents change.
10. **Clean untrusted text** with `remote::clean` before showing it.
11. **`theme::t()` leaks on purpose.** Each scheme switch leaks the old
    scheme so earlier `&'static` references stay valid. Do not free it.
12. **The config is read once.** A config change needs a restart.
13. **Which terminals are shown:** those labelled `bg=1`, plus anything they
    started, at any depth.
14. **Closing is destructive, so it asks first.** One rule, in
    `src/ui/confirm.rs` (`needs_confirm`), for every path: the header's ×,
    a sidebar row's ×, ⋯ → Close, the selection bar's Close, ⌘W and ⌘K.
    Closing a terminal whose program is running (an agent, or a program in
    its shell), or whose foreground is unknown, opens its menu with Close
    armed ("Click again to close"); the same press again (a click, Enter or
    ⌘W) closes it, Esc or a click elsewhere cancels. A plain shell at its
    prompt (`is_bare_shell`), an exited terminal, a card (archived), a run
    and an opened deploy close at once. Deleting a card, workspace or
    project for good always asks, the same way (⌘K "Delete cards" and
    "Delete workspace" too; an archived card's × arms first). What is armed
    is the action *and* its exact targets (`Confirm`): leaving the menu's
    list or a target going away disarms it, and a key repeat (holding ⌘W or
    Enter) never confirms. Asking leaves a maximized node maximized; only
    closing it restores the canvas. A plain shell whose program ends is closed
    at once; one with a role or an agent program stays as "exited" (with its
    exit code) until closed, without a confirm (`attention::keeps_pane_when_exited`).
    `terminal on-exit="keep"` keeps every one.
15. **A card's height is not its size.** `fit_cards` grows a card, every
    frame, to hold its text at its text size (⌘= ⌘− ⌘0 and ⋯ → Text size
    work on cards as on terminals; the body scales, the header stays;
    absent, the configured `font` size). `save_layout` writes a card's size
    only when the user gave it one (its grip, the selection's sizes:
    `Node::user_sized`), never the grown height: that would become its
    minimum and the card could never shrink back (`card_changes`).
16. **A terminal's box holds its whole grid.** Its size is always
    `grid_node_size` of its grid, and nothing else may take height from its
    body: the "typed bytes may not have arrived" and "typing is off" strips
    lie over the top of the body instead of above it, since a shorter body
    would hide the grid's last rows (a fullscreen agent's prompt). The cell
    (`CanvasView::cell`) is measured again whenever the settings change
    (`remeasure_cells`, from `config_changed`), because painting always uses
    the font in use now. ⋯ → Refit and ⌘K "Refit focused terminal" repair
    one by hand (`refit_terminal`): the box fitted to its grid, and its
    program told its size again, one row shorter and back, since a resize to
    the same size sends no SIGWINCH, so it redraws everything.

Names the app depends on: hc labels `bg`, `bg.name`, `bg.role`, `bg.tags`;
`bg-view` keys `camera`, `cameras`, `minimap`, `sidebar`, `project`, `split`,
`sidebar_order`, `sidebar_fold`, `theme`, `sources_off`, `fleet_hud`, `open`,
`unsaved_at_quit`; card colors `red` = Blocked, `green` = Done, `blue` = Todo.
New terminals get `TERM=xterm-256color`, `COLORTERM=truecolor`,
`TERM_PROGRAM=battleground`.

## Environment variables

| Variable | Effect |
|---|---|
| `BG_HOSTS` | Extra ssh hosts by name, `;`-separated |
| `BG_SHOT_DIR`, `BG_SHOT_SCENE`, `BG_STRESS`, `BG_FORCE_DRAW`, `BG_SCENE_GO` | The screenshot and stress harness |
| `BG_KITTY_DEBUG`, `BG_KITTY_*` | Debugging |

`HC_*`, `XDG_*` and `BG_CONFIG` are read by the transport and config crates.

## UI components (`src/ui/`)

Small pieces every node, the sidebar and the menus draw with, so they can't
drift apart. They are plain builders that return a gpui `Div`; the caller
adds its own mouse handler, because that needs the view's `cx.listener`.

| File | What |
|---|---|
| `confirm.rs` | The "click again to …" rule for anything that ends a program or deletes for good |
| `menu.rs` | The one menu: frame, heading, rows, placement inside the window |
| `pick.rs` | A list to choose from: rows (with ▸, ✓, or faint when it can't be used), a cursor and a typed filter, and the keys every such list takes (↑↓ ⌃P ⌃N, typing, ⌫, Enter, → on ▸, Esc and ←). No drawing; `choose.rs` draws it with `menu.rs`. Also `fuzzy` and `one_line`, which ⌘K uses |
| `icon_button.rs` | The small button: ⋯, ×, –, □ |
| `chip.rs` | The chip: a short label in a small box. `Look` picks how it is drawn (`Wash`, `Plain` on node headers; `Outline`, `Solid` on desk and deploys; `Tag` in the fleet view; `Button`, `Framed` for text buttons) |
| `text.rs` | Named text sizes (`TextSize::Small` is 11 points). `.text_scaled(size, zoom)` on a node, `.text_style(size)` in the sidebar and menus |

New menus, buttons, chips and confirms use these; a new look is a new
variant there, not a local closure in a node file. A size used in several
places gets a name in `text.rs`; a one-off (a big number) may stay a literal.
`prefs.rs` and `settings.rs` do not use them yet.

## Screenshots

Built only with `--features screenshot`. With `BG_SHOT_DIR` set the window is
a pop-up and one of two runners starts:

- `BG_SHOT_SCENE=name`: `run_scene` loops `step = 0, 1, 2…` calling
  `CanvasView::scene_step(scene, step, viewport)`. Each step changes the view
  and returns `Some((shot_name, wait_ms))`, or `None` to end. After the wait
  the runner forces a draw, calls `window.render_to_image()` and saves
  `<dir>/<scene>-<step>-<name>.png`. A scene can ask for a real synthesized
  mouse drag.
- `BG_STRESS=N`: N offline terminals fed colored lines every 16 ms, with frame timing at four camera positions (the last, `stress-away`, has every terminal off screen). The feed asks for a frame by the same rule as real output.

With `BG_SHOT_DIR` set but neither `BG_SHOT_SCENE` nor `BG_STRESS`, the app
prints an error and exits with code 2 before it opens the window.

With `BG_SHOT_DIR` set, `main` also refuses (code 2, before gpui starts and
so before anything connects) unless the environment names an isolated core
and a config made for the run: `isolation::check` in `src/isolation.rs`, documented there and in
[../development.md](../development.md).

There are 30 scenes, one file per family in `src/canvas/scenes/`
(`scene_step` in `scenes.rs` passes each scene to its family's `match (scene,
step)`). They print reports to stderr; **nothing is asserted**. Scenes create
and delete real projects, terminals and cards, so they must run against an
isolated core: `just shot <scene>` makes one.

The headless tests (`src/canvas/harness.rs`, `src/canvas/tests/`) are where
scenes go to assert (`tests/nav.rs`, `layout`, `sidebar`, `panes`, `nodes`, `focus`, `dashboard`, `sources`, `looks`, `io`, `lifecycle`: scenes ported; every
scene's fate: [../testing.md](../testing.md#the-scenes)). They need no
core and run in `cargo test -p battleground`; see
[../testing.md](../testing.md#writing-a-harness-test).

## Platform

- aarch64-darwin only. gpui draws with Metal; shaders compile at start
  (`runtime_shaders`), so the build needs no Xcode `metal` tool.
- A Finder-launched app gets only the system `PATH`; `launcher.c` adds the
  Nix profile paths so `hc` and `bgr` are found. It is compiled C because
  macOS treats a bundle whose executable is a script as an Intel app.
- `bgr` is expected beside the app binary; its folder is added to each local
  terminal's `PATH`.

## Where the size is

`CanvasView` has about 95 fields. Plan item 6.2 split the old `src/canvas.rs`
(2,300 lines) with no behavior change; one type, several `impl CanvasView`
blocks in different files:

| File | Lines | Takes |
|---|---|---|
| `canvas.rs` | 78 | The module list and the shared imports |
| `canvas/model.rs` | 947 | Data types, the struct, constructors, lookups |
| `canvas/render.rs` | 663 | Drawing |
| `canvas/input_mouse.rs` | 496 | Mouse, scroll, pinch |
| `canvas/input_keys.rs` | 261 | Keys, IME |

The scenes are out already (`canvas/scenes/`, plan item 5.7).
`hosts.rs` (2,206 lines) was split the same way in plan item 6.3, again with no
behavior change:

| File | Lines | Takes |
|---|---|---|
| `canvas/hosts.rs` | 1,039 | Connection and events; the machine rows; camera, prefs and quit writes; the lookups (`record_of`, `term_name`…) and the pure decision functions other files reach as `hosts::…` (`takes_keys`, `on_screen`, `card_color`…) |
| `canvas/hosts_attach.rs` | 381 | Attach, the first paint, output, `body_seen`, the grid asked for; `output_needs_frame` |
| `canvas/hosts_create.rs` | 610 | Shells, agents, browsers, cards; placing and focusing what was made; the machine a new thing goes on |
| `canvas/hosts_keys.rs` | 228 | ⌘ hotkeys; mark seen, dismiss, resume, close |

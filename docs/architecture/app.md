# The app (`src/`)

A single-window macOS program. It draws the canvas with gpui (Zed's GPU UI
library) and emulates each terminal with libghostty-vt (Ghostty's VT core).
Terminals do not run inside the app: they run in herdr-core, and the app
attaches to them.

## Files

| File | Job |
|---|---|
| `src/main.rs` | Starts gpui, opens one window holding one `CanvasView`, binds ⌘Q, hosts the screenshot runners |
| `src/canvas.rs` | The view: data model (`Node`, `NodeKind`, `Key`, `Saved`, `Region`, `Drag`), the `CanvasView` struct, mouse/keyboard/IME input, rendering, and (about half the file) the screenshot scenes |
| `src/canvas/*.rs` | 27 files, each an `impl CanvasView` block for one feature (table below) |
| `src/terminal.rs` | One terminal: libghostty-vt state, key/mouse/paste encoding, selection, building a `TermFrame`, painting it |
| `src/kitty.rs` | Kitty graphics protocol images to gpui images |
| `src/camera.rs` | World ↔ screen maths, animated jumps. `screen = (world − pos) × zoom`, zoom 0.1–4.0 |
| `src/remote.rs` | Config hosts to hc machines (`HostPlan`), `HcPty` (an hc terminal seen as a PTY), `clean` for untrusted text |
| `src/pty.rs` | `PtyBackend` trait; `LocalPty` (only for `BG_NO_DAEMON`, `BG_STRESS` and unit tests) |
| `src/theme.rs` | The color scheme as a global swapped at runtime (`theme::t()`) |
| `src/ui/` | Small pieces shared by menus and lists. `confirm.rs`: the one confirm rule (`needs_confirm`) and the armed-action type (`Confirm`) |
| `src/settings.rs` | Loads `config.kdl` once into a static |
| `src/olddaemon.rs` | First run only: counts sessions in the old daemon's database |
| `nix/launcher.c` | The `.app` bundle's executable: adds Nix profile dirs to `PATH`, then `execv`s the real binary |

`src/canvas/` by feature:

| Module | Job |
|---|---|
| `hosts.rs` | Connection to herdr-core, the change-event loop, attaching terminals, creating terminals/agents/browsers/cards, ⌘ keys |
| `sync.rs` | Rebuilds nodes and regions from `State::canvas()`; writes moves and resizes back |
| `writes.rs` | Ordered write lanes, in-flight counting, quit-waits-for-writes |
| `splits.rs` | Two canvases in one window |
| `projects.rs`, `workspaces.rs` | Projects (one canvas each) and regions |
| `fleet.rs`, `fleetviz.rs` | Sources: connect, follow updates, place widgets; drawing of agents, runs, HUD, toasts |
| `desk.rs`, `deploys.rs`, `deploys_act.rs` | agent-desk decision cards; deploy-control cards and their press-twice buttons |
| `machines.rs` | The per-machine board and CPU/memory sampling |
| `panels.rs`, `sidefold.rs`, `sidemenu.rs`, `sideorder.rs` | Sidebar and minimap |
| `palette.rs`, `nodemenu.rs` | ⌘K palette; a node's ⋯ menu |
| `cards.rs`, `cardedit.rs` | Cards |
| `arrange.rs`, `sizes.rs`, `nav.rs` | Multi-select and snapping; sizing; ⌥hjkl and ⌘1–9 |
| `attention.rs` | The "needs you" queue and ⌘J |
| `windows.rs`, `settings.rs`, `appearance.rs` | Minimize/maximize/text size, the ⌘, overlay, scheme picker |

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
2. `new` loads the config, then calls `init_hosts` (or spawns one local shell
   under `BG_NO_DAEMON`).
3. `connect` opens the one connection to this machine's core and retries
   every 3 s on failure.
4. `connected` lists this machine's terminals (so they can be shown before
   the documents are read), adds configured hosts as hc machines, starts
   resource sampling and starts `State::watch`.
5. `watching` stores the `State`, spawns the change-event loop, reads the
   `bg-view` document (camera, panels, theme, sources switched off) and runs
   the one-time import.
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
   `LinkLost`/`LinkBack`, `Resize` and `Ended`, then asks for a redraw.
5. On the next frame `render_node` calls `frame()`. If the session is dirty,
   `build_frame` walks libghostty's render state into a `TermFrame`: text
   segments, color runs, background spans, cursor, images, and no libghostty
   handles.
6. The frame moves into a gpui paint closure that calls
   `terminal::paint_frame`. Below a 6 px on-screen font it paints one colored
   block per word instead of glyphs.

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
  documents win.
- The state layer's own debounce is switched off; the app flushes queued
  layout itself after 300 ms of quiet, so every write is counted and quit can
  wait for it.

### Quit

⌘Q and the close button flush layout and camera and wait until no writes are
in flight (a second ⌘Q quits at once). The Dock's Quit and logout bypass this:
gpui gives about 200 ms. For that case the app writes an `unsaved_at_quit`
note into `bg-view` and shows it at the next start.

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
   `canvas.rs`, so they see `CanvasView`'s private fields. Methods called
   across siblings are `pub(super)`. Nothing but care keeps features apart.
5. **A new user-editable property goes in three places:** `Saved`,
   `sync_node` (respecting the hold) and `save_layout`.
6. **`render` has side effects.** It syncs state, moves pinned cards, starts
   camera-save timers and records hit rectangles that input handlers read on
   the next event. The other split is drawn first on purpose, so those
   leftovers belong to the active split.
7. **Splits work by swapping fields.** With a split open, `CanvasView`'s own
   `camera`, `project`, `regions`, `selected`… belong to the active split and
   the other split's copies live in `Split::other`. `swap_pane` exchanges
   them by hand. **A new per-pane field must be added to `CanvasView`,
   `PaneState` and `swap_pane`.** Use `on_pane(second, |v| …)` to act on a
   given split.
8. **Three identities.** Node **id** (a stable counter), node **index** into
   `self.nodes` (changes: clicking a node moves it to the end, which is also
   the z-order) and terminal **session index**. `Drag` variants hold indices;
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
    closing it restores the canvas. A terminal whose program ends is closed
    at once.

Names the app depends on: hc labels `bg`, `bg.name`, `bg.role`, `bg.tags`;
`bg-view` keys `camera`, `cameras`, `minimap`, `sidebar`, `project`, `split`,
`sidebar_order`, `sidebar_fold`, `theme`, `sources_off`, `fleet_hud`, `open`,
`unsaved_at_quit`; card colors `red` = Blocked, `green` = Done, `blue` = Todo.
New terminals get `TERM=xterm-256color`, `COLORTERM=truecolor`,
`TERM_PROGRAM=battleground`.

## Environment variables

| Variable | Effect |
|---|---|
| `BG_NO_DAEMON` | No herdr-core; one local shell as a child of the app (a dev tool; the name is from the old design) |
| `BG_HOSTS` | Extra hosts, `;`-separated |
| `BG_SHOT_DIR`, `BG_SHOT_SCENE`, `BG_STRESS`, `BG_FORCE_DRAW`, `BG_SCENE_GO` | The screenshot and stress harness |
| `BG_DEBUG_PTY`, `BG_KITTY_DEBUG`, `BG_KITTY_*` | Debugging |

`HC_*`, `XDG_*` and `BG_CONFIG` are read by the transport and config crates.

## Screenshots

Built only with `--features screenshot`. With `BG_SHOT_DIR` set the window is
a pop-up and one of three runners starts:

- `BG_SHOT_SCENE=name`: `run_scene` loops `step = 0, 1, 2…` calling
  `CanvasView::scene_step(scene, step, viewport)`. Each step changes the view
  and returns `Some((shot_name, wait_ms))`, or `None` to end. After the wait
  the runner forces a draw, calls `window.render_to_image()` and saves
  `<dir>/<scene>-<step>-<name>.png`. A scene can ask for a real synthesized
  mouse drag.
- `BG_STRESS=N`: N local terminals printing constantly, with frame timing.
- Neither: the original five-shot demo, which is stale and broken.

There are about 45 scenes in one `match (scene, step)`. They print reports to
stderr; **nothing is asserted**. Scenes create and delete real projects,
terminals and cards, so they must run against an isolated core: see
[../development.md](../development.md).

## Platform

- aarch64-darwin only. gpui draws with Metal; shaders compile at start
  (`runtime_shaders`), so the build needs no Xcode `metal` tool.
- A Finder-launched app gets only the system `PATH`; `launcher.c` adds the
  Nix profile paths so `hc` and `bgr` are found. It is compiled C because
  macOS treats a bundle whose executable is a script as an Intel app.
- `bgr` is expected beside the app binary; its folder is added to each local
  terminal's `PATH`.

## Where the size is

`src/canvas.rs` is 4,400 lines and `CanvasView` has about 95 fields. A split
that needs no behavior change (child modules keep field access):

| New file | Takes |
|---|---|
| `canvas/scenes/` (all `#[cfg(feature = "screenshot")]`) | `scene_step` and helpers, one file per scene family: about 2,240 lines, half the file |
| `canvas/model.rs` | `Node`, `NodeKind`, `Key`, `Saved`, `Region`, `Drag`, constants |
| `canvas/render.rs` | The `Render` impl, `render_pane`, `render_node`, `render_region`, painting helpers |
| `canvas/input_mouse.rs`, `canvas/input_keys.rs` | Mouse handlers; `on_key_down`, `TerminalInput` |

Scenes first: it halves the file and touches nothing in normal builds.
`hosts.rs` (1,750 lines) splits the same way into connection and events,
attach and output, creation, and keys.

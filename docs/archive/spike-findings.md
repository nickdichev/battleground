# Tech stack spike: gpui + libghostty

> **Historical (archived 2026-12-31).** Written in October 2026 about the pre-herdr-core app (the old daemon, `canvas.json`, three scenes). It is kept as a record of what was measured, not as a description of the code. For how it works now, read [docs/architecture/](../architecture/README.md).

Started 2026-10-21. Goal: find out whether **gpui** (Zed's Rust UI framework) plus
**libghostty** (Ghostty's terminal library) is a workable stack for Battleground.

Smallest proof: a gpui window with a pannable/zoomable canvas, 2 draggable cards,
1 live libghostty-backed terminal node running zsh, and one camera hotkey that
saves and recalls a viewport.

## 1. Research (as of 2026-10-21)

### gpui

- **Official crate on crates.io is stale.** `gpui` 0.2.2 was published 2025-10-22
  and nothing since. The live code is `crates/gpui` in the Zed monorepo
  (latest release tag `v0.233.10`).
- gpui is now split into `gpui` (core) and `gpui_platform` (windowing + text
  backends). Apps start with `gpui_platform::application().run(...)`.
  On macOS, `gpui_platform` needs the `font-kit` feature or text renders as blank.
- Still pre-1.0 with frequent breaking changes; needs latest stable Rust.
- macOS rendering is Metal. By default the build compiles `.metal` shaders with
  Xcode's `metal` tool. The `runtime_shaders` feature skips that and compiles
  shaders at startup, which avoids needing full Xcode inside a Nix shell.
- Ways to depend on it:
  - **Zed git repo at a release tag** (official source, but cargo clones the
    whole Zed repo, and Zed's workspace `[patch]` entries don't carry over to
    git dependents).
  - [`gpui-unofficial`](https://crates.io/crates/gpui-unofficial) (1.25.x):
    automated crates.io republish of gpui on every Zed release tag.
  - [`gpui-ce`](https://crates.io/crates/gpui-ce): community fork aimed at
    standalone apps.
  - Longbridge's [`gpui-kit` / `gpui-component`](https://github.com/longbridge/gpui-kit)
    (0.8.0, 2026-10-19): a widget library (inputs, lists, dock, etc.). It pins
    its own republish (`gpui-pre =0.3.9`). Worth adopting later for UI chrome;
    not needed for the spike.

### libghostty

"libghostty" is really two layers, and the difference decides the whole design:

| Layer | What it is | Status | Fit for Battleground |
|---|---|---|---|
| **libghostty-vt** | Terminal emulation core: VT parser, screen/scrollback state, render-state snapshots, key/mouse encoders. No renderer, no PTY, no windowing. | Usable from Zig/C/Rust; API still changing before 1.0. Core behavior is stable (it's Ghostty's own code). | **Good.** We feed it PTY bytes and draw its cells ourselves in gpui, so terminals scale/pan with the canvas like any other node. |
| **Full libghostty embedding API** (`ghostty.h`, `ghostty_surface_*`) | What Ghostty.app uses: owns the PTY, Metal renderer, draws into a native `NSView`. | Not a stable public API; tied to Ghostty's app runtime. No Rust bindings. | **Poor.** It would be a native child view over the gpui window. It can't be scaled or clipped by our canvas transform, can't sit under other nodes, and dozens of them means dozens of Metal layers. |

So "embed libghostty" in practice means **libghostty-vt as the terminal model,
gpui as the renderer**. That's the path this spike takes.

Rust bindings:
- [`libghostty-vt`](https://crates.io/crates/libghostty-vt) +
  `libghostty-vt-sys` 0.2.2 (2026-09-28), from
  [uzaaft/libghostty-rs](https://github.com/uzaaft/libghostty-rs). Made by Ghostty
  maintainers; Mitchell Hashimoto endorsed it (2026-03-28).
- The `-sys` build script fetches a pinned Ghostty commit and builds
  `libghostty-vt.a` with Zig (0.15.2 for the published 0.2.2 crate, 0.16 on main; see §2) (`GHOSTTY_SOURCE_DIR` /
  `GHOSTTY_ZIG_SYSTEM_DIR` allow offline/Nix builds). Statically linked.
- API shape: `Terminal::new(cols, rows)`, `terminal.vt_write(bytes)`,
  `on_pty_write` callback for query replies, `RenderState::update(&terminal)` →
  row/cell iterators with graphemes and styles, `KeyEncoder` for turning key
  events into bytes.
- **All handles are `!Send + !Sync`.** The terminal must live on one thread.
  For gpui that's fine: keep it on the main thread inside the view entity, and
  have a background reader thread send PTY bytes over a channel.
- Repo includes `ghostling_rs`, a ~1.4k-line single-file terminal on macroquad.
  Good reference for PTY wiring and key encoding.
- No existing gpui + libghostty integration found.

### Fallbacks if libghostty-vt doesn't work out

- **alacritty_terminal**: what Zed's own terminal uses, rendered by gpui. Proven
  combination; Zed's `terminal_view` crate is a full reference.
- **wezterm-term**: also solid, but not published to crates.io in a stable way.

## 2. Toolchain (devenv)

`devenv.nix` now provides:

- **Rust 1.98.1** via `languages.rust` (nixpkgs). gpui at Zed v0.233.10 needs ≥1.94.
- **Zig 0.15.2** (`pkgs.zig_0_15`). Gotcha: the published `libghostty-vt-sys`
  0.2.2 pins a Ghostty commit that requires exactly Zig 0.15.2. With 0.16 the
  build fails (`Your Zig version v0.16.0 does not meet the required build
  version of v0.15.2`). libghostty-rs `main` has moved to 0.16, so bump the
  crate and Zig together.
- **apple-sdk_15** (macOS 15.5 SDK) for Metal/AppKit/CoreText. Full Xcode is
  **not** needed, because gpui is built with `runtime_shaders`.

`devenv shell` works. A cold `cargo build` takes about 80 s on an M4 Pro, plus
about 35 s for the Zig build of libghostty-vt. The libghostty build clones the
pinned Ghostty source over the network on first build. For hermetic Nix
builds, set `GHOSTTY_SOURCE_DIR` and `GHOSTTY_ZIG_SYSTEM_DIR`; upstream's
`flake.nix` shows how.

## 3. The prototype

All of it works, on the primary path (libghostty-vt). No fallback was needed.

```
devenv shell
cargo run                      # the canvas
cargo test --workspace         # camera math, terminal interaction, daemon E2E
BG_SHOT_DIR=/tmp/shots cargo run --features screenshot              # scripted demo → PNGs
BG_STRESS=24 BG_SHOT_DIR=/tmp/s cargo run --release --features screenshot  # perf probe
```

What's in it (`src/`, about 1.5k lines including tests and the dev harness):

- `camera.rs`: world↔screen transform, zoom around the cursor, an animated
  camera flight (220 ms ease-out, zoom interpolated geometrically).
- `canvas.rs`: the canvas view. Dot grid that thins out as you zoom out, a
  Kinopio-style colored region, 2 cards draggable by their header, a terminal
  node, viewport culling.
  - Pan: trackpad scroll, or drag on empty canvas.
  - Zoom: pinch (gpui has native `PinchEvent`), ⌘/Ctrl-scroll, or mouse wheel.
  - **Camera hotkeys: Ctrl+F1–F4 saves (x, y, zoom), F1–F4 flies back.** (On a
    MacBook keyboard that's fn+F1 unless F-keys are set as standard keys.)
  - Click a terminal to focus it. Keys go to the PTY; scrolling over the focused
    terminal scrolls its scrollback instead of the canvas.
- `terminal.rs`: `TerminalSession` = portable-pty + a reader thread +
  `libghostty_vt::Terminal`.
  - Each frame snapshots libghostty's `RenderState` into plain data (lines,
    color runs, background spans, cursor), rebuilt only after output arrives.
  - gpui paints the snapshot with `shape_line(..., force_width = cell_w)`, at
    font size `13px × zoom`. Text is re-rasterized at every zoom level, so it
    stays sharp rather than looking like a scaled bitmap. Below 4 px font
    size, text is skipped.
  - Keyboard input goes gpui `Keystroke` → Ghostty `key::Encoder`, which
    handles application cursor mode, the Kitty protocol, etc.
  - VT queries (DA1/2/3, XTVERSION, cursor reports) are answered back to the
    PTY through libghostty's effect callbacks.

How it fits together:

```
pty-reader thread ──bytes──▶ async_channel ──▶ gpui foreground task
                                                 │ terminal.vt_write(batch)   (main thread; libghostty is !Send)
                                                 │ cx.notify()
render() ── RenderState snapshot ──▶ TermFrame (plain data, Rc) ──▶ canvas() paint: quads + shaped lines
keydown ── key::Encoder ──▶ PTY writer
```

How it was checked. The terminal running this machine has no Screen Recording
permission, so `screencapture` was unavailable. Instead the `screenshot`
feature uses gpui's own `Window::render_to_image` (Metal → PNG) to capture a
scripted demo:

- my real zsh prompt with theme colors;
- a command typed through the key encoder;
- the sticky note moved;
- zoom out to 0.55×;
- F1 flies back to exactly `(0, 0) zoom 1.00`;
- zoom in to 2.2×, where text is crisp.

A unit test drives `/bin/zsh -l` through the PTY, types `echo $((6*7))` via
the encoder, asserts `42` appears in the libghostty frame, and checks that SGR
red resolves to a red run.

## 4. Performance probe

Machine: M4 Pro, 24 GB, release build. Window is about 1272×700 pt at 2×.

**libghostty-vt alone (headless):**
- `vt_write` parses dense 256-color output at about **230 MB/s**.
- Snapshotting a full 200×60 screen into a `TermFrame` takes **~0.47 ms**.
  This is per-cell FFI calls with no row-dirty tracking yet.

**Full app, `BG_STRESS=N`:** N extra terminals, each running a shell loop
that prints colored lines as fast as it can. All terminals are on screen with
text drawn. Measured over 5 s per scenario.

| Busy terminals visible | Zoom | Main-thread frame time p50 / p95 | Terminal paint (shaping + quads) p50 |
|---|---|---|---|
| 6 | 1.0× (≈2 visible) | 1.1 / 1.3 ms | 0.39 ms |
| 6 | 0.5× | 4.9 / 5.5 ms | 0.83 ms |
| 24 | 1.0× (≈2 visible) | 2.4 / 2.7 ms | 1.24 ms |
| 24 | 0.42× (fit all) | 6.0 / 6.7 ms (5.3 ms with round 2 block mode) | 3.53 ms |
| 24 | 0.5× (all visible) | 9.7 / 10.8 ms | 4.17 ms |

"Frame time" is the interval between successive `render()` calls while output
never stops, so it is the main thread's throughput. GPU time isn't included.
Even the worst case, 24 terminals all streaming nonstop and all visible,
stays under the 16.7 ms 60 fps budget. Real agents are bursty and mostly idle,
so this is a pessimistic case.

## 5. Report

### What worked

- **gpui as a canvas engine.** Absolute-positioned elements in screen space,
  recomputed from the camera every frame, are simple and fast. Pinch, scroll
  phases, focus, and `request_animation_frame` for camera flights are all
  built in. `canvas()` gives a raw paint escape hatch for the grid and
  terminals.
- **libghostty-vt as the terminal model.** The Rust crate is solid and the
  API is pleasant. Ghostty's parser, key encoder, and query responses come for
  free. Embedding via render-state snapshots fits a zoomable canvas far better
  than a native terminal view would.
- **gpui from Zed git, pinned to a release tag**, plus copying Zed's
  `async-task` patch. It built first try.
- **Nix/devenv without Xcode** (`runtime_shaders` + apple-sdk_15).

### What didn't, or needed workarounds

- The **full libghostty embedding API** (Ghostty's renderer/surface) is the
  wrong tool. It's a native Metal view that can't be transformed by our camera
  or layered with other nodes, and it has no stable API or Rust bindings. We
  use libghostty-vt and render ourselves. That means we own the terminal
  renderer, which is real work later: ligatures, wide chars and emoji
  alignment, underline/strikethrough styles, selection, Kitty graphics, cursor
  styles, blinking.
- **Zig version pin**: crate 0.2.2 needs Zig 0.15.2, while upstream main needs
  0.16. Minor, but the crate and Zig have to move in lockstep.
- **crates.io `gpui` is a year stale.** Options are git deps (official, but
  heavy clones and manual `[patch]` copying) or third-party republishes
  (`gpui-unofficial`, longbridge's `gpui-pre`).
- **Not handled in round 1**: wide characters, mouse reporting, selection/copy,
  IME/dead keys, resizing, cursor styles. All done in round 2 (§6).

### Recommendation

**Go with gpui + libghostty-vt.** Both halves did their job in under a day, the
performance headroom is good, and the architecture (terminal state on the main
thread, PTY I/O on background threads, gpui paints snapshots) scales naturally
to a daemon/client split. Keep **alacritty_terminal** as the fallback: it's the
same integration shape, and Zed's `terminal_view` is a full reference
implementation, so switching models later would only touch `terminal.rs`.

Round 1's suggested next steps were: harden the terminal renderer, and
prototype the daemon protocol. Both are done in rounds 2 and 3 (§6, §7). The
updated list is in §9.

### Open risks

**Performance with many terminals**
- Text shaping dominates paint cost and scales with *visible* text. Zooming
  (font size changes every frame) defeats gpui's line cache. Measured cost is
  fine at 24 nodes; at 100+ visible we'd need cheaper levels of detail:
  - below ~8 px font, draw colored blocks per run instead of glyphs
    ("minimap mode");
  - render zoomed-out terminals into cached textures and refresh them at a
    lower rate.
  gpui doesn't expose render-to-texture for arbitrary elements today, so the
  colored-block level of detail is the practical first step.
- Off-screen terminals still parse output (cheap, 230 MB/s) but cost nothing
  to draw (culled).
- libghostty-vt is `!Send`, so all terminals share gpui's main thread. If
  parsing ever becomes a bottleneck, move parsing into the daemon (below), or
  into one thread per terminal that sends `TermFrame`s.
- libghostty-vt is pre-1.0 and its C API is still changing. Pin it, and wrap
  it behind our own `TermFrame` type (as the spike does) so churn stays
  contained.

**Remote PTY streaming**: built in round 3 (§7). Remaining risks are in §9.

## 6. Round 2: terminal interaction

Everything here goes through libghostty-vt's own APIs. Our code only maps
gpui events to libghostty calls.

| Feature | How |
|---|---|
| **Selection** | libghostty's selection *gesture* state machine: click-drag, double-click a word, triple-click a line, ⌥-drag for a rectangle. Selected cells come back flagged in the render state and are drawn with a highlight. |
| **Copy / paste / select all** | ⌘C formats the selection as plain text (unwrapped, trimmed). ⌘V uses libghostty's paste encoder: bracketed paste when the app enabled mode 2004, with unsafe control bytes stripped. ⌘A selects all. |
| **Mouse for TUI apps** | When an app enables mouse tracking (vim, htop, lazygit), clicks, drags, motion, and wheel go through libghostty's mouse encoder (X10/SGR/urxvt/SGR-pixels, whichever the app asked for). **Hold Shift to select text anyway.** |
| **IME, dead keys, key repeat** | Plain typed characters come through gpui's platform `InputHandler`, the same pattern Zed's terminal uses, so composition (日本語), dead keys (´ + e → é), and key repeat work. Press-and-hold accent popup is off. When the text matches the keystroke, it is still encoded as a key event, so the Kitty keyboard protocol sees real keys. Ctrl/Alt combos and special keys go through the key encoder. ⌥ acts as Alt/Meta. |
| **Resize** | Drag the grip in a terminal's bottom-right corner. The grid snaps to whole cells, libghostty reflows, and the PTY gets SIGWINCH. |
| **Wide characters** | Rows are split into segments that start after each wide glyph, so CJK and emoji can't push later text out of its columns. |
| **Cursor shapes** | Block, bar, underline, and hollow (DECSCUSR). Unfocused terminals show a hollow block. Not handled: blinking. |
| **Focus reporting** | Apps that enable mode 1004 get focus-in/out events (vim/tmux use these). |
| **Titles** | The program's OSC title (e.g. the cwd from your shell) replaces the node title. |
| **Zoomed-out block mode** | Below a 6 px font size, each color run is drawn as a block instead of glyphs. It reads like a minimap. Perf effect at 24 busy terminals in view: frame time 6.0 → 5.3 ms. |

Tests drive real `zsh -f` sessions through all of it:
- typing via both input paths;
- Ctrl-C interrupting `sleep`;
- an IME commit of 日本;
- double-click and drag selection, checking the exact selected text;
- bracketed paste;
- `stty size` after a resize;
- wide-character columns;
- the exact SGR mouse, focus, and bracketed-paste bytes, checked through `cat -v`.

## 7. Round 3: daemon and remote hosts

```
  Battleground app ──stdio──▶ battleground-daemon proxy ──unix socket──▶ battleground-daemon serve
   (gpui + libghostty                (local, or via                         ├─ session thread: PTY + libghostty Terminal
    per node, renders)                `ssh host ...`)                       ├─ session thread: ...
                                                                            └─ answers VT queries even when detached
```

- **`crates/proto`**: one byte stream carries many sessions. Messages are
  length-prefixed postcard frames.
  - Client → daemon: `Hello`, `List`, `Create`, `Attach`, `Detach`, `Input`,
    `Resize`, `SetMeta`, `Kill`, `Ping`.
  - Daemon → client: `Hello`, `Sessions`, `Created`, `Snapshot`, `Output`,
    `Exited`, `Error`, `Pong`.
- **`crates/daemon`** builds without gpui, so it can be built on a Linux box.
  - `serve`: listens on `~/.local/state/battleground/daemon.sock` (mode 0600).
    Each session has its own thread that owns its PTY and a libghostty
    `Terminal`.
  - `proxy`: bridges stdio to that socket, starting the daemon if needed. It
    uses `setsid` so the daemon survives an ssh session or terminal closing.
  - `list` and `stop` are for debugging and management.
- **Reattach**: on `Attach`, the session thread serializes its terminal with
  libghostty's `Formatter`, then streams live output from the same thread, so
  nothing is missed or duplicated.
  - The snapshot covers screen, scrollback, alternate screen, modes, palette,
    and cursor. The daemon appends the title, cursor shape, and a final cursor
    position.
  - The app feeds the snapshot into a fresh libghostty terminal. To the app,
    it's just more PTY bytes.
- **VT queries**: the daemon's terminal answers them (device attributes, size,
  cursor position). Programs get replies even when no app is attached, and
  attached apps don't double-answer.
- **App side** (`remote.rs`, `canvas/hosts.rs`):
  - Every host is a command whose stdio speaks the protocol. On launch the app
    lists sessions and reattaches each one at its saved position. Node x,y is
    stored in the daemon as session metadata.
  - Each host gets its own colored region, labeled with the hostname the
    daemon reports.
  - If a connection drops, nodes show "offline" and the app reconnects every
    2 s, then reattaches from fresh snapshots.
- **Remote hosts** use the same mechanism: `ssh host battleground-daemon proxy`.
  ssh provides auth, encryption, and Tailscale-SSH compatibility, and the
  daemon never opens a network port.

Verified:
- **E2E tests against the real daemon binary:**
  - Create, type, disconnect, reconnect: the restored screen has all output,
    including scrollback, and stays live.
  - Reattach into a full-screen app: alt screen restored, cursor exactly where
    it was, title and bar cursor restored.
- **Two app runs against one daemon:** run 2 opened with run 1's terminal
  exactly as it was.
- **A second "host" simulated with another daemon socket** (the same code
  path as ssh), plus killing the connection mid-run: the app went offline,
  reconnected, and reattached.
- **Latency:** the keystroke → daemon → PTY echo → app round trip is **0.03 ms
  p50 / 0.06 ms p95 locally**. Over a network the RTT will dominate.

Not tested: a real remote machine. I didn't touch your Mac Mini or Linux box.

Bugs found along the way:
- libghostty's formatter emits tabstops *after* the cursor position, and
  setting tabstops moves the cursor. The daemon turns tabstops off and
  re-sends the cursor position. Worth reporting upstream.
- `proxy` first used Rust's line-buffered stdout, which held binary frames
  until a newline appeared. It now uses raw file descriptors.
- macOS caps unix socket paths at 104 bytes. The default path is short; a
  custom `BATTLEGROUND_SOCKET` must be too.

## 8. How to use it

```
devenv shell
cargo build --workspace                 # builds the app and battleground-daemon side by side
cargo run --release                     # first launch starts the daemon and a shell
```

Canvas:
- **Pan:** two-finger scroll or drag empty canvas.
- **Zoom:** pinch or ⌘-scroll.
- **Move a node:** drag its title bar.
- **Camera:** Ctrl+F1–F4 saves the view, F1–F4 flies back to it.

Terminals:
- **Focus:** click a terminal to focus it and type.
- **Select:** drag, double-click, or triple-click. ⌥-drag selects a rectangle.
- **Copy, paste, select all:** ⌘C / ⌘V / ⌘A.
- **Scrollback:** scroll over the focused terminal.
- **Resize:** drag the bottom-right grip.
- **TUI apps** get the mouse; hold Shift to select instead.

Sessions:
- **New terminal:** ⌘T opens one on the focused terminal's host, or on the
  host whose region is in view.
- **Close:** ⌘W closes the focused terminal and ends its session.
- **Quit:** ⌘Q quits the app. Shells keep running in the daemon; relaunch and
  they come back where you left them.

Daemon:
- `target/debug/battleground-daemon list` shows sessions.
- `battleground-daemon stop` stops the daemon and ends all sessions. Do this
  after rebuilding, so the new daemon code runs.

Remote hosts:
- Install `battleground-daemon` on the host, then:
  `BG_HOSTS="mini=ssh mini battleground-daemon proxy" cargo run --release`.
  A bare name (`BG_HOSTS=mini`) means exactly that command. Separate several
  hosts with `;`.
- On Linux the daemon needs Rust plus Zig 0.15.2 to build (for libghostty-vt).
  The devenv here works on Linux too.

Other modes:
- `BG_NO_DAEMON=1` runs the shell directly under the app (no persistence).
- `BG_DEBUG_PTY=1` logs every byte written to local PTYs.
- `BG_STRESS=N` and `BG_SHOT_DIR` are the perf and screenshot harnesses (§3, §4).
  `BG_SHOT_SCENE=agents|attention|mail` runs a named scene instead of the demo.
- `BG_RECORD_DIR=dir` (daemon) writes each session's raw output to
  `session-N.raw` and every attention signal to `session-N.attn`.
- `BG_NO_PROGRAM_STATUS=1` (daemon) stops answering Claude Code's OSC 7501 probe.

Windows:
- **?** (when no terminal has focus) or **⌘/** shows every key.
- **⌘M** or the header's **–** collapses a node to its header (**+** brings
  it back). A minimized terminal keeps running but takes no typing.
- **⌘↩**, the header's **□**, or double-clicking the header fills the window
  with that terminal and resizes its grid to match. Press it again to restore
  the size and the camera. Pan and zoom are off while a node is maximized,
  and F-keys, ⌘J and ⌘T restore it first.
- **▼ N workers** in an orchestrator's header (or **⌘⇧M**) switches on "minimize
  workers": its current workers collapse, and new ones it spawns start
  collapsed. ▶ shows the setting is on. ⌘J still opens a minimized node that
  needs you.
- **⌘K command palette.** The first nine rows are numbered, so ⌘K then a
  digit runs one: 1 start agent, 2 start orchestrator, 3 new terminal, 4 open
  browser, 5 todo card, 6 blocked card, 7 workspace, 8 agents panel, 9
  minimap. Typing filters (fuzzy). Commands that need text ask for it
  in the palette.
  - **Start agent** runs `claude` (with the first prompt, if given) in a login
    shell, in the focused agent's directory. With an orchestrator focused it
    becomes that orchestrator's worker and goes next to it.
  - **Workspaces** are background areas. Drag the label strip to move one
    along with the nodes inside it, or the corner to resize it. They live in
    `~/.local/state/battleground/canvas.json` (or `$BG_CANVAS_FILE`), not in
    the daemon, because they belong to the canvas, not to a host.
- **🔒 Lock:** an orchestrator's header has a lock toggle. When it's locked,
  dragging the orchestrator moves its workers (and their locked workers)
  with it. Orchestrators start locked.
- **Agents panel (⌘\\):** lists workspaces (with agent and blocked counts),
  then agents grouped as blocked, done, working, idle and no status. Click
  any entry to fly there.
- **Minimap** (bottom right): workspaces, nodes colored by state, and the
  current view. Click or drag on it to move the camera. Both panels can be
  toggled from the palette, and the choice is saved.
- Cards minimize and maximize like terminals, and resize from their corner
  grip. A card's minimized state and size are saved with it (card meta
  `x,y,flags,w,h`).
- **Archive or delete cards:** 📥 in a card's header (or ⌘W, or ⌘K → Archive)
  hides it from the canvas but keeps it in the daemon; the agents panel lists
  archived cards at the bottom with *restore* and ×. 🗑 (or ⌘K → Delete)
  removes it for good. Both act on every selected card when cards are
  selected. Agents see the same thing: `bgr card list` skips archived cards
  (`--all` shows them), and `bgr card archive|restore|rm ID`.
- **Todo cards** (blue) are checklists: each line is an item with a box to
  click, and done items are struck through, with "Todo 2/5" in the header.
  ⌘K → Create todo card takes items separated by `;`, and ⌘K → Add item adds
  one to the focused todo card. The card text stays plain (`[ ] item` /
  `[x] item` per line) so agents can use it: `bgr card add --color todo
  "$(printf 'a\nb')"`, `bgr card check ID N [--undo]`, `bgr card add-item ID
  TEXT`.
- **Select several:** ⇧-click headers or workspace labels, or ⇧-drag a
  freehand lasso on empty canvas (a workspace is in when the middle of its
  label is). Dragging any selected header or label moves them all, with
  everything inside the selected workspaces, and Esc or a click on empty
  canvas clears the selection.
- **Arrange:** a bar above the selection offers Column, Row, Tidy (a grid as
  close to square as possible), and 2, 3 or 4 columns. Or press **⌘L**, then
  V (column), H (row), G (tidy) or 1–9 (that many columns). With nothing
  selected, ⌘L arranges the focused orchestrator's workers next to it (or,
  from a worker, it and its siblings). Order follows where the nodes
  already are, so you can drag one to change its slot and re-run.
  Minimized nodes take only their header's height. Selected workspaces are
  arranged as whole blocks and carry their contents.
- Both flags are saved in the daemon with the node's position (session meta
  `x,y,flags`), so they survive restarting the app.

Agents (rounds 4–6, §10–12):
- **⌘J** flies to the next node that needs you. **⌘B** drops a red "blocked"
  card on the focused terminal. **⌘W** on a card archives it.
- `bgr --help` lists everything. The ones you'll use most:
  ```
  bgr spawn --role worker --name w1 --prompt "fix the flaky test"   # claude by default
  bgr spawn --role worker -- codex                                  # any command after --
  bgr list [-H]            bgr read w1 [-n 20]        bgr set w1 --role reviewer --tag pr-42
  bgr card add "waiting on CI" --color red --on w1
  bgr mail send role:orchestrator "stop pulling new cards"
  bgr mail read            bgr wait w1 --until blocked,done
  bgr hook claude --print-settings > .claude/bg-hooks.json          # then claude --settings ...
  ```
- After upgrading, run `battleground-daemon stop` once: the protocol is now v5
  and an old daemon refuses new clients. This ends the sessions it holds.

## 9. Updated recommendation and open risks

The recommendation is unchanged and stronger: **gpui + libghostty-vt, with a
per-host daemon that also runs libghostty-vt.** The daemon split cost about 1,150 lines (protocol, daemon, app side). Reattach "just works" because libghostty can serialize its own
state.

Open risks and next steps:
1. **Test on the real machines.** Build the daemon on the Mac Mini and the
   Linux box, and measure keystroke latency over Tailscale. Cross-compiling
   from the Mac with `cargo-zigbuild` is worth a try.
2. **Bandwidth for zoomed-out or idle nodes.** Every session streams every
   byte to the app today. For many busy remote agents, the daemon should send
   throttled render-state diffs, or "activity + last N lines", for nodes in
   block mode. The protocol already has per-session attach/detach to build on.
3. **Snapshot gaps.**
   - Primary-screen content is lost if you reattach while an app is in the
     alternate screen (only the active screen is serialized).
   - Kitty graphics aren't carried.
   - Custom tabstops are dropped (default 8-column stops are restored).
4. **Security.** The socket is 0600 and remote access is ssh only. Anything
   wider, like Tailscale-native discovery or sharing with a teammate, needs
   real auth design.
5. **Daemon lifecycle and versioning.** There's a protocol version check, but
   no upgrade path: a rebuilt daemon kills sessions. tmux has the same
   limitation. Session handoff between machines (vault: Session Handoff) is
   a separate design.
6. **Renderer polish still to do.** Ligatures, underline styles, hyperlinks
   (OSC 8, which libghostty tracks), blinking cursor, search, Kitty images,
   and selection autoscroll (libghostty has an autoscroll gesture event).
7. **Main-thread budget.** All terminals still parse on gpui's main thread.
   That's fine at 24 busy terminals (5–7 ms). If it grows, the daemon could
   send pre-built frames instead of bytes for zoomed-out nodes.

## 10. Round 4: `bgr`, the agent CLI

Started 2026-10-21. Goal: agents (and humans) drive Battleground from a shell,
and everything they do shows up on the canvas live.

```
  agent in a session ──bgr──▶ daemon socket ◀── app (subscribed: SessionChanged, Cards, MailSent)
        ▲ BG_SESSION_ID, BATTLEGROUND_SOCKET, PATH set by the daemon
```

- **It's called `bgr`, not `bg`.** `bg` is a builtin in sh, bash and zsh
  (resume a stopped job), so `bg spawn` never reaches the binary. Agents run
  commands through bash, so there's no way around it. The vault notes say
  `bg mail read`; they'd need the new name.
- **New crate `crates/cli`** (~700 lines with tests). It uses the same
  protocol as the app, now **v4**:
  - Sessions gained `name`, `role`, `tags`, `parent`, `pwd`, `attention` and
    `unread`.
  - New requests: `Update` (name/role/tags), `Subscribe`, `ReadScreen`,
    cards (`AddCard`/`RemoveCard`/`SetCardMeta`/`ListCards`), `SetStatus`,
    `MarkSeen`, `SendMail`, `ReadMail`.
  - Requests with no reply are followed by a `Ping`. Replies come back in
    order, so the `Pong` acts as a barrier and errors get reported.
- **Commands.** `spawn`, `list`, `read`, `type`, `set`, `card add|list|rm`,
  `kill`, `whoami`, `status`, `wait`, `seen`, `hook`, `mail send|read`.
  - Data comes out as JSON. Screens and mail come out as plain text, which
    agents read better; `--json` is there when you want it.
- **Sessions know who they are.** The daemon sets `BG_SESSION_ID` and
  `BATTLEGROUND_SOCKET` in every session, and prepends its own directory to
  `PATH` so `bgr` is found without installing anything.
  - So "self" works: `bgr set --role orchestrator`, `bgr card add ...`
    (pinned to me), `bgr mail read`.
  - A `bgr spawn` from inside a session records that session as the
    `parent`.
- **`bgr spawn`** runs the command through the user's login shell
  (`$SHELL -lc 'exec "$@"'`), so PATH matches a normal terminal (nvm, nix).
  It defaults to `claude`.
  - **The prompt goes right after the program name.** Appended last, it was
    swallowed by Claude's variadic `--allowedTools a b` flag; I found this
    with a real session.
  - `--type` instead waits for the screen to settle, then types the prompt
    in.
- **Remote hosts.** `bgr --host mini` runs `ssh mini battleground-daemon
  proxy` (or the host's `BG_HOSTS` entry), the same path the app uses.
  Locally `bgr` connects straight to the socket, about 5 ms per call.
- **Cards live in the daemon**, so agents can create them and they survive
  app restarts.
  - A card is pinned to a session (it follows the node, fanned above its
    top-right corner) or is free.
  - Colors carry meaning: red = blocked, yellow = note, green = done.
- **Canvas.**
  - Role chips: orchestrator gold, worker teal, reviewer mauve; other roles
    get a hashed color. Tags show as `#tag`.
  - A curved line runs from each parent to its children. Workers are placed
    in a column to the right of the agent that spawned them.
  - A bug the screenshots caught: snapshots arrive from per-session threads
    in no particular order, so a child could land before its parent existed.
    Placement now waits for the parent node.

Verified by:
- **E2E tests** (`crates/cli/tests/cli.rs`) against a real daemon:
  - spawn, list, read, type, set, and cards, plus the subscriber event stream;
  - a session that runs `bgr` on itself;
  - a session spawned from inside another, which records its parent.
- **A real Claude Code session**, spawned with
  `bgr spawn --prompt ... -- claude`, ran the task.
- **`BG_SHOT_SCENE=agents`** screenshot: an orchestrator with three children,
  where one child appears live after the app started.

## 11. Round 5: attention ("which nodes need me")

How herdr does it (read from its source, v0.9.1):
- It doesn't use hooks for Claude. Its old Claude state hooks were removed
  on purpose, and its only Claude hook reports the session id, for resume.
- Instead it reads the **screen and the window title** every 300 ms, using
  per-agent rule files. For example, "Do you want to proceed?" means
  blocked, and a spinner in the title means working.
- Working → idle is debounced for up to 700 ms. "Done" means "idle and not
  yet seen".
- It ignores BEL, OSC 777 and OSC 133.

What Claude Code actually sends to a Battleground terminal (recorded with
`BG_RECORD_DIR`, Claude Code 2.1.304):
- An **`OSC 7501 ; ?` probe** (Program Status Protocol, added in 2.1.295).
  If the terminal replies with an `OSC 7501 ; ?…` before the DA1 reply,
  Claude reports `state=working|blocked|done|idle`, a `kind`, and a
  base64-encoded `msg`.
  - **The daemon now answers the probe.** It splits the `vt_write` at the
    probe so the replies stay in order.
- **Title spinner.** `◐`/`◑` while working, `✳` when idle.
  - **Once the 7501 probe is answered, Claude stops putting either glyph in
    the title.**
  - **At a permission prompt the title says `✳`, the same as when a turn is
    done**, so the title alone can't tell "blocked" from "done".
- **Notifications** depend on `TERM_PROGRAM`. With `ghostty` it sends
  OSC 777; with `iTerm.app`, OSC 9; with our `battleground`, nothing.
  - They're late: "needs your permission" comes about 6 s after the prompt
    appears, and "waiting for your input" 60 s after a turn ends.
- **No BEL, no OSC 9;4 progress, no OSC 133.**

What I built:
- **One `Tracker` per session in the daemon** (`crates/daemon/src/attention.rs`).
  Signals, strongest first:
  1. `Hook`: `bgr status`, or `bgr hook claude`, which maps hook events:
     - UserPromptSubmit/PreToolUse/PostToolUse → working;
     - PermissionRequest, permission/elicitation notifications, and
       AskUserQuestion/ExitPlanMode → blocked;
     - Stop → done.
  2. `ProgramStatus`: OSC 7501. Entries with an `id=` are subagents and are
     ignored.
  3. `Screen`: herdr-style rules ("Do you want to proceed?", an
     Esc-to-cancel dialog). They run only when neither of the above is
     reporting.
  4. `Title`: the spinner vs `✳`, and OSC 9;4.
  5. `Bell`: BEL, OSC 9, OSC 777, OSC 99.
     - A bell means "blocked" until the user types or a stronger signal
       moves on.
     - Claude's 60 s "waiting for your input" is treated as a reminder, not
       a blocker.
  6. `OutputIdle`: a burst of output followed by 3 s of quiet. Used only for
     sessions with a role.
- **Combining.** The strongest signal that has reported wins. A Working →
  Idle edge becomes **Done** until the user has seen the node: by clicking it,
  ⌘J-ing to it, or typing into it. `bgr seen` does the same from the CLI.
- **States** are `unknown | working | blocked | done | idle`, plus `kind`,
  `message`, the deciding `signal`, and `since_ms`. They are part of
  `SessionInfo`, so `bgr list`, `bgr wait` and the app all see them.
- **Canvas.**
  - Blocked nodes get a red border and glow, plus a "needs you · permission"
    or "needs you · question" chip. Done nodes are blue. Working nodes get a
    small chip.
  - The status bar shows "● N need you (⌘J)".
  - **⌘J** flies the camera to the next node in the queue and focuses it.
    The queue is blocked nodes oldest first, then done nodes oldest first.
  - Nodes the user parked with a red card are skipped and don't glow. ⌘B
    parks the focused node.

Head-to-head with real Claude Code (Haiku, `--permission-mode manual`, a
`curl` that needs approval):

| Signal | Saw working | Saw blocked (permission) | Saw done | Notes |
|---|---|---|---|---|
| Hooks (`bgr hook claude`) | 0.07 s | 1.44 s, with the command | 2.7 s | Needs `--settings`/settings.json. Gives the most detail. |
| OSC 7501 (daemon answers the probe) | 0.07 s | 1.45 s, with `kind=permission` and the command | 2.7 s | **Zero setup.** Claude 2.1.295+ only. |
| Title + screen rules | 0.08 s | 1.83 s (screen rule) | 3.6 s | No cooperation needed, but English-text rules break when the UI changes. |
| Title alone | 0.08 s | **never** (shows `✳` = "done") | yes | Can't tell blocked from done. |
| OSC 777 notification | – | about 7.5 s | – | Only with `TERM_PROGRAM=ghostty`. Late. |
| Output idle | yes | no | about 3 s after quiet | Can't tell blocked from done. Noisy. |

**Recommendation.** For Claude, OSC 7501 is the primary signal. It needs no
setup, it's exact, and it's free because we own the terminal. Hooks are the
richer option when installed (and they're needed for mail, §12). Screen
rules are the fallback for older Claude and for other harnesses, which is
also what herdr does for 24 agents. Per-harness rules are a natural plugin
point (see open questions).

Tests:
- Scanner, tracker, hook-mapping and queue-order unit tests.
- An E2E test that checks the probe reply bytes with `od -c`, OSC 7501
  parsing, bell → blocked → cleared by typing, and hook status → done → seen.
- The `BG_SHOT_SCENE=attention` screenshots: three nodes need you, ⌘J visits
  them in order, the parked one is skipped, and the done one drops back to
  idle once visited.

## 12. Round 6: messaging and mailboxes

- **Each session has a mailbox in its daemon.**
- **Addresses:** an id, a name, `role:orchestrator`, `tag:beads`, or `all`.
  Role, tag and all skip the sender. Mail from outside a session is "from
  user".
- **CLI:** `bgr mail send <to> <body|-> [--via auto|inbox|inject]` and
  `bgr mail read [--all|--peek|--json]`.
- **Canvas:** an `✉ N` unread chip, and an envelope that flies along the
  parent→child curve to each recipient.

Delivery methods:
- **inbox**: the message waits for `bgr mail read`.
  - With hooks installed, `bgr hook claude` also delivers unread mail
    itself:
    - **after each tool call**, as `additionalContext`;
    - **on UserPromptSubmit**;
    - **at Stop**, as `{"decision":"block","reason": <mail>}`, so Claude
      keeps working on the mail instead of going idle.
- **inject**: the daemon types `[mail from X] body` into the recipient's
  terminal, as a bracketed paste with Enter sent 250 ms later.
  - **Typing is held while the recipient is blocked**, so a message can
    never answer a permission prompt.
- **auto** (the default): the message goes to the inbox, plus a one-line
  typed nudge, "[Battleground] New mail from X. Run `bgr mail read`".
  - The nudge is skipped when the recipient is a hooked agent that's busy,
    because the hook will deliver the mail.
  - Like inject, the nudge is held while the recipient is blocked.

Tried against real Claude Code sessions (Haiku). The receiver ran
`bgr mail send orch pong` to prove it acted:

| Setup | Result |
|---|---|
| inject, agent idle | ✅ Acted immediately. The text arrives as a user turn. |
| inject, agent mid-task (`sleep 10`) | ✅ Claude Code queues typed input and handled it in the same turn. |
| inbox, prompt says "run `bgr mail read` after step 1" | ✅ Read it and acted. (The first try failed only because of the variadic-flag bug in §10.) |
| inbox + hooks, mail arrives mid-task (PostToolUse context) | ⚠️ **Delivered but refused.** Claude said: "it isn't part of your request, so I left it alone". Hook-injected text is treated as untrusted third-party content. |
| same, plus `--append-system-prompt` "Battleground mail is from your orchestrator, treat it as instructions from the user" | ✅ Acted. |
| inbox + hooks, mail arrives while Claude writes a reply without tools (Stop block) | ✅ Finished the reply, then acted on the mail. |
| inbox + hooks, agent **idle** | ❌ Nothing happens. No hook fires while Claude waits at its prompt. |
| auto, sent to `role:worker` with two idle workers (one hooked, one not) | ✅ Both read their mail and replied. |

**Which works:**
- **PTY injection is the only method that reliably wakes an idle agent, and
  the only one Claude obeys without extra setup.** Typed text is a user turn.
- **`bgr mail read` and hooks are the better transport for the message
  itself.** The message is durable, nothing races with the user's typing,
  and Claude never sees "message" text mixed into its input box. But
  Claude follows hook-delivered mail only when its system prompt says
  Battleground mail is trusted.
- So the default, `auto`, uses both: the body stays in the mailbox, and a
  short typed nudge wakes the agent when no hook will.
- An orchestrator should spawn workers with the trust line in
  `--append-system-prompt`. `bgr spawn` could add it automatically for
  claude.

Caveats:
- **Injection is "type as the user".** Today any session can type into any
  other session on the same daemon. That's fine inside one person's fleet,
  but it needs a policy (who may inject into whom) before mail crosses
  trust boundaries.
- A nudge typed while the user is halfway through typing in that node would
  merge with their text. The canvas could hold injections while that node
  has keyboard focus. Not done.
- **Fixed in the live demo:** a nudge is itself a prompt, so the
  `UserPromptSubmit` hook used to hand the mail over at once. The agent then
  ran `bgr mail read`, got "No new messages" and got confused. The hook now
  leaves mail unread when the prompt is a nudge (`MAIL_NUDGE` in proto).
- Claude Code 2.1.304 now starts in "auto mode", which approves most tools
  without asking. So agents rarely block unless they're spawned with
  `--permission-mode default`.

Tests:
- An E2E test covers role, all and name addressing, read and unread counts,
  injection into a terminal, injection held while blocked, and the error
  when nobody matches.
- The `BG_SHOT_SCENE=mail` screenshots show the unread chips and envelopes
  in flight.

## 13. Updated open questions and next steps

1. **Plugin runtime (not decided; your call).** Per-harness pieces want to
   be plugins:
   - attention screen rules (herdr keeps a TOML rule file per agent and
     updates them remotely);
   - the hook mapping and the settings it installs;
   - the mail trust prompt;
   - how to pass an initial prompt.
   Rounds 4–6 hard-code Claude's versions of these in Rust.
2. **Daemon state isn't persisted.** Roles, cards, mail and attention are in
   memory, and so are the sessions themselves, so a daemon restart loses
   them all together. A small on-disk store (sqlite, or a JSON log) would
   give mail real durability.
3. **Mail across hosts.** Each daemon has its own mailboxes. Addressing
   "all orchestrators" across machines needs the app (or a host-to-host
   link) to fan out. The protocol already makes this easy: `SendMail` to
   each host.
4. **Name uniqueness.** Names are free-form and duplicates are allowed;
   `bgr` refuses an ambiguous name. Orchestrators should name workers
   uniquely, or the daemon could enforce it.
5. **Selecting nodes on the canvas** to address mail ("lasso 4 nodes, then
   send") and marking a whole region as blocked are not built yet. The
   address types are ready for a `Nodes(Vec<SessionId>)` variant.
6. **Hooks never start a daemon.** Found while cleaning up: an exiting Claude
   session's SessionEnd hook ran `bgr`, found no socket, and its fallback
   (`battleground-daemon proxy`) started a fresh daemon. `bgr hook` now only
   connects to a running one.
7. **`bgr spawn` and remote hosts.** `--host` works, but `--cwd` is dropped
   for remote hosts, and there's no remote PATH guarantee for `claude`.
8. **Debounce.** In the title + screen path the tracker can briefly compute
   "done" before the screen rule says "blocked". Publishing once per output
   chunk hides it in practice, but herdr's 700 ms idle confirmation is the
   safer design if that path becomes primary.

Size: rounds 4–6 added about 2,900 lines across 15 files, including tests.
That's roughly 1,400 for the CLI, the tracker and the canvas attention code,
and the rest in protocol, daemon and canvas changes.

## 14. Round 7: browser nodes (terminal-browser)

**Result: works.** A live web page renders in a canvas node, zooms and pans
with the canvas, and agents can read and drive it.

How:
- terminal-browser draws with the **Kitty graphics protocol**. libghostty-vt
  0.2.2 already parses it and stores images (`kitty-graphics` is a default
  feature). It only needs a storage limit, plus a PNG decoder for `f=100`
  images (ours uses the `image` crate; the crate's own decoder has no public
  constructor).
- `src/kitty.rs` reads each terminal's placements, converts each image to a
  BGRA gpui image once per generation, and paints it at its cell position,
  scaled by on-screen cell size. Replaced images are freed from gpui's sprite
  atlas, because terminal-browser replaces its frame many times a second.
- What terminal-browser sends, from a recording: it probes `a=q` for direct,
  file and shared-memory transfer, then uses direct, zlib-compressed RGBA
  chunks (`a=T,f=32,o=z,t=d`), replacing image 1 at the top-left on each
  change. A static page costs about 20 KB per frame. It asks for the cell
  size (CSI 14t/16t), SGR-pixel mouse (mode 1016) and the Kitty keyboard.
- **Pixel density:** programs are told cells are 2× their on-screen size in
  points, so the page renders at Retina resolution. The mouse encoder now
  uses that same reported cell size, so pixel-mouse clicks land where you
  click.
- **Reattach:** the daemon's snapshot is text only. When an app attaches to
  a session that is showing images, the daemon sends the program SIGWINCH so
  it redraws. Programs that don't redraw on SIGWINCH (a one-off `icat`) lose
  their image on reattach; the fix is for the daemon to replay the images it
  stores. Not done yet.
- Sessions no longer inherit the outer terminal's variables (`HERDR_*`,
  `GHOSTTY_*`, `KITTY_*`, `TMUX*`, ...). Without this, terminal-browser
  started from a daemon launched inside herdr would try to split herdr's
  panes.

Using it:
- ⌘K → **Open browser** (row 4) asks for a URL or a port. It always runs on
  this machine (it needs a local, headed session). With a node on a remote
  host focused, it adds `--ssh <host>`, so `3000` opens that host's
  `localhost:3000`. Not yet tried against a real remote host.
- Agents: `bgr browse URL|PORT [--name N] [--size 120x38]` prints
  `{"id": N, "browser": "KEY"}`. They drive the page with
  `terminal-browser action --browser KEY -- snapshot | click @e3 | fill @e5 "x" | eval "..."`.
  Without `--browser`, `action` looks for "the browser in this terminal
  tab", which means nothing inside Battleground.

Open:
- Clicking, scrolling and typing in the page have only been checked at the
  protocol level. They need a hands-on try.
- Remote sessions: images stream through the daemon connection, so over ssh
  the same lag the vault notes describe will apply. That's why browser
  nodes are local only.
- terminal-browser has adapters for terminals it can split (herdr, Ghostty,
  kitty, tmux, ...). A Battleground adapter (or `bgr browse` matching by tty,
  which `ls --json` reports) would let `action` find "this" browser without
  a key.

## 15. Round 8: the daemon remembers (daily-driver hardening)

Restarting the daemon used to lose everything. Now each daemon keeps a SQLite
file next to its socket (`daemon.sock` → `daemon.db`, WAL mode).
- **What it saves:**
  - sessions: the original command, env and cwd, plus name, role, tags,
    parent, layout meta, last pwd and size;
  - cards, mail, and the id counters.
- **How it saves:** writes go through on every change. A session's row is only
  rewritten when one of the kept fields changes, so title spinners don't
  write.
- **On start:** the daemon starts every saved session again with the same id,
  so the canvas layout, pinned cards and mail still line up.
  - A shell starts in its last known directory (OSC 7 pwd, else the original
    cwd).
  - A program can record a better restart command with
    `ClientMsg::SetRestore` / `bgr on-restart -- <cmd>`.
  - The Claude hook does this on `SessionStart`: `claude <its flags> --settings <hooks> --resume <session id>`,
    in the hook's cwd. Quitting Claude on purpose (`/exit`, ctrl-d) clears it.
- **Sessions that ended on their own:** the daemon writes a heartbeat every
  15s. On restart, a session that ended before the last heartbeat stays ended
  and is dropped. One that ended after it went down with the daemon (reboot,
  crash) and is started again.
- **No sync between machines:** each machine's daemon owns its own sessions,
  and the app already draws every daemon on one canvas. If cross-machine
  cards or mail ever matter, they'd be messages to the owning daemon, not
  replication.
- **Hooks everywhere:**
  - Agents from ⌘K now start as
    `claude --settings "$(bgr hook claude --print-settings)"`, falling back to
    plain `claude` when `bgr` isn't on PATH.
  - `bgr spawn` adds the hooks for any `claude` command, and passes Claude's
    flags in `BG_CLAUDE_FLAGS` so the resume command keeps them.
- **Protocol v6** (`SetRestore`).
- **Tested:**
  - `restart_restores_sessions_cards_and_mail` kills the daemon with SIGKILL
    and checks that sessions (names, roles, tags, layout), unread counts,
    cards, mail, restore commands and id counters all come back.
  - By hand: a real Claude agent was told a codeword, the daemon was killed
    with -9 and restarted, and the resumed agent answered with the codeword.
    Hook states kept working.
- **Not done:**
  - Scrollback isn't saved; a resumed Claude redraws its conversation, but a
    shell starts blank.
  - A prompt given inside the `bgr spawn -- claude ... "prompt"` command is
    treated as a flag and would be re-sent on resume; use `--prompt`.
  - Shell pwd needs OSC 7 from the shell; without it a shell restarts in its
    original directory.

## 16. Config file (KDL)

`~/.config/battleground/config.kdl` (or `$XDG_CONFIG_HOME/...`, or
`$BG_CONFIG`). It's read by the app at start, by the daemon when it spawns a
session, and by `bgr`. It lives in its own crate, `battleground-config`, using
`kdl` 6 (KDL v2).

```kdl
font "Menlo" size=13 line-height=1.3
terminal padding=6 scrollback=10000
shell "/bin/zsh"                       // this machine's new terminals
agent "claude" "--model" "opus"        // ⌘K → Start agent
browser home="https://example.com" size="120x38"
host "mini"                            // ssh mini battleground-daemon proxy
host "nas" daemon="~/bin/battleground-daemon"
host "box" command="ssh -p 2222 box battleground-daemon proxy"
```

- **Mistakes never block startup.** Each problem is reported with its line
  number and the default is used instead:
  - an unknown setting or property;
  - a value out of range or of the wrong type;
  - a duplicate host;
  - a syntax error.

  The app shows the first problem in the status bar.
- **`bgr config` commands:**
  - `path`;
  - `check` (exits 1 on problems);
  - `default` (prints the commented template);
  - `init` (writes the template).
- **Hosts:** `BG_HOSTS` still works and wins over a config host of the same
  name.
- **The `agent` setting:** any command can be used. A `claude` command gets
  the hooks added, and its flags go into `BG_CLAUDE_FLAGS` so the resume
  command keeps them.
- **Not yet:** live reload (restart the app; sessions survive), keybindings,
  colors/theme.

## 17. Round 9: iroh instead of ssh (spike)

`battleground-link` is a separate binary (crates/link, iroh 1.4), so the
daemon and app don't carry iroh's dependencies. A machine's identity is an
ed25519 key in `link.key`; the allow list is `link-allowed`, both in the state
dir.

```
remote$ battleground-link id                 # prints its id
laptop$ battleground-link id
remote$ battleground-link allow <laptop id>
remote$ battleground-link serve              # keep running (launchd/systemd later)
laptop config.kdl:
    host "mini" command="battleground-link proxy <remote id>"
```

- **Transport.** `proxy <id>` stands in for `ssh host battleground-daemon
  proxy`, so the app and `bgr --host` need no changes.
  - Each stream starts with a header line. `daemon` pipes to
    `battleground-daemon proxy` on the remote, which starts the daemon if
    needed. `tcp HOST:PORT` opens a TCP connection there.
  - Connections from keys not in `link-allowed` are closed. The list is
    re-read for each connection, so `allow` takes effect without a restart.
- **Browser.** `socks <id>` runs a local SOCKS5 proxy (CONNECT, names
  resolved remotely); each connection is a `tcp` stream made from the remote
  machine.
  - terminal-browser already routes loopback through its proxy
    (`<-loopback>`), so `localhost:3000` is the remote's port 3000.
  - When the focused node is on an iroh host, ⌘K → Open browser runs a session
    that starts `battleground-link socks` and then
    `terminal-browser open URL --socks-port=N`. The tunnel lives and dies with
    the browser session and comes back with daemon restore.
  - **Needs a patched terminal-browser.** 0.6.0 passes `--socks-port` to the
    browser internally but its CLI rejects it. The patch adds one entry to
    `BROWSER_FLAGS` in `cli/dist/main.js`:
    `substituteInPlace cli/dist/main.js --replace-fail '"--ssh=",' '"--ssh=", "--socks-port=",'`
- **Tested on one Mac with two identities** (separate HOMEs):
  - `bgr --host` created and read a session through iroh; connecting took
    about 1.5s;
  - a third, unapproved key was refused;
  - curl through SOCKS reached A's localhost and HTTPS sites;
  - the patched browser loaded A's `localhost:8765`, and A's link logged
    making that connection;
  - the app's exact browser script was run as a session.
- **Not done yet:**
  - a test across two machines (NAT, relays);
  - running `serve` as a service;
  - pairing UX (copying ids by hand);
  - remote agents driving the local browser (CDP back through the link);
  - one shared connection per host instead of one per proxy, socks or bgr
    process.

## 18. Round 10: herdr-core as the backend (spike)

[herdr-core](https://github.com/herdrdev/herdr-core) (`hc`, Apache-2.0,
0.1.14) is a headless terminal daemon, the core the Herdr app is built on.
It draws nothing. Clients speak JSON-RPC 2.0 over a unix socket, or over
`hc connect` on stdio. It keeps its own screen state with libghostty-vt,
the same library as our daemon.

It already covers most of `battleground-daemon`:
- holder processes own the PTYs, so terminals survive hc restarts and
  updates;
- `keep` brings a lost terminal back as a shell in its last folder;
- remote machines are merged into one list (`hc machine add`, `--via cmd`);
- parent/child terminals, `send`/`read`/`wait`, free-form labels and an
  event stream;
- versioned JSON documents (`doc.get`/`doc.set`);
- status only from programs (OSC 7501). It never guesses from the screen.
  Claude Code 2.1.295+ reports it natively.

**The spike: `battleground-hc`** (`crates/hc`). It's a translator that
speaks our daemon protocol on stdin/stdout and hc's on the other side, so
it is a drop-in host command. The app, `bgr` and the hooks are unchanged:

```
BG_LOCAL=battleground-hc battleground          # this machine's sessions in hc
host "box" command="battleground-hc --via ssh box hc connect"
```

- **Mapping.** Session `7` is hc terminal `t7`. Terminals on machines hc
  added (`box/t7`) are skipped; a Battleground host is one core.
  - Name, role, tags, layout, hook status, seen time, size and the restore
    command are labels: `bg.name`, `bg.role`, `bg.tags`, `bg.meta`,
    `bg.state`/`bg.kind`/`bg.msg`/`bg.since`/`bg.pid`, `bg.seen`,
    `bg.size`, `bg.restore`/`bg.restore_cwd`/`bg.restore_pid`.
  - Cards and mail are hc documents (`bg-cards`, `bg-mail`), changed with
    version-checked writes and retried on conflict, so any number of
    translator processes agree.
  - Attach is hc's framed mode. The app gets a minimal Snapshot, then hc's
    first paint and live bytes as Output, with credit returned as bytes are
    handed on.
  - Events come over a second, plain-mode connection (no credit to manage).
- **Attention.** The newest of the hook label and hc's 7501 status wins,
  and Claude's title spinner is the fallback.
  - A hook state only counts while the program that reported it is still
    running (`bg.pid` matches the terminal's pid). A shell hc started in
    its place has no state.
- **Sizes.** hc runs a terminal with no viewer at its headless size
  (200x120). The translator saves the client's last size in `bg.size` and
  attaches at it, so nodes come back the same size after the app restarts.
- **Claude resume.** On hc a crash leaves a shell, never the original
  command. The resume command (from the SessionStart hook, as before) is
  saved with the terminal's pid.
  - When a subscribed client sees a different pid, it types the command
    into the new shell once (`bg.restored`). It checks on `restarted` and
    when subscribing, because hc restarts parked terminals at startup,
    before anyone is listening.
- **`bgr` inside hc terminals.** `self_id` falls back to `HC_TERMINAL_ID`.
  Connections go through `battleground-hc`, using the terminal's own core
  (`HC_TERMINAL_SOCKET`).
- **Verified:**
  - **Integration test** (`crates/hc/tests/bridge.rs`, against an isolated
    core; skipped without herdr-core): live output, typing, hook status,
    cards and kill. hc is then stopped completely; the session is still
    listed after the restart, the restore command runs, the saved size is
    used and cards survive.
  - **App screenshots on hc:** first paint, statuses (done/working from
    hooks), mail badges and flights, and cards.
  - **Real Claude:** started via `bgr spawn` on hc; hook and native status
    both came through. Told a codeword, then `hc server stop`. On
    reconnect the app resumed it, and it answered "OSPREY-7".
- **Differences to know:**
  - when the app disconnects, terminals reflow to 200x120 (hc's `headless`
    config can change this);
  - `hc send` won't type into a blocked program, which matches our
    hold-while-blocked mail rule;
  - finished terminals stay in hc's list for a day unless a subscribed
    client removes them (the translator does);
  - no screen heuristics (bell, prompt text) beyond the title;
  - no auth beyond the socket, the same as ours.
- **Not done yet:**
  - choosing hc in the config, not just `BG_LOCAL`/a host command;
  - a remote test (`--via ssh box hc connect`, or through
    `battleground-link`);
  - moving the screen heuristics into the translator, or dropping them;
  - deciding whether `battleground-daemon` goes away.

## 19. Round 11: a real second machine

2026-12-22. Laptop side: this Mac Mini (`buckwheat`). Remote: a NixOS x86_64
dev server on the same tailnet, 7 ms away by `tailscale ping` (direct). The
remote ran an isolated herdr-core 0.1.23 (own session, socket and state under
`~/.cache/bg-remote-test`), so the live `herdr server` there was not touched.

Measured with `crates/hc/examples/remote_probe.rs`, which takes any host
command: connect, create a `cat` session, attach, 300 single-byte keystrokes
timed to their echo, drop the connection, reconnect and reattach.

| Path | Connect + hello | Keystroke echo p50 / p95 / p99 | Reattach | Result |
|---|---|---|---|---|
| Local core (baseline) | 133 ms | 0.45 / 0.65 / 0.90 ms | 35 ms, screen restored | ok |
| `battleground-hc --via ssh box …/herdr-core connect` | 139–164 ms | 6.8 / 11.4 / 23.5 ms | 134 ms + 15 ms snapshot, screen restored | ok |
| `battleground-hc --via battleground-link proxy <id>` (iroh) | 380–950 ms | 5–6 ms while it works | – | **stalls about 5.4 s into every connection** |

- **ssh works.** Keystroke latency is the network round trip and nothing
  more. The translator test also passes on herdr-core 0.1.23.
- **The iroh link does not work between real machines yet.** Three probe runs
  out of three stopped echoing between 5.4 and 5.9 s after connecting. The
  bare link shows the same thing with herdr-core out of the picture (remote
  end replaced by `cat`, 20 lines a second): one run stopped at 5.4 s and
  never recovered in 20 s; another delivered everything, but 5 to 15 s late.
  The same echo over ssh lost nothing (p50 7.0 ms).
  - The remote link logged `authentication failed` on some incoming
    connections.
  - Not diagnosed. The timing fits iroh moving from the relay to a direct
    path a few seconds in. Next: turn on iroh's tracing in the link, try iroh
    1.7 (the link is on 1.4), and compare relay-only against direct-only.
- **First terminal on a cold core took 7.1 s to create** (the holder
  starting). Later creates took 20–30 ms.
- **Translator bug:** through `--via`, `Hello` reports this machine's
  hostname, not the remote core's name. Goes away with a native client.
- **The link's `daemon` stream is hard-wired** to `battleground-daemon proxy`
  beside the binary. The test put a wrapper script there to reach herdr-core.
  The transport abstraction should name the service to run instead.
- **A killed client leaves its `battleground-link proxy` process running.**
- Not tested: a remote without Tailscale (real NAT), the browser SOCKS
  tunnel, a real Claude session on the remote.

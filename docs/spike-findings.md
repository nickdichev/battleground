# Tech stack spike: gpui + libghostty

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

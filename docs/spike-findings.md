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
  `libghostty-vt.a` with **Zig 0.16** (`GHOSTTY_SOURCE_DIR` /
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

(in progress)

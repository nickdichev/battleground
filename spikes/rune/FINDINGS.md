# Rune spike (plan T8): findings

Rune: https://github.com/anomalyco/rune, branch `dev`, pinned at
**`60692252b953373ac66b1322550544fcb3999d4f`** (2026-12-23, "fix(paint): track parked_topo_gen…").
Machine: the M4 Pro used for spike-findings §4 and T7. Done in one session, 2026-12-23.

## Recommendation

**Stay on gpui for the state-layer work, and make Rune the named fallback renderer.**

- Rune passed every check in the plan: `grid()` fed by libghostty-vt, pan, pinch zoom, one
  Kitty image, then 24 busy terminals. Every step worked on the first or second build, with no
  patches to Rune.
- Its per-frame cost is in the same range as the gpui app. Statically it is about 1 ms
  cheaper at 0.5× and about 1 ms (at most) dearer at 1×. Neither renderer comes near the frame budget at
  60 Hz. Speed is no reason to switch.
- Switching now would mean rewriting the renderer, input and canvas code while T3–T6 rebuild
  the state layer underneath them. It would also add a pre-release framework with daily
  commits, a newer toolchain and one vendor that accepts no pull requests.
- **When to revisit:** look again in either of two cases.
  - gpui stops holding the display rate. (The 33 ms pacing in the table below was only gpui
    0.3's default cap for *inactive* windows. T7's review measured 16.7 ms with the window
    active, or with the cap off, so this is not a reason today.)
  - We start the terminal-renderer backlog from §5: selection, box drawing, level of detail and
    accessibility. Rune already ships much of that in `grid()`. Before then, spend one or two
    days on an input spike in Rune (keys through `key::Encoder`, mouse, selection, IME,
    resize). Input is the half this spike didn't touch.

## What was built

`spikes/rune/` is its own cargo workspace (its own `[workspace]` table and `Cargo.lock`). The
root manifest and lockfile are untouched. About 900 lines in `src/main.rs` and `src/term.rs`.

- **Terminal model**: libghostty-vt 0.2.2, the same crate and version as the app on
  `state-layer`. A PTY comes from portable-pty 0.9, read on a thread per terminal and fed on the
  UI thread in `AppSpec::poll`. VT queries are answered back to the PTY.
- **Screen → `grid()`**: each libghostty row becomes one `GridRow`:
  - the line text, with colour, bold, italic and underline `Span`s;
  - background runs from `.fill()`;
  - wide glyphs and emoji pinned to their column with `.cell()`.
  
  Rows are kept in a map keyed by a hash of their content, so a row that only scrolled hands
  Rune the same `Rc<GridRow>`. Rune then reuses its shaped layout. The cursor uses
  `grid_caret` and `grid_caret_color`.
- **Camera**: one "world" element holds every node, with `live_offset` + `live_scale`
  (`origin(0, 0)`). Pan (`on_wheel`) and pinch / ⌘-scroll (`on_magnify`) only set two `Live`
  values and call `tx.live_only()`. The view is not rebuilt for camera moves. The camera math
  and the node layout (90×26 cells, Menlo 13 px, line height 1.3, 6 pt padding, 28 pt header)
  are the gpui app's.
- **Kitty image**: libghostty parses the protocol. Its placements become `Pixels` (RGBA) on an
  absolutely placed `el()` inside the node, sized from the cell size the program was told.
- **Stress**: `SPIKE_STRESS=24` runs the gpui probe's busy script verbatim at the gpui probe's
  node positions. It also runs the same three camera scenarios with the same 2.5 s warm-up and
  5 s per scenario, then a fourth, a continuous zoom. It prints statistics, kills the shells
  and quits.

## What worked

1. **`grid()` with libghostty-vt.** Shown in `shots/one-terminal.png`:
   - 16-colour and bold text, background runs and inverse;
   - CJK pinned to two columns;
   - colour emoji (🚀✨), underline and italic;
   - the caret.
   
   The `GridRow` API maps almost one to one onto the gpui app's `TermFrame`, which already
   builds segments, runs and background spans. The port was mechanical.
2. **Pan and pinch zoom.** A scripted headless run drives the real handlers
   (`scripts/pan-pinch.json`: three wheel pans, then two pinches of +0.4). Rune's element tree
   afterwards puts node 0 at the drawn rect `(130.4, -72.4)` at scale 1.96, which is exactly
   what the camera math gives. Text is crisp at 1.96× (`shots/after-pan-pinch-1.96x.png`).
   Rune rasterizes at 2^(1/4) scale steps while the scale changes, then re-rasterizes at the
   exact scale 0.1 s after it stops.
3. **Kitty image.** A 192×96 RGBA image sent with `a=T,f=32`, chunked, is placed at row 5,
   column 51. It lands on that cell at the right size and stays put under pan and zoom.
4. **24 busy terminals, windowed, real PTYs.** All three scenarios plus continuous zoom held a
   steady 16.67 ms frame interval (p95 ≤ 16.74 ms) on this display. Text stays legible as
   glyphs even at the 0.21× fit-all zoom (`shots/live-24-fit-all.png`,
   `shots/live-fit-all-closeup.png`). No shells were left running after any run.
5. **Agent tooling.** `--snap`, `--scene`, `--script`, `--tree` and `--strip` render and
   inspect the real renderer without a window or Screen Recording permission. Every check above
   was made that way. It is better than our `render_to_image` screenshot feature.
6. **Building it.** Nothing to vendor and no `[patch]`. A clean release build of the spike
   with this feature set takes about 1 m 35 s. The binary is 44 MB (it includes the `tooling`
   and `frame-profile` features).

## What did not work, or needed a workaround

1. **devenv's Rust is too old to read Rune's manifests.** cargo 1.98.1 fails with
   "`default-features = false` cannot override workspace's `default-features`" (Rune pins
   1.99.1). Workaround, run from the repo root's devenv:
   `devenv shell -- nix shell nixpkgs#rustc nixpkgs#cargo -c cargo build --release`. That
   gives nixpkgs rustc and cargo 1.99.1 over devenv's Zig 0.15.2 and Apple SDK. T7's devenv
   bump (rustc 1.100.1) would remove the need.
2. **`debug` on the release profile silently makes libghostty a Zig Debug build.** cargo sets
   `DEBUG=true` for build scripts, so `libghostty-vt-sys` passes `-Doptimize=Debug`. In that
   mode `Page.verifyIntegrity` runs on every scroll, and 24 busy terminals stalled the UI
   thread completely (found with `sample`). This is not a Rune problem. It applies equally to
   the main app if anyone adds `debug = …` to its release profile. Set
   `LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast` if debug info is ever needed.
3. **My first feed loop starved the UI.** It parsed inside the `try_recv` loop, so 24
   producers kept the loop going. I fixed it the gpui app's way: take what is queued, then
   parse once. Wakes from the reader threads are also coalesced to at most one per frame (an
   atomic flag cleared in `poll`).
4. **Colour emoji need Rune's `png` feature** (Apple Color Emoji is `sbix` PNG). With
   `default-features = false` they are silently blank.
5. **Box drawing has gaps** (`┌─┬─┐`): Menlo's glyphs don't fill a cell with 1.3 line height.
   The gpui app has the same gap. Rune's way to fix it is `GridRow::shape` (vector strokes over
   the row), which I didn't try.
6. **Discoverability.** Many `El` methods (`live_scale`, `on_wheel`, `on_magnify`) are
   generated by macros, so grepping the source misses them. The rustdoc comments are thorough,
   though, and the spike compiled on the first try apart from one borrow error of mine.

**Not attempted (out of the time box):** keyboard input, mouse reporting, selection, IME,
resize, scrollback scrolling, PNG (`f=100`) Kitty images, colour-block level of detail, GPU
time, memory, input latency, Linux and Windows.

## Frame cost against the gpui app

**What was measured.** Release builds on the same machine and display, with 24 busy terminals
running the gpui probe's script plus one login shell, at the gpui probe's node positions and
camera scenarios, over 5 s each. Figures are p50, except intervals (p50 / p95).

- **Rune `update`**: Rune's own `FrameEncoded::update_ms`. It covers the main thread from frame
  start to built frame: events, `poll` (our libghostty feed, snapshot and `GridRow` build), the
  view, layout and paint. It is a superset of what gpui's two numbers cover.
- **Rune `encode`**: `encode_ms`, which covers uploads, draw encode and submit. gpui's
  equivalent is not instrumented.
- **gpui**: the T7 report's `render()` + terminal paint, which leaves out VT parsing and gpui's own layout,
  scene and Metal encode. Neither side counts GPU time.

| Scenario | Visible | gpui 0.3 (T7): interval / render / paint | gpui render+paint | Rune: interval | Rune update (of which grid rows) | Rune encode |
|---|---|---|---|---|---|---|
| fit-all (Rune 0.211×) | 25 | 33.3–16.7 / 2.1 / 0.26 | **≈2.4 ms**, colour blocks | 16.67 / 16.73 | **3.0 ms** (1.2), glyphs | 1.3 ms |
| 1× at (1150, −20) | 4 | 33.3 / 0.74 / 0.91 | **≈1.7 ms** | 16.67 / 16.71 | **2.4–2.5 ms** (1.0–1.1) | 0.45 ms |
| 0.5× at (1150, −20) | 12 | 33.3 / 2.1 / 3.1 | **≈5.2 ms** | 16.67 / 16.71 | **2.9–3.0 ms** (1.2) | 1.2 ms |
| continuous zoom 1×↔0.25× | varies | not measured | — | 16.67 / 16.72 | **7.5–8.0 ms**, p95 9.2–10.1 | 1.0 ms |

The Rune figures span two runs; the zoom row is the camera mode Rune uses (`live_scale`).

Notes:

- **gpui's intervals don't measure cost.** gpui 0.3 paces redraws to 33 ms (T7). Rune redrew
  every 16.67 ms with no drops. That interval is the display's refresh, so it measures
  nothing either. Compare the per-frame cost columns.
- **Fit-all is not like for like.** The same fit-all formula on the same node positions gives
  0.211× here (the gpui scene also has cards, so its zoom may differ slightly). At that zoom the
  gpui app is below its 6 px glyph cut-off and paints colour blocks. Rune paints every glyph
  and still costs about 3 ms.
- **The 1× gap is mostly our `poll`.** At 1×, about 1.1 ms of Rune's 2.4 ms is my
  `GridRow` build for all 25 terminals, visible or not. The gpui app builds frames only for
  terminals it renders. Building rows only for visible nodes would likely close most of that
  gap.
- **Continuous zoom is the expensive case.** The scaled subtree draws through a layer and
  re-rasterizes glyphs at each scale step. At about 8 ms (p95 about 10 ms) it fits 60 Hz but
  not 120 Hz. Re-shaping at `13 px × zoom` every frame instead (gpui's approach,
  `SPIKE_RESCALE=1`) costs about the same during zoom (8.0 ms) and 0.5–0.7 ms more when
  static. The gpui app was never probed under continuous zoom, so there is no gpui number to
  compare against.
- **Base (pre-T7) numbers** from the T7 report, interval / render / paint: fit-all 5.5 / 0.16
  / 3.2, 1× 2.4 / 0.04 / 1.1, 0.5× 9.4 / 0.15 / 3.8. Those intervals were unpaced, so they
  measured throughput. The newer T7 numbers are the fairer baseline.

## Reproduce

From `spikes/rune/`, inside the repo's devenv with the 1.99.1 toolchain from `nix shell`:

```
devenv shell -- nix shell nixpkgs#rustc nixpkgs#cargo -c cargo build --release
./target/release/rune-spike                         # one shell + Kitty image; scroll pans, pinch or ⌘-scroll zooms
SPIKE_STRESS=24 ./target/release/rune-spike         # opens a window for ~23 s, prints the table's numbers, quits
SPIKE_STRESS=24 SPIKE_RESCALE=1 ./target/release/rune-spike   # re-shape per zoom instead of live_scale
# headless, canned content (no PTYs):
./target/release/rune-spike --snap one.png --scene one --size 1272x700 --scale 2
./target/release/rune-spike --scene one --script scripts/pan-pinch.json --snap after.png --at 1 --size 1272x700
SPIKE_STRESS=24 ./target/release/rune-spike --snap fit.png --scene fit-all --size 1272x700
```

Set `CARGO_INCREMENTAL=0`. Don't put `debug` on the release profile (see "What did not work",
item 2).

## Third-party code

Before building I read Rune's build scripts that are in this graph. Only `rune-preview`'s
build script runs (`rune-cli` and `rune-update` are not dependencies). It reads `.git` refs
with `std::fs` and runs `rustc -vV` only under the `hot` feature, which is off here. The
other build scripts belong to ordinary crates.io crates (libc, proc-macro2, syn, nix,
portable-pty, wasm-bindgen and so on) and to libghostty-vt-sys, which the app already builds.
Nothing else Rune's docs suggest (`rune` CLI, `scripts/*`) was run.

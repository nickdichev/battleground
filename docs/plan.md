# Plan: acting on the 2026-12-31 scan

The ordered work that follows from the decisions in
[scan-2026-12-31.md](scan-2026-12-31.md). **Status: proposed, waiting for the
owner's approval.** Nothing here has been started.

Each numbered item is one pull request from its own worktree. Items in a
phase can run in parallel unless "after" says otherwise. Every item ends
with the checks of the phase it is in, and says in the pull request what was
run.

## Order, and why

1. **Clear out** first: deletions make every later change smaller and every
   build faster, and they touch many files, so they should land before
   anything else is in flight.
2. **Checks** second: the formatting commit rewrites every file, so it must
   land while nothing else is open; after it, every later item is held to
   clippy, format and tests that cannot skip.
3. **Bugs** third, each with a regression test.
4. **Behavior changes** that were decided.
5. **Tests**: the shared kit, goldens, properties, the headless harness.
6. **Structure**: the refactors that the harness then protects.

## Phase 1: clear out

| # | Item | Notes |
|---|---|---|
| 1.1 | Delete `crates/daemon`, `crates/proto`, `crates/hc`, `crates/link` | Remove from `members`; drop the second libghostty pin. Check `cargo tree` loses tokio and iroh |
| 1.2 | Remove the old-daemon import | `src/olddaemon.rs`, `crates/state/src/import.rs`, `State::import*`, `bgr state import`, `bg-import` handling, `rusqlite` from three manifests, `pkg-config`/`sqlite` from the flake, the `BG_CANVAS_FILE`/`BATTLEGROUND_SOCKET` variables |
| 1.3 | Shrink `crates/transport` to `local` | Remove `ssh`, `iroh`, `command`, external transports, `Target::from_config`, the `bg-net:` facts parsing. Config: drop `command=`/`daemon=`/`transport="iroh"` host forms and fix the template's host comments; the app's `HostPlan` keeps "host entry → hc machine". Rewrite `docs/design/transport.md`. After 1.2 |
| 1.4 | Remove `BG_NO_DAEMON`, `LocalPty`, `run_demo`/`demo_step` | `BG_SHOT_SCENE` becomes required with `BG_SHOT_DIR`. Needs a terminal without a PTY for the existing terminal unit tests and `BG_STRESS`: add `TerminalSession::offline` here (item 5.4 builds on it) |
| 1.5 | Remove unused harness code | `install_hooks`, `uninstall_hooks` and helpers, `osc7577::send`, `osc7577::agent_pid`, `spawn --outlive-parent`; `model::Unknown` and `addr::KINDS` in `crates/source`; the unused `serde` dependency in `crates/cli` |
| 1.6 | Docs | Move `docs/spike-findings.md` and `docs/plan-state-layer.md` to `docs/archive/` with a "historical" line. Correct `docs/design/sources.md` (unknown kinds and protocol refusal are not built; status; the "Not built" list), `desk.md`, `harness.md`, `fleet-viz.md`, `state.md`'s API outline. Fix the `--help` gaps (exit code 3, `--until` words, `open` kinds) |

Checks for this phase: `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo clippy -p battleground --features screenshot -- -D warnings`, `cargo test
--workspace` with `hc` on `PATH` and no `skipped:` lines.

### Found during phase 1

Not fixed in phase 1; each fits a later phase, except the archive note, which records a move already made.

- **Phase 2 (clippy, 2.1; done):** the `scene_drag` field (`src/canvas.rs`) is never
  read outside the `screenshot` feature, which is one of the known clippy warnings (2.1);
  gate it with the scenes.
- **Phase 2 (conventions; done in 2.1):** after 1.1, `cargo tree --workspace --target all`
  still finds one tokio, through gpui's wasm-only `wasm-bindgen-futures`. It is
  in no target we build and only in `Cargo.lock`. Say so where the conventions
  say "no tokio" (`docs/rust-conventions.md`), so the next check for tokio
  does not chase it.
- **Phase 6 (structure):** `is_outer_terminal_var` is written twice with the
  same list, in `crates/transport` and `src/pty.rs` (a third copy was in
  `crates/proto`, deleted by 1.1). Keep one.
- **Phase 6 (nit):** `TermSession::new`'s doc comment (`src/terminal.rs`) says
  "False for daemon sessions", old-daemon wording.
- **Phase 6 (nit):** the doc comment of `send_in` in
  `crates/harness/src/osc7577.rs` has uneven line breaks.
- **Archive:** `docs/briefing/index.html`, a pre-herdr-core briefing that
  describes `crates/proto` and iroh, moved to `docs/archive/briefing/` with
  the other two historical documents (item 1.6); nothing linked to it.

## Phase 2: checks

| # | Item | Notes |
|---|---|---|
| 2.1 | Clippy clean (**finished**) | Fix the 6 warnings on `main` (they were 7 until 1.1 deleted a legacy crate; they include screenshot-only items to gate, a type alias, item orders and a test lint: list them with `cargo clippy --workspace --all-targets`). Add `[workspace.lints]`, `[workspace.package]` and `[workspace.dependencies]` as proposed in [rust-conventions.md](rust-conventions.md); each crate opts in. Add the missing `// SAFETY:` comment in `src/theme.rs`. Done: both clippy commands pass with `-D warnings`. Five lints of the proposed block (`needless_pass_by_value`, `trivially_copy_pass_by_ref`, `unused_self`, `unnecessary_wraps`, `option_option`) had about 70 hits that change signatures, so they are `allow` in `[workspace.lints]` until phase 6 |
| 2.2 | Format once (**finished**) | `rustfmt.toml` (`edition = "2024"`, `max_width = 180`, `use_small_heuristics = "Max"`), one commit that is only `cargo fmt --all`, its hash in `.git-blame-ignore-revs`. **Nothing else may be open when this lands.** Then remove "do not run `cargo fmt`" from `AGENTS.md`. **Finished:** the rule is gone; `cargo fmt --all --check` must pass, and `.git-blame-ignore-revs` lists the formatting commit |
| 2.3 | Pin herdr-core | Package it the way the owner's Nix config does (`dotfiles/pkgs/herdr-core`: the release tarball from `releases.herdr.dev/core/<version>/`, installing `herdr-core` with an `hc` link), as `nix/herdr-core.nix` here at the same version, used by `devenv.nix` and the flake's checks. `BG_REQUIRE_HC=1` in the dev shell turns `need_hc!` into a failure; the same for missing `python3` and `script`. `LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast` in the dev shell. **Finished:** the package is `nix/herdr-core.nix` (also `packages.<system>.herdr-core` in the flake); the flake `checks` that use it are item 2.4 |
| 2.4 | Flake `checks` and `just check` (**finished**) | Below. After 2.1–2.3. **Finished:** `checks.<system>` for x86_64-linux, aarch64-linux and aarch64-darwin (`clippy`, `fmt`, `doc`, `test`, beside the packages `bgr` and `herdr-core` that `main` already made checks; on aarch64-darwin also the `battleground` package, `clippy-app`, `clippy-app-screenshot`, `test-app`), crane, dev profile. `just check`, `just lint`, `just test`. Sandbox answer: **no**, the herdr-core tests cannot run in a Nix build (below), so `test` runs the unit tests (less one that needs `/bin/ps`) and the herdr-core tests stay in `just test`. The darwin checks were built on the owner's Mac; Nixbot builds the x86_64-linux ones (its first `test` failed one unit test that needs CA certificates, now skipped on Linux); build 15 passed all six; it leaves the aarch64 ones out, and `just check` builds the darwin ones on a Mac (see [development.md](development.md#the-flake-checks)). Eight doc-link warnings fixed and `rustdoc::invalid_html_tags` allowed in `bgr` (its doc comments are `--help` text) so `doc` passes |
| 2.5 | Isolation | **Done.** An explicit `HC_SOCKET` beats `HC_TERMINAL_SOCKET` in `crates/transport`, with a test. Screenshot scenes refuse to start unless the core is isolated. `just shot <scene>` builds a temp core, runs the scene and stops the core. Update `AGENTS.md`, `development.md` and the worktree skill |
| 2.6 | Panic log | **Done.** A panic hook in the app and `bgr` (not `bgr hook`) that appends the panic and a backtrace to a log file under the state directory. The app shows a "something broke, restart" notice and keeps running. The watch thread reports its own end as a `Change` so a dead thread is visible |

### 2.4 in detail: what Nixbot needs

Nixbot evaluates the flake's `checks` output and builds each derivation in it
as its own job, reported as a GitHub check run. It builds nothing from
`packages` unless it is also under `checks`. The owner's instance builds
`x86_64-linux` only, in the Nix sandbox.

So:

- `checks.x86_64-linux` (what Nixbot runs), built with crane from the shared
  dependency derivation:
  - `package-bgr`: the `bgr` package itself. This is the first proof that
    `bgr` builds on Linux.
  - `clippy`: `cargoClippy` with `--all-targets -- -D warnings` for the
    crates that do not need gpui.
  - `fmt`: `cargoFmt`.
  - `test`: `cargoNextest` (or `cargoTest`) for the same crates, with the
    pinned herdr-core on `PATH` and `BG_REQUIRE_HC=1`.
  - `doc`: `cargoDoc` with warnings as errors.
- `checks.aarch64-darwin`: the same, plus the app (`package-battleground`,
  clippy with and without `--features screenshot`, the app's unit tests).
  Nixbot will not build these; `just check` does, on the Mac.
- `just check` runs `nix flake check -L` for the current system. `just test`
  and `just lint` run the cargo commands directly for a fast loop.

One thing must be proven before the `test` check can be trusted in the
sandbox: the herdr-core tests make their temp directories under a hardcoded
`/tmp` and start real server processes on unix sockets. They need to use the
build's temp directory while keeping socket paths under about 100 bytes, and
herdr-core has to run inside the sandbox at all. If it cannot, the `test`
check runs the unit tests only, and the herdr-core tests stay in `just test`
until a non-sandboxed runner exists. The item is done when that is known
either way and written down.

**The answer (2026-12-31): they cannot**, and not because of `/tmp`. Details
in [testing.md](testing.md#the-flake-checks).

- macOS, proven: the sandbox is off on the owner's Mac, and even an
  unsandboxed Nix build stops at the first test helper that runs `/bin/ps`,
  which the build user may not run. A sandboxed build only takes more away.
- Linux, reasoned: the sandbox has only `/bin/sh` by default; the tests run
  `/bin/cat`, `/bin/ps`, `/usr/bin/script`, `/bin/zsh` and `/usr/bin/perl` by
  absolute path. It has a writable `/tmp`, so the hardcoded `/tmp` is not the
  obstacle.
- So the `test` check runs `--lib --bins` for every crate but the app (and
  `test-app` the app's unit tests on a Mac), skipping the one transport unit
  test that runs `/bin/ps` (and on Linux the platform-verifier test, for want
  of CA certificates). The way to more: the test kit (5.1) looks its
  tools up on `PATH`.
- Nixbot builds `checks.x86_64-linux` (it allows import from derivation);
  its build 7 passed all but `test`, which then got the Linux skip, and
  build 15 passed all six.
  Evaluating the Linux checks on the Mac needs nixpkgs overridden, because
  the devenv-nixpkgs input patches nixpkgs in a build for the target system
  (import from derivation); for the same reason Nixbot could not evaluate the
  aarch64 checks, and since 2027-01-01 it leaves them out.

## Phase 3: bugs

Each with a regression test that fails before the fix.

| # | Bug | Fix |
|---|---|---|
| 3.1 | Terminal ids with letters | **Done.** (#36 did the id grammar and list order; this finished the rest.) One resolver shared by `Ctx::resolve` and mail: a token that is exactly an existing terminal's id on that machine is that terminal, otherwise a name. Drop the bare-number shorthand. Refuse a `--name` equal to an existing id, a reserved word, or containing `:` or `/`; warn on a duplicate. Sort `bgr list` by creation, not by parsing the id. Test: start enough terminals on one core to reach letter ids (or seed them), then `read`, `wait`, `mail send` by id. Update `guide.md` |
| 3.2 | Mail to agents not started by `bgr spawn` | **Done.** A terminal whose root command is an agent is as before. One whose root is not an agent but whose foreground program is (herdr-core's `foreground`: `argv[0]`, else the process name; `harness::for_foreground_program`) follows the owner's rule, "type only a fixed nudge, only at an idle interactive Claude": no hooks, never `--via inject`, and the fixed line ``: '[Battleground] New mail from someone. Run bgr mail read and act on it.'`` (the no-op `:` with the notice single-quoted, so inert at a sh, bash or zsh prompt: nothing runs, the mail stays unread; a `bgr spawn`-ed Claude's nudge, naming the sender, is unchanged) only while hc's status says `app: claude-code`, `state: idle` (sent with `if: idle`); otherwise nothing is typed and it is `inbox_only` (the review of #60 ran a sender's name and an inject body at the prompt of a shell whose `claude` did not read the tty). `bgr mail send` adds `"inbox_only"` to each JSON entry and one stderr line per such recipient; exit code unchanged. The line can still land at the shell prompt: if the user quits Claude during hc's quiet wait (about 3 s, up to 60 s with a draft such as a typed `/exit`), or when hc's status is stale (one printed before a non-interactive `claude -p` starts persists into it, so the line is typed into it and the shell reads it when it exits); both now end with a line that does nothing (the re-review of #60 (https://github.com/nickdichev/battleground/pull/60) showed the earlier line's backticks ran `bgr mail read`, and its unquoted `[Battleground]` globbed to a one-letter file and ran it with the mail text as arguments). Not closed: hc's status is trusted, so the line can be typed at a program that is not a Claude, which reads it as input; closing the quit race needs herdr-core to check the foreground pid when it types; no test used a real Claude. Was: Pick the harness from the foreground program. `bgr mail send` says on stderr, and in its JSON, when a recipient has neither hooks nor a nudge |
| 3.3 | Terminal sessions never freed | **Done.** Key sessions by node id (or clear the slot) in `remove_node`; release Kitty images on drop (gpui 0.3.0 frees an image's atlas tiles itself once the dropped session held its last `Arc`); stop the `killed` set growing |
| 3.4 | Text attributes not drawn | **Done.** `build_frame` carries each run's attributes (`Run`, `Attrs`, `Underline` in `src/terminal.rs`) and `paint_frame` draws them: italic with the italic face, faint as a half-opacity text color, invisible shaped but not drawn (still selectable and copied), every underline style and strikethrough as bars of its own (gpui's wave for curly), snapped to device pixels and kept inside their row at any cell size. `sgr_attributes` and `recording_less` changed; `attributed_blanks` is new. Blink, overline, underline color and cursor blink are still not drawn. Was: Carry italic, underline (with style), strikethrough, faint and invisible through `build_frame` to `paint_frame`. Tested by the frame goldens of 5.4, so land after it or with it |
| 3.5 | Overflow on label numbers | **Done.** `saturating_add` in `attention.rs` (three sums were unchecked; the other uses were already saturating), with two tests using `ms = u64::MAX`. No other unchecked label arithmetic was left in the file |
| 3.6 | `bgr` panics on a closed pipe | **Done.** `default_sigpipe` at the start of `main` for every command but `hook` (which keeps Rust's ignoring of SIGPIPE, so a hook is never killed by a signal); `bgr … | head` now dies quietly from the signal. The panic log no longer skips failed prints. Was: Restore default `SIGPIPE` at the start of `main`, not in `bgr hook`. Test: `bgr list` into a reader that exits. Then drop the panic log's filter for `bgr`'s failed prints to stdout or stderr (`skipped` and `failed_print` in `crates/config/src/panics.rs`, from 2.6) |
| 3.7 | Source records vanish silently | **Done.** Count snapshot and push parse failures, keep the last error, show both in `bgr source list` (and `--json`) and the app's settings row |
| 3.8 | `Model::runs` grows for ever | Prune finished runs with the history. **Done.** `prune_history` (every 30 s and after a join or a history reply) also drops finished runs that started and ended before the 7-day cut, with their events and trace; it keeps live runs and each agent's newest finished run |
| 3.9 | Small ones, one pull request | **Done.** Four in #54 (https://github.com/nickdichev/battleground/pull/54): the zoom clamp, `strip_prefix`, the CLI source test and the `card_set` size check (a non-finite side of a size is ignored and the old value kept, unlike a font, which is cleared). The fifth, the `401` token hint, in #61 (https://github.com/nickdichev/battleground/pull/61) (owner's decision: desk item `ec5209ba-1e01-4272-8fff-93e0ca73846c`): a source that answers HTTP 401 or 403 has a down reason, in `bgr source list` and the app's Settings row, that says the token was rejected and names its `token-env` variable (never the token), or that the variable is unset or none is configured |

## Phase 4: decided behavior

| # | Item | Notes |
|---|---|---|
| 4.1 | The app launches agents through `harness.launch` | **Done.** One launch path with `bgr spawn`: hooks, prompt position, note, resume record. `state::launch::agent_spec` (the note, trust line and `harness.launch`, moved out of `bgr spawn`) builds the terminal for both; the app adds a login shell around it. A worker the app starts under an orchestrator now gets the note and trust line as a spawned one does; a prompt goes before the user's flags, not after. Was: the app ran a shell script that added `--settings` only when `bgr` was on `PATH` |
| 4.2 | Merge with the user's own flags | **Done.** Battleground's hooks are merged into a user `--settings` (file or inline JSON, `--flag v` or `--flag=v`), and its note and trust line appended to a user `--append-system-prompt`, in `harness.launch`, so `bgr spawn`, the app and resume all get it. Hooks do not conflict: the user's groups first, ours after, both run; every other setting is the user's. A settings *file* is read only when the agent runs on this machine (a relative path from the launch's cwd; a regular file of at most 1 MiB) and its merge goes to a private copy (mode 0600, `battleground/settings` in the state directory) whose path is passed, so the file's contents never reach argv, `bgr list` or the resume command. What can't be merged (a remote file, unreadable, not a JSON object) is passed as given without our hooks, and `bgr spawn` warns on stderr. The record keeps the user's `--settings` (a relative path made absolute) and resume merges again. Mail trust is left as it was (a worker with its own system prompt trusts mail only with `--trust-mail`, which now appends the line instead of failing). Was: the user's flag replaced ours |
| 4.3 | Exit and ⌘W | A plain shell that exits still closes its pane. A terminal with a role or an agent program stays as "exited" until closed. ~~⌘W on a live agent asks first~~ **Done** (the one confirm rule, `src/ui/confirm.rs`); **Done** too: `attention::keeps_pane_when_exited` (a role label, or an agent program in `argv` or the foreground) decides; the app closes only a plain shell on exit (`on-exit="keep"` still keeps all), and an exited pane says "exited with code N" / "ended by signal N" in its badge or placeholder. No change to `bgr`'s output shapes. Agents see the change while the app runs: an ended agent or worker stays in herdr-core until its pane is closed, so `bgr list` shows it `alive: false`, `bgr wait` sees it finish, the parent's finished-child attention fires and `finished_ms` is the real end time |
| 4.4 | `bgr wait` | **Done** in #67 (https://github.com/nickdichev/battleground/pull/67). Reproduced with a real Claude worker on an isolated core: Esc (`hc interrupt`) ended a running turn with no `Stop` hook, so the hook stayed `working` while hc's status went `idle` (its `turn` up by one); attention showed `idle` (`signal: program_status`) and `bgr wait` timed out (exit 1, "timed out; t4 is idle"). A turn that finished on its own returned as before. The default (no `--until`) now returns on `blocked` or `done` (as before, so a worker already done when the wait begins returns at once), or when a turn that was running at or after the wait began has ended, whatever is shown then (`idle`, `waiting`): `attention::Until::TurnEnd`, which compares no time with the waiting machine's clock (a newer `bg.turn` counts only with a report newer than it: after an interrupt, the next prompt's `UserPromptSubmit` alone is a turn beginning, not ending). `--until` is unchanged. Was: First reproduce: a real Claude worker, `bgr wait` on it, watch `attention.signal` after it stops. Then: return on `blocked`, or when a turn that was running at or after the wait began has ended |
| 4.5 | No frame for hidden output | **Done.** Skip `cx.notify()` when the terminal that produced output is off screen, minimized or on another project in both splits. Measure with `BG_STRESS` before and after. Done: `on_output` asks for a frame only when the body is drawn in a split (or the batch was more than data, a copy request, or a new title); the `BG_STRESS` feed follows the same rule, and the run has a fourth position, `stress-away`. Numbers are in the PR |

## Phase 5: tests

| # | Item | Notes |
|---|---|---|
| 5.1 | `crates/testkit` (**done**: the kit and the moves below; the flake `test` check still runs unit tests only, because two herdr-core tests fail in a Nix build, see testing.md) | One `Root`, `Core`, `Pair`, `via`, `slow_via`, `within`, `until` and one `isolate()` for all six test files; a socket-path length check; a deadline on every child `bgr` so a hang fails instead of hanging; tools (`ps`, `cat`, `script`, `zsh`, `perl`) found on `PATH` instead of `/bin/…`, so the flake `test` check can run the herdr-core tests (2.4) |
| 5.2 | Goldens for `bgr` (**done**: `crates/cli/tests/golden.rs`, 19 tests, snapshots in `crates/cli/tests/snapshots/`; see testing.md; it showed bugs 22 to 25 of the scan, recorded as they are; exit 75 (a kill on a machine whose line goes, an action with no reply), the `--host b` lines and a source that is down are goldened; not reached, with the reasons in testing.md: a successful `browse` and the "too slow to be listed" lines) | `insta` snapshots of every command's JSON and text, every error line with its exit code, `bgr guide` and each `--help`. Changes show in review; there is no compatibility promise. After 3.1 |
| 5.3 | Properties | **Done.** `proptest` for the frame codecs, OSC 7577, labels, addresses and ids, document parsing, `config::parse`, the cleaners, `ops` (applied twice equals once; every node in one region) and attention. Build `cargo fuzz` targets for the frame readers; do not run them in checks. Done: `proptests.rs` in `config`, `hcclient`, `harness`, `source` and `state` (plus `clean_text` in `out.rs` and `clean` in `src/remote.rs`), about 2 s in all; `fuzz/` holds `hc_frame`, `source_frame` and `osc7577` (its own workspace; `cargo build` in `fuzz/` shows they build; `cargo-fuzz` and nightly are not in the dev shell). Two bugs found (properties ignored, not fixed): scan bug 19, `card.edit_item` is not safe to apply twice; scan bug 20, `clean` lets format characters (tag characters, U+2060-2064, U+00AD, U+180E) through. How to run: `docs/testing.md` |
| 5.4 | Frame goldens | **Done.** `src/terminal/golden.rs`: `dump(frame)` prints a `TermFrame` as text (rows, segments, runs with color and bold, background spans, cursor, images; every frame struct destructured without `..`, so a new field fails to compile until `dump` prints it), and `insta` snapshots on `TerminalSession::offline` (from 1.4) for SGR attributes, colors, wide characters, wrap and resize, the alternate screen, scrollback, selection, cursor, a Kitty image, and two committed recordings (a bash session, `less`). Colors print as scheme tokens; a test pins the default scheme for its thread (`theme::pin_default_for_test`). `sgr_attributes` records today's frame, with only bold and inverse: 3.4 changes it. Was: `TerminalSession::offline`, `dump(frame)`, and snapshots for SGR attributes, colors, wide characters, wrap and resize, the alternate screen, scrollback, selection, cursor, a Kitty image; two or three committed recordings |
| 5.5 | hc contract test (**done**) | `crates/hcclient/tests/hc_facts.rs` asserts the facts table in `docs/design/state.md` and prints the hc version. One test per row of the Facts table, `the_table_and_the_tests_agree` fails on a row with no test or a test with no row; each names the hc version in its failure, and a test fails when `hc --version` is not the version the table names. All 19 facts held against 0.1.23 , so no bug was found; the text of two rows was corrected to what hc does (OSC 7577 recovery, Addresses), not the code. Learned on the way: a core gives its terminals an `OSC7577_TOKEN` (so resume works) when it made its own identity, whether or not `XDG_RUNTIME_DIR` is set; one started from the seeded `core.json` of `Core::new` gives none. The tests run only in a local `just test`, not in Nixbot |
| 5.6 | Headless app harness | **Done.** gpui `test-support` as a dev-dependency; `CanvasView::for_test` with no core, a `StaticSource` and offline terminals; first tests for key routing, focus and navigation. Done: `src/canvas/harness.rs` (`Scene`, `Harness`), twenty tests in `src/canvas/tests/` (keys, nav, documents, sources), the `nav` scene ported as the worked example, and "Writing a harness test" in `docs/testing.md`. The documents are a fixed `Canvas` read through the real `sync_canvas`; document writes are not sent (no `State`) |
| 5.7 | Port scenes | **Done.** Each scene family becomes asserting tests on the harness and moves out of `src/canvas.rs`. A few scenes stay as PNG generators for docs, in `src/canvas/scenes/`. After 5.6. First PR: the scenes moved to `src/canvas/scenes/` (one file per family), the harness gaps they hit closed (`layout_write`, `unsent`, `settle`, no `config.kdl` in tests), the layout family ported (`src/canvas/tests/layout.rs`, seven scenes). Then: the sidebar family (`tests/sidebar.rs`, with the writes the view can't send kept in `writes::Unsent`; three scenes cut down to what needs a `State`) and the panes family (`tests/panes.rs`). Then the nodes family (`tests/nodes.rs`: six scenes and `tools`' card step; cards in a `Scene`, card, rename, move and close writes kept in `unsent`, `confirm_cards`). Then the sources, looks, io and lifecycle families (`tests/sources.rs`, `looks.rs`, `io.rs`, `lifecycle.rs`: `ask`, `desk`, `themes`, `textsize`, `links`, `failed`), with the earlier reviews' tidy list. Focus and dashboard came first in PR #98 (https://github.com/nickdichev/battleground/pull/98) (`tests/focus.rs`, `tests/dashboard.rs`: seven scenes, `wand`'s ⌘T and `flat`'s "needs you"; `widgets` cut down to a machine's menu). Every scene's fate, the nine follow-up PRs and what phase 6 needs for the rest: [testing.md, "The scenes"](testing.md#the-scenes) |
| 5.8 | Source fixtures (**part 1 done**; part 2, the real services' recordings, needs the owner) | **Part 1 done:** the fakes, the recorder and the replayer are behind `battleground-source`'s `fake` feature (off by default: the Nix `bgr` and the app have none of it; the tests, the app's tests and `screenshot` turn it on); the binary is `bg-fake-source`, a flake package (`nix run .#bg-fake-source`); `crates/source/src/recording.rs` has a line-oriented recording format, a recorder (`bg-fake-source --record`, joins and for `fleet` asks history, sends no action or read), a fail-closed scrubber and a replayer on the command transport (`--replay`); recordings of the fake's fleet, desk and deploys are committed with a test each (`crates/source/tests/replay.rs`), and the how-to for part 2 with "tried against real: not yet" per source is in testing.md ("Source recordings"). Also scan bug 29 (a test started a bare launcher name) fixed. Part 2: record the real desk and deploys once each, scrub, commit, un-ignore their tests. Was: Put the fakes behind a `fake` feature; rename the binary `bg-fake-source` and install it. Record a session from the real desk and deploys services and replay each as a test over the command transport, with a "tried against real" note per source. Needs the owner's access to those services |
| 5.9 | Speed (**done**: `just test` runs `cargo nextest` (in the dev shell; `.config/nextest.toml`: 16 tests at a time, `SLOW` at 30 s, killed at 150 s), then the doctests: about 1 minute, was about 4 to 5; the 93 s test split in five, two fast; a slow set, `#[ignore = "slow: …"]` in a `slow` module for tests over 25 s, `just slow`; `BG_TEST_BUDGET` on every deadline and "must be fast" limit; `just bench`; the load-24 flake of the dialog test was a test assumption, fixed; `docs/testing.md`, "Speed") | `cargo nextest` with a slow-timeout; split the 93 s test; a slow set; a multiplier for the "must be fast" limits. `just bench` for `bench_frame` and the stress run |
| 5.10 | Scale and fault tests (**done**: `crates/state/tests/scale.rs`, 10 and 50 terminals by default, 200 ignored as slow, budgets scaled by `BG_TEST_BUDGET`; `crates/state/tests/faults.rs` on hcclient's failure points, behind the non-default `failpoints` feature; found scan bugs 26, 28 and 30, recorded, not fixed; with the 5.1 review's kit follow-ups) | N live terminals against one isolated core with memory and time budgets; failure points on the write engine's error paths, asserting no leaked processes or sockets |

## Phase 6: structure

After 5.6 and 5.7, so the harness protects each step.

| # | Item | Notes |
|---|---|---|
| 6.1 | A test that fails when `PaneState` and `swap_pane` disagree | **Done**: `swap_pane` takes `PaneState` apart with every field named, so a new field is a compile error until swapped; `swap_pane_exchanges_every_pane_field` (`src/canvas/tests/panes.rs`) checks the pairs |
| 6.2 | Split `src/canvas.rs` | **Done.** `model.rs`, `render.rs`, `input_mouse.rs`, `input_keys.rs`; scenes are already out after 5.7. No behavior change. The four files are in `src/canvas/`; `canvas.rs` keeps the module list and imports |
| 6.3 | Split `src/canvas/hosts.rs` and `crates/cli/src/main.rs` | Connection and events, attach and output, creation, keys; one module per `bgr` command group with a method saying which start a command needs. **Done.** The `bgr` half: `Cmd::start`, one module per command group. The app half: `hosts.rs` keeps connection and events, with `hosts_attach.rs`, `hosts_create.rs` and `hosts_keys.rs` beside it in `src/canvas/`. No behavior change |
| 6.4 | A real `PaneState` | The owner answered (agent-desk, 2027-01-02): more than two panes are likely, so it is designed for N: [design/panes.md](design/panes.md) (the pane in hand plus a list, pane ids, a split tree; six steps, the UI still opens two until the owner picks the keys). Was: `CanvasView` holds two panes and functions take a pane. Depends on whether more than two panes are likely |
| 6.5 | The watch loop | **Done** in #112 (https://github.com/nickdichev/battleground/pull/112). Documents are read together, per machine and across machines (the resync, `load_machine`, `load_regions`, a batch of events, failed reads, `bgr`'s `load_all`); mailboxes are counted by the loop after the start, 64 at a time, never telling old mail as new; every listing of every machine is boxed by `Options::list_timeout` (6 s) and one that runs out is skipped, never taken as empty; a machine name (or the local socket) that points at a core with another id forgets what the old core said; hcclient's first `machine.list` has `ping_timeout`, and `State::start`'s `machine.list`, `events.subscribe` and its first event have the call timeout, so the app's start fails and retries instead of hanging (a local core replaced under the same socket is noticed before the next read or write; a named machine's window is scan bug 37). Measured against two machines behind a 0.25 s line (`tests/watch.rs`): first full read 12.3 s to 1.5 s, resync 12.1 s to 1.3 s, `once` + `load_all` 4.6 s to 1.5 s; with the unread badges, which now come after the canvas, the start went from 12.2 s to 2 to 8 s. [state-layer.md, "The watch loop"](architecture/state-layer.md#the-watch-loop). Was: Read documents concurrently, read mailboxes lazily, time-box `list_all`; drop the cache when a machine's core id changes; timeouts on the start-up calls |

## Not planned

Left as they are by decision: mail trust; unknown source kinds and protocol
refusal (the design note is corrected instead); pixel goldens; a
compatibility promise for `bgr`'s JSON.

**Interim, to remove:** mail nudges a `done` foreground Claude with no `if` (scan
entry 31) until herdr-core's `send --if` accepts `done`; then `foreground_send_if`
in `crates/state/src/state.rs` can go back to one `if` for both states.

## How it would be run

One orchestrator session dispatches each item to a worker in its own
worktree (`bgr spawn`, the `managing-worktree` skill), reviews the result
against this page and the checks, and opens the pull request. Phase 1 items
1.1, 1.2, 1.5 and 1.6 can start together; 2.2 lands alone.

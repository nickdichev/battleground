# Battleground: notes for agents

A canvas of terminals for running coding agents, and `bgr`, its command line.
The terminals are [herdr-core](https://github.com/herdrdev/herdr) (`hc`)
sessions; the macOS app lays them out on a zoomable canvas. This is personal
software with one owner, who is not a Rust expert: explain Rust-specific
choices plainly when you report.

Read [docs/architecture/README.md](docs/architecture/README.md) before a
change that crosses crates. If you are an agent *using* Battleground rather
than changing it, run `bgr guide`.

## Two rules that have already cost something

1. **Never let a run reach the user's real herdr-core.** You are almost
   certainly inside one of the user's herdr terminals, so `HC_TERMINAL_SOCKET`
   is inherited, and it beats `HC_SESSION` and `XDG_STATE_HOME`; only an
   `HC_SOCKET` you set beats it. Before running the app, a dev `bgr` or `hc`
   by hand:

   ```sh
   D=$(mktemp -d /tmp/bg-XXXXXX)
   mkdir -p $D/config/battleground && : > $D/config/battleground/config.kdl
   unset HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SCOPE HC_SOCKET XDG_RUNTIME_DIR OSC7577_TOKEN BG_CONFIG BG_HOSTS
   export XDG_STATE_HOME=$D/state XDG_CONFIG_HOME=$D/config HC_SESSION=bg-$$ HC_SOCKET=$D/hc.sock
   ```

   Start the isolated core, check its socket is under `$D`, and
   `hc server stop` with the same environment afterwards. `cargo test`
   isolates itself and is safe. Read-only `bgr` commands (`list`, `whoami`,
   `read`, `guide`, `region list`, `source list`) are safe on the real core.
   For a screenshot scene, `just shot <scene>` does all of this; a scene
   refuses to start unless the core is isolated (`src/isolation.rs`).
2. **A green `cargo test` may have tested nothing.** Integration tests skip
   and pass when `hc` (or `python3`, or `script`) is missing, unless
   `BG_REQUIRE_HC` (non-empty and not `0`; the dev shell sets `1`) turns the skip into a failure.
   The cached shell below may predate that: look for `skipped:` in the output.

## Build, check, test

`cargo` is not on `PATH` in an agent shell. Source the cached dev shell:

```sh
bash -c 'PS1= source .devenv/shell-*.sh
export PATH=$PATH:/etc/profiles/per-user/nick/bin:/usr/bin   # libtool for libghostty; hc until the shell is rebuilt
cargo build -p battleground-cli'
```

| To | Run |
|---|---|
| Build `bgr` | `cargo build -p battleground-cli` (fast: no Zig, no gpui) |
| Build the app | `cargo build` (aarch64-darwin, needs Zig 0.17) |
| Lint | `just lint`: `cargo fmt --all --check` (must pass; `cargo fmt --all` fixes it), `cargo clippy --workspace --all-targets -- -D warnings`, then `cargo clippy -p battleground --features screenshot -- -D warnings` |
| Unit tests only (seconds, no core) | `cargo test --workspace --lib --bins` |
| Test one crate | `cargo test -p battleground-state` (also `-hcclient`, `-transport`, `-harness`, `-config`, `-source`, `-cli` (build `bg-fake-source` first: see [docs/testing.md](docs/testing.md)), and `-p battleground` for the app) |
| Test everything | `just test` (`cargo nextest run --workspace` with `BG_REQUIRE_HC=1`, then the doctests; about 1 minute. Without nextest in the shell, `cargo test`, about 4). The slow set: `just slow` (about 1 minute). Benchmarks: `just bench` |
| The flake checks | `just check` (`nix flake check -L`: this computer's checks in Nix builds, the app's too on a Mac; about 2 minutes after a code change, 16 from cold). Unit tests only: the herdr-core tests cannot run in a Nix build |
| Screenshot a scene | `just shot <scene>`: a temp core of its own, shots in `target/shots`, the core stopped afterwards; scenes are in `src/canvas/scenes/`, one file per family, dispatched by `scene_step` |

Nixbot, the owner's CI, builds `checks.x86_64-linux` (`bgr`, `bg-fake-source`, `herdr-core`,
clippy, fmt, doc, unit tests). It leaves the aarch64 systems' checks out
("not part of this build"); the darwin ones are built only by `just check` on
a Mac. Run `just lint` and
the tests of the crates you touched before a pull request (`just check` too
when you change `flake.nix`, `nix/` or dependencies), and say in the PR what
you ran. More in
[docs/development.md](docs/development.md) and
[docs/testing.md](docs/testing.md).

Work in a worktree when others are working too: see
`.claude/skills/managing-worktree/SKILL.md`. Never commit to `main`; open a
pull request.

## Layout

| Path | What |
|---|---|
| `src/` | The macOS app (package `battleground`): gpui view, libghostty-vt terminals. `src/canvas.rs` lists the view's modules; `src/canvas/model.rs`, `render.rs`, `input_mouse.rs` and `input_keys.rs` are the view itself, and the other `src/canvas/*.rs` files are its features |
| `crates/cli` | `bgr` |
| `crates/state` | Regions, layout, cards, mail and attention as herdr-core documents and labels |
| `crates/hcclient` | The typed client for herdr-core |
| `crates/transport` | Runs `hc connect` as a child and guarantees it is cleaned up |
| `crates/harness` | Per-agent knowledge: Claude hooks, mail policy, resume (OSC 7577) |
| `crates/source` | Sources (fleet, desk, deploys, signoz): client, models, fakes |
| `crates/signoz` | `bg-signoz`: polls SigNoz and speaks the source protocol for it (`command=`) |
| `crates/config` | `config.kdl` and color schemes |
| `docs/architecture/` | How the code works today |
| `docs/design/` | Design notes written as proposals; mostly built, partly drifted |
| `docs/scan-2026-12-31.md`, `docs/plan.md` | Known bugs and risks, the decisions made on them, and the ordered plan |
| `spikes/` | Experiments outside the workspace |
| `fuzz/` | `cargo fuzz` targets for the frame readers; its own workspace, never built by `cargo build` or Nix (`docs/testing.md`) |

## How the system works, in six lines

- herdr-core is the database. The app and `bgr` hold no state; they run
  `hc connect` as a child and speak JSON-RPC over its stdio.
- Battleground's data is **documents** (versioned JSON, compare-and-swap,
  names `bg-…`) and **labels** on terminals (`bg.…`, last writer wins).
- The app rebuilds its canvas from the documents after every change. A local
  edit survives only while its write is in flight.
- "Does this terminal need the user?" is one pure function,
  `crates/state/src/attention.rs`, fed by hook reports, the program's own
  status and `bgr need-user` / `bgr waiting`.
- Agents report through Claude hooks that `bgr spawn` passes with
  `--settings`; each hook runs `bgr hook claude`, which must never fail and
  never take over 4 s.
- A source is an outside service that owns nodes (`portal:agent/x`); it only
  sends data.

## Rules for the code

The reasons, and more rules, are in
[docs/rust-conventions.md](docs/rust-conventions.md).

**Rust**

- No tokio and no other async runtime, anywhere that ships. Library
  `async fn`s wait only on channels and timers; blocking work goes on a
  named `std::thread`.
- Never hold a `Mutex` guard across `.await`. Follow the documented lock
  order in `crates/hcclient/src/conn.rs`.
- Libraries return their own typed `Error`; binaries use `anyhow`. Do not
  flatten a typed error into a string: `bgr` picks its exit code from the
  error's type.
- Keep "nothing was sent" apart from "it may have happened" in every error
  path. The second is exit code 75.
- Every `unsafe` block gets a `// SAFETY:` comment directly above it.
- No panicking operations on outside data (`[i]`, string slicing, `unwrap()`,
  unchecked `+` on numbers from labels). Locks are taken with
  `.lock().unwrap()`, so one panic on a background thread takes the UI down.
- libghostty objects never leave the main thread. Cross threads with plain
  data.

**State**

- Edit documents as JSON in place, touching only your own fields. Never
  write one by serializing a typed struct: that deletes fields a newer
  client wrote.
- Every document operation (`crates/state/src/ops.rs`) must be pure and safe
  to apply twice.
- Collections in documents are objects keyed by id, never arrays.
- Never store an `Addr` or a machine name in a document; store a `NodeRef`
  (core id).
- Never clean something up because it is missing from a listing. Only
  `not_found` from a reachable machine proves it is gone.
- Nothing types into a terminal because of something it read. Any new path
  that types goes through `State::typing_held`.

**Edges**

- Strings from documents, labels, sources, other machines and terminals are
  untrusted: clean them (`state::clean`, `remote::clean`) before printing or
  drawing.
- `bgr`'s output is an interface that agents parse: JSON shapes, exit codes
  (0, 1, 2, 3, 75), the mail text format, the nudge line. Change them on
  purpose, update `crates/cli/src/guide.md`, and say so in the PR.
- Label names, document names, hook names and the OSC 7577 frame are wire
  formats shared with running agents and other machines.
- A field added to a source record gets `#[serde(default)]`.

**The app**

- A new user-editable node property goes in `Saved`, `sync_node` and
  `save_layout`.
- A new per-pane field goes in `CanvasView`, `PaneState` and `swap_pane` (the compiler fails until `swap_pane` names it; a test checks the pairs).
- A document write goes through `run_write` or `write_thread` with the right
  lane, or quit will not wait for it.
- Prefer simplification over new chrome.

## Adding things

| To add | Touch |
|---|---|
| A `bgr` command | `crates/cli/src/cmd.rs` (the `Cmd` tree, and `Cmd::start`: bare or listed, with its test), the arm in the module of its group (`spawn.rs`, `terminal.rs`, `declare.rs`, `mail.rs`, `region.rs`, `card.rs`, `sync.rs`, `config.rs`; a new group: a module and a line in `run` in `main.rs`), `out.rs` for output, `guide.md` if agents use it, a test in `crates/cli/tests/cli.rs` |
| A document operation | `crates/state/src/ops.rs` (pure, re-appliable) with unit tests there, then a `State` method |
| A new document type | Also `Kind::of_name` in `crates/state/src/doc.rs` |
| An agent program | A file in `crates/harness/src/`, an entry in `all()`; `generic` stays last |
| A source kind | The nine places listed in [docs/architecture/sources.md](docs/architecture/sources.md) |
| A color token | The `tokens!` macro in `crates/config/src/theme.rs` and each built-in scheme |
| A screenshot scene | An arm in its family's file in `src/canvas/scenes/` (a new family: a file there and a line in `scene_step`), behind the `screenshot` feature. Prefer a harness test (`docs/testing.md`) unless the docs need the picture |
| Something the user makes or starts in the app | A ⌘K entry in `src/canvas/palette.rs`, **and** a row in the menu of where it belongs (`sidemenu.rs` `side_acts`, `nodemenu.rs` `menu_rows`). If it picks from things the app already knows (sources, machines, projects), a list in `src/canvas/choose.rs`, not a typed name |

## When you finish

- Say what you ran and what it printed. If a test was skipped or you could
  not run something, say that.
- Keep the docs true: if you change behavior described in
  `docs/architecture/`, `crates/cli/src/guide.md` or a `--help` string,
  change it in the same pull request.
- If you find a bug outside your task, add it to
  `docs/scan-2026-12-31.md` (or tell the user) rather than fixing it
  silently.

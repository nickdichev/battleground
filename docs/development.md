# Development

How to build, run and check Battleground. For how the code is put together
see [architecture/](architecture/README.md); for the tests see
[testing.md](testing.md).

## The dev shell

The dev shell is [devenv](https://devenv.sh): `devenv shell`, or direnv. It
provides Rust 1.100.1 (rustc, cargo, clippy, rustfmt, rust-analyzer), Zig
0.17, python3, the macOS SDK and herdr-core (`hc` and `herdr-core`), pinned
in `nix/herdr-core.nix` (0.1.23, the release tarball; also the flake's
`herdr-core` package). It sets two variables:

- `BG_REQUIRE_HC=1` (any value but empty or `0` counts): a test that needs
  `hc`, `python3` or `script` and does not find it fails instead of skipping.
  `cargo test -p battleground-cli` alone also fails there on a target directory without
  `bg-fake-source`; build it first with `cargo build -p battleground-source --features fake --bin bg-fake-source`
  (or test with `--workspace`). The fake source is behind the source crate's `fake` feature, so
  `cargo build` alone no longer builds it; `nix run .#bg-fake-source` runs the packaged one.
- `LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast`, see below.

Outside the dev shell, `hc` and `herdr-core` must come from your own profile
on `PATH` (or be named by `BG_HC`). The minimum version is 0.1.23
(`MIN_VERSION` in `crates/hcclient/src/client.rs`).

After a change to `devenv.nix`, rebuild the cached shell (`devenv shell`);
agents source `.devenv/shell-*.sh`, which is stale until then.

### From an agent's shell

`devenv` and `cargo` are not on `PATH` in a coding agent's shell. Source the
cached shell in bash:

```sh
bash -c 'PS1= source .devenv/shell-*.sh
export PATH=$PATH:/etc/profiles/per-user/nick/bin:/usr/bin   # libtool for libghostty; hc until the shell is rebuilt
cargo build -p battleground-cli'
```

In a worktree, source the primary checkout's `.devenv/shell-*.sh` and `cd`
into the worktree (see `.claude/skills/managing-worktree/SKILL.md`).

## The isolation rule

**Never let a test run, the app, `bgr` or `hc` started by hand reach the
user's real herdr-core.**

Why this is easy to get wrong: herdr-core sets `HC_TERMINAL_SOCKET` in every
terminal it runs. Anything started from such a terminal inherits it, and
`crates/transport` passes it on to `hc connect` as `HC_SOCKET`. A socket path
beats `HC_SESSION` and `XDG_STATE_HOME`. Only an `HC_SOCKET` you set yourself
beats it: then the transport leaves `HC_SOCKET` alone (it did not before
2026-12-31). Coding agents run inside the user's herdr terminals, so this is the
default for them. On 2026-12-29 a screenshot run reached the real core this
way and left stray terminals and a region there.

Before running anything by hand:

```sh
D=$(mktemp -d /tmp/bg-XXXXXX)            # keep it short: unix socket paths are limited to about 104 bytes
mkdir -p $D/config/battleground && : > $D/config/battleground/config.kdl
unset HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SCOPE HC_SOCKET XDG_RUNTIME_DIR OSC7577_TOKEN BG_CONFIG BG_HOSTS
export XDG_STATE_HOME=$D/state XDG_CONFIG_HOME=$D/config HC_SESSION=bg-$$ HC_SOCKET=$D/hc.sock
# start the isolated core, check its socket is under $D, then run
# …
hc server stop                            # with the same environment, when done
```

`cargo test` is safe without this: every integration test builds its own
isolated core and overrides the environment itself (`testkit::isolate` in
`crates/testkit`). The app and
`bgr` run by hand are not.

Read-only `bgr` commands are safe on the real core: `guide`, `--help`,
`list`, `whoami`, `read`, `mail read --peek`, `config path|check|default`,
`source list`, `region list`, `card list`.

## Build

```sh
cargo build -p battleground-cli      # ./target/debug/bgr; no Zig, no gpui, builds on Linux
cargo build                          # the root package: the app (aarch64-darwin only)
cargo build --workspace              # everything
```

What the app build needs: Zig 0.17 (libghostty-vt builds from source), and on
macOS `libtool` and `nmedit`. The dev shell supplies `nmedit`; `libtool` is
`/usr/bin/libtool`.

**A dev build runs a debug-mode terminal core.** libghostty's build script
picks Zig `Debug` under cargo's dev profile, which runs integrity checks on
every scroll. Render and scroll speed under `cargo run` is not the installed
app's. The dev shell sets `LIBGHOSTTY_VT_SYS_OPTIMIZE=ReleaseFast`, which
overrides it (one libghostty rebuild); unset it to get the debug core.

## Run

Isolate first (above).

```sh
cargo run                            # the app; needs hc on PATH, retries every 3 s without it
./target/debug/bgr guide
```

### Screenshots

```sh
just shot <scene>                    # shots in target/shots
just shot <scene> <dir>
```

Scenes are in `src/canvas/scenes/`, one file per family (`scene_step`
in `src/canvas/scenes.rs` picks the family). Each run saves
`<dir>/<scene>-<step>-<name>.png` and quits. Scenes create and delete real
projects, terminals and cards, so `just shot` makes a temp core the way the
block above does (also unsetting `BG_HC`), checks its socket is under the
temp directory, runs `BG_SHOT_DIR=<dir> BG_SHOT_SCENE=<scene> cargo run
--features screenshot` (the two passed as quoted arguments), and stops the
core when the run ends, also when it fails. The temp directory is kept and
its path printed. A relative `<dir>` is taken from the repository root, where
`just` runs recipes, not from where you ran `just`.

The screenshot build also checks for itself (`src/isolation.rs`): with
`BG_SHOT_DIR` set it exits with code 2 before anything connects unless
`HC_TERMINAL_SOCKET`, `BG_HC` and `BG_HOSTS` are unset, `HC_SOCKET` and
`XDG_STATE_HOME` are absolute paths inside `/tmp`, `/private/tmp` or
`$TMPDIR`, and so is the config file the app would load (`BG_CONFIG`, else
`$XDG_CONFIG_HOME/battleground/config.kdl`, else `~/.config/…`:
`battleground_config::path_from`). The user's core keeps its socket and
state under `~/.local/state`, and the user's config lists hosts, which the
temp core would reach over ssh, real cores and all; `BG_HOSTS` adds more.
The check covers the stress run below too. It guards against mistakes, not
malice, and has two known limits: it trusts `$TMPDIR` (whoever sets
`TMPDIR=~/.local` makes `~/.local/state` count as temporary), and it reads
paths as written, without resolving symlinks (a link in `/tmp` to real state
passes).

`BG_STRESS=24 BG_SHOT_DIR=/tmp/s cargo run --release --features screenshot`,
isolated, prints frame timing for 24 busy offline terminals (no program and no
core behind them).

### Which `bgr`

There are usually two: the installed one on `PATH` (a Nix build, possibly
older than `main`) and `./target/debug/bgr`. Agents get the installed one,
and their hooks call whichever `bgr` spawned them, by absolute path, for as
long as they live. Spawn real agents with the installed `bgr`; use the dev
build against an isolated core.

### The panic log

The app and `bgr` (every command but `bgr hook`) append each panic, with
its thread name and a backtrace, to `$XDG_STATE_HOME/battleground/panic.log`
(else `~/.local/state/battleground/panic.log`); past 1 MiB it moves to
`panic.log.old`. The panic still prints to stderr as usual. In an isolated
run (above) it lands under `$D/state`. After a panic on a background
thread the app keeps running and shows a "something broke, restart" note.
Details: [architecture/cli-and-harness.md](architecture/cli-and-harness.md#panics)
and [architecture/app.md](architecture/app.md#panics).

## Check

There is no CI and no pre-commit hook. Run these before a pull request, in
the dev shell:

```sh
just lint     # cargo fmt --all --check, and both clippy runs with -D warnings (below)
just test     # cargo nextest run --workspace, then the doctests, BG_REQUIRE_HC=1: about 1 minute, see testing.md
just check    # nix flake check -L: this computer's flake checks, in Nix builds
```

`just slow` runs the slow set (tests ignored as `slow: …`, in a `slow`
module), and `just bench` the benchmarks; both are in
[testing.md](testing.md#speed). Run `just slow` too when a change touches
what a slow test covers (a slow or frozen machine, scale).

`just lint` and `just test` run cargo directly, for a fast loop. `just lint`
is:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p battleground --features screenshot -- -D warnings   # the feature compiles different code
```

On Linux both recipes leave the app out (`--exclude battleground`) and the
screenshot clippy run is skipped.

### The flake checks

`just check` builds the flake's `checks` for the current system, each a Nix
build of its own, with crane. "The crates" below are every crate but the app:
they need neither gpui nor Zig.

| Check | What it runs | Systems |
|---|---|---|
| `bgr`, `bg-fake-source`, `herdr-core` | the packages of the same names (every package but `default` is a check) | all |
| `clippy` | `cargo clippy --workspace --exclude battleground --all-targets -- -D warnings` | all |
| `fmt` | `cargo fmt --all -- --check` | all |
| `doc` | `cargo doc --no-deps` for the crates, `RUSTDOCFLAGS=-D warnings` | all |
| `test` | the crates' unit tests (`--lib --bins`), the pinned herdr-core on `PATH`, `BG_REQUIRE_HC=1` | all |
| `battleground` | the app package (`nix build .#battleground`) | aarch64-darwin |
| `clippy-app` | `cargo clippy -p battleground --all-targets -- -D warnings` | aarch64-darwin |
| `clippy-app-screenshot` | `cargo clippy -p battleground --features screenshot -- -D warnings` | aarch64-darwin |
| `test-app` | `cargo test -p battleground` (the app's unit tests) | aarch64-darwin |

- The checks use cargo's dev profile, as `cargo test` in the dev shell does
  (crane's default is release), so debug assertions and the `BGR_TEST_HOLD`
  test hook are in. Their dependencies build once per system in a `-deps`
  build (one for the crates, one for the app) that every check reuses until
  `Cargo.lock` or a `Cargo.toml` changes. The toolchain is the pinned Rust
  with clippy and rustfmt; the packages keep the minimal one, so adding the
  checks did not change their hashes.
- The `test` check runs unit tests only (`--lib --bins`). It leaves out
  every integration test (`crates/*/tests/`): the herdr-core tests, which
  do not all run in a Nix build yet (testing.md says what stops them), and about 48 that need no herdr-core
  (`source/tests/client.rs` and `tls.rs`, `cli/tests/source.rs`,
  `transport/tests/connect.rs`). It leaves out the doctests too. Of the unit
  tests it skips one transport test that runs `ps`, and on Linux
  `wire::tests::the_platform_verifier_builds` in `battleground-source` (the
  sandbox has no CA certificates for it to load).
  [testing.md](testing.md#the-flake-checks) says why. All of these run in
  `just test` / `cargo test --workspace`.
- How long, measured on the owner's Mac (aarch64-darwin) on 2026-12-31:
  about **2 minutes** after a change to our code (the dependency builds
  cached); about **16 minutes** from cold (everything built or fetched
  afresh, the vendored crates and the dependency builds included); under a
  second when nothing changed (Nix caches the evaluation).
- **Nixbot**, the owner's CI for Nix flakes, builds `checks.x86_64-linux`
  (the first five rows above) in the Linux sandbox, and reports them in one
  GitHub check, `nixbot/nix-build`, with a row per check. It leaves the
  aarch64-darwin and aarch64-linux checks out ("not part of this build";
  before 2027-01-01 it tried them and failed to evaluate them, for the import
  from derivation below). The darwin checks are built
  only by `just check` on a Mac.
- Evaluating anything for Linux on the Mac fails: the flake's nixpkgs input
  (`cachix/devenv-nixpkgs`) patches nixpkgs in a build for the target system
  (import from derivation), which needs a Linux builder. Nixbot evaluates on
  x86_64-linux, where that works if it allows import from derivation. To
  check on the Mac that the Linux checks evaluate, override the input with
  plain nixpkgs at the same revision (the `test` derivation came out the
  same as the one Nixbot built):

  ```sh
  nix eval .#checks.x86_64-linux --apply builtins.attrNames \
    --override-input nixpkgs github:NixOS/nixpkgs/5845f98838c97f955775009bea141c8e442b692c
  ```

`cargo fmt --all --check` must pass; `cargo fmt --all` fixes it. The settings
are in `rustfmt.toml`. The one commit that formatted the whole tree is listed
in `.git-blame-ignore-revs`; to make `git blame` skip it, run once per clone:

```sh
git config blame.ignoreRevsFile .git-blame-ignore-revs
```

`spikes/` is outside the workspace and stays unformatted.

### Bringing an open branch over the formatting commit

A branch made before item 2.2 conflicts with the format commit wherever it
touched a line the formatter rewrote. Bring it over in steps, so that
`-X ours` is used once, at the one point where the two sides differ by
formatting alone. Run these in the branch, in the dev shell:

```sh
git fetch origin
FMT=$(git show origin/main:.git-blame-ignore-revs | grep -v '^#' | head -n1)   # the format commit
git merge $FMT^                    # main up to just before the format, with rustfmt.toml
                                   #   real conflicts can happen here: resolve them by hand
cargo fmt --all && git commit -am "Format branch"   # your branch, formatted the same way
git merge -X ours $FMT             # your formatted code wins where only formatting differs
git merge origin/main              # everything merged after the format; resolve by hand
cargo fmt --all --check            # must pass; then clippy and tests
```

Why `-X ours` is safe in that merge and only there: after the format commit your
branch and `$FMT` come from the same code (`$FMT^`) and the formatter has
run on both, so the only lines on which they disagree are lines you changed.
"Ours" keeps your formatted version of your own change. Used on a merge of
`origin/main` it would also throw away main's real changes, so the last merge
is a plain one. Do not rebase the branch over the format commit: each of its
commits would conflict with the formatting separately.

Integration tests **skip and pass** when `hc` (or for some, `python3` or
`script`) is missing, unless `BG_REQUIRE_HC` is on (non-empty and not `0`): then the skip is a
failure. The dev shell sets it and provides `hc`. In a shell that does not
(an agent's cached shell from before 2.3, or your own), a green run does not
prove they ran; look for `skipped:` lines in the output, or set
`BG_REQUIRE_HC=1` yourself.

## Pins that move together

| What | Where |
|---|---|
| Rust version | `devenv.nix` and `flake.nix` |
| nixpkgs and rust-overlay revisions | `flake.nix` and `devenv.lock` |
| libghostty-rs git revision | `Cargo.toml` |
| Ghostty commit | the `ghostty` input in `flake.nix` and `GHOSTTY_COMMIT` in libghostty-rs's `build.rs` |
| Package version `0.0.1` | every `Cargo.toml` and `flake.nix` |

A mismatch in the Ghostty commit breaks only the Nix build, because the
sandboxed build cannot fetch.

## The Nix build

`flake.nix` builds packages, and the checks above (no `devShells` or
`formatter`), with crane:

- Dependencies build in one derivation and the workspace crates in a second.
- `nix build .#bgr` is `cargo build --locked -p battleground-cli -p battleground-signoz` (`bgr` and `bg-signoz`), on Linux
  and macOS.
- `nix build .#bg-fake-source` is `cargo build --locked -p battleground-source --features fake
  --bin bg-fake-source`: the fake source, the recording replayer and the recorder (plan 5.8),
  for demos and tests (`nix run .#bg-fake-source -- --desk --play`). It builds on `bgr`'s
  compiled dependencies. The `fake` feature stays out of `bgr` and the app.
- `nix build .#battleground` builds the app and `bgr` together, then a
  `Battleground.app` bundle with `Info.plist` and the compiled
  `nix/launcher.c`. aarch64-darwin only.
- `nix build .#herdr-core` is the pinned herdr-core (`nix/herdr-core.nix`). The package file supports aarch64-darwin, x86_64-darwin, aarch64-linux and
  x86_64-linux; the flake exposes it on its three systems (aarch64-darwin,
  x86_64-linux, aarch64-linux). Its version and the four hashes change
  together. Unproven from the owner's Mac: the Linux builds (autoPatchelf and
  the rest). Bump it together with the owner's dotfiles `herdr-core` package:
  the dev shell's `hc` comes first on `PATH`, so a mismatch tests against a
  different herdr-core than the one installed.
- The packages run no tests (`doCheck = false`); the `test` and `test-app`
  checks run the unit tests.
- The flake patches `gpui_platform_apple`'s build script with
  `substituteInPlace --replace-fail`. A gpui upgrade that changes that line
  fails the Nix build loudly.

`just publish` builds the default package and pushes it, with its compiled
dependencies, to the private niks3 cache. `just push` pushes the installed
build as it is.

## Worktrees

Parallel work uses Worktrunk (`wt`); the project skill is
`.claude/skills/managing-worktree/SKILL.md`. A new worktree gets a
copy-on-write clone of `target/`, so its first build recompiles only the
`battleground-*` crates.

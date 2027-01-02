# Testing

What the test suite covers today, how to run it, the rules its tests follow,
and a ranked plan to make it stronger. Measured on 2026-12-31 at commit
`1c8733f` with herdr-core 0.1.23.

## Where it stands

- **Green and stable**: 349 tests passed, 0 failed, 3 ignored, in 3 min 48 s
  for `cargo test --workspace`. The five slowest binaries passed a second
  time with near-identical times. (On 2027-01-01, after items 5.8 and 5.9: 801
  tests and 3 doctests; `just test` runs 782 and the doctests in about a
  minute under nextest, skipping the 7 of the slow set and 12 ignored for a
  bug or run by hand. [Speed](#speed).)
- **Strong where the product is riskiest for agents**: `bgr` end to end, the
  mail and typing rules, machines that freeze, slow down or vanish. These
  tests use real herdr-core processes in temp directories.
- **Thin where the product is biggest**: the gpui app. On 2026-12-31 no test
  built a `CanvasView`; since item 5.6 a headless harness does (below,
  [Writing a harness test](#writing-a-harness-test)), with tests for key
  routing, focus, navigation and (item 5.7, in progress) picking and laying
  out nodes. `fleet.rs`, `fleetviz.rs`, `panels.rs`, `desk.rs` and
  `deploys.rs` have no tests of their own yet; item 5.7 ports the screenshot
  scenes to the harness, family by family ([The scenes](#the-scenes)).
- **Only the unit tests run automatically, and only where a Nix build runs
  them.** The flake `checks` (`just check`; Nixbot builds
  `checks.x86_64-linux`) run the unit tests but not the herdr-core tests,
  which cannot run in a Nix build (see [The flake checks](#the-flake-checks)). Those run
  only in `cargo test` / `just test`, where every one of them passes silently
  when `hc` is not installed and `BG_REQUIRE_HC` is off (unset, empty or `0`;
  the dev shell and `just test` set `1`). Under `BG_REQUIRE_HC`, `cargo test -p battleground-cli`
  alone also fails on a target directory without `bg-fake-source`; build it with
  `cargo build -p battleground-source --features fake --bin bg-fake-source`, or test with `--workspace`.

## Three layers

1. **Unit tests beside the code** (`#[cfg(test)] mod tests` in `src/` files)
   check pure logic: layout maths, attention rules, document operations,
   config parsing, hook payloads. They can reach private functions and need
   no core.
   Among them, the **frame goldens** (`src/terminal/golden.rs`, below)
   compare what a terminal builds for the screen with committed text.
2. **Integration tests** in `crates/*/tests/` run the real `bgr` binary and
   the real client libraries against real, isolated herdr-core processes, and
   against the in-process fake source server. Each file there is its own
   program and sees only the crate's public API.
3. **Headless app tests** (`src/canvas/tests/`, on `src/canvas/harness.rs`)
   run the real `CanvasView` in gpui's test platform with no core: keys and
   clicks in, focus, layout and what a terminal was sent out. See
   [Writing a harness test](#writing-a-harness-test).
4. **Screenshot scenes** (`--features screenshot`) drive the real app
   through 30 scripted scenes and save PNGs. They are not tests: nothing
   asserts and nothing compares the PNGs.

Counted and timed on 2027-01-01 (after item 5.9) with `cargo test
--workspace`; "slowest" is the binary's slowest test under nextest. A test
marked slow is in the [slow set](#the-slow-set).

| Test binary | Tests | Time (slowest) | Needs |
|---|---|---|---|
| `crates/testkit` unit, `tests/core.rs` | 17, 2 | 0.3 s, 0.4 s | `sh`; hc and `ps` for `core.rs` |
| App unit tests (`src/**`) | 168 + 3 ignored (the frame benchmark, a recording replay, scan bug 20) | 3.2 s for the binary (2.6 s) | nothing (terminals are `TerminalSession::offline`) |
| App headless tests (`src/canvas/tests/`, items 5.6, 5.7) | 59 + 1 ignored (scan bug 27) | (in the same binary) | nothing (gpui's test platform) |
| `crates/cli` unit | 17 + 1 ignored (scan bug 20) | 0.0 s | |
| `crates/cli/tests/cli.rs` | 38 + 3 slow | 24.7 s (21.5 s) | hc; python3 for 8 (3 of them slow) |
| `crates/cli/tests/source.rs` | 22 | 21.7 s (20.5 s) | the fake source |
| `crates/cli/tests/golden.rs` (item 5.2) | 19 | 50.8 s (50.6 s) | hc for 8 (two cores, and `perl`, for one); the fake source for 6 (one of them with hc); `bg-fake-source` for 1; `--help`, usage, config and hook need nothing |
| `crates/config` unit | 36 | 0.2 s | |
| `crates/harness` unit | 39 | 0.4 s | |
| `crates/harness/tests/osc7577_hc.rs` | 4 | 14.4 s | hc, python3 |
| `crates/hcclient` unit | 33 (3 in `fail.rs`, built when the workspace is, with the `failpoints` feature) | 0.0 s | |
| `crates/hcclient/tests/client.rs` | 18 + 1 slow | 17.6 s (16.6 s) | hc |
| `crates/hcclient/tests/hc_facts.rs` | 21 | 6.9 s | hc |
| `crates/source` unit | 81 | 0.1 s | |
| `crates/source/tests/client.rs`, `tls.rs` | 29, 5 | 11.7 s, 2.0 s | the fake source; its own CA |
| `crates/source/tests/replay.rs` (item 5.8) | 7 + 2 ignored | 1.8 s | `bg-fake-source` (built with the tests); the ignored two wait for recordings of the real desk and deploys |
| `crates/state` unit | 110 + 2 ignored (scan bugs 19, 20) | 0.7 s | |
| `crates/state/tests/local.rs` | 16 | 15.7 s | hc |
| `crates/state/tests/remote.rs` | 4 | 3.9 s | hc, two cores |
| `crates/state/tests/frozen.rs` | 2 + 2 slow | 9.5 s | hc, three cores |
| `crates/state/tests/faults.rs` (5.10; three more in 6.5: the start-up calls) | 16 + 3 ignored (scan bugs 26, 28, 30); one fails since the sync engine (scan bug 36) | 35.8 s (10.7 s: the leak check's own test waits out its 10 s; the tests take turns) | hc; hcclient's `failpoints` feature (its dev-dependency) |
| `crates/state/tests/scale.rs` (5.10) | 2 + 1 slow (10 and 50 terminals by default, 200 slow) | 0.8 s | hc; ptys |
| `crates/state/tests/watch.rs` (6.5) | 6 | 14.3 s | hc, three cores; python3 for two (a line that delays each chunk) |
| `crates/transport` unit, `tests/connect.rs` | 11, 10 | 3.4 s, 2.1 s | `/bin/sh`; hc for 1 |
| Doctests (`hcclient`, `source`, `state`) | 3 | 0.0 s | `cargo test --doc` only: nextest does not run them |

`cargo test` runs test binaries one after another, so its wall time is about
the sum of each binary's slowest test: 230 s now, 333 s before 5.9.
nextest (`just test`) runs every test as a process of its own, 16 at a time:
about 60 s ([Speed](#speed)). The slow ones are slow by design: they wait
out herdr-core's own timers (its 3 s listing wait, 2 s exit grace) or add
real delay to a line. The slowest in the default run is `golden`'s
`a_source_that_is_down_or_refuses_its_token` at 51 s; until 5.9 it was
`a_machine_too_slow_to_be_listed_is_said_so` at 93 s, now split.

## Running

Set up the shell as in [development.md](development.md). `cargo test`
isolates itself from the real core.

| Purpose | Command |
|---|---|
| Fast loop, no core | `cargo test --workspace --lib --bins` (unit tests only, a few seconds) |
| Everything, a skip failing | `just test` (`cargo nextest run --workspace`, then `cargo test --doc --workspace`, with `BG_REQUIRE_HC=1`; arguments replace `--workspace`, and then the doctests are left out). [Speed](#speed) |
| The slow set | `just slow` (`cargo nextest run --profile slow --run-ignored only -E 'test(/(^\|::)slow::/)'`) |
| Benchmarks | `just bench` (`bench_frame`, then the `BG_STRESS` run; `just bench 0` skips the latter) |
| What Nix checks | `just check` (below) |
| One crate | `cargo test -p battleground-state` |
| One integration file | `cargo test -p battleground-cli --test cli` |
| One test | `cargo test -p battleground-cli --test cli mail_addressing` |
| Everything, one binary after another | `cargo test --workspace` (about 4 minutes; 230 s measured) |
| Ignored tests | `cargo test -p battleground-state --test faults -- --ignored` (the slow set and the tests ignored for a scan bug alike) |
| Frame goldens | `cargo test -p battleground golden` |
| Source recordings replayed | `cargo test -p battleground-source --test replay` |
| `bgr` goldens | `cargo test -p battleground-cli --test golden` |
| Accept changed goldens | `INSTA_UPDATE=always cargo test -p battleground golden` (frame) or `-p battleground-cli --test golden` (`bgr`), then read the `.snap` diff (or `cargo insta review`, if installed) |
| Frame benchmark | `cargo test --release -p battleground bench_frame -- --ignored --nocapture` (or `just bench 0`) |
| Scale test, the slow size (200) | `cargo test -p battleground-state --test scale -- --ignored --nocapture --test-threads=1` |
| On a slow or loaded machine | `BG_TEST_BUDGET=3 just test` (multiplies every deadline and "must be fast" limit: [Speed](#speed)); with nextest's longer leash too: `BG_TEST_BUDGET=3 just test --workspace --profile slow` |
| Scenes still compile | `cargo check -p battleground --features screenshot` |

The usual loop: unit tests, then the one integration file for the crate you
changed, then everything before a pull request.

## Speed

Plan item 5.9: nextest, a slow set, one multiplier for every time limit, and
`just bench`. Measured on this Mac (10 cores) on 2027-01-01, herdr-core
0.1.23, at load average 2 to 6 unless said.

### nextest

`just test` runs [cargo nextest](https://nexte.st) (`cargo-nextest` is in the
dev shell, `devenv.nix`) with `.config/nextest.toml`, then the doctests with
`cargo test --doc --workspace`, because nextest does not run doctests (three
today, in hcclient, source and state; with arguments, `just test -p …`, the
doctests are left out). Each test is a process of its own and the binaries
run side by side, 16 tests at a time: most tests wait on herdr-core's
timers, not the CPU (the run took 86 s at 10, one per core, 59 s at 16, 57 s
at 24). `cargo test` runs the binaries one after another, so it takes about
the sum of each binary's slowest test.

- **A hung test is killed.** A test still running at 30 s is reported `SLOW`;
  at 150 s (five periods) nextest kills it and it fails. The kit's deadline
  for one child (120 s, `testkit::DEADLINE`) usually fires first, with what
  the child printed. The slow profile (`--profile slow`, `just slow`) waits
  60 s and kills at 300 s. Neither is scaled by `BG_TEST_BUDGET`: on a
  loaded machine add `--profile slow`.
  **A kill leaves the test's cores behind.** nextest ends the test process
  with SIGTERM, so no `Drop` runs, and the test's herdr-core servers, the
  `herdr-core hold` and the python relay of the joined-core tests were
  started through launchd (parent pid 1), outside nextest's process group:
  they keep running, and so do the `/tmp/bgt-*` directories. Ctrl-C under
  `cargo test` has always left the same. None of it can reach the owner's
  real core (each test's socket, state and session are under its own temp
  dir).
  **Find the leftovers by the test directories, not by `ps`.** List the
  `/tmp/bgt-*` directories (a short `$TMPDIR` or `BG_TEST_TMP` moves them
  to that directory) and, inside each, the socket
  (`find /tmp/bgt-XXXX -name 'hc.sock'`). Do not use `ps … | grep
  /tmp/bgt-` to find them: it matches any process whose arguments merely
  mention that path (an agent's own terminal on the owner's real core, for
  one), and it never lists the servers, whose command line is `herdr-core
  --hc-launchd /tmp/hc-launchd-…/ready`, the same as the real core's.
  **Stop each core by its socket**, for a directory no running test is
  using (check that no `cargo`/`nextest` is running):

  ```sh
  D=/tmp/bgt-XXXXXX            # one directory you listed
  unset HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SCOPE XDG_RUNTIME_DIR
  for s in $(find "$D" -name hc.sock); do HC_SOCKET=$s hc server stop; done
  rm -rf "$D"
  ```

  `HC_SOCKET` beats everything else `hc` reads, so the stop can only reach
  the core that socket belongs to. A directory with no socket in it has no
  core to stop: `rm -rf` it. If a `herdr-core hold --socket "$D/…"` or a
  relay is still in `ps -axo pid,command` afterwards, read its whole command
  line: only when it names your `$D` (and nothing else) stop that one pid by
  number (`kill <pid>`), never by name. **Never `pkill` or `kill` by a pattern**
  (`herdr-core`, `hold`, `python`, even `/tmp/bgt-`): a pattern cannot tell
  a test's process from the owner's real core or a terminal of an agent
  that mentions the path, and killing those loses work.
- **Nothing that ran before stopped running.** Before 5.9 `cargo test
  --workspace` ran 725 tests and 3 doctests, with 13 ignored; nextest ran the
  same 725 with the same 13 skipped, binary for binary. Now there are 801 (745 when 5.9 was written; 5.8 and the
  mail work added the rest): the 93 s test became five (two in the slow set)
  and the dialog test four, so `just test` runs 782 and the 3 doctests, and
  skips 19 (the 7 of the slow set and 12 ignored for a scan bug or run by hand). The counts per binary
  are in the table under [Three layers](#three-layers).
- **A skip still fails.** `just test` and `just slow` set `BG_REQUIRE_HC=1`
  (the dev shell does too), so a test that cannot find `hc`, `python3` or
  `script` fails under nextest as under cargo (checked with `hc` taken off
  `PATH` on `state/tests/remote.rs`: each test failed, "BG_REQUIRE_HC is
  set, but: herdr-core isn't on PATH"). Without it nextest hides a skip's `skipped:`
  line, as cargo hides a passing test's output; `--success-output immediate`
  shows them.
- **Safe as separate processes, side by side.** Every core a test starts
  lives in a `mkdtemp` dir of the test's own, with its own socket and state,
  so the session name never meets another's; cores talk over unix sockets,
  and the fake source binds `127.0.0.1:0`, so no port is shared. The locks
  some files take (`faults.rs` and `scale.rs` `SERIAL`, transport's
  `ONE_AT_A_TIME`, `theme::switching_lock`) only keep tests of one process
  apart, and under nextest a process holds one test; "no child of this
  process", the fault tests' leak check, is then exact. Sixteen tests with
  up to three cores each is under 50 cores and well under the 511 ptys macOS
  allows. The scale test runs alone (`threads-required`): its budgets are
  wall times, and at 200 terminals it takes 200 ptys. The whole suite passed
  three times in a row at 16 at a time (58-59 s each), three times at 10
  (86 s each, load 3 to 13) and once at 24.
- **Start order.** The two longest tests (the golden tests below), then the
  binaries holding the other long ones (`cli`, `golden`, `source`, `local`,
  `osc7577_hc`, hcclient's `client`) start first (`priority`), so the 51 s
  test is not the last to start.
- **Without nextest** (a cached dev shell from before 5.9), `just test` says
  so and runs `cargo test`, which runs everything, doctests included, and
  `just slow` runs `cargo test -- --ignored slow::` (both tried: green, 236 s
  and 128 s).
- **The flake checks** are unchanged: the `test` check stays `cargo test
  --lib --bins` (crane's `cargoTest`). nextest would not make the herdr-core
  tests runnable in a Nix build: what stops them is a build's missing
  terminal, store paths and multi-call coreutils (see [The flake
  checks](#the-flake-checks)), not the runner, and process-per-test changes
  none of that.

### The slow set

A test that takes over 25 s on this Mac is `#[ignore = "slow: <why>"]` and
sits in a module named `slow` in its file, so the filter `slow::` finds the
whole set with either runner and nothing ignored for a bug comes with it:

```sh
just slow                                     # nextest, the slow profile
cargo test --workspace -- --ignored slow::   # without nextest
```

| Test | Time | What it waits for |
|---|---|---|
| `cli` `slow::a_machine_too_slow_to_be_listed_is_said_so` | 28 s | three calls, each past hc's 3 s listing wait and a 2 s probe, on a 3.5 s line |
| `cli` `slow::mail_by_id_to_a_machine_too_slow_to_be_listed_works` | 28 s | one send by id: 24 s of reads and a write on that line |
| `cli` `slow::a_wait_on_a_machine_too_slow_to_be_listed_says_why` | 23 s | one `wait --timeout 1`: 21 s of reads before its timeout counts |
| `frozen` `slow::a_machine_frozen_during_a_resync_keeps_its_entries` | 42 s | a resync held up by two frozen machines, then 15 s that the entry stays |
| `frozen` `slow::machines_frozen_at_watch_start_keep_their_entries` | 38 s | the watch's first resync with two machines frozen |
| hcclient `client` `slow::the_cap_lands_before_hcs_own_timeout` | 47 s | past hc's own 30 s call timeout (ignored since 5.5) |
| `scale` `slow::two_hundred_terminals_against_one_core_within_budget` | 7 s | 200 live terminals and ptys |

`just slow` took 58 s. The mail and wait tests are under 25 s alone but
over it in a loaded run, and they are the long part of what was one test.
Over 25 s and not in the set: `golden` `a_source_that_is_down_or_refuses_its_token`
(51 s) and `terminals_from_spawn_to_kill` (39 s). `golden.rs` was outside
5.9's scope (item 5.8 had it in flight); they bound the default run. Run
`just slow` before a pull request that touches what these cover.

**The 93 s test**, `a_machine_too_slow_to_be_listed_is_said_so`, waited on
no single timeout: every `bgr` call over a line that takes 3.5 s a round
trip pays hc's 3 s listing wait, the 2 s probe, then a round trip per read
and write (a send by id 24 s, a `wait --timeout 1` 21 s), one after
another. It is five tests now, on one setup (`slow_machine`), with every
assertion kept: `a_machine_that_answers_within_hcs_wait_is_listed` (5 s) and
`a_parent_whose_worker_is_on_a_machine_too_slow_to_be_listed_is_not_done`
(12 s) in the default run, the three `slow::` ones above.

### The multiplier

`BG_TEST_BUDGET` (a number, default 1; below 1 or not a number counts as 1;
above 1000 counts as 1000) multiplies every deadline and "must be fast" limit
that means *patience*, so one variable lets a slow or loaded machine pass. It
never shortens anything.

**Two kinds of limit.** Of the 36 lines outside the kit that called `budget()`
or `budget_kib()`, 24 are patience: waiting longer for something that will
come (a deadline, a leak check, a perf ceiling of the scale tests, a sleep
until a thing has happened), where a bigger number only makes the test more
forgiving. 12 *race a product timer*: the limit says "this happens before
timer X", and scaled past X the test passes whether the product is right or
not. They go through `testkit::budget_below(d, timer)`: `d` times the
multiplier, never above 95% of `timer`, never below `d`, with the timer named
as a constant in the test file. They are the table below. Before adding a
"must be fast" limit, ask what the next timer in the product above it is; if
there is one, it is `budget_below`.

**Patience limits with a ceiling.** `cli.rs` about 1026 and 1074 (the dialog
tests' scaled sleeps) pass hc's quiet-wait cap at a multiplier of about 30 or
more; the test then fails, it is not vacuous. `process.rs` about 692 becomes
vacuous at 150 or more, because its fixture sleeps 300 s. `faults.rs` about
162 passes a literal 30 s to `rig.state(..)`: it stands for the pending
expiry and is not scaled.

**Not scaled past a timer** (`budget_below`: at any multiplier the limit stays
under the timer it races; 13 calls: `frozen_with_calls` takes its deadline from its caller now, and two of its three callers race a timer):

| Limit | Test | Stays under | What it tells apart |
|---|---|---|---|
| 12 s | `frozen` `a_pending_write_to_a_frozen_line_expires_on_time` | 20 s: hcclient's verdict (`BUSY_CAP`) | expired on `pending_expiry` (3 s) from hcclient's verdict |
| 28 s | hcclient `slow::the_cap_lands_before_hcs_own_timeout` | 30 s: hc's own call timeout | b shown silent before hc answers its calls `unavailable` |
| probe + 3 s | hcclient `local_answers_dont_hide_a_frozen_line` | 20 s: `BUSY_CAP` | silent well before the cap |
| 4 s, twice | hcclient, a drop noticed (banner; poll) | 5 s: the probe and ping timeout | noticed by the line's own signal, not the probe |
| 3 s | hcclient `hello_has_its_own_timeout` | 10 s: the default `hello_timeout` | the 300 ms option is used |
| 8 s | `hc_facts` `terminal_list_and_a_machine_that_does_not_answer` | 30 s: hc's call timeout | a listing waits about 3 s, not a call timeout |
| 15 s | `faults` `converges` | 30 s: the `pending_expiry` given to `State` | the retry writes; it does not wait for the write to expire |
| 8 s | cli, `b is not answering` (three calls) | 30 s: hc's call timeout | says so fast (`ctx.rs` `LIVE` is 5 s) |
| 1 s, twice | cli, a hook with b frozen; a hook on a stopped core | 4 s: the hook's `BUDGET` | it answers, not the hook's own give-up |
| 1 s | cli, `bgr status` with b frozen | 5 s: `ctx.rs` `LIVE` | it does not wait on the frozen line |
| 5 s | cli, "no hc" | 5 s: `ctx.rs` `HELLO` | already at the timer, so not scaled at all |

Not scaled past a timer also means the timer's own value is in the test file
as a constant with its source named, so a change to the timer shows up in a
search.

- The kit: `within`, `until` and the deadline of every child (`output`,
  `wait_output`, 120 s), so every `wait_for`, `expect` and `T` built on them.
- Each file's own waits: `expect`, `output_until` and `next_signal` in the
  hcclient tests, `expect` in the state tests, the hand-rolled loops in
  `frozen.rs`, `hc_facts.rs` and the transport unit tests, and the
  positive waits in `osc7577_hc.rs`.
- The "must be fast" assertions: cli's `b is not answering` within 8 s, a
  hook and `bgr status` within 1 s with b frozen, a hook on a stopped core
  within 1 s, "no hc" within 5 s; hcclient's drop noticed within 4 s (twice),
  a bad `hc` refused within 3 s, a silence within its deadline
  (`frozen_with_calls`), a listing within 8 s (`hc_facts`); a pending write
  expired within 12 s (`frozen`); a FIFO not blocking within 2 s (harness);
  and the scale and fault budgets (5.10).

Not scaled, on purpose: waits that prove something did *not* happen (the
4 s and 1 s sleeps in the dialog tests, `frozen`'s `stays`, the 10 s in
`osc7577_hc.rs` after which no resume may have run), lower bounds (a listing
takes at least 2 s, a slow line at least three probes), observation windows
(events queued over 2 s), and herdr-core's own timers a test waits out (its
~5 s startup age, its 3 s listing wait).

**The flake at load 24.** `nothing_is_typed_into_a_dialog_that_opens_while_hc_waits`
failed once in a run at load average about 24 and passed four times alone.
Its last part used a stand-in that drew, idle by its own status, for a fixed
2 s before opening a dialog no status shows; the send had to reach hc's wait
for quiet, typing only while idle, inside those 2 s (the spawn, the test's
polls, `bgr`'s listing and its re-read). Late, `bgr` read it as working, asked
hc to type with no condition, and the Enter went into the dialog; or the test
never saw the ticks at all. A test assumption, not a product bug: an agent
working by its own status without our hooks is typed into once it is quiet,
by design (the plain case). Now each stand-in works until the test writes a
file, and the send is held before its re-read (`BGR_TEST_HOLD`, so it has
listed the agent idle); after it is released, the re-read and the request to
hc get `BG_TEST_BUDGET` times 2 s before the dialog opens. hc says nothing
when it has the request, so that last wait stays a timed one. The test is
four now, one per stand-in (7 s each instead of 35 s); they passed three
times in a row at load 11 to 23 (24 busy `yes` processes).

### Benchmarks

`just bench` runs `bench_frame` (a release build: libghostty's parse, then
`build_frame` of a 200 x 60 screen of colored text), then `BG_STRESS=24` (24
offline terminals fed colored lines every 16 ms, in the release app with
the screenshot feature, against a temp core of its own; a window opens for
about 25 s), and prints a header (date, commit, load) and the numbers.
`just bench 0` runs `bench_frame` only. Compare runs on an idle machine;
no check gates on them.

Today's numbers (2027-01-01, this Mac, the window on screen and active; two
runs a minute apart, at load average 4.9 and 7.6). The stress columns are
frames per second, then `render()` and terminal paint at their medians; the
frame interval's median was 16.7 ms at every position on screen.

| Measure | Run 1 (load 4.9) | Run 2 (load 7.6) |
|---|---|---|
| `vt_write` (6 MB of colored text) | 333 MB/s | 384 MB/s |
| `build_frame` 200 x 60 | 483 µs a frame | 461 µs a frame |
| `stress-fit-all` | 46.2 fps, 4.81 ms, 0.38 ms | 44.2 fps, 5.96 ms, 0.44 ms |
| `stress-zoom-1x` | 46.0 fps, 1.18 ms, 3.28 ms | 42.6 fps, 1.50 ms, 4.28 ms |
| `stress-zoom-0.5x` | 47.6 fps, 1.80 ms, 5.13 ms | 50.8 fps, 1.70 ms, 5.08 ms |
| `stress-away` (every terminal off screen) | 0.6 fps: no frames asked for (item 4.5) | 0.8 fps |

The first run took 109 s (the release builds), the second 25 s. The spread
between them (up to 15 %) is what a loaded machine does; look for changes
larger than that, or run both sides on an idle machine.

### How long things take

| What | Before 5.9 | After |
|---|---|---|
| `cargo test --workspace` (`BG_REQUIRE_HC=1`) | 333 s (at load 5) | 230 s (at load 2) |
| nextest, the default run | 117 s (10 at a time, the 93 s test included) | 86 s at 10 at a time (three runs, load 3 to 13), 59 s at 16 |
| `just test` (nextest and the doctests) | the `cargo test` above | 63 s (nextest 58-59 s in three runs, load 2 to 5) |
| `just slow` | | 58 s |
| `just check` | about 2 min warm, 16 min cold (2026-12-31) | 14 min (847 s), every dependency build redone (not in this Mac's store for the current `Cargo.lock`); green, 524 unit tests |
| `just bench` | | 109 s cold, 25 s warm |

Per binary: the table under [Three layers](#three-layers).

## Property tests and fuzzing

**Properties** (`proptest`, plan 5.3) sit beside the code in a `proptests.rs`
module per crate (`crates/{config,hcclient,harness,source,state}/src/`), plus
one in `crates/cli/src/out.rs` (`clean_text`) and one in `src/remote.rs`
(`clean`). They are unit tests: they run in `cargo test --workspace --lib
--bins` and in the flake's `test` check, in about 2 s in all (200-300 cases
each). What they check:

| Where | Rules |
|---|---|
| `hcclient` frames, `Addr`, `id_shaped` | Encode then read is the identity, however the bytes arrive; a cut frame is an error, a cut between frames a clean end; a huge length is refused; any bytes never panic; `parse` then `to_string` is the identity |
| `source` frames and `NodeAddr` | Round trip; any text is a frame or a reason; a reserved prefix is never a source |
| `harness` OSC 7577 | Encode then `decode` is the identity; a wrong token or a clock 61 s off is refused; **any single changed byte** is refused |
| `state` labels, keys, ids | Every label round-trips; any text parses to an answer; any key writes back as it was read |
| `state` documents | Any JSON parses, inside the numeric clamps; inputs just under, at and over `MAX_NODES`, `MAX_CARDS`, `MAX_MAIL` (the newest are kept), `MAX_REGIONS` (the oldest), `MAX_LABEL` and `MAX_FILTER` are cut there and nowhere else. `MAX_ITEMS` (widget pins) has no such property: the operations property below edits past it (190 to 230 pins) and checks only that a repeat changes nothing; the cut itself is two unit tests (`doc.rs`, `ops.rs`) |
| `state` cleaners (and `remote::clean`, `out::clean_text`) | Checked against a table of Unicode Cc, Cf, Zl and Zp written in the test, over the whole scalar range: cleaning removes only those, keeps everything else in order, and twice is once. *That no such character survives fails today (scan bug 20) and is `#[ignore]`d* |
| `state` operations | Every operation (`node_items` too) applied to its own result changes nothing and returns what it returned the first time; a node operation touches only its node and keeps unknown fields; a move (put, drop, repeats, repair) never leaves a node in no region and ends with it in exactly one; a deleted region's nodes land in `home` |
| `state` attention | Any world (parent loops included, and label times of 0, `u64::MAX` and far past and future) gets a consistent answer; a declared need is counted; a terminal that is not live asks for nothing |
| `config` | Any text parses; what Settings saves reads back equal; a number out of range does not get in |

When a property fails, proptest prints the smallest input that fails and
writes its seed to `proptest-regressions/<file>.txt` beside the crate's
`src/`. Commit that file when the failure is real: it replays first on every
run. Then follow the bug rule: add the minimal input to
`docs/scan-2026-12-31.md`, and `#[ignore = "reason"]` the property only if it
cannot pass without a fix. Four are ignored now: scan bug 19 (`card.edit_item` is not safe to apply twice) and scan bug 20 (`clean` lets Cf characters through; one property in each of `state`, `out.rs` and `remote.rs`). `cargo test --workspace --lib --bins -- --ignored` shows each failing with its input. The seed of a failing case is saved only when no earlier seed in the file fails first, so when recording a new one, move the file aside, run the property, and merge the new `cc` line back. To run more cases once:
`PROPTEST_CASES=20000 cargo test -p battleground-state --lib proptests`.

**Fuzz targets** (`fuzz/`, plan 5.3) are `cargo fuzz` targets for the byte
readers: `hc_frame` (the framed stream from `hc connect`; it includes
`crates/hcclient/src/frame.rs` by path, as that module is private),
`source_frame` (a source's line) and `osc7577`. `fuzz/` is its own workspace
(`[workspace]` in its `Cargo.toml`), so `cargo build`, `cargo test
--workspace`, clippy and the Nix build never compile it, and no flake check
runs it. It has its own `Cargo.lock`. To fuzz, with a nightly toolchain and
`cargo install cargo-fuzz`:

```sh
cd fuzz
cargo +nightly fuzz build                       # all targets
cargo +nightly fuzz run hc_frame -- -max_total_time=60
cargo +nightly fuzz run osc7577 -- -max_total_time=60
```

A crash is saved in `fuzz/artifacts/`; replay it with `cargo +nightly fuzz
run <target> fuzz/artifacts/<target>/<file>`, shrink it with `cargo fuzz
tmin`, and put the input in the scan document. Without nightly, `cd fuzz &&
cargo build` checks that the targets compile (each is a plain binary that
takes libFuzzer's flags, e.g. `target/debug/hc_frame -runs=20000`, with no
coverage guidance).

## Scale and fault tests

Plan item 5.10, in `crates/state/tests/`: how the client paths hold up with
many terminals, and what the write engine does on each of its error paths.

### Scale (`scale.rs`)

One isolated core, N live terminals, and the paths the app and `bgr` use:
start them, list them (hc's listing, and `bgr list`'s `State::once` and
`refresh`), see them in the app's `State::watch`, label each and see every
label arrive on the event stream, place every node in one region (N writes
to one document, which grows) and read the canvas back, then attach to all
of them and take a burst of 400 lines from each at once. Every step has a
wall-time budget; at the end, so do the resident memory of the core and of
the test process (the client), read with `ps -o rss=`.

| N | Runs | Why this size |
|---|---|---|
| 10 | by default (about 1 s) | cheap enough for every run |
| 50 | `#[ignore]`, slow | a busy canvas: the owner's hold dozens of agents, and `BG_STRESS` uses 24 |
| 200 | `#[ignore]`, slow | four times that; needs 200 free ptys (macOS allows 511 in all, `kern.tty.ptmx_max`, and the test says so when too few are free) |

```sh
cargo test -p battleground-state --test scale -- --ignored --nocapture --test-threads=1
```

`--nocapture` prints each step's time and budget. Measured on this Mac
(10 cores) on 2027-01-01, at load average 5 and at 33 (20 `yes` processes),
for N = 200:

| Step | Load 5 | Load 33 | Budget |
|---|---|---|---|
| Start 200 terminals | 1.9 s | 2.6 s | 13 s |
| List (hc) | 16 ms | 16 ms | 0.5 s |
| List (`State::once` + `refresh`) | 62 ms | 38 ms | 0.9 s |
| The app sees them all | 47 µs (at load 10) | | 4 s |
| Label 200 | 1.1-1.9 s | 1.1 s | 10.5 s |
| Every label on the event stream | 1-3 ms | 3 ms | 3 s |
| Place 200 nodes (200 writes to one document) | 1.7-2.1 s | 3.3 s | 12.5 s |
| Read the canvas back | 21 ms | 21 ms | 0.9 s |
| Attach to 200 | 40 ms | 190 ms | 1.1 s |
| A burst from each (4.8 MB in all) | 0.33 s | 0.58 s | 2 s |
| RSS of herdr-core | 233 MB | 233 MB | 432 MB |
| RSS of the test process | 20 MB | 22 MB | 114 MB |

herdr-core holds about 1.1 MB per terminal (23 MB at 10, 68 MB at 50). The
time budgets are about seven times the numbers at load 5, with floors of
half a second to two seconds per step, and load 33 passes. A run at load 10
(on 2027-01-01, while `just check` built) measured, at 200: start 1.5 s,
label 0.82 s, place 1.6 s, the burst 0.22 s.

What a tenfold slowdown does, from these numbers:

- **Caught at 200:** start (1.5-1.9 s; ten times is 15-19 s, against 13 s),
  place (1.6-2.1 s against 12.5 s) and the burst (0.22-0.33 s against 2 s,
  only just at 0.22 s).
- **Label at 200 only sometimes:** its budget is 10.5 s, so a tenfold
  slowdown fails only while the step takes over 1.05 s. It measured 1.1-1.9
  s at load 5 but 0.82 s at load 10, where ten times over (8.2 s) passes.
- **Passed at 200:** both lists, the app seeing them all, every label on
  the event stream, the canvas read and attach. At load 5 they sit 14 times
  (the `State::once` list) to 3,000 times (the event stream) under their
  budgets, and the app sees them all in microseconds (it has them before
  the step starts). They catch a hang or a blow-up.
- **Passed at 50, with two on the edge:** label 0.20-0.26 s against 3 s,
  the burst 0.10 s against 1.1 s, and the rest pass ten times over. Start
  (0.40 s against 4 s) and place (0.31-0.354 s against 3.5 s) are on the
  edge: ten times 0.40 s is start's budget, and ten times 0.354 s (3.54 s)
  fails place's.
- **At 10** the floors dominate everything: the default run catches a hang
  or a blow-up, not a slope.

The floors stay because a tighter budget would flake at load 33. Memory does
not swell with load; its budgets are about twice what was measured.

**`BG_TEST_BUDGET`** (`testkit::BUDGET_VAR`): a number, default 1, that
multiplies every time and memory budget of these tests (`testkit::budget`,
`testkit::budget_kib`). Set it for a slow or loaded machine
(`BG_TEST_BUDGET=3 cargo test …`); a value below 1 or not a number counts as
1. Since item 5.9 it also scales every deadline and "must be fast" limit in
the other tests ([The multiplier](#the-multiplier)).

### Faults (`faults.rs`)

**The failure points** are in `crates/hcclient/src/fail.rs`: a test arms a
`Fault` at a `Point` on its own client (`Client::arm("doc.set", Point::Send,
Fault::ChildDies, 1)`), and the next matching call meets it. The fault acts
on the real thing (it kills or stops the `hc connect` child's process group,
closes the pipe to it, drops a request or a reply, or sends a stale version)
and the rest (the error, the reconnect, the engine's retry) is the shipped
code.
`Client::hold_next_install` is the one point that is not a fault: the
client's next reconnect stops after its new child's hello and before it
becomes the live connection, until the returned `Held` is released, so a
test can put a close in that gap every time (scan bug 30).

They exist only with hcclient's **`failpoints` cargo feature** (it turns on
transport's of the same name, for `Handle::kill_for_test` and
`stop_for_test`). Not `cfg(test)`: that is set only when a crate's own unit
tests are built, never when an integration test links it. Not a variable
read at run time like `BGR_TEST_HOLD`: the points would then be in every
build. The feature is not on by default; only `crates/state`'s
dev-dependencies turn it on. Cargo joins features across one build, so a
`cargo test` or `cargo clippy --all-targets` of the workspace builds hcclient
with the points (unused: a fault is armed only by a test, on its own
client), while `cargo build`, `nix build .#bgr` and the app build it without
them, the same code as before 5.10 (check with `cargo tree -p
battleground-cli -e normal -f '{p} [{f}]'`).

| Fault | At `Send` (nothing reached the core) | At `Reply` (the core did it) |
|---|---|---|
| `PipeClosed` | refused before sending: `DidNotHappen` (exit 1), the document unchanged; the client dials again | |
| `ChildDies` | the child is killed with the request queued: `ConnectionLost`, unknown; retried after the reconnect, one write | the reply is lost with the child: unknown; the retry reads, finds it done, writes nothing |
| `Lost` | never written: the call times out, unknown; read again, written once | the reply never comes: times out; the retry writes nothing |
| `Frozen` | the child stops (SIGSTOP) and its pipe fills; the ping timeout replaces it; written once | |
| `StaleVersion` | a real `conflict`: read again, written once; forever: `Busy` after the budget, nothing written | |

Each test checks that the outcome keeps "nothing was sent"
(`Error::did_not_happen`, exit 1) apart from "it may have happened"
(`MayNotHaveBeenSaved`, exit 75: `Lost` forever, or a landed write whose
line stays down past the expiry), that running it again converges (one
card, the document exactly one version on), and, in `Rig::run`, that
nothing is left once the test's values drop, also when it panics:

- no child of the test process (an `hc connect`, its watchdog, a script),
  zombies included (`testkit::children`, `Traces`);
- no core of its own (its pid from `hc server status`, `Core::pid`), and no
  process naming its temp dir (a core's `herdr-core hold --socket …`);
- no socket file and no temp dir.

The fault tests take turns (a lock in the file), since "no child of this
process" only means something while no other test starts children. The
check drops the clients first and looks for their children while the core
still runs (a live `hc connect` child exits with its core, so a leaked
client would not show after it), then stops the core and looks for the
rest. `a_leaked_client_is_seen_by_the_leak_check` leaks a client on purpose
and checks that the check reports its child.
`a_failing_fault_test_leaves_nothing_behind` fails on purpose, with a
frozen child and a write out, and checks the same; its line is down, so the
client can't dial again while the test drops it (that would meet scan bug
30, and the test failed about one run in twenty before it did this).
Deleting a region (`set_at`, which resolves an unknown outcome by reading
the version) has its own test. Three tests are `#[ignore]`d for bugs they
found: scan bug 26 (running `bgr card add` again after a 75 makes a second
card), 28 (a read that fails while a write's outcome is unknown is exit 1,
not 75) and 30 (a client dropped while it dials again keeps its new `hc
connect` child until the core stops; the test stops the reconnect in that
gap with `Client::hold_next_install`, a failpoints-only hold, so it fails
every time).

Not here: a remote machine's line lost during a write (`LineLost`). The
engine treats it as it treats `ConnectionLost` (both are
`may_have_happened`); `a_silent_unreachable_or_lost_machine_is_said_so` in
the cli tests checks that a call whose line is cut while it is out
(`BGR_TEST_HOLD`) is exit 75. The app's side of the lifecycle scenes
(quitting with writes in flight) waits for phase 6.

## Source recordings

A **recording** is what a source sent a client during one session, kept as
a small text file and replayed to the real client over the command
transport (item 5.8). It checks the client (the engine, the model, the
parsing of every record) against what a service really sends, where the
fake can only check it against the fake's own reading of the service's
documents. The code is `crates/source/src/recording.rs`; the files are in
`crates/source/tests/recordings/`; the tests are
`crates/source/tests/replay.rs`. All of it, and `bg-fake-source`, is behind
the source crate's `fake` feature, which a shipped `bgr` and the app leave
out.

**The format**, one item per line:

```text
# bg-source-recording 1
# topic: queue
# from: the fake: bg-fake-source --desk --play
# made-by: bg-fake-source --record --for 22 --keep-text
# recorded: 2027-01-02
# scrubbed: 2027-01-02, scrub rules 4
# text: kept (a recording of the fake, --keep-text)
# time-base: 1800000000
# tried-against-real: not yet
> ["1","1","queue","phx_join",{}]
< ["1","1","queue","phx_reply",{"response":{"items":[…]},"status":"ok"}]
< [null,null,"queue","item",{"item":{…}}]
```

- The first line is the magic line. Then the header, `# key: value`:
  `topic` (the channel joined), `from` (what was recorded, in words),
  `made-by` (the command), `recorded` and `scrubbed` (UTC dates, and the
  version of the scrub rules: `recording::SCRUB_RULES`, 4 today), `text`
  (how the text was written: `replaced (only the keep-list's fields are as
  sent)`, or `kept (a recording of the fake, --keep-text)`), `time-base`,
  and `tried-against-real`.
- `>` is a frame the client sent, `<` one the source sent: the Phoenix v2
  frame (`[join_ref, ref, topic, event, payload]`) exactly as the command
  transport carries it, one JSON array per line, in the order it went, with
  object keys sorted (the same bytes whatever serde_json features a build
  has). Heartbeats are left out.
- Times (`at`, `deadline`, `since`, `until`, `time`, `timestamp`, `ts`,
  `expires`, and any key ending in `_at` or `_until`, when it holds unix seconds) are
  moved so the session starts at `time-base` (1800000000), a fixed value so a
  re-recorded file differs only where the service did. The replayer moves
  them to its own clock, so a week of history stays a week old and a deadline
  stays ahead.

**Replaying**: `bg-fake-source --replay FILE` is a command source:
`source "desk" command="bg-fake-source --replay FILE" topic="queue"`. It
writes the recorded `<` frames in order; each recorded `>` frame waits for
the client's frame with the same topic and event, and the replies after it
carry the client's refs. After the last frame it keeps the line open and
answers what the client asks: a `read` with `replayed N frames` (the tests'
barrier: the line keeps the order, so every push has reached the model when
the read returns), anything else with the error `not in the recording`. The
tests start the client from a config line with `battleground_source::start`,
as `bgr` and the app do, and then check the model: no record failed to parse
(`parse_failures` is 0), every record the source sent is in the model, and
what each recording must show.

**Recording**: `bg-fake-source --record FILE --source NAME [--for SECS]
[--from TEXT] [--name WORD]… [--keep-text]` connects to the configured
source NAME from the config `bgr` reads (`BG_CONFIG`, else
`~/.config/battleground/config.kdl`), with its `url`, `topic`,
`token-env`/`token-file` and `token-in`, exactly as `bgr` would. It joins
the topic (for `fleet` it also asks for `history`, as the client does),
records for `--for` seconds (20), and sends nothing else: never an
`action`, never a `read`. On a websocket it sends a heartbeat every 30 s.
The frames stay in memory until they are scrubbed; a recording the
scrubber stops on is not written. It refuses to start, with a message and
before connecting, when the source's token is shorter than 12 characters
(`recording::MIN_TOKEN`: the scrubber looks for the token in what it
writes, and a shorter one would match ordinary text and stop every
recording), and when `--keep-text` is given for a source that is not the
fake (below). `crates/source/tests/recordings/record-fakes.sh` re-makes the
fake's three recordings: each fake runs as a command source
(`bg-fake-source … --play --stdio`) and is recorded with `--keep-text`.

### Scrubbing

`recording::scrub`, rules version 4. **The model is default-deny.** A
recording exists to replay the protocol's structure to the client; it does
not need the real words. So every string value the source sent is replaced
by a placeholder, unless it is one of a fixed set of words the client
branches on, at its exact place in the protocol's messages (the
keep-list). What is written as it is must then pass the checks. An error names the line, the path of keys and the rule, never the
value (never a key that is itself the problem, and a replaced key by its
placeholder); what it prints from the source is cleaned of control
characters first.

**What is replaced** (the default, `TextMode::Replaced`; the only mode for
a real source):

- Every string value becomes a placeholder: `person-N` under a person's key
  (`author`, `by`, `filer`, `owner`, `queue_owner`, `acting_for`,
  `askers`, `requested_by`, `requested_by_id`, `user`, `username`,
  `login`, `email`, `person`, `actor`, any `*_by`; a role such as `agent`,
  `operator` or `deploy_control` is kept), `host-N` under a machine's
  (`host`, `hostname`, `machine`, `origin`), else `text-N`. The same text
  gets the same placeholder everywhere in the recording (a person's name in
  any case), so equal values stay equal: an item's `recommended` still
  names one of its options, a deployment's `target` still names its
  target's `name`.
- Record ids keep their kind: `agent/o11y-triage` becomes `agent/text-3`,
  and a run's `agent: "o11y-triage"` becomes `text-3`, so references
  between records still match (the kinds: `agent`, `run`, `item`, `target`,
  `deployment`, `promotion`, `request`; `request/candidate/<uuid>` keeps
  both words and replaces the uuid as the request's `record_id` is). So
  **every id is pseudonymized**, random ones (run ids, ULIDs, uuids, commit
  shas) as well as those that could identify something (agent names,
  target names, hosts, people).
- A key the protocol does not have becomes `key-N`, and everything under it
  is replaced (its keys too): a person's or machine's name used as a map
  key, a field a newer service added. The protocol's keys are the fields of
  the client's models, listed per source kind in `recording.rs`
  (`COMMON_KEYS`, `FLEET_KEYS`, `DESK_KEYS`, `DEPLOYS_KEYS`).
- An event the protocol does not have becomes `event-N`, and its payload is
  replaced whole. A topic other than the one joined and `phoenix` becomes
  `topic-N` (`run:<id>` keeps `run:`). A ref that is not digits is
  replaced.
- Numbers, booleans, null and empty strings are kept. Times are moved to
  `time-base`, `pid` and `ppid` become 0, and a value under a secret's key
  (`token`, `access_token`, `refresh_token`, `id_token`, `api_key`,
  `apikey`, `x_api_key`, `key`, `password`, `passwd`, `pwd`, `passphrase`,
  `secret`, `client_secret`, `authorization`, `cookie`, `set_cookie`,
  `private_key`, `sig`, `signature`, `jwt`; keys compared in lower case
  with `-`, `.` and camelCase turned into `_`) becomes `<scrubbed>`.

**What is kept** (`recording::KEEP`, the one place that says it). Each
entry is a field at its exact place in the protocol's messages, for one
source kind, with the fixed set of values the client's models (and the
app) match on, and where in the code they come from. A record's field is
kept in the join's reply (`phx_reply`, `response.<list>[].<field>`) and in
its push (event `<event>`, `<event>.<field>`); `[]` is an array's elements.

| Kind (topic) | Record (reply list / push) | Field | Values kept | From |
|---|---|---|---|---|
| every kind | the reply itself (`phx_reply`) | `status` | `ok`, `error` | `client.rs`: `ok` takes the reply, else it is an error |
| fleet (`fleet`) | `runs` / `run` | `outcome` | `running`, `succeeded`, `success`, `ok`, `failed`, `error`, `timeout`, `timed_out`, `interrupted`, `cancelled`, `canceled` | `viz::class`, `Run::is_running` |
| fleet | `agents` / `agent` | `last_run.outcome` | as `outcome` | as `outcome` |
| fleet | `runs` / `run` | `trigger_kind` | `operator`, `timer`, `webhook` | `Run::trigger_kind`; the app's `operator` (`fleetviz.rs`) |
| fleet | `runs` / `run` | `attention.reason` | `failed`, `interrupted` | `AttentionInfo` |
| fleet | `runs` / `run` | `subjects[].kind` | `pr`, `pull_request` | `viz::subject_label` |
| fleet | `agents` / `agent` | `actions[]` | `run_now`, `enqueue_job`, `step_in` | `ActionReply::job_id`; the app's `ask.rs`, `fleet.rs`, `fleetviz.rs`; `bgr`'s `main.rs` and `spawn.rs` |
| fleet | `agents` / `agent` | `trigger.kind` | `timer`, `webhook`, `manual` | `viz::trigger_label`, `viz::compute` |
| fleet | `events` / `event` | `kind` | `init`, `turn`, `tool`, `tool_done`, `result`, `error` | `Event`, `Trace::fold` |
| desk (`queue`) | `items` / `item` | `state` | `open`, `sent_back`, `answered`, `expired`, `withdrawn`, `closed` | `Item::state`, `is_active`, `needs_answer` |
| desk | `items` / `item` | `urgency` | `low`, `normal`, `urgent` | `Item::urgency`, `urgency_rank` |
| desk | `items` / `item` | `actions[]` | `answer`, `reply`, `enqueue_job`, `withdraw` | `Item::actions`, `needs_answer` |
| desk | `items` / `item` | `attention.reason` | `urgent`, `blocks_orchestrator`, `deadline` | `Item::attention`, as `fakedesk::attention_for` sets it |
| desk | `items` / `item` | `messages[].kind` | `question`, `reply` | `ItemMessage`; the app's `desk.rs` |
| deploys (`deploys`) | `targets` / `target` | `environment` | `production`, `staging` | `Target::environment`, `is_production` |
| deploys | `targets` / `target` | `actions[]` | `request_staging`, `release_start`, `promotion_prepare` | the app's target card (`src/canvas/deploys.rs`) |
| deploys | `targets` / `target` | `observed.state` | `coherent`, `mixed`, `unknown` | `Observed::state`; the app's `target_tone` |
| deploys | `targets` / `target` | `last_deployment.state` | as a deployment's `state` | as a deployment's `state` |
| deploys | `targets` / `target` | `last_deployment.kind` | as `deployment_kind` | as `deployment_kind` |
| deploys | `targets`, `deployments`, `promotions`, `requests` / `target`, `deployment`, `promotion`, `request` | `attention.reason` | `awaiting_approval`, `needs_operator`, `failed`, `refused` | the app's `deploy_attention`, `deploy_pressing` |
| deploys | `deployments` / `deployment` | `state` | `queued`, `running`, `cancelling`, `reconciling`, `needs_operator`, `succeeded`, `failed`, `cancelled`, `restored`, `needs_revalidation` | `Deployment::state`, `DEPLOYMENT_FINAL`; the app's `deployment_tone` |
| deploys | `deployments` / `deployment` | `deployment_kind` | `staging`, `promote`, `hotfix`, `redeploy`, `restore` | `Deployment::deployment_kind` |
| deploys | `deployments` / `deployment` | `steps[].state` | `dispatched`, `running`, `succeeded`, `failed`, `skipped`, `uncertain`, `needs_operator` | `Deployment::current_step`; the app's `step_color` |
| deploys | `deployments` / `deployment` | `steps[].category` | `execution`, `bookkeeping` | `Step::category`, `Deployment::progress` |
| deploys | `deployments` / `deployment` | `actions[]` | `cancel` | the app's deployment card |
| deploys | `promotions` / `promotion` | `state` | `open`, `approved`, `consumed`, `stale`, `declined`, `expired` | `Promotion::state`, `is_active`, `text::promotion_status` |
| deploys | `promotions` / `promotion` | `promotion_action` | `promote`, `hotfix` | `Promotion::promotion_action` |
| deploys | `promotions` / `promotion` | `actions[]` | `ship` | the app's target card |
| deploys | `requests` / `request` | `state` | `requested`, `admitted`, `prepared`, `refused` | `Request::state`, `is_decided`; the app's `prepared` |
| deploys | `requests` / `request` | `request_kind` | `staging`, `candidate`, `promotion` | `Request::request_kind` |

A value outside its entry's set, and the same key anywhere else (an
item's `links[].state`, `form.status`, `options[].kind`, a push's own
`status`), becomes a placeholder: there is no pattern that lets an unknown
word through, so a name, a customer, a short secret or a token split by a
dot is never written from a kept field. A kept value still passes the
checks below. A test (`every_keep_list_entry_keeps_only_its_values_at_its_places`)
puts each value, and an unknown word, at each place. Another
(`a_recording_with_its_text_replaced_replays_to_the_same_shape`) replays
each of the fake's recordings with its text replaced and checks that the
model has as many records of each kind, in the same states, outcomes and
kinds: the sets are enough for that. Words the fakes send that no code
matches on (a step's `planned`, an output's `kind`, a run's `subjects`
strings) become placeholders and change nothing the client does. What
replaced text does change: anything the client shows (titles, questions,
names, those words), and `viz::class`'s reading of a `failure_reason` (a
timeout told by its words). A real service's value outside a set is lost
to the replay, not leaked: if the client needs it, it goes in the set,
with where the client matches on it.

**Keeping the text**: `--keep-text` (`TextMode::Kept`) writes the text as
it came, for **the fake's own recordings only**, so the committed three stay
readable and their tests can assert the fake's titles. The recorder knows
what it connected to: `--keep-text` works only for a command source that
runs the fake exactly as `record-fakes.sh` does, `bg-fake-source
[--desk | --deploys] [--play] --stdio`, with no other argument
(`recording::is_the_fake`). For anything else, a URL included (even on
`127.0.0.1`: a real service can be reached through a local port), it
refuses before connecting, and `finish` refuses again what `record` did not
mark as the fake (tests: `keep_text_is_refused_for_anything_but_the_fake`,
and the live one in `replay.rs`). In this mode the person, machine and
secret rules run as they did before (rules 1 to 5 in `scrub`'s doc): people
and machines become `person-N` and `host-N` and are replaced in free text
too, paths become `/home/user` or `/tmp/scrubbed`, local ports `:0`,
`<name>.<tailnet>.ts.net` `host.example.ts.net`, e-mail addresses
`person@example.com`, and a key named like a secret (containing `token`,
`secret`, `passw`, `passphrase`, `pwd`, `credential`, `auth`, `cookie`,
`bearer`, `apikey`, `privatekey`, `signature`, `signing` or `jwt`, or with
`key`, `sig` or `pass` as a whole part) that holds text stops the
recording; so do two keys that would become one.

**The checks on what is kept.** Every text written as it is (in the default
mode: the kept values, the protocol's keys, the topic and event; with
`--keep-text`: every value and key) is checked on its **canonical forms**
first: round after round (at most 8, until nothing changes) it is
percent-decoded (`%2F`, and `%252F` over two rounds), its JSON escapes are
undone (`\"token\":\"…\"` in a text that quotes a request body), its
invisible and control characters are taken out (zero-width spaces,
direction marks), and its lines are joined (a run of white space holding a
line break removed). The rules run on every intermediate form, each split
into fragments of the characters a token can hold (`A-Za-z0-9+/=_-`):

- a well-known token prefix (`ghp_`, `gho_`, `github_pat_`, `glpat-`,
  `sk-`, `xoxb-`, `AKIA`, `tskey-`, `dca_`, `eyJ` for a JWT, …) at the
  start of a fragment or after a `=`, `/`, `+`, `-` or `_` inside it;
- `Bearer ` or `Basic ` before a credential; a PEM block (`-----BEGIN`); a
  URL with a user or password in it;
- a `name=value` or `name: value` (a URL's query parameter, `"name":
  "value"` written in a text) whose name is named like a secret, whatever
  its value unless it is a number (`max_tokens=5` passes);
- outside the id fields (with `--keep-text`; listed one by one: `id`,
  `sha`, `commit`, `commit_sha`, `source_sha`, `release`, `digest`, `ref`,
  `version`, `record_id`, `item_id`, `run_id`, `job_id`, `agent_id`,
  `target_id`, `deployment_id`, `promotion_id`, `request_id`,
  `candidate_id`, `session_id`): a fragment of 20 or more with a digit, an
  upper- and a lower-case letter; a run of 32 or more hex digits; a run of
  24 or more letters and digits with both in it.

Each stops the recording. **The endpoint's own token** stops it too: the
recorder connects with that token and hands it to the
scrubber (it stays in memory; the error says only "the endpoint's own token
appears in message N"). It is looked for as it is, percent-encoded and in
hex, each in any case, and in base64 (standard and URL-safe, also inside a
longer base64 text such as `Basic` credentials), in each field and then in
every canonical form of **the whole line** as it would be written (and of
the header), once more with its white space taken out: no key exempts from
it, an id field included. A token shorter than 12 characters is refused at
the start (above), so this check never runs on one that would match
ordinary text.

Scrubbing a scrubbed recording, in the mode its header names, changes
nothing (in a recording whose `scrubbed` header names the current rules
the placeholders already there are kept, and a new one is never one of
them; in a fresh recording a text shaped like a placeholder,
`text-15551234567`, is the source's and is replaced like any other:
`finish` writes that header only after its scrub); a test checks that of every committed file, with a fixed set of
made-up words of a computer to remove too (so it gives the same answer on
every computer, whatever the user and host are called), and that each
one's header is complete and names the current rules, that only a
recording of the fake keeps its text, and that its `>` frames are only
`phx_join` and `history`.

**What can still go wrong.**

- A number: numbers are kept everywhere, under every key, replaced or not
  (a count, a cost, an amount, a phone number sent as a number under an
  unknown key, `{"key-1": 4155550123}`, a number under a secret-named key,
  `{"db_pass": 12345678}`).
- A kept field tells which of its fixed words the session had (a state,
  an urgency): that is the point of keeping it.
- The shape of the session: how many records, of which kinds and states,
  at what times, is the point of a recording and stays.
- With `--keep-text` (the fake only), everything the checks cannot see: a
  short secret, one written as prose, one under an id field without a
  token prefix, a prefixed token split by a space, and any free text. That is why
  the mode is refused for a real source.

So **the owner still reads a real recording before committing it**. With
the text replaced that is short work: the kept words, the numbers, and
that no real name or word is left.

### Per source

| Source | Recording of the fake | Tried against real |
|---|---|---|
| Fleet (`topic` `fleet`) | `fleet-fake.rec`: the demo roster, a week of history, the live run ending, a whole run played (8 events) and the next begun | the client was used against the real console (`docs/fleet-demo.md`); no recording. Not in part 2 |
| Desk (`queue`) | `desk-fake.rec`: the four demo items, one sent back and replied to, and one filed during the session | **not yet** (5.8 part 2) |
| Deploys (`deploys`) | `deploys-fake.rec`: four targets, deployments, a promotion, requests; the staging deployment moving a step | **not yet** (5.8 part 2) |

### Part 2: recording the real desk and deploys (not done)

This needs the owner's access to the services; an agent does not do it on
its own. For each of desk and deploys, on a computer whose config already
names the source (the names below are the config's; use yours):

1. `cargo build -p battleground-source --features fake --bin bg-fake-source`
   (or `nix build .#bg-fake-source`).
2. `target/debug/bg-fake-source --record crates/source/tests/recordings/desk-real.rec --source desk --for 60 --from "the real agent-desk"`
   (and `deploys-real.rec`, `--source deploy`, `--from "the real deploy-control"`).
   No `--keep-text`: it is refused for a real source. It reads the
   source's token the way `bgr` does and never prints it. If the scrubber
   stops, it says where (the line and the keys) and which rule, never the
   value: decide whether it is a secret, and change the rules in
   `recording.rs` (with a unit test) rather than the file.
3. Read the file: the kept words, the numbers, and that nothing real is
   left. If the replay misses a value the client needs (a placeholder
   where a state was), add it to its entry's set in `KEEP`, with where the
   client matches on it, and record again. Set its header's `tried-against-real` to the
   date.
4. In `crates/source/tests/replay.rs`, remove the `#[ignore]` on
   `the_real_desks_recording_replays` (or `the_real_deploys_recording_replays`)
   and add what the recording must show, by its placeholders; run it three
   times. Update the table above and the "Tried against the real service"
   row in `docs/architecture/sources.md`.

## The flake checks

`flake.nix` has a `checks` output: each check is a Nix build of its own,
built with crane on top of a dependency build it shares with the others.
`just check` (`nix flake check -L`) builds this computer's checks;
[development.md](development.md#check) has the list and timings. The `test`
check runs the **unit tests only** (`--lib --bins` for every crate but the
app, less one test, two on Linux; `test-app` runs the app's on a Mac), with
the pinned herdr-core on `PATH` and `BG_REQUIRE_HC=1`. The herdr-core tests
stay in `cargo test` / `just test`.

Why: **the herdr-core tests cannot run in a Nix build, sandboxed or not.**
Found out on 2026-12-31 (item 2.4):

- **macOS, proven here.** The sandbox is off on the owner's Mac
  (`nix config show sandbox` prints `false`), so a build there runs
  unsandboxed, as the `_nixbld` user, with none of the caller's environment
  (no `HC_*`, `BG_*` or `XDG_*` variables; `HOME=/homeless-shelter`; the
  owner's herdr-core state directory is not even readable). Built that way,
  the whole suite stopped at the first test that ran `/bin/ps`: the build user
  may not run it (`Operation not permitted`). The helpers in
  `crates/cli/tests/cli.rs`, `crates/state/tests/common/mod.rs` and
  `crates/hcclient/tests/client.rs` run it, and so does one unit test in
  `crates/transport/src/process.rs`
  (`a_failed_exec_is_an_error_and_retires_the_watchdog`, which now finds `ps`
  on `PATH` instead of by absolute path), which the `test` check skips for
  that reason. A sandbox only takes more away, so the darwin
  sandbox cannot run them either; it was not tried.
- **Linux, reasoned, not tried.** By default the Linux sandbox has `/bin/sh`
  and nothing else in `/bin` or `/usr/bin`, and the tests run `/bin/cat` (23
  times), `/bin/ps`, `/usr/bin/script`, `/bin/zsh` and `/usr/bin/perl` by
  absolute path. Temp directories are not the obstacle: the Linux sandbox has
  a writable `/tmp` of its own, and `/private/tmp` is open to a build on the
  Mac.
- **Linux unit tests, built by Nixbot.** Its first build of
  `checks.x86_64-linux.test` (build 7) failed one unit test,
  `battleground-source`'s `wire::tests::the_platform_verifier_builds`: "No CA
  certificates were loaded from the system". The sandbox has no
  `/etc/ssl/certs`; a Linux machine has them, and on the Mac the test passes
  (the macOS verifier asks the keychain). So `test` skips it on Linux only.
  Cargo stopped at that crate, so the `battleground-state` and
  `battleground-transport` unit tests had not run on Linux before this skip.
- **`/tmp`.** Before the test kit the helpers made their directories under a
  hardcoded `/tmp`. `testkit::Root` now uses `$TMPDIR` when it is short
  (a Nix build's is), else `/tmp`, and a core whose socket path is too long
  fails with that said. `/tmp` was never the obstacle.

**After the test kit (plan item 5.1), tried 2027-01-01 on the Mac.** The tests
now find `ps`, `cat`, `script`, `zsh`, `perl`, `sleep`, `true`, `bash` and
`kill` by name on `PATH` (`testkit::TOOLS`), and put their temp dirs under
the build's `$TMPDIR` when it is short (else `/tmp`). The `test` check was
run with all of `cargo test --workspace --exclude battleground`, the tools
added to `nativeCheckInputs` (`coreutils`, `perl`, `zsh`, `bashInteractive`;
`darwin.adv_cmds` for `ps` and `darwin.shell_cmds` for `script`, `sleep`,
`true`, `kill`; on Linux `procps` and `util-linux`), the pinned herdr-core
and `BG_REQUIRE_HC=1`. On aarch64-darwin (unsandboxed, as the build user) the
herdr-core tests **start and mostly pass**: 30 of the 32 in `cli/tests/cli.rs`
passed, so `ps` now works for the build user. Two failed, and cargo stopped
there, so the other crates' integration tests were not seen in a Nix build (the next try should run with `cargo test --no-fail-fast`, so that one failure does not hide the rest):

- `a_hook_in_a_nested_terminal_keeps_the_resume_as_a_label`: the hook said
  "resume through OSC 7577 isn't possible here (process N has no terminal)". A
  build has no controlling terminal; the test runs a python pty wrapper under
  a core and expects the frame to reach it.
- `a_machine_too_slow_to_be_listed_is_said_so`: a `--host b` spawn of the
  `cat` found on `PATH` (a `/nix/store/…-coreutils/bin/cat`) failed with
  "cannot start … No such file or directory", so a path in the store is not
  visible to the second core (or its line) as it is to the first; not
  understood.

Also known, not tried on Linux (no builder here): the two tests that make a
stand-in `claude` a link to `sleep` or `cat` cannot work with Nix coreutils,
which is one multi-call binary that does not run under another name
(`testkit::system_tool` uses `/bin/sleep` where there is one); the transport
unit test in `src/process.rs` that runs `ps` (from `PATH`) is outside the kit; and
the `the_platform_verifier_builds` skip stays. So the `test` check is left as
it was (`--lib --bins`); what stops it is this list. Each of these is a test
or two to make independent of the build (a terminal, a shared store path,
a non-multi-call stand-in), after which the check can run everything.

## How a herdr-core test is wired

```mermaid
flowchart LR
  t["#[test] fn"] -- "Command + isolated env" --> bgr["target/debug/bgr (CARGO_BIN_EXE_bgr)"]
  bgr -- "hc connect" --> hc["herdr-core, started on first use"]
  subgraph D["/tmp/bgcli-TAG-XXXXXX (removed on drop)"]
    cfg["config.kdl: agent = a stand-in script"]
    sock["hc.sock"]
    st["state/"]
  end
  hc --- sock
  hc --> pty["terminals: /bin/cat, sh scripts, a stand-in 'claude'"]
  t -- "second core + via script" --> hcb["isolated core 'b'"]
  t -. "SIGSTOP / SIGKILL the via script" .-> hcb
```

- `Core::new` (cli's, on the kit's `Core`) makes a `Root` (`mkdtemp` under a short
  directory: see the rules) and writes a config whose default agent is a
  stand-in script, with links to the test tools in its `bin`.
- `testkit::isolate` (cli's own `Core::isolate`, on top of it, adds `PATH` and `SHELL`)
  sets `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `HC_SESSION` and `HC_SOCKET`, and
  removes `XDG_RUNTIME_DIR`, `HC_TERMINAL_SOCKET`, `HC_TERMINAL_ID`,
  `HC_SCOPE`, `OSC7577_TOKEN` and the `BG_HOST`, `BG_HOSTS`, `BG_CONFIG`,
  `BG_AGENT_PROGRAM` and `BG_CLAUDE_FLAGS` variables.
- A "remote machine" is a second core on the same computer, joined with
  `hc machine add --via SCRIPT`. The script records its pid, so a test can
  freeze the line (`SIGSTOP`) or cut it (`SIGKILL`). A slow machine is the
  same script behind a Python relay that delays every chunk.
- `Drop` thaws the line, stops the core and its systemd units, and removes
  the directory (see "Teardown" below).

The recipe lives once, in `crates/testkit` (`Root`, `Core`, `Pair`, `via`,
`slow_via`, `isolate`, `within`, `until`, `output` and `wait_output` with a
deadline, `tool`). Each test file adds only what needs the crate it tests: the
typed clients (an extension trait on the kit's `Core`), `expect`, and the
helpers that know `bgr`'s output. `testkit` is a dev-dependency only; it
knows no other crate of ours.

Every child a test starts and waits for runs under a deadline
(`testkit::DEADLINE`, 120 s): a hang fails the test with what the child had
printed, instead of hanging the suite. A child started by `testkit::output`
leads a process group of its own, and the deadline kills the whole group.
(Until 5.10, `sh -c` and `kill` in `harness/tests/osc7577_hc.rs` and `hc
server stop` in `transport/tests/connect.rs:238` waited with no deadline.)

A test's temp dir is under `BG_TEST_TMP`, else `$TMPDIR` when that is
short (a Nix build's), else `/tmp`; a core whose `hc.sock` path is too long for
a unix socket fails at once with that said.

The tests run `ps`, `cat`, `script`, `zsh`, `perl` and the like by name, found
on `PATH` (`testkit::tool`, `testkit::TOOLS`), not at `/bin/…`. Absolute paths that remain: `/bin/sh`
(every system has it, a Nix sandbox too); `/bin` and `/usr/bin` at the end of
cli's test `PATH`, in the no-`hc` tests and in the `PATH` the nudge test
gives its shells (`cli/tests/cli.rs:773`); the search list in
`transport/tests/connect.rs`; and `testkit::system_tool`, which prefers
`/bin/sleep` and `/bin/cat` (see above).

### Teardown

On Linux with a systemd user manager, herdr-core runs each core as user
units made with `systemd-run`: `hc-serve-…` (the server), `hc-hold-…` (the
holder of its terminals, which starts the server again while it has
terminals to hold) and `hc-shutdown-<16 hex>`, an empty oneshot that orders
the other two at logout and that herdr-core itself never stops (its name is
the 64-bit FNV-1a hash of the core's session directory,
`$XDG_STATE_HOME/herdr-core/$HC_SESSION`). `hc server stop` stops the first
two when all goes well; nothing stops the third.

So `testkit::Core`'s drop, after `hc server stop`, and `testkit::Root`'s
drop, before it removes the directory, call `testkit::stop_units`: it stops
every serve and hold unit whose process has an `HC_SOCKET` inside that
directory (looking again, up to three times, for a server a holder started
again), and the `hc-shutdown-…` unit of each core session directory in it.
`Root` catches what a `Core` could not: a server that a still-open client
started again after the core's drop (`drop(p.cores.a)` in the hcclient
tests), and a core started without a `Core` (`transport/tests/connect.rs`).
It never touches a unit it cannot tie to the test's own directory, so the
user's own core and other runs' cores are safe. Like every step of a drop,
it runs under `step` and `finish`: the steps after a failed one still run,
and the failure then fails the test (a hung or unspawnable `hc server stop`
must not pass unseen), except while the test is already panicking, when it
is only printed: a second panic would abort the test binary and leave every
core in it running. A test binary killed from outside (Ctrl-C,
a signal) still leaves its cores behind.

## Writing a harness test

The headless harness (`src/canvas/harness.rs`, plan item 5.6) opens the
real `CanvasView` in gpui's test platform: no core, no network, no window
server, no fonts (gpui's `NoopTextSystem`). A test describes a canvas, sends
keys and clicks as the platform would, and asserts on what the view holds.
The tests live in `src/canvas/tests/`, one file per feature, each listed in
`src/canvas/tests.rs`; they run in `cargo test -p battleground` and in the
flake's `test-app` check.

```rust
use gpui::TestAppContext;

use crate::canvas::harness::{Harness, Scene, term};

#[gpui::test]
fn alt_l_moves_the_focus_to_the_right(cx: &mut TestAppContext) {
    let scene = Scene::new().terminal(term("a").at(0., 0.)).terminal(term("b").at(900., 0.));
    let mut h = Harness::new(cx, scene);
    h.fit_all();
    h.click("a");
    h.keys("alt-l");
    assert_eq!(h.focused().as_deref(), Some("b"));
    assert_eq!(h.sent("a"), b"", "navigation types nothing");
}
```

**The canvas.** `Scene` builds the documents and the terminal records:
`.project(name)`, `.workspace(name, (x, y, w, h), project)`,
`.terminal(term(name)…)` with `.at(x, y)`, `.grid(cols, rows)`,
`.inside(region)`, `.role(r)`, `.child_of(name)`, `.minimized()`, `.at_prompt()` (its foreground is its
shell, so closing it asks nothing), `.running("less")` (a program in the
foreground, so closing it asks), `.cwd(dir)` (the folder it is in), and what
its program said, as labels that name its pid: `.hook(state, kind, msg, ms)`
(its hooks' report, `bg.hook`), `.needs_user(why, ms)` (`bgr need-user`,
`bg.decl`) and `.resume_offered(argv)` (`bg.restore`: with `.at_prompt()`, a
resume is offered); `.card(card(text).at(x, y))` (also
`todo(text)` and `blocked(text).pinned_to(terminal, dx, dy)`), a card in the
scene's `bg-cards` document;
`.source(Arc<StaticSource>)` (keep your own `Arc` to push updates with
`StaticSource::apply`); `.entry(entry(source, path).on(project).at(x, y))`
(also `.size(w, h)`, `.filter(f)`), a source's entry in the documents (a
widget, or an agent, a decision or a deploy target placed on its own);
`.show(project)` to open on that canvas;
`.view(json)` to start with `bg-view` fields set, as a restart reads them
(`h.written_view()` is what a run wrote: the way to test "the next start"). Terminals
are found by name (`bg.name`) in every helper.

**Input.** `h.keys("cmd-k down enter")` (gpui's keystroke names,
space-separated), `h.type_text("ls")` (key, then text input, as the
platform sends it), `h.click(name)`, `h.click_header(name, modifiers)`,
`h.click_world(x, y, modifiers)`, and `h.drag_world(&[(x, y), …],
modifiers)`, a left-button drag through world points (from the empty
canvas the wand, with `Modifiers::alt()` a lasso; from a header a move); `h.press_world` and `h.release_world` are its two halves, for a step done with the button still held. `h.hover_world(x, y, modifiers)` moves the pointer with no button (⌘ over a link). A
click or drag must land on the canvas part of the window: call
`h.fit_all()` first when it may not. An open palette's rows and ask line:
`titles()` and `ask_line()` on `v.palette`. `h.update(|v, cx| …)`
calls the view directly, for a step no input reaches; prefer real input, it
tests the routing too. `h.documents(|canvas| …)` changes the documents as
another computer's write would, and the view reads them again.

**Reading.** `h.focused()`, `h.canvas_name()`, `h.shown()`,
`h.selected()`, `h.maximized()`, `h.rect(name)`, `h.status()`,
`h.source_nodes()`, `h.has_focus()`; `h.sent(name)` is what a terminal
would have sent its program since the last call (keys, pastes, query
replies); `h.feed(name, bytes)` is output from its program;
`h.unsaved(name)` is what `save_layout` would write for it (`pos`, `min`,
`min-workers`, `lock-workers`, `font`, `grid`; a card's `size`, `pin`),
asked of the same `layout_write` the real write uses, and
`h.move_target(name)` the workspace a move would go into (or `home`);
`h.new_workspaces()` is the workspaces the view would have made, each with
the terminals it would be made around; `h.unsent()` and `h.take_unsent()`
are the other writes (below), `h.written_view()` the `bg-view` fields. The
core's answer to a write is a change to the documents: `h.add_project`,
`h.add_workspace`, `h.rename_region`, `h.remove_region`, `h.move_terminal`
(or `h.documents`). Window points, not world ones: `h.click_window(x, y)`,
`h.drag_window(from, to)` (the sidebar's rows, the divider). **Attention**
("needs you", ⌘J's queue, the chips) is what the state computes from the
records: `h.attend(now)` runs the same pure `attention::attention` over each
record's `Facts` (and `resume::offered`) and hands the results to the view's
own `on_changes`, as the state's events; set the facts, never the
attention (`Term::hook`, `h.set_label`, `h.need_user`), and call it again
after a change. `h.changes(batch)` is any other event the state sends (mail
arrived, a resume done). **A terminal the view starts** (`create_session`)
is an `Unsent::Create`; `h.answer_create(name, dir)` is herdr-core's reply
(handed to the view's own `created`), then the two events that race in the
app: `h.listed(name)` (the state lists it, no entry yet) and
`h.answer_place(name)` (the place the view wrote lands). `h.put_entry(e)` is
the documents after a source's entry is written (a widget moved, sized,
filtered or added, an agent placed). Cards are found by the start of their text wherever a name is taken (`h.rect`, `h.unsaved`, `h.click_header`). `h.confirm_cards()` applies the card changes among the unsent writes to the cards document with the core's own `card_set` and has the view read it again, returning what it applied; call it after each user step whose write the next step would differ from (a save writes what differs from the documents). `h.made_card(card)` is a card the core made for a `NewCard` write. Anything else: `h.read(|v| …)`. The tests are inside the `canvas` module, so the view's
private fields can be read.

**What stands in for the core, and what that leaves out.**

- The documents are a fixed `Canvas` (`fixed_canvas`, read by
  `sync_from_state` in place of a `State`'s), so the canvas is built by the
  same `sync_canvas` a real read goes through. There is no `State`: **a
  write the user makes is not sent** (the status says the canvas is still
  being read). Assert on `h.unsaved`, `h.move_target`, `h.new_workspaces`
  or the view instead. Other writes are recorded where they find no
  `State` (`unsent`, a list only the tests keep, `writes::Unsent`): a
  workspace, a project made, renamed or deleted, a node moved to a project
  or a workspace, a workspace to a project, a workspace's rect (`Region`: moved, or grown around its members), cards, a terminal renamed,
  closed or started, a resume, a `done` seen, a source's entry placed or
  taken back, a widget's frame and filter, a widget added, and the
  `bg-view` fields (the sidebar's folds and order, the project on screen
  and the cameras, the split, the panels, the color scheme, the sources turned off, the HUD,
  new terminals' machine, the settings changed here). A test that needs
  another adds its kind there. What
  the view does to itself *after* the write starts (it leaves a deleted
  project, drops a moved node) is behind the `State` and not run: that is
  what the three cut-down sidebar scenes are still for.
- Terminals are `TerminalSession::offline`, attached by `attach_offline`
  through the real attach's `show_session`. They are not in `links` (no
  herdr-core terminal behind them); the view keeps them in `offline`
  (tests only), and `is_attached` counts them, so a new terminal taking
  the focus (`try_focus_new`) works. What reads `links` itself (offered
  files, `bgr`-side typing holds) does not see them.
- Keys that need herdr-core (⌘T, ⌘J, ⌘B, ⌘W on a terminal) do nothing: ⌘W
  on a terminal is reached as `close_key` from `h.update` (an open menu takes
  ⌘W as a key), ⌘B as the palette's "Create blocked card", ⌘J as its "Go
  to next node that needs you", and ⌘T as the `create_session` it runs,
  from `h.update`. A machine's menu offers nothing to start (it is "not
  connected yet").
- Camera flights and glides (an arrangement, a fit) are timed by the wall
  clock: `h.land()` ends a flight at once (`fit_all` does), `h.settle()`
  ends both, each gliding node left to save where it landed. gpui's
  timers run on the test executor's clock, which only moves when a test
  moves it (`h.cx.executor().advance_clock(d)`).
- Settings are the defaults in every app test, never the user's
  `config.kdl`: under `cfg(test)` `src/settings.rs` neither reads it at
  start nor sees it change (`file_stamp`, `read_file`). Each test thread
  has its own settings (tests run side by side in one process), so a test
  may change them (`set_setting`) or give its own file
  (`crate::settings::write_file_for_test(text)`; the watch, or
  `reload_config`, reads it again). A reload refreshes the colour scheme:
  call `theme::pin_default_for_test()` first, and the process-wide scheme
  is left alone.

**Porting a screenshot scene** (plan item 5.7): follow
`src/canvas/tests/layout.rs` (seven scenes ported), `tests/sidebar.rs`
(writes kept in `unsent`, answered by changes to the documents, and a
restart from `written_view`) or `tests/nav.rs` (one, the first). What the scene made through the core becomes the `Scene`; each
step's action becomes input (`keys`, `click`, `drag_world`) where one
reaches it; each `eprintln!` report becomes an assertion; the waits go.
The scene's arms are deleted in the same pull request, and its row below
says so. A new test file runs three times in a row before it is merged,
to show it is not flaky.

## The scenes

The screenshot scenes (`just shot <scene>`) are in `src/canvas/scenes/`,
one file per family. Plan item 5.7 turns them into harness tests, family
by family; a few stay, for the pictures the docs show or because they
check the real thing end to end. This is every scene and its fate.

| Scene | Family (file) | Fate |
|---|---|---|
| `sizes`, `arrange`, `windows`, `tools`, `wand`, `keys`, `agents` | layout | Ported in the first 5.7 PR: `tests/layout.rs`, one test each, arms deleted (the whole family). `wand`'s ⌘T in the focused terminal's folder is ported in PR #98 (https://github.com/nickdichev/battleground/pull/98), `the_wand_scene_new_terminal_in_the_focused_folder` in `tests/focus.rs` (the terminal asked for, with its folder; the shell itself needs a core). `tools`' last step (a card minimized) is ported in PR #93 (https://github.com/nickdichev/battleground/pull/93), `the_tools_card_step` in `tests/nodes.rs` |
| `nav` | focus | Ported in 5.6 (`tests/nav.rs`); its arms deleted in the first 5.7 PR |
| `sidemenu`, `sidefold`, `sidefold2`, `sideorder`, `sideorder2`, `projects`, `projects2`, `rings`, `machine` | sidebar | Ported in PR #91 (https://github.com/nickdichev/battleground/pull/91) (`tests/sidebar.rs`, one test per scene, the `…2` scenes folded into their first: a `Scene` started from the `bg-view` fields the first wrote). `sideorder`, `sideorder2`, `rings`, `sidefold2` and `projects2` are gone. **Three scenes stay, cut down to what the tests can't reach**, because what the view does right after a write is sent sits behind the `State`: `sidemenu` (deleting the project on screen: the view goes to the Inbox and the row goes), `sidefold` (a terminal and a workspace dropped on other projects: focus, selection and maximize go off the canvas), `projects` (the Inbox's shell moved to the project: it leaves the canvas at once). `machine` keeps its sampling steps (0–4); its board opening, closing and the unreachable machine's reason are tested (`unsampled_reason_when`). `rings`' alignment was a picture: the test asserts the data behind it (which machines have rings) |
| `splits`, `splits2` | panes | Ported in PR #91 (`tests/panes.rs`, one test for both). `splits` keeps only its ⌘T race (it needs a spawn: until phase 6), now three steps of its own; `splits2` is gone |
| `cards`, `cards2`, `cardtext`, `cardtext2`, `flat`, `nodemenu` | nodes | Ported in PR #93 (https://github.com/nickdichev/battleground/pull/93) (PR 3): `tests/nodes.rs`, `the_cards_scene`, `the_cards2_scene`, `the_cardtext_scene` (which also holds `cardtext2`: the documents read again), `the_flat_scene`, `the_nodemenu_scene`, and `the_tools_card_step`; the scenes file is deleted. `flat`'s "needs you" step is ported in PR #98 (https://github.com/nickdichev/battleground/pull/98), `the_flat_scene_needs_you_step` in `tests/focus.rs`. Not ported: `nodemenu`'s Inbox document read back from the core (the move is asserted as the write it makes). Also dropped: the `create_session` spawns (`flat` 0, `nodemenu` 1, `cards2` 0, `cardtext` 0: a spawn needs a core, so they are `Scene` fixtures until phase 6), and where a new card lands (a free card mid-view, a pin fanned above the terminal's corner: `add_card_then`'s `State` branch, unreachable here; the test hardcodes the pin) |
| `newfocus`, `attention`, `attn`, `mail` | focus | Ported in PR #98 (https://github.com/nickdichev/battleground/pull/98) (PR 4): `tests/focus.rs`, `the_newfocus_scene` (with `a_new_terminal_listed_before_its_place_lands_takes_the_focus_on_the_inbox`, the other order of the race, and the same on a project, `#[ignore]`d: scan bug 27), `the_attention_scene`, `the_attn_scene`, `the_mail_scene`; `scenes/focus.rs` is deleted. Dropped: `newfocus`' project made first (the sidebar's test; it starts on the project), `attn`'s "Resuming in …" status (set once the write is sent), `mail`'s `send_mail` (only the scene called it: deleted; the test hands the view the state's `Mail` and `Mailbox` events) and its envelope's flight (a wall-clock picture: the envelopes are asserted as data) |
| `ask`, `desk` | sources | Ported in PR #97 (https://github.com/nickdichev/battleground/pull/97) (`tests/sources.rs`, `the_ask_scene`, `the_desk_scene`), arms and the scenes' fakes in `fleet.rs` deleted. `ask`: the list, the ask line, the request the source gets and the run that opens for its job id (and the camera flight to it), with the answer's rows; what it does not reach is the fake's own playing of the run (the source is a `StaticSource` with a recording action). `desk`: the cards, the flight from the sidebar's row, ⌘J's order (urgent first, then the oldest), the hold (5 s on the test executor's clock), Undo, a number key, own words. ⌘J is called as `jump_to_next_attention` (the key needs a core) |
| `fleet`, `fleetviz`, `fleetlive`, `deploys` | sources | Stay PNG generators for the docs (`docs/fleet/`, `docs/fleet/viz/`, `docs/fleet/live/`, `docs/deploys/`) |
| `fleetvizlive` | sources | Stays a scene: it shows a real console, which a test cannot have |
| `widgets`, `widgets2`, `prefs` | dashboard | Ported in PR #98 (https://github.com/nickdichev/battleground/pull/98) (PR 6): `tests/dashboard.rs`, `the_widgets_scene` (which holds `widgets2`: a `Scene` of the entries and `bg-view` fields it wrote) and `the_prefs_scene` (the file given to `settings.rs`, read by the watch on the test's clock). **`widgets` stays, cut down to its last step**: a machine's menu (New terminal here, Start agent here…) offers them only when connected to herdr-core. Dropped: the project made first (the sidebar's test) and the zoomed picture of the agent placed. The frame-as-node steps PR #76 (https://github.com/nickdichev/battleground/pull/76) added to the scene (16, 23 to 27) are `tests/widgets.rs`: the selection kept after a corner resize, arranged widgets not overlapping by their frames, a workspace holding a dropped widget's whole frame |
| `themes`, `textsize` | looks | Ported in PR #97 (https://github.com/nickdichev/battleground/pull/97) (`tests/looks.rs`). `themes`: each scheme shown as the cursor moves over it (the terminal's frame takes its background), Esc puts the first back, Enter writes `theme` to `bg-view`; it is not ported: the scene's content (a workspace, the 16 colors printed, a `need-user` declared through the core, cards) and Settings. `textsize`: ⌘= four times (grid refits, box kept, font and grid to be saved), the menu's text size rows, maximized and smaller, restored, ⌘0; not ported: the saved entry read back from the core (`unsaved` says what would be written). The scheme is the process's: the test puts the default back when it ends |
| `glyphs` | looks | Stays a scene: it is a look at real fonts (Nerd Font, emoji, CJK widths), which the no-op text system doesn't have; cell widths are the frame goldens' (5.4) |
| `links` | io | Ported in PR #97 (https://github.com/nickdichev/battleground/pull/97) (`tests/io.rs`, `the_links_scene`): the scene set the hover by hand; the test moves the pointer with ⌘ over a link fed to an offline terminal (`hover_world`), and clicks it (the opened URL is the test platform's) |
| `clipboard`, `offer` | io | Stay scenes: end-to-end checks of this Mac's clipboard and of `bgr offer` and its fetch through herdr-core (they print PASS or what failed) |
| `browser` | io | Stays a scene: it needs `terminal-browser` running in a terminal |
| `failed` | lifecycle | Ported in PR #97 (https://github.com/nickdichev/battleground/pull/97) (`tests/lifecycle.rs`): `Change::Failed` handed to `on_changes`: the status, the canvas drawn again from the last read with every region dimmed (the harness's fixed canvas becomes `last_canvas` on a failure, `cfg(test)`). Not reached: the state and `hc` going (there are none), a reconnect (its 3 s retry would start a real `connect`, so no test moves the clock) |
| `state`, `restored`, `ops`, `quitmove`, `quitcheck`, `dockquit`, `dockcheck`, `pickgone`, `nudge`, `fixcheck`, `quitslow`, `placeb`, `restart`, `watch`, `link` | lifecycle | Wait for phase 6 (5.10's fault tests now cover the write engine's error paths below the app, not these scenes' app side): they check the write engine, quitting with writes in flight, slow and lost machines and a restart, against a real core, several driven by a script from outside (`BG_SCENE_GO`, `hc machine rm`). The harness has no core by design |

**The follow-up pull requests**, one family each: one scenes file, one test
file and a line in `tests.rs`. They were planned to merge cleanly in parallel;
they did not, because they also share `scenes.rs` (the dispatch lines),
`harness.rs`, `writes.rs` (`Unsent`), this file and `docs/plan.md`: two in
flight at once meant a rebase for the second:

| PR | Scenes file | Test file | Scenes to port |
|---|---|---|---|
| 1 | `scenes/sidebar.rs` | `tests/sidebar.rs` | 9 (done, with 3 cut down, see above) |
| 2 | `scenes/panes.rs` | `tests/panes.rs` | 2 (done) |
| 3 | `scenes/nodes.rs` | `tests/nodes.rs` | 6 (and `tools`' card step) (done) |
| 4 | `scenes/focus.rs` | `tests/focus.rs` | 4 (and `wand`'s ⌘T step, `flat`'s "needs you"; done) |
| 5 | `scenes/sources.rs` | `tests/sources.rs` | 2 (4 stay for the docs, 1 stays): done in PR #97 (https://github.com/nickdichev/battleground/pull/97) |
| 6 | `scenes/dashboard.rs` | `tests/dashboard.rs` | 3 (done, `widgets` cut down) |
| 7 | `scenes/looks.rs` | `tests/looks.rs` | 2 (1 stays): done in PR #97 (https://github.com/nickdichev/battleground/pull/97) |
| 8 | `scenes/io.rs` | `tests/io.rs` | 1 (3 stay): done in PR #97 (https://github.com/nickdichev/battleground/pull/97) |
| 9 | `scenes/lifecycle.rs` | `tests/lifecycle.rs` | 1 (15 wait for phase 6): done in PR #97 (https://github.com/nickdichev/battleground/pull/97) |

**What the harness lacks, and what each gap holds up:**

- **No `State`** (projects, cards, mail, prefs, quit, restart): a write is
  not sent. `save_layout`'s writes are read through `layout_write`
  (`h.unsaved`, `h.move_target`); a new workspace is kept in `unsent`
  (`h.new_workspaces`). PR 1 added projects (made, renamed, deleted), moves
  to a project or workspace and the `bg-view` fields; PR 3 added cards
  (`Cards`, `NewCard`, from `change_cards`, `add_card_then` and the card
  part of `save_layout`) and a terminal renamed (`RenameTerminal`) and
  closed; PR 4 a terminal started (`Create`), a resume and a `done` seen;
  PR 6 a source's entry placed or taken back, a widget's layout, a widget
  added and four `bg-view` keys. What the
  view does to itself at once after a write it sends can't run without a
  `State`: the part of a scene that checks it stays a scene (PR 1's three).
  Quitting and restarting are timing against a real core: phase 6.
- **Offline terminals are not in `links`** (no herdr-core terminal behind
  them): `is_attached` counts them (PR 4), so a new terminal takes the
  focus; offered files and the `nudge` scene's typing holds read `links`
  itself and stay scenes or wait.
- **Attention** comes from the state: PR 4 feeds the view what the pure
  `attention` function says about the records (`h.attend`), not a stand-in.
- **The wall clock**: flights and glides end with `h.land()` and
  `h.settle()`. gpui's timers (the desk's 5 s hold, `later`) run on the test
  executor's clock: `h.cx.executor().advance_clock(d)` moves them, and `desk`
  does. `Instant::now()` (a node's `hold_until`, the desk's `due`) is the real
  one. The fleet's start time and time zone (`init_fleet`, which the harness
  doesn't run) start at zero. **Never move the clock past a timer that
  reconnects** (`Change::Failed`'s 3 s `connect`): it would start a real
  connection.
- **No `init_hosts`** (no machines, no sampling): `rings` fakes its rows
  and samples as the scene does; `machine`'s unreachable step needs only a
  configured row. Reconnecting (`restart`, `watch`, `link`) waits for
  phase 6.
- **The no-op text system** (no fonts): sizes are in the fixed cell it
  gives, so a test asserts relations (smaller, the same, fits), not pixel
  counts; glyph widths stay `glyphs`' picture and 5.4's goldens.

**What phase 6 needs for the rest** (the 15 `lifecycle` scenes, `splits`'
⌘T race, `wand`'s ⌘T in a folder, `nudge`, the attention scenes that declare
through the core, and the parts of `sidemenu`, `sidefold` and `projects` that
run after a write is sent):

- **An injectable write engine, or a `State` stand-in.** What the view does
  after it sends a write (leave a deleted project, drop a moved node, hold a
  node while its write is in flight, quit when the writes are done) is behind
  `State` and `run_write`. A stand-in that takes the write, applies it to the
  fixed canvas and answers would replace both the `unsent` list and the
  tests' own `add_project` / `move_terminal` answers, and let `quitmove`,
  `quitcheck`, `dockquit`, `pickgone` and `fixcheck` be tests.
- **A movable clock.** gpui's timers already follow the test executor, but
  the code also reads `Instant::now()` (`hold_until`, the desk's `due`,
  `project_set_at`, glides and flights) and `now_secs()`. A clock the view is
  given would make `quitslow`, `restart`, `watch`, `link` and the flights
  testable without `land()` and `settle()`, and would let a test run the
  reconnect timer safely.
- **Real spawns.** `create_session` and ⌘T need a core (or a fake that makes
  a record and a session): `newfocus`'s race, `wand`'s ⌘T, the `create_session`
  steps the node scenes dropped, `try_focus_new`, offered files and the typing
  holds (`nudge`). Offline terminals would have to be in `links` for this.
- **Fault injection in a core** (`hc machine rm`, a frozen line) for `quitslow`,
  `placeb` and the machine scenes: plan item 5.10.

## Rules for tests

- **Never the real core.** Every core a test uses is one it started in its
  own temp directory.
- **Never the real Claude Code, never an installed `bgr`.** Terminals get the
  user's login `PATH`, so tests run stand-ins by absolute path. A program
  counts as Claude when its file name is `claude`; tests make a script with
  that name.
- **Never the owner's shell configuration.** herdr-core gives each terminal
  a fresh login environment: neither the core's environment nor the `hc`
  or `bgr` that spawned it reaches the terminal (measured 2027-01-01: a
  variable exported by the test was missing, and `ZDOTDIR` was the owner's).
  Only a per-spawn `env` does (`Spec::env`, found in the 5.5 review; `hc
  run` has no option for it). So a
  test terminal that runs `zsh` without `-f` reads the owner's config; use
  `/bin/sh` or `zsh -f`. Known exception: a `--keep` terminal lost without a
  resume command comes back as `/bin/zsh -l` with the owner's config
  (`osc7577_hc.rs`, `a_record_owned_by_the_hooks_shell_is_gone_after_the_grace_period`).
- **Keep socket paths short.** A unix socket path is limited to about 103
  bytes on macOS. `testkit::Root` makes temp directories for you (under `/tmp`
  unless `$TMPDIR` is short) and `Core` fails clearly when a path is too long.
- **Put a deadline on every child.** `testkit::output` and
  `testkit::wait_output`, not `Command::output()` or `wait_with_output()`.
- **Run tools by name.** `testkit::tool("cat")`, not `"/bin/cat"`.
- **Time and memory budgets go through `testkit::budget` and
  `testkit::budget_kib`**, so `BG_TEST_BUDGET` can loosen them for a slow
  run: every "must be fast" assertion, and every deadline a file keeps
  itself (the kit's `within`, `until` and child deadlines already do). Not a
  wait that proves something did *not* happen, nor a lower bound.
- **A test over 25 s goes in the slow set**: `#[ignore = "slow: <why>"]`, in
  a module named `slow` ([The slow set](#the-slow-set)); or split it.
- **Poll with a deadline; do not sleep to wait for something to happen**
  (`wait_for`, `until`, `within`, `expect`). A fixed sleep is right only to
  prove that something did *not* happen.
- **Test names are sentences**: `a_hook_does_not_start_a_stopped_core`.
- **Unit tests go beside the code.** A test that needs a core goes in
  `crates/X/tests/`.
- **Do not change or assert the process-wide color scheme in an app test**
  unless it is the one test that already does; results would depend on test
  order.
  A test that needs fixed colors calls `theme::pin_default_for_test()`: its
  own thread then sees the built-in default scheme (the frame goldens do).
  The scrollback limit a terminal reads from the owner's config
  (`terminal scrollback=`, 10,000 lines by default) does not affect the
  frame goldens while it is at least seven lines: `recording_shell` keeps
  seven lines in scrollback (`scrollback` keeps five), and no golden keeps
  more.
- **Never update a golden to get past a failure.** A changed `.snap` is
  accepted only when the change is meant; say in the pull request why it
  changed.
- **A skipped test is not a passed test.** `need_hc!()` prints `skipped:` and
  returns, and Rust (and nextest) hide the output of passing tests. With `BG_REQUIRE_HC`
  on (non-empty and not `0`; the dev shell sets `1`) a missing `hc`, `python3` or `script` fails the
  test instead; without it, say in your report that the test skipped.

Two "tests" are helpers that re-run the test binary as a child
(`helper_client` in `connect.rs`, `helper` in `osc7577_hc.rs`); they return
at once on their own.

hcclient's failure points (`Client::arm` and `Client::hold_next_install`, the non-default `failpoints`
feature) make a call meet a fault; see [Faults](#faults-faultsrs).

`BGR_TEST_HOLD=FILE` makes a debug-build `bgr` pause before a write, or
after a read of `bgr wait` that didn't end the wait, until the file is
removed; it writes `FILE.at` when it gets there. It exists for the tests and
is compiled out of release builds.

## What is deliberately not tested

Real ssh, a real remote machine, the real Claude Code, and the
real fleet, desk and deploy services ([Source recordings](#source-recordings)
replay what a service sent; recordings of the real desk and deploys are
plan 5.8 part 2). "Remote" always means two cores on one computer.

## What is missing

| Gap | Detail |
|---|---|
| Skips pass | About 66 herdr-core tests, the ones that matter most, report "ok" without `hc` unless `BG_REQUIRE_HC` is on (`1` in the dev shell; not in a stale cached one) |
| No automation for the herdr-core tests | No CI, and the flake checks cannot run them (below); they run only in `cargo test` by hand |
| Scenes are not compiled by any routine check | They sit behind a feature |
| Two copies of the isolation recipe | The test kit has the one for tests (plan item 5.1, done); `just shot` has its own |
| The app | Key routing, focus, navigation, layout (sizes, arrangements, the lasso and the wand), the sidebar (projects, folds, order, machine rings), splits, cards and the node menu, a new terminal's focus, attention and ⌘J, the resume button, mail's envelopes, widgets and Settings' rows have harness tests (5.6, 5.7). Drop onto the minimap, quit-after-writes, reconnect, what the view does right after a write it sends (it has no `State`), and most other features: not yet (5.7 ports the scenes: [The scenes](#the-scenes)) |
| Rendering | The frame goldens (item 5.4) cover what `build_frame` hands the painter: attributes (bold, italic, faint, each underline style, strikethrough, inverse, invisible), colors, wide characters, wrap and resize, the alternate screen, scrollback, selection, the cursor, Kitty images. Nothing checks `paint_frame` itself (no pixel goldens, decided); unit tests check the pure steps from a run's attributes to the text run and the lines it paints (`run_style`, `drawn_lines`, `run_lines`), including that every line stays inside its row and run over a range of cell sizes and screen scales |
| Wire formats | Properties and fuzz targets now feed the frame readers, labels, documents and OSC 7577 random input ([Property tests and fuzzing](#property-tests-and-fuzzing)); the source frame decoder has a fuzz target, but the code that reads lines off a source's stdout (`wire.rs`) and `config::parse` have properties only, no fuzz target yet |
| `bgr`'s output | Goldens (item 5.2) hold every command's output whole; what they cannot reach is listed under "Goldens for `bgr`" below |
| Config | `parse` is tested on strings; `path()` and `load()` are not tested |
| Timing limits | The "must finish under 1 s" assertions and every deadline read `BG_TEST_BUDGET` (5.9), but it is off by default: a loaded machine without it can still fail one ([The multiplier](#the-multiplier)). One timed wait is left where hc gives no event (the dialog test's 2 s before the dialog opens) |
| The hc version | Tests depend on 0.1.23's timings. `hc_facts.rs` (item 5.5) prints the version and asserts each row of the Facts table in `docs/design/state.md`; its failure says which fact and which version, and `the_hc_version_is_the_one_the_table_names` fails when the version is not the one the table names. They run only in a local `just test`, not in Nixbot |

## The plan

Ranked by value for the cost. Three references were studied for it.

**Ghostty** ([ghostty-org/ghostty](https://github.com/ghostty-org/ghostty)),
whose VT core this app embeds:

- Tests sit at the bottom of the file they test; thousands in
  `src/terminal/`.
- Terminal tests feed bytes and compare a plain-text dump of the screen.
- AFL++ fuzz targets for the parsers, with a committed corpus and a
  crash-replay script; CI builds the fuzzers but does not fuzz.
- Whole-screenshot comparison tests were removed in 2026; pixel goldens
  remain only for sprite glyphs.
- Committed goldens for the C API, with the rule "never update the goldens
  to get past a failure".
- One required CI job that depends on all the others; a path filter that
  skips CI for non-code changes.
- An `AGENTS.md` that gives the test command and says to prefer a filter
  because the full suite is slow; more `AGENTS.md` files in subdirectories.

**Rex** is Superlogical's terminal multiplexer built on libghostty. Its code
is closed and there is no written account of how it is tested. What exists is
what Mitchell Hashimoto has said and written, mainly in
[The Peterman Pod, episode 79](https://www.developing.dev/p/e079-mitchell-hashimoto)
(2026-12-14) and on [his blog](https://mitchellh.com/writing). The points
below are paraphrased from those through a summarizing tool; check them
against the source before quoting.

About Rex:

- **Differential testing against reference terminals.** Rex's agent-written
  bindings to libghostty are checked by running the same input through
  Ghostty itself and about a dozen other terminals and comparing. Bugs found
  this way were mostly in the references, and were fixed upstream.
- **Review depth follows verifiability.** The core is read in full by a
  person; code whose output a suite can check is left to agents.
- **Small tasks, and a second, adversarial review** by another agent after
  the first is accepted.
- **Bug reports are reproduced from first principles**, not trusted as
  written.
- **Benchmarks run on an idle machine.**
- **Scale runs**: thousands of live terminals against one server, with
  memory and responsiveness budgets.

About Ghostty and in general:

- **Fault injection for error paths**
  ([tripwire](https://mitchellh.com/writing/tripwire)): named failure points
  force cleanup code to run under a leak-detecting allocator.
- **Leak checking on every commit**, and a regression test with every fix.
- **A committed baseline for the public interface**, enforced in CI.
- **Harness engineering**
  ([post](https://mitchellh.com/writing/my-ai-adoption-journey)): give the
  agent fast, reliable tools that tell it when it is wrong, such as filtered
  test runs and a screenshot script; add a line to `AGENTS.md` each time an
  agent makes a mistake worth preventing.

The open project
[shuv1337/rex-rune](https://github.com/shuv1337/rex-rune), an unofficial Rust
client for Rex with a stack close to this one, was also read:

- Headless UI tests build the workspace, inject a model as JSON and assert
  on the commands the UI sends out.
- An in-process mock server on `127.0.0.1:0`; probes against a real server
  are opt-in.
- Written rules for determinism (bundled fonts, timers moved by hand, no
  sleeps and no retries) and for fixtures (a test owns the files it writes; a
  budget for socket path length).
- Rendered captures fail on a blank frame and measure ink bounds instead of
  diffing whole images.

What transfers here beyond the numbered plan below: a regression test with
every bug fix; a scale test (N live terminals against one isolated core, with
budgets); fault injection on the write engine's error paths, asserting no
leaked processes or sockets (both done, item 5.10: [Scale and fault
tests](#scale-and-fault-tests)); and differential tests of this app's frame
building against Ghostty's own text dump for the same bytes.

The claims about all three were gathered by research agents and have not
been re-checked line by line.

### 1. Make the suite run, and make skips fail (half a day)

- `need_hc!` panics when `BG_REQUIRE_HC=1`. Put herdr-core in `devenv.nix`. (Done, item 2.3.)
- A `just test` recipe. (Done, item 2.4: it sets `BG_REQUIRE_HC=1`; the tests isolate themselves.)
- CI, wherever it runs: clippy with `-D warnings` on all targets and
  features; `cargo check -p battleground --features screenshot`; the tests
  with `BG_REQUIRE_HC=1`.
- A Linux job: `nix build .#bgr` and the tests of the crates that do not need
  gpui. (Partly done, item 2.4: `checks.x86_64-linux` builds `bgr` and runs
  those crates' unit tests, and Nixbot builds it; the herdr-core
  tests need the test kit first.)

### 2. One shared test kit (half a day) — done, plan item 5.1

A `crates/testkit` crate (`publish = false`, a dev-dependency only) holding
`Root`, `Core`, `Pair`, `via`, `slow_via`, `within` and `until`, with one
`isolate()` that removes every `HC_*`, `BG_*` and `OSC7577_TOKEN` variable
and checks the socket path is under 100 bytes. This is the code that keeps
tests away from the real core; it should exist once.

### 3. Golden tests for `bgr`'s output

**Done (item 5.2).** The text below is the proposal; what was built is this section.

`crates/cli/tests/golden.rs` runs the real `bgr` against an isolated
herdr-core (through the test kit) or the fake source, records each call as
`$ bgr ARGS`, `exit: N`, `stdout:`, `stderr:`, and snapshots a scenario's
calls together with `insta` in `crates/cli/tests/snapshots/golden__NAME.snap`:

- `help`, `help__COMMAND`: the `--help` of `bgr` and of every command,
  found by walking clap's own `Commands:` list. One test fails when a
  command has no committed `--help` golden (or one is left of a command that
  is gone), so a command cannot be added without one.
- `guide`, `usage_errors` (exit 2), `no_hc`, `config`, `hook`.
- `terminals`, `mail`, `regions_and_cards`: every command with a core, as
  text and `--json`, and each error line with its exit code. `regions_and_cards`
  has a project (a region of kind project, a region made into it, a terminal
  in it and `whoami`).
- `host_b` (two cores, joined as machine `b`): exit 75 (a kill goes out, the
  line is lost once `b` has done it), and the `--host b` lines "b is not
  answering" (a frozen line) and "b is unreachable ... hc machine update b".
- `nudge_in_a_shell`: a `claude` stand-in in a shell gets the fixed nudge only
  while herdr-core says it is an idle `claude-code`.
- `source_portal`, `source_portal_with_a_core` (with `step_in --open`, which
  starts a stand-in launcher), `source_ask`, `source_desk` (with a `wait`
  that ends when the item is decided), `source_deploy`: the source verbs on
  the fake source (`wait` on a run the source removes is exit 3).
- `source_75`: an action whose line goes before the reply, and one that gets
  none (the `command=` source is the fake behind a `perl` filter that stops
  at the first action; the second takes `bgr`'s 10 s).
- `source_down`: a source nobody listens on and one that refuses a wrong
  token, in `source list` and in `read`, `wait` and `action`.

What the normalizer changes (`Env::clean` and `canonical_json`, in one place),
and nothing else:

- the temp directory (`<DIR>`), this build's `bgr` path (`<BGR>`), and the
  number of the version in `bgr --version` (`bgr <version>`: the version is
  not recorded);
- the number after `"since_ms": `, `"sent_ms": `, `"created_ms": ` and
  `"placed": ` (`<ms>`; a zero stays), an age before ` ago` (`<age>`), an
  action's attempt id (`bgr-` and 16 hex digits) and the id made from it, and
  the ids a test names with `Env::redact` (region and job ids, the core ids,
  the fake's URL and a closed port);
- **key order and JSON layout**: the keys of a JSON stdout are sorted and the
  JSON is written again, one line or with a two-space indent as `bgr` laid it
  out, so **the whitespace inside it is not recorded**. Where `bgr` sorts its
  own keys (no `preserve_order`: `cargo test -p battleground-cli`) the test
  asserts the rewrite equals `bgr`'s text; in the workspace build (gpui turns
  `preserve_order` on, bug 25) a change of indent width or spacing is not
  seen. Arrays keep their order.

Terminal ids are not redacted: a fresh core hands out `t1`, `t2`, ....
The fake's demo fleet and queue are built from the clock, so the test moves
their times to a fixed moment first.

Not reached, and why:

- A successful `browse`, and its `"browser": null` after the 45 s wait for the
  browser's key. A stand-in `terminal-browser` on `PATH` is not what the
  terminal runs: a terminal's `PATH` starts with the user's login `PATH`, so
  a real `terminal-browser` there is probably found first (tried once in an
  isolated core: the terminal's screen stayed empty and `browse` printed
  `"browser": null` after 45 s; the cause was not looked into further).
  Running the real one in a test is not acceptable.
- `source_down`'s snapshot holds `Connection refused (os error 61)`: 61 is macOS's
  errno (Linux's is 111), so that golden does not pass on Linux (nor does the
  rest of the file run in Nixbot: the herdr-core tests cannot run in a Nix build).
- The goldens' `PATH` holds a test-owned `bin` (links to `hc`, `herdr-core`
  and the kit's tools) and the build's directory, nothing else. A terminal's
  own `PATH` starts with the login `PATH`, so a test starts nothing there by a
  bare name: the step-in stand-in is an absolute path that the fake source is
  told to send (`FakeState::set_step_in_program`), and its marker file is
  asserted; the nudge's `claude` is an absolute link; the `browse` calls are
  refused before anything is started.
- `slow::a_machine_too_slow_to_be_listed_is_said_so`'s lines ("... answered too
  slowly to be listed"): the delaying line needs `python3`, and the tests are
  slow (see `cli.rs`, which asserts them, mostly in its slow set).
- `bgr list --every-machine` and a source with `token-file=`: only their
  `--help` and the guide are snapshotted (`help__list`, `config`, `guide`);
  no scenario runs them. `--every-machine` needs a second machine
  (`host_b` has one, but does not list it), and a `token-file=` source is
  tested in `cli/tests/source.rs` (`a_desk_source_with_a_token_file`), not
  as a golden. Left for the next change to `golden.rs` (out of item 5.9's
  scope).
- `spawn` of the real Claude, and a real Claude's status (see "What is
  deliberately not tested").

`bgr` prints the bugs it showed as they are: see `docs/scan-2026-12-31.md`,
bugs 22 to 25. The key order depends on the build (`gpui` turns on
`serde_json/preserve_order`, so `cargo test --workspace` builds a `bgr` that
prints keys in code order; bug 25), and the goldens pass in both.

**The proposal, as written before it was built:**

A golden (snapshot) test keeps the expected output as a file in git; the
test fails on any difference and a reviewer approves changes. With the
`insta` crate in `crates/cli/tests/golden.rs`:

```rust
#[test]
fn list_json_shape() {
    let c = Core::new("gold", need_hc!());
    c.spawn(&["--name", "w1", "--role", "worker", "--", "/bin/cat"]);
    insta::assert_json_snapshot!(c.json(&["list"]), {
        "[].id" => "[id]", "[].pwd" => "[pwd]", "[].attention.since_ms" => "[ms]",
    });
}
```

One snapshot each for `list`, `list -H`, `whoami`, `region list`,
`card list`, `mail read --json`, `mail send`, `wait`, `source list`, every
error line with its exit code, and `bgr guide` and `--help`. This output is
the contract agents parse. Rule to adopt with it: never update a golden to
get past a failure; say in the pull request why it changed.

### 4. A headless harness for the app (three to five days; the largest gap)

(Done, item 5.6: `CanvasView::for_test` builds the view with no core from a
`Scene`, with offline terminals and `StaticSource`s; twenty tests in
`src/canvas/tests/`; `tests/nav.rs` is the `nav` scene ported. How to write
one: [Writing a harness test](#writing-a-harness-test). The scenes: item 5.7,
[The scenes](#the-scenes).)

gpui 0.3.0 ships what is needed behind the `test-support` feature the
screenshot build already turns on: `TestAppContext`, `VisualTestContext`,
`simulate_keystrokes`, `simulate_event`, `run_until_parked` and a clock the
test moves by hand.

1. Add gpui with `test-support` under `[dev-dependencies]`.
2. Give `CanvasView` a constructor that takes its backend instead of
   connecting: no core, a `StaticSource` for fleet data, a fake terminal fed
   with bytes.
3. Tests in `src/canvas/tests.rs`:

```rust
#[gpui::test]
fn alt_l_moves_the_keys_to_the_right_neighbour(cx: &mut gpui::TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| CanvasView::for_test(two_by_two(), cx));
    cx.simulate_keystrokes("alt-l");
    view.read_with(cx, |v, _| assert_eq!(v.focused_name().as_deref(), Some("top-right")));
}
```

Then port the scenes: a scene is already a script of steps, and each step
becomes a test that asserts on view state instead of saving a PNG. Start
with `nav`, `newfocus`, `splits`, `sideorder`, `sidefold`, `quitslow`. This
also moves 2,000 lines out of `src/canvas.rs`. A cheaper first step in the
same direction: more pure decision functions with table tests (the hold
decision in `sync_node`, `save_layout`'s diff, and a test that fails when
`PaneState` and `swap_pane` disagree).

### 5. Golden tests for terminal rendering (two days)

Do not re-test Ghostty's parser; test this app's layer, from
`TerminalSession::feed` to `frame()`, on `TerminalSession::offline` (a
terminal with no pty behind it). It needs a `dump(frame) -> String`
that prints the rows, then the style runs, cursor and selection:

```rust
#[test]
fn sgr_attributes() {
    let mut s = TerminalSession::offline(40, 5, 8., 17.).unwrap();
    s.feed(b"\x1b[1mbold\x1b[0m \x1b[4munder\x1b[0m \x1b[38;2;1;2;3mrgb\x1b[0m");
    insta::assert_snapshot!(dump(&s.frame()));
}
```

Cases: every SGR attribute, 256 and true color, wide and combining
characters, wrap then resize, the alternate screen, scrollback, selection
across a wrap, cursor shapes, a Kitty image at an offset. This would have
shown that only bold and inverse are drawn. Pixel goldens are a later,
optional step for three or four scenes; Ghostty removing its
whole-screenshot tests is a warning about their upkeep.

(Done, item 5.4, in `src/terminal/golden.rs`: `dump` prints the rows with
their segments, runs (text, color, attributes) and background spans, then the
cursor, the images and the header fields; colors print as the scheme token
they are, with the scheme pinned to the built-in default for the test's
thread. Eleven snapshots in `src/terminal/snapshots/`, two of them replaying
recorded byte streams (`src/terminal/recordings/`: a bash session, `less`).
The owner decided against pixel goldens. `sgr_attributes` recorded that only
bold and inverse reached the frame; item 3.4 changed it, and blink,
overline and underline color still print as plain.)

### 6. Property tests and fuzzing for parsers and wire formats (one to two days)

**Done (plan 5.3)**: see [Property tests and fuzzing](#property-tests-and-fuzzing) for what was built; the table below is the original sketch. Not built: a random *sequence* of different operations (the move protocol is modeled instead), and "a blocked terminal always holds typing" (that rule is in `State`, not in `attention.rs`).

A property test generates many random inputs and checks a rule that must
always hold. `proptest` is already in the dependency tree.

| Target | Rule |
|---|---|
| `hcclient/src/frame.rs` | Any bytes give a frame, "need more" or an error; never a panic. Encode then read is the identity. Splitting at any byte gives the same frames |
| `source/src/frame.rs` | `decode` never panics; round trip |
| `harness/src/osc7577.rs` | `decode` never panics; a wrong token, an old time or one flipped bit is refused |
| `state/src/labels.rs` | Parse of a written label gives it back; never panics, including on huge numbers |
| `Addr::parse`, `NodeRef::parse`, `source::addr::parse`, terminal ids | Round trip; never panics; ids with letters are ids |
| `state/src/doc.rs` | Any JSON parses without panic; unknown fields survive a write |
| `config::parse` | Any text gives a `Config` and a list of problems |
| `state::clean`, `out::clean_text` | Output holds no control or bidi character; cleaning twice equals cleaning once |
| `state/src/ops.rs` | Random sequences of operations keep every node in exactly one region; every operation applied twice equals once |
| `state/src/attention.rs` | Random trees of terminals: a blocked terminal always holds typing; no input panics |

Two of these would have caught bugs from the scan: the label overflow and
the letter ids. Fuzzing proper (`cargo fuzz` targets for the frame readers
and `config::parse`) can come later, built in CI and run by hand.

### 7. Fakes beside the real services (two days, optional)

- Keep the real-core tests: they found behavior a fake would have hidden.
- A contract test, `crates/hcclient/tests/hc_facts.rs` (**done**, 5.5), that
  asserts the facts table in `docs/design/state.md` and prints the hc
  version. When hc is upgraded it says what changed before sixty other
  tests fail in confusing ways. To add a fact: add a row to the table and a
  test that starts with `fact(&hc, "<the row's first cell>", |f| ...)`;
  `the_table_and_the_tests_agree` fails until both exist. These tests run only
  in `just test` on the Mac: Nixbot's `test` check runs `--lib --bins` and only
  compiles them, so a herdr-core bump needs a local `just test` (or
  `BG_REQUIRE_HC=1 cargo test -p battleground-hcclient --test hc_facts`).
- A scripted fake core for `hcclient` only, for error paths the real hc
  cannot produce on demand: a malformed reply, an unknown event, a late
  reply.
- For sources: a recorded session from each real service, replayed over the
  command transport as a test. The machinery, and recordings of the fake, are
  **done** (5.8 part 1, [Source recordings](#source-recordings)); the
  recordings of the real desk and deploys are part 2.

### 8. Speed (half a day)

**Done (item 5.9)**: see [Speed](#speed) for what was built. What differs
from this sketch: nextest at 16 tests at a time, not one binary per core
(the wall time is the total over the slots, about 60 s, not the slowest
test); the 93 s test became five, two of them fast; the slow set's
threshold is 25 s; the multiplier is `BG_TEST_BUDGET` (5.10's), in the kit.
The sketch, as written:

- `cargo nextest` runs test binaries in parallel, so wall time becomes about
  the slowest test (93 s) instead of the sum (228 s), and it kills hung
  tests.
- Split the 93 s test into three.
- Mark tests over 30 s as a slow set so the inner loop stays under 20 s.
- Give the "must be fast" limits a multiplier from an environment variable
  for CI. Do not shorten the waits that prove a negative.

### 9. Benchmarks (half a day)

**Done (item 5.9)**: `just bench`, numbers in [Benchmarks](#benchmarks).
The sketch: `bench_frame` and `BG_STRESS` exist. Add a `just bench` recipe and record
its numbers in the pull request when `src/terminal.rs` or the paint path
changes. No CI gate: shared runners are too noisy.

### What CI should run

| Job | Runner | Commands | Blocks merge |
|---|---|---|---|
| lint | macOS | `cargo clippy --workspace --all-targets --all-features -- -D warnings` and `cargo fmt --all --check` | yes |
| test | macOS | `BG_REQUIRE_HC=1 cargo nextest run --workspace`; `cargo test --doc --workspace` | yes |
| scenes compile | macOS | `cargo check -p battleground --features screenshot` | yes |
| linux | Linux | `nix build .#bgr`; tests for the non-gpui crates | yes |
| package | macOS | `nix build .#battleground` | on main only |
| slow | macOS, nightly | `just slow` (the slow set only: `--run-ignored all` would also run the tests ignored for a scan bug, which fail) | no |

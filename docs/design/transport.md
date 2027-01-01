# Transport

How Battleground gets a byte stream to herdr-core. Code: `crates/transport`.
Status: built; the app and `bgr` both use it (`Options::local`).

## Decision

**Battleground opens one connection, to this machine's core, by running
`hc connect` as a child process whose stdin and stdout are the stream.**
That core reaches every other machine (option B below). A `host` entry in
the config is an ssh host that the app adds as an hc machine of the same
name (`HostPlan` in `src/remote.rs`); Battleground never dials another
machine itself.

The command is `$BG_HC`, else `herdr-core` beside this executable or on
`PATH`, else `hc`, then `connect`. A `Target` can name another command line
in its place (split on whitespace, no shell) and a `--session`; the tests use
that to reach an isolated core. Variables that describe the terminal we were
started from (`HERDR_*`, `GHOSTTY_*`, `TMUX*`, …) are removed from the
child's environment, and inside an hc terminal `HC_TERMINAL_SOCKET` is passed
on as `HC_SOCKET`, so a program in that terminal talks to the core that owns
it. An `HC_SOCKET` set by hand wins and is left as it is.

**Removed (2026-12-31).** This crate used to have five transports: `local`,
`ssh`, `iroh` (the `battleground-link` tunnel), `command` (a `command=` host,
run as written) and external `battleground-net-NAME` programs that could
report `bg-net:` facts such as latency on stderr. The config had matching
host forms: `command=`, `daemon=` and `transport="iroh"` or any other name.
Once option B was chosen, herdr-core reached the other machines itself and
only `local` had a caller; the old daemon that `command=` and `daemon=`
entries reached is gone, and iroh is not wanted. So the rest went. The config
now reports those forms (`bgr config check`, and the app's status bar): a
`daemon=` host is kept as the ssh host it always was, and a `command=` host
or another transport is skipped.

## Who reaches the hosts: herdr-core (option B)

Option A was one connection per host from Battleground; option B, built, is
one connection to the local core, which reaches the hosts
(`hc machine add --via CMD`, terminals as `box/t7`, `on: "box"` for
documents, `terminal.run`, `file.*` and `machine.exec`). Tested 2026-12-23
with hc 0.1.23, two isolated cores joined with `--via`: attach, screen
restore, input, resize, labels, exit codes and documents (including the
other machine's document events) all work through the local core, and the
extra hop adds nothing at p50 and under 1 ms at p95. What B costs, and what
`crates/hcclient` handles:

- the local core must run (`hc connect` starts it);
- a dropped link shows as the text `[line to NAME lost; reconnecting...]`
  inside the terminal stream, and there is no machine-state event, so the
  client polls `machine.list`;
- keys typed during a drop are silently lost, and document changes made
  during a drop are not replayed (the subscription gets only `missed`);
- hc accepts a remote of any version, so the client checks
  `machine.list[].version`;
- hc owns the host list (`machines.json`) and the network policy (ssh, or a
  `--via` command). The app adds a configured host when it is missing and
  never removes one.

## The stream

`Transports::connect(&Target) -> Result<Connection, Error>`, where
`Connection { reader, writer, handle }`. It returns as soon as the command
runs; whether a core answers is for the protocol's `hello` to find out. The
halves are `futures-io` `AsyncRead`/`AsyncWrite` over the child's pipes in
`async-io`'s `Async`, so they work on gpui's executor and under `block_on`
in `bgr`, with no tokio. Closing the `Writer` half-closes the pipe. The
connection lives while the reader, the writer or any `Handle` is alive; a
task that only waits for the end holds `handle.watch()`, which doesn't keep
it alive.

## Errors and reconnecting

- `Error::Config` (an empty command line) and `Error::NotFound` (the
  program isn't installed) are permanent: retrying won't help. `Error::Spawn`
  is not. With each, nothing was sent to the core and nothing is left
  running: a command that did start is killed and reaped first.
- `Backoff` (250 ms doubling to 30 s, ±20 % jitter, reset after 20 s up)
  paces redialling, which `crates/hcclient` drives, because reconnecting
  means redoing hello, subscriptions and terminal sizes.
- When the stream ends, the reader hits EOF and the client calls
  `handle.close()`. `handle.closed()` then gives `Closed { code, signal,
  by_us, lasted, stderr }`, with the last 20 lines of stderr (64 KiB at
  most per line). stderr is also copied to ours. It displays as one line:
  `local lost after 12.3s: exit code 1: …`.
- `handle.info()` gives `Info { host, argv, pid, started, latency }`;
  latency is a moving average of the round trips the client reports with
  `note_round_trip`.

## Child cleanup

The command must not outlive us, even if we are SIGKILLed (findings §19: a
killed client once left its connection command running).

- The command runs in **its own session** (`setsid`): it leads its own
  process group, so its children go with it, and it has no controlling
  terminal, so nothing can stop it on a prompt.
- **A watchdog `sh`** in another process group ignores ^C and HUP, reads the
  group id, then blocks on a pipe only we can write to. When we die for any
  reason the pipe hits EOF, and it sends the group SIGTERM, then SIGKILL
  after the grace time (1 s). It is plain POSIX sh, tested under `/bin/sh`,
  dash and bash (busybox too when on `PATH`).
- **No unwatched moment.** The watchdog starts first; the child, between
  fork and exec, calls `setsid` and writes its own pid to the watchdog's
  pipe without allocating.
- **No signal to a reused group id.** We reap the command ourselves with
  `WNOWAIT` first, kill the rest of its group while the leader is a zombie,
  and signal nothing after the reap.
- **Closing normally** (`handle.close()`, or dropping the last half) does
  the same from a background thread, so the UI never blocks.
- **Tests** (`crates/transport/tests/connect.rs`): dropping the connection
  and SIGKILLing a client (the test binary run again as a helper) both kill
  a fake host that ignores EOF and SIGTERM, and its child; the command leads
  its own session and can't open `/dev/tty`, also when the client has a
  terminal (under `script`); `local` reaches an isolated core.
- **Limits:** a process that leaves the group on purpose (`setsid`) is not
  killed. After we die, the watchdog's SIGKILL could in principle reach a
  group that reused the id within the grace time. A fork on another thread
  can inherit the watchdog's pipe end on macOS, which makes cleanup late,
  not lost. `PR_SET_PDEATHSIG` is Linux-only and signals only the leader.

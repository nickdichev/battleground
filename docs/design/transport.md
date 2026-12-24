# Transport

How Battleground gets from a `host` entry in the config to a byte stream
connected to that host's herdr-core. Code: `crates/transport`. Status: T1 of
`plan-state-layer.md`; nothing uses it yet (T5 moves `bgr` and T6 moves the app).

## Decision

**A host is reached through a command whose stdin/stdout are the stream.**
Named transports are built in and each one only decides which command to run:

| `transport=` | runs | settings |
|---|---|---|
| `local` (this machine) | `hc connect` | `service`, `session` |
| `ssh` | `ssh -T -o BatchMode=yes -o ConnectTimeout=10 -o ServerAlive… [-p PORT] -- TARGET 'hc connect'` | `target` (default: the host name), `port`, `service`, `session` |
| `iroh` | `battleground-link proxy ID`, unchanged | `id` |
| *(none: `command=`)* | the command as written | none |
| any other name `foo` | `battleground-net-foo connect HOST SERVICE [KEY=VALUE]...` | anything; passed on. HOST, `foo` and each KEY are refused when they start with `-` |

For Battleground's own transports this answers "host as a command, or named
network plugins": **both, because a plugin is a command.** A network plugin
is a program called `battleground-net-NAME`, found next to the Battleground
binaries or on `PATH`. It does **not** settle the question before it:
herdr-core 0.1.23 reaches other machines itself, so Battleground may not need
per-host transports at all. See [Who reaches the hosts](#who-reaches-the-hosts-battleground-or-hc)
first; it is the main decision for the gate.

`service=` names what runs on the far side (default `hc connect`), and
`session=` adds `--session S`. How `service=` is read depends on the
transport:

- `local`: a command line on this machine, split on whitespace like
  `command=` (no shell);
- `ssh`: a shell line, run by the remote shell, so `~/bin/hc connect`
  works;
- external `foo`: one argument (`SERVICE`), meant as a shell line for the
  far side. The program decides how to run it there;
- `iroh`: refused (see below).

Programs (`hc`, `ssh`, `battleground-link`, `battleground-net-NAME`) are
looked up beside this executable first, then on `PATH`. That is a change
for `ssh`, which `command=` entries used to find on `PATH` alone.

This replaces the link's hard-wired
`battleground-daemon proxy` (findings §19) for every transport except iroh
(see [iroh today](#iroh-what-it-can-and-cant-reach-today)).

## Who reaches the hosts: Battleground or hc?

- **A (this branch):** Battleground opens one transport per host and
  speaks to each host's core.
- **B:** Battleground opens one connection, to the local core. The local
  core reaches the hosts: `hc machine add --via CMD --name box`, terminals
  as `box/t7`, and `on: "box"` for `doc.*`, `terminal.run`, `file.*` and
  `machine.exec`.

**Tested 2026-12-23 with hc 0.1.23** on this machine: two isolated cores
(own state, config, session and socket; never the default core), joined
with `hc machine add --via <script> --name b` on core A, where the script
runs the remote line against core B. A Python client spoke framed
JSON-RPC to core A only, and to B directly for comparison.

| Check, through core A | Result |
|---|---|
| Join | Works. hc runs `CMD 'sh -c "…exec herdr-core connect"'`: the remote line is the **last argument**. The list is kept in A's state (`machines.json`). |
| `terminal.run on=b`, list | `b/t1` in A's list, with B's labels and size |
| Attach + screen restore | Works. First paint has the screen; reattach in 2.7 ms, screen restored |
| Input | Works (echo) |
| Resize | A RESIZE frame on A's channel resizes the terminal on B |
| Labels | `terminal.label b/t2` sets them on B |
| Exit | The attached channel gets CLOSE; A's subscription gets `finished` with `exit_code: 7` |
| `doc.get`/`doc.set` with `on` | Works, including a stale version: `conflict`, the same error as direct |
| B's **document** events on A's `events.subscribe` | **Yes**, also on a docs-only subscription, both for writes made on B directly and through A. Tagged `"machine": "b"`, name and version only (then `doc.get on=b`). `docs: ["b/…"]` matches nothing: the filter is by name across all machines |
| B's terminal events | `created`, `foreground`, `size`, `finished` for `b/tN` |
| Link drops | The attached channel **stays open**, and hc writes `[line to b lost; reconnecting...]` into the terminal stream itself. The subscription gets nothing. Calls `on=b` fail at once with `unavailable` and a hint. `terminal.list` leaves B's terminals out and shows `b` as `unreachable` |
| Link returns | hc redials by itself (waits of 1, 1, 2, 4 s seen). The **same** attached channel repaints and takes input again, with no reattach. The subscription gets `missed` and a fresh snapshot |
| Keystroke echo, 400 keys (probe floor about 2.5 ms) | Local terminal p50 2.72 / p95 4.53 ms. Through A to B 2.73 / 5.19. B direct 2.56 / 4.35. **The extra hop adds nothing at p50 and under 1 ms at p95** on one machine; over a network the hop is local, so the network adds what ssh adds in A |
| Local core always running? | **Yes for B.** `hc connect` starts a stopped core (113 ms), and it redials `b` from `machines.json` within 0.4 s |

Not tested (needs a remote machine): hc's own ssh dialing and its login
flow (`hc machine login`), a real network, and iroh.

**Recommendation: B, with this crate kept for the one local hop.**

- Everything Battleground needs works through the local core. That
  includes the document events that the canvas layout (T2's backend
  documents) depends on, and reconnecting, which hc does better than T3
  would. The attached stream survives the drop, so T3 needs no per-host
  reconnect, resubscribe or reattach logic.
- One connection, one subscription and one address space (`box/t7`) for
  every host, instead of N of each merged in the app.
- What B costs, and what T3 must handle:
  - the local core must run (it starts itself on connect);
  - the link-lost banner arrives as text inside the terminal stream;
  - there is no machine-state event. `missed` comes only once the link is
    back, so during a drop the only signals are `machine.list` (poll it) and
    the banner;
  - **keys typed during a drop are silently lost**: the channel stays open
    and accepts them, but they never reach B. The app (T6) must notice the
    drop and stop sending input. Under A the write fails at once;
  - **document changes made during a drop are not replayed**: the
    subscription gets only `missed`. T4 must then re-read every document on
    every machine, and key its state by (machine, name);
  - **hc accepts a remote of any version** (fake 0.1.5 and 0.2.0 cores both
    joined), and Battleground never sees the remote's `hello`. T3 must check
    `machine.list[].version` against a minimum;
  - **a remote host sits in front of the local core's API**, not only
    Battleground's client. hc denies by default: a hostile fake core tried
    `machine.exec`, `terminal.run`, `terminal.send`, `doc.set` and
    `file.write` toward the local core, all were refused, and forged events
    for other machines were dropped;
  - hc owns the network policy: ssh, or any `--via` command.
- **iroh under B** needs `--via battleground-link …` to run the remote line
  that hc passes. hc's line is always the same (`… exec herdr-core connect`),
  so a wrapper could ignore it and have the remote link run a fixed
  `hc connect`. iroh stays a question either way (open question 3).
- **Where the host list lives:** in hc (`machines.json` of the local core),
  so `hc machine ls` and the canvas agree. Battleground's `host` entries
  could stay as a declaration that the app adds with `machine.add` when it
  is missing (`already_added` / `name_taken` make that idempotent), or go
  away. Open question 7.
- **What stays useful from this crate:** the process layer (SIGKILL-proof
  cleanup, its own session, the stderr tail, `Closed`), the futures-io
  stream for T3, `Backoff`, and `local`, which is B's only transport.
  `ssh`, `iroh` and external plugins become `--via` commands for hc, which
  is a reason to give plugins hc's calling convention now (open question
  6). Nothing is rebuilt on this branch.
- **Several local cores work** (two laptops on one host): each saw the
  other's document writes, and a write race gave one new version and one
  `conflict`.
- **Hooks on the remote** talk to the remote's own core, and a label they set
  shows up here as `b/t1`. `bgr` must be installed there; `hc machine
  update` installs only hc.
- **A mix stays possible:** a client can talk to a host's core directly and
  through the local core at the same time (the test did). So A remains the
  fallback for a host hc can't reach.

## Why (for Battleground's own transports)

- **It already works.** ssh through a command measured at network round trip
  plus nothing (findings §19: p50 6.8 ms against a 7 ms ping). herdr-core
  publishes its API on stdio for this purpose (`hc connect`). hc's own
  `hc machine add --via CMD` is also a command, with a different calling
  convention (see open question 6).
- **Auth and encryption stay in ssh or iroh.** Battleground never listens on
  a port.
- **Plugins need no ABI.** Write one in any language, or as a shell script; a
  crash takes down one connection, not the app; and it can be tested with a
  fake script (the tests do this).
- **Cost:** one process per connection plus a small `sh` watchdog, and a few
  ms to spawn them. A client should keep one connection per host (open
  question 4).

### Rejected

- **In-process plugins** (dylibs or linked crates for iroh, Tailscale and so
  on): an unstable Rust ABI, iroh+tokio linked into the app, and a plugin
  crash kills the app.
- **Connecting to the local core's unix socket directly:** this saves one
  process, but finding the socket (`HC_SOCKET`, `HC_SESSION`,
  `XDG_RUNTIME_DIR`, starting the server) is hc's job, and `hc connect`
  already does it. Adding it later means changing the crate: the
  `Transport` trait only returns a command (`Launch`), and
  `Transports::get` is a fixed list. The boxed `Reader`/`Writer` mean the
  callers would not change.
- **Recognising transports by parsing command strings**, as
  `HostSpec::link_id` and `ssh_target` do today. The transport name says
  which one it is.

## Config (KDL, `crates/config`)

```kdl
host "box"     transport="ssh" target="me@box.tail" port=2222
host "nixdev"  transport="ssh" service="~/.nix-profile/bin/hc connect" session="bg"
host "mini"    transport="iroh" id="9f3c…"            // see "iroh today"
host "lab"     transport="tailscale" machine="lab"     // runs battleground-net-tailscale
host "scratch" transport="local" session="scratch"     // a second core on this machine
host "box2"    command="docker exec -i dev hc connect"   // a container on this machine
```

- **`command=` is split on whitespace, and quotes are not honoured**, as
  before (existing configs keep their meaning). A command that needs a
  quoted argument, such as `fly ssh console -a dev -C 'hc connect'`, goes
  in a wrapper script: `command="/Users/me/bin/fly-dev"`, where the script
  runs `exec fly ssh console -a dev --pty=false -C 'hc connect'`.

- **Existing configs parse exactly as before.** `Host.name` and
  `Host.command` keep their values, and the old app and `bgr` keep using
  `command`. A new field, `Host.transport`, holds what the new stack reads:
  - `host "mini"` and `daemon=` set it to plain `ssh` (the daemon path
    means nothing to herdr-core);
  - `command=` leaves it unset, and the command is used as written;
  - a `transport=` entry has an empty `command`, so until T5/T6 the old app
    and `bgr` report "empty host command" for it.
- `bgr config check` reports unknown settings for the built-in transports,
  iroh without `id=` or with `service=`/`session=`, `transport=` together
  with `command=`, `transport="command"`, and a `transport=` that isn't
  text (that entry is dropped). Settings for external transports are not checked
  here; their program checks them, and exits 2 when one is wrong.

## The stream

`Transports::connect(&Target) -> Result<Connection, Error>`, where
`Connection { reader, writer, handle }`. It returns as soon as the command is
running. Whether the far side answers is for the protocol's `hello` to find
out (T3).

**The halves are `futures-io` `AsyncRead`/`AsyncWrite`: the child's pipes
in `async-io`'s `Async`.** I picked these with T3's async JSON-RPC
client in mind:

- The app runs on gpui's executor, not tokio, and the smol family is
  already in its dependency tree: gpui → `util` → `smol`, with
  `async-process` 2.5 and `async-io` 2.6 in `Cargo.lock`. The new crate adds
  no runtime and no new versions. (It spawns with `std::process` rather
  than `async-process`, so that it reaps the command itself; see [child
  cleanup](#child-cleanup).)
- `async-io` drives its own reactor, so the halves work on gpui's executor,
  and `bgr` (synchronous) uses them under `futures_lite::future::block_on`.
- tokio code can adapt the halves with `tokio-util::compat`. tokio streams
  would have forced a tokio runtime thread into the app.
- Plain blocking pipes would only have been wrapped again by T3.

Closing the `Writer` closes the pipe, so the far side sees EOF while reading
continues. The connection lives while the reader, the writer or any `Handle`
clone is alive, and dropping the last one stops it. A task that only waits
for the end should hold `handle.watch()`, which doesn't keep it alive; a
`Handle` waiting in `closed()` does.

## Connect errors and reconnect policy

- `Error::Config` (the entry is wrong) and `Error::NotFound` (a program is
  missing; for `foo`: "no transport "foo"; it would be the program
  battleground-net-foo") are **permanent**. The client doesn't retry until
  the config or the install changes, or the user asks.
- `Error::Spawn` and dropped connections are retried by **`Backoff`**: 250 ms,
  doubling to 30 s, ±20 % jitter (`fastrand`), and reset once a connection has stayed up
  for 20 s.
- The client that owns the protocol drives reconnecting (T3), because
  reconnecting means redoing hello, subscriptions and terminal sizes, which
  the byte stream knows nothing about. It does not reconnect after
  `Closed.by_us`, or after `Closed::is_permanent()` (an external transport
  exited 2).

## How a dropped connection is reported

1. The `Reader` hits EOF or an error. This is how the protocol layer
   notices, and **it then calls `handle.close()`**: a command can close
   its stdout and keep running, and then `closed()` never resolves on its
   own.
2. `handle.closed().await`, or `try_closed()`, returns `Closed { code,
   signal, by_us, lasted, stderr }`, where `stderr` is the last 20 lines of
   the command's stderr. stderr is also copied to ours, as `Stdio::inherit`
   did before. Only the first 64 KiB of a line are read; the rest of it is
   skipped, so a command that never writes a newline can't grow the buffer. It displays as one line for the status bar:
   `box (ssh) lost after 12.3s: exit code 255: ssh: connect to host box port 22: Connection refused`.
3. A dead network with no error:
   - while connecting, ssh's `ConnectTimeout=10` gives up on a host that
     doesn't answer, instead of TCP's connect timeout (about 75 s on macOS,
     2 min or more on Linux);
   - once connected, ssh's `ServerAliveInterval=15` and
     `ServerAliveCountMax=3` end it within about 45 s instead of TCP's
     hours;
   - for iroh it is QUIC's idle timeout inside the link (not tuned, not
     measured);
   - for `command=` and external transports the crate knows nothing, so
     **T3's `hello` needs its own timeout**, and its pings can be faster
     than all of these.

## Child cleanup

The command must not outlive us, even if we are SIGKILLed (findings §19: a
killed client left `battleground-link proxy` running).

- The command runs in **its own session** (`setsid`): it leads its own
  process group, so its children (ssh's ProxyCommand and so on) go with it,
  and it has **no controlling terminal**.
- **A watchdog `sh`** in another process group ignores ^C and HUP. It reads
  the group id, then blocks on a pipe that only we hold the write end of.
  When we die for any reason, the pipe hits EOF. The watchdog sends the
  group SIGTERM, then SIGKILL after the grace time (1 s, whole seconds).
  It is plain POSIX sh (`kill -s TERM -- -PG`) and is tested under
  `/bin/sh`, dash and bash (busybox too when it's on `PATH`); `/bin/sh` is
  dash on Debian and Ubuntu.
- **No unwatched moment at startup.** The watchdog starts first. The
  command, between fork and exec, calls `setsid` and writes its own pid to
  the watchdog's pipe, so if we die at any point after the fork, the
  watchdog already has the group, or the child still holds the pipe open
  until it has written it.
- **No signal to a reused group id from here.** We reap the command
  ourselves, and only after killing the rest of its group: we wait with
  `WNOWAIT`, so the leader is still a zombie and its id can't be reused,
  and nothing signals the group once it has been reaped.
- **Closing normally** (`handle.close()` or dropping the last half) does the
  same from inside the process, on a background thread so the UI never
  blocks. When the command exits on its own, anything left in its group is
  killed and the watchdog is retired.
- **Tests** (`crates/transport/tests/connect.rs`) use a fake host that
  ignores stdin EOF and SIGTERM and has a child:
  - dropping the connection kills both;
  - SIGKILLing a client process (the test binary run again as a helper)
    kills both within the grace time;
  - with the watchdog disabled, the SIGKILL test fails;
  - the command leads its own session and can't open `/dev/tty`, also when
    the client has a terminal (run under `script`).
- **Limits:**
  - A process that leaves the group on purpose (`setsid`, ssh's
    ControlPersist master) is not killed. That is intended.
  - The command has no terminal, so nothing it runs can prompt. A prompt
    fails at once (`/dev/tty: Device not configured`), and the message is
    in `Closed.stderr`, instead of the command stopping on SIGTTIN and the
    connection hanging. ssh runs with `BatchMode=yes` as well (open
    question 5).
  - **This is a change for `bgr`.** Today `bgr` runs a `command="ssh …"`
    host in its own foreground group, so ssh can ask for a password, a key
    passphrase or a new host key in the shell. Once `bgr` moves onto this
    crate (T5), those entries can no longer prompt. Use `transport="ssh"`
    with a key in the agent, or run `ssh HOST` once by hand for a new host
    key.
  - **After we die**, the leader is reaped by init. The watchdog's SIGKILL,
    a grace time after its SIGTERM, could then reach a new process group
    that reused the id. That needs the pid counter to wrap around within
    1 s, and a group leader to land on that exact id. Making the watchdog
    the command's parent would close it, but `sh` can't start a process in
    a new session portably, so it would need a helper program.
  - **Inherited pipe ends.** std makes pipes with `pipe()` and then sets
    close-on-exec in a second step on macOS. A fork on another thread in
    between can inherit the watchdog's write end, and the watchdog then
    sees EOF only when that process exits too. Cleanup is late, not lost.
  - **Why not `PR_SET_PDEATHSIG` on Linux:** it signals only the leader,
    not the group, and fires when the spawning *thread* exits, not the
    process. It is not on macOS either.

## What a transport reports about itself

`handle.info()` returns `Info { host, transport, argv, pid, started,
latency, facts }`. Latency comes from one of two places:

- an external transport prints `bg-net: latency-ms=7 path=relay` on stderr.
  These lines are parsed into `latency` and `facts` and are not copied to
  our stderr. Only an external transport's lines count: ssh forwards the
  remote's stderr, and the remote mustn't set our facts;
- the protocol layer calls `handle.note_round_trip(rtt)` for each request
  and reply. The result is a moving average.

The built-in transports report nothing themselves, so their latency is
whatever T3 measures.

## iroh: what it can and can't reach today

`battleground-link` is unchanged. `proxy <id>` opens a `daemon` stream, and
the remote link answers it by running `battleground-daemon proxy`, found
beside itself or on `PATH`.

- **What it can reach:**
  - whatever is called `battleground-daemon` on the remote. That is the
    real daemon, whose old protocol is useless to the new stack, or a
    wrapper with that name that runs `hc connect`, as in the §19 test;
  - `tcp HOST:PORT` streams, which `socks` uses for the browser. This is no
    way to reach herdr-core, which doesn't listen on TCP.
- **What it can't do:** choose the service. The iroh transport refuses
  `service=` and `session=` with a config error, instead of silently
  reaching the daemon. The 5 s stall (§19) is untouched.
- **What would fix it** (a change to `battleground-link`, not part of T1): a
  `run NAME` header, where NAME is looked up in a list on the remote
  (`link-services`, for example `hc = hc connect`) and is never a command
  line sent by the peer. The iroh transport would then pass `service`
  through.

## Open questions for Nick

0. **A or B** ([above](#who-reaches-the-hosts-battleground-or-hc))?
   *Recommendation:* B, with `local` from this crate as the only hop.
1. **Does `host "mini"` mean herdr-core after the cutover?** Today it means
   `ssh mini battleground-daemon proxy`. The new stack reads it as
   `transport="ssh"` running `hc connect`, and `daemon=` stops meaning
   anything. *Recommendation:* yes, and `bgr config check` warns that
   `daemon=` is ignored.
2. **What happens to old `command=` entries?** Entries such as
   `command="battleground-link proxy <id>"` or `… battleground-daemon proxy`
   reach the old daemon, so they will fail hc's `hello` once the stack
   switches. *Recommendation:* at T5/T6, `bgr config check` flags commands
   that end in `battleground-daemon proxy` and suggests the `transport=`
   form.
3. **When does iroh get a service header?** *Recommendation:* together with
   the stall investigation, since both need the remote machine.
4. **One connection per host?** T3 should run sessions, documents and
   events over a single connection per host, using hc's framed channels,
   instead of one process per use. This matters most for iroh, where each
   connection costs a 0.4–1 s handshake. *Recommendation:* yes; confirm.
5. **Can ssh go through Battleground without prompts?** With
   `BatchMode=yes` there are never password or host-key prompts, so the
   first contact with a new host is a plain `ssh box` once. The command
   has no terminal either way (its own session), so a prompt fails at
   once. Under B, hc asks for passwords and codes itself
   (`hc machine login`). *Recommendation:* keep it.
6. **Should `battleground-net-NAME` take hc's `--via` convention?** hc runs
   `VIA… 'REMOTE LINE'`, with the line as the last argument (like ssh).
   This crate runs `battleground-net-NAME connect HOST SERVICE KEY=VALUE…`.
   With hc's convention, `battleground-net-NAME [KEY=VALUE]… HOST LINE`,
   one plugin works both here and as
   `hc machine add --via 'battleground-net-tailscale lab' --name lab`.
   Nothing uses the contract yet, so changing it costs a few lines.
   *Recommendation:* match hc, whichever of A and B is chosen. Not done on
   this branch, so the gate can decide first.
7. **Under B, who owns the host list?** hc keeps it (`machines.json`).
   *Recommendation:* hc owns it. Battleground's `host` entries become
   optional declarations, added with `machine.add` when they are missing
   and never removed by the app.

# Architecture

How Battleground is put together today. These pages describe the code on
`main` as of 2026-12-31 (commit `1c8733f`); where a design note in
`docs/design/` disagrees with them, the code and these pages are right.

| Page | Covers |
|---|---|
| [app.md](app.md) | The macOS app in `src/`: canvas, terminals, rendering, input, splits, screenshots |
| [state-layer.md](state-layer.md) | `crates/transport`, `crates/hcclient`, `crates/state`: how everything is stored in herdr-core |
| [cli-and-harness.md](cli-and-harness.md) | `bgr`, the Claude hooks, mail, attention, OSC 7577, config |
| [sources.md](sources.md) | `crates/source`: fleet, desk and deploys feeds, the wire protocol, the fakes |
| [../development.md](../development.md) | Building, running, the isolation rule, the Nix build |
| [../testing.md](../testing.md) | The test suite today and the plan to strengthen it |
| [../rust-conventions.md](../rust-conventions.md) | The Rust rules this repo follows, with the reason for each |
| [../scan-2026-12-31.md](../scan-2026-12-31.md) | Bugs, risks and stale docs found by the first full scan, and the decisions made on them |
| [../plan.md](../plan.md) | The ordered work that follows from those decisions |

## The system in one page

Battleground is two programs and a set of libraries:

- **`battleground`**, the macOS app (root package, `src/`): one window with an
  infinite, zoomable canvas. On it sit terminals, cards and source widgets.
- **`bgr`**, the command line (`crates/cli`): what agents and the user run to
  spawn, read, wait on and message terminals, and to arrange the canvas.

Neither keeps state of its own. Terminals run in **herdr-core** (`hc`), a
separate long-lived server, one per machine. Everything Battleground adds
(regions, projects, layout, cards, mail, "does this need me?") is stored inside
herdr-core as **documents** (versioned JSON) and **labels** (strings on a
terminal). The app and `bgr` both go through the same state layer, so a change
made by `bgr` shows up in the app live, and the app can quit without any
terminal dying.

```mermaid
flowchart TB
  subgraph programs["What ships"]
    app["battleground (macOS app, src/)<br/>gpui + libghostty-vt"]
    bgr["bgr (crates/cli)<br/>one process per command"]
  end
  subgraph libs["Library crates"]
    state["state<br/>documents, labels, attention, mail"]
    hcclient["hcclient<br/>typed JSON-RPC client for hc"]
    transport["transport<br/>runs `hc connect`, owns the child"]
    harness["harness<br/>per-agent knowledge: Claude hooks, OSC 7577"]
    source["source<br/>fleet / desk / deploys feeds"]
    config["config<br/>config.kdl, color schemes"]
  end
  hc[("herdr-core on this machine")]
  remote[("herdr-core on other machines")]
  feeds[("sources: agent console, agent-desk, deploy-control")]

  app --> state & hcclient & source & harness & config
  bgr --> state & hcclient & source & harness & config
  state --> hcclient --> transport
  state --> harness
  transport -- "child process: hc connect (stdio)" --> hc
  hc -- "ssh, owned by hc" --> remote
  source -- "websocket or child stdio" --> feeds
```

## Crates

| Crate | Path | Ships | Job |
|---|---|---|---|
| `battleground` | `.` (`src/`) | the app | Canvas view, terminal emulation and painting, widgets |
| `battleground-cli` | `crates/cli` | `bgr` | The command line |
| `battleground-state` | `crates/state` | lib | Typed API over hc documents and labels |
| `battleground-hcclient` | `crates/hcclient` | lib | hc's framed JSON-RPC, attach, subscribe, machines |
| `battleground-transport` | `crates/transport` | lib | Starts `hc connect` and guarantees it is cleaned up |
| `battleground-harness` | `crates/harness` | lib | Launch, hooks, mail policy and resume per agent program |
| `battleground-source` | `crates/source` | lib + `bg-fake-fleet` | Source client, models, text views, fakes |
| `battleground-config` | `crates/config` | lib | `config.kdl` and color schemes |
| `battleground-proto`, `-daemon`, `-hc`, `-link` | `crates/{proto,daemon,hc,link}` | **nothing** | Legacy: the pre-herdr-core daemon, its protocol, a translator spike and an iroh tunnel. No live crate depends on them. See "Legacy" below |

`bgr` does not depend on gpui or libghostty, which is why it builds on Linux
while the app builds only on aarch64-darwin.

## Ideas that hold everywhere

These are worth knowing before reading any one page.

1. **herdr-core is the database.** The app and `bgr` connect only to this
   machine's core, by running `hc connect` as a child and speaking JSON-RPC
   over its stdio. That core forwards to other machines. Battleground never
   opens a core's socket itself (one exception: `bgr hook`'s liveness check).
2. **Documents are the truth; the canvas is a projection.** The app rebuilds
   its nodes from the documents after every change event. A local edit
   survives only while its write is in flight.
3. **No async runtime.** Library functions are `async fn`, but all I/O runs on
   named OS threads and callers only wait on channels. The same code runs on
   gpui's executor in the app and under `block_on` in `bgr`. There is no tokio
   in anything that ships.
4. **Errors say whether the thing happened.** "Nothing was sent" and "it may
   have happened" are different error variants all the way up; `bgr` turns the
   second into exit code 75.
5. **Nothing types because of something it read.** Text is typed into a
   terminal only by a sender's own `send_mail`, by `bgr type`, or on the
   user's click. Documents and labels can change layout, never drive input.
6. **Strings from documents, labels, sources and other machines are
   untrusted.** They are stripped of control characters before they are
   printed or drawn.
7. **Identity is the core id, not the machine name.** `t7` here is `box/t7`
   from the laptop. Stored references use the 32-hex core id; `Addr` and
   `Machine` are relative to the connection and are never stored.

## Words

| Word | Meaning |
|---|---|
| herdr-core, hc, core | The terminal server. One per (machine, session). `hc` is its CLI |
| terminal | A PTY and its program inside a core. Id `t7`, or `box/t7` on another machine |
| node | One thing on the canvas: a terminal, a card, a source widget, or a placeholder |
| region, workspace | A colored box on the canvas; one document `bg-r-<id>` |
| project | A region with `meta.kind = "project"`: its own canvas. Nodes in no project are in the Inbox |
| card | A sticky note, free or pinned to a terminal |
| document | A named JSON value in a core with a version, written compare-and-swap |
| label | A string key/value on a terminal (`bg.name`, `bg.hook`, …); last writer wins |
| attention | The computed answer to "what is this terminal doing, and does it need the user?" |
| harness | What Battleground knows about one agent program (today: `claude`, and `generic`) |
| source | An outside service that owns nodes: `portal:agent/x`, `desk:item/42` |
| fleet | The agent console's source (topic `fleet`). In the app's code, "fleet" also names the whole source-widget subsystem |
| machine | Another computer whose core this core has added (`hc machine add`) |

## Legacy

Four workspace members are left from the design before herdr-core:
`crates/daemon` (a PTY daemon with SQLite), `crates/proto` (its wire
protocol), `crates/hc` (a spike that translated the old protocol to hc; it is
**not** the hc client, that is `crates/hcclient`) and `crates/link` (an iroh
tunnel). Nothing that ships depends on them, but `--workspace` builds still
compile them, including all of tokio and iroh. `docs/plan-state-layer.md` said
to ask before deleting them; that question is still open (see the scan page).

Live code that still knows about the old world: `src/olddaemon.rs` and
`crates/state/src/import.rs` (a one-time import of the old `canvas.json` and
`daemon.db`), `bgr state import`, the `BG_NO_DAEMON` variable, and the
`command="ssh … battleground-daemon proxy"` host form in the config.

`docs/spike-findings.md` and `docs/plan-state-layer.md` are history. The
`docs/design/` notes were written as proposals; most of what they propose is
built, and the scan page lists where each one has drifted.

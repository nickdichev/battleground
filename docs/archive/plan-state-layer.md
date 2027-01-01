# Plan: state layer rebuild on herdr-core

> **Historical (archived 2026-12-31).** A finished plan: the state-layer rebuild on herdr-core, merged 2026-12-27. Its working rules (branch `state-layer`, no pull requests) no longer apply, and the paths it cites for the old daemon are gone or going. For how the code works now, read [docs/architecture/](../architecture/README.md); for what to do next, [docs/plan.md](../plan.md).

Input for `/herdr-orchestrator`. Written 2026-12-23.

## Goal

Battleground keeps its renderer and replaces its state layer. Sessions, regions, layout, cards and mail move onto herdr-core (`hc`), spoken to natively over JSON-RPC. The app and `bgr` stop depending on `battleground-daemon` and on the `battleground-hc` translator.

Done means: the app and `bgr` run against a herdr-core on this machine and on a remote host over ssh, with canvas layout stored in backend documents instead of `canvas.json`, and `cargo test --workspace` green.

## Background a worker needs

- Decisions and their reasons: `~/Documents/Notes/01 - Notes/Projects/Battleground/Roadmap - Orchestration Phase.md`, section "Decisions (2026-12-22)". Read-only for workers.
- What was built and measured: `docs/archive/spike-findings.md`. §18 covers herdr-core behind the daemon protocol, §19 the remote test, §17 the iroh link.
- The existing translator, `crates/hc/src/main.rs`, is the reference for how Battleground concepts map onto hc today: holders own PTYs, labels are `bg.*`, cards and mail live in documents `bg-cards` and `bg-mail`. Reuse its mapping; do not reuse its shape (it re-serves the old postcard protocol).
- Today's protocol surface is `crates/proto/src/lib.rs` (`ClientMsg`, `DaemonMsg`). The new client must cover what the app and `bgr` actually use from it.
- Today a host is a command whose stdio speaks the protocol: `src/remote.rs` (`HostSpec`, `Connection`) and `crates/cli/src/conn.rs` (`host_command`).
- State is split today: daemon SQLite (sessions, cards, mail), app `canvas.json` (workspaces), and a meta string `x,y,flags,w,h` per session.

## Rules for every worker

- Run everything through `devenv shell -- <command>`.
- **Never use the default herdr-core or the live `herdr server`.** Tests and manual runs use an isolated core: set `XDG_STATE_HOME`, `XDG_CONFIG_HOME`, `HC_SESSION` and `HC_SOCKET` to paths in a temp directory, and unset `XDG_RUNTIME_DIR`, `HC_TERMINAL_SOCKET` and `HC_TERMINAL_ID`. `crates/hc/tests/bridge.rs` shows the pattern. Stop the isolated core when done.
- Do not touch any remote machine. Remote checks are the orchestrator's to escalate.
- herdr-core is 0.1.23. Confirm method names against `hc --help` and its API description before coding; do not trust this plan for exact names.
- Do not change `src/terminal.rs`, `src/camera.rs`, `src/kitty.rs` or canvas interaction code except where they read or write state.
- Each task works in its own `git worktree` on branch `sl/<task-id>`, branched from `state-layer`. Commit there. **No push, no PRs, no merge to `main`.**
- Validation for every code task: `cargo build --workspace`, `cargo test --workspace`, `cargo clippy --workspace -- -D warnings`.

## Rules for the orchestrator

- Create branch `state-layer` from `main` first. Merge each task branch into `state-layer` locally after its review passes. Never push; never merge into `main`.
- There are no PRs in this repo, so the PR and Olive gates do not apply. The review gate is: one reviewer reads the task branch's diff against `state-layer` and re-runs the validation commands.
- At most 3 workers at once.
- T1 and T2 are design gates. After both are reviewed, stop and show Nick the two design documents before starting T3. Everything after is built on them.
- Escalate to Nick: anything that needs the remote machine, any hc limitation that forces state outside backend documents, and any deletion of `crates/daemon` or `crates/hc`.

## Tasks

### T1. Transport interface (design + trait) — first

Write `docs/design/transport.md` and the code it describes in a new crate `crates/transport`.

- A transport turns a host entry from config into a connected byte stream to that host's herdr-core.
- Default position to write down and justify, or argue against: the lowest layer stays "a command whose stdio is the stream". Named transports (`local`, `ssh`, `iroh`) are built in and resolve to such a command. An unknown name `foo` resolves to an external `battleground-net-foo` binary. This settles the open question "host as a command, or named network plugins".
- Cover: config syntax in KDL (`crates/config`), connect, reconnect policy, how a dropped connection is reported, child-process cleanup (§19 found a killed client leaves `battleground-link proxy` running; the design must prevent that), and what a transport reports about itself (name, latency if known).
- Code: the trait, the `local` and `ssh` implementations, the `iroh` one wrapping today's `battleground-link proxy` unchanged, and the external-binary fallback. Tests with a fake host command.
- Not in scope: fixing the iroh stall.

### T2. Harness interface (design + trait) — first, parallel with T1

Write `docs/design/harness.md` and a new crate `crates/harness`.

- A harness is one coding agent program (Claude Code first; Codex and Pi must fit later without core changes).
- Inventory first: find everything Claude-specific in `crates/daemon/src/session.rs`, `crates/daemon/src/attention.rs`, `crates/cli/src/hook.rs`, `crates/cli/src/main.rs` and `src/canvas/hosts.rs`, and list it in the document.
- The interface must cover: how to launch, how to resume (session id capture today; hc's OSC 7577 program resume where supported), how status is learned (OSC 7501 and hooks; screen-text rules are dropped), hook installation, and how mail is delivered and whether the harness trusts injected mail (§12).
- Code: the trait, a `claude` implementation holding the moved logic, and a `generic` one for a plain shell. Sketch in the document, without code, how Codex would implement it; note anything that would not fit.

**Gate: Nick reviews both design documents here.**

### T3. Native herdr-core client — after T1

New crate `crates/hcclient`: a typed async client for herdr-core's JSON-RPC, running over a `crates/transport` stream.

- Sessions: list, create, attach with screen restore, input, resize, kill, labels, exit events.
- Documents: read, write with version check, subscribe to changes (0.1.23 has document-filtered subscriptions).
- Reconnect that keeps the remote size and re-subscribes.
- Fix on the way: the host name reported must be the remote host's, not the local one (§19, `crates/hc/src/main.rs` `hostname()`).
- Tests against an isolated core, covering each group above and a reconnect.

### T4. State model as backend documents — after T3

New crate `crates/state`, on `crates/hcclient`.

- Write `docs/design/state.md` first, short: document names, schemas, versioning, and what happens when two writers race.
- One versioned document per region holding its nodes and layout (replaces `canvas.json` and the `x,y,flags,w,h` meta string). An index document listing regions. Cards and mail keep the `bg-cards` and `bg-mail` mapping unless the design finds a reason to split them.
- Typed API with change events: regions (create, list, rename, set metadata, move node in or out), layout, cards, mail (send, read, mark seen), session status.
- A one-shot importer from an existing `canvas.json`.
- Tests against an isolated core, including two clients seeing each other's changes and a version conflict.

### T5. `bgr` on the new stack — after T4

Move `crates/cli` from `conn.rs` + the daemon protocol onto `crates/state` and `crates/transport`.

- Every existing subcommand keeps its behaviour; `crates/cli/tests/cli.rs` is ported to an isolated core and passes.
- Add `bgr region`: `create`, `list`, `set`, `move`.
- Hooks (`crates/cli/src/hook.rs`) go through `crates/harness`.

### T6. App on the new stack — after T4, parallel with T5

Move the app's state access (`src/remote.rs`, `src/canvas/hosts.rs`, the workspace code in `src/canvas.rs`) onto `crates/state` and `crates/transport`.

- Regions, layout, cards, mail and attention come from backend documents and their change events. `canvas.json` is read once by the importer and never written again.
- Terminal nodes attach through `crates/hcclient`.
- Renderer code is untouched apart from call sites.
- Check by running the app against an isolated core: create terminals, move them, restart the app, layout and screens come back. The worker reports what it ran and saw.

### T7. Dependency moves — independent, any time before T6 merges

- `gpui` and `gpui_platform` to the crates.io 0.3.0 release.
- libghostty-vt to 1.1 (needs Zig 0.17 in `devenv.nix` for the vendored build, or link an installed library; pick the one that builds and say which).
- The 24-terminal stress from the spike still runs. Report frame behaviour before and after if it changed.

### T8. Rune spike — independent, time-boxed to one worker session

In `spikes/rune/`, outside the workspace's default members. Pin a git revision of https://github.com/anomalyco/rune `dev`.

- One terminal node drawn with Rune's `grid()` element fed by libghostty-vt, canvas pan, pinch zoom, one Kitty image, then 24 terminals.
- Deliverable is `spikes/rune/FINDINGS.md`: what worked, what did not, frame cost against the gpui app, and a recommendation. No changes outside `spikes/rune/`.

## Order

```
T1 ─┬─ (gate) ─ T3 ─ T4 ─┬─ T5
T2 ─┘                    └─ T6
T7, T8: independent, start alongside T1/T2
```

## Out of scope

- Deleting `crates/daemon` and `crates/hc`. They stay until Nick has used the new stack; ask first.
- Diagnosing the iroh stall (needs the remote machine).
- Units, watch rules, worktree provider, projects, dispatcher, playbooks, Loro, sync, phone.

# Harness interface

Status: proposal for the T2 gate. Code: `crates/harness`. Written 2026-12-23.

## Decision

A **harness** is a plain Rust trait, `battleground_harness::Harness`, with one
implementation per agent program, all inside `crates/harness`. Today there are
two: `claude` and `generic` (anything else, including a plain shell). Callers
pick one with `for_argv(argv)` (by program file name) or `by_name("claude")`
(config, `bgr hook claude`).

A harness is **pure policy**. It never talks to herdr-core and never keeps
state. It answers five questions, and the caller (`bgr`, the app) acts on the
answers through hc and `crates/state`:

| Question | Trait method | Claude | Generic |
|---|---|---|---|
| How to launch | `launch(LaunchRequest) -> Launch` | Adds `--settings <hooks>` and an optional trust line. Puts the prompt right after them, before the user's flags. Saves the flags in `BG_CLAUDE_FLAGS`. | Runs argv as given. The prompt is typed in. |
| How to resume | `on_hook(..).resume` gives `Resume::Set{argv,cwd}` or `Clear`; `osc7577::send` sends it | SessionStart gives `claude <flags> --settings … --resume <id>`. The hook sends it to hc as **OSC 7577**. | None. hc `keep` starts a shell in the last folder. |
| How status is learned | `Status::from_program(..)` reads hc's OSC 7501 record; `on_hook(..).status` reads hooks; `pick()` keeps the newer one | OSC 7501 plus hooks. | OSC 7501 only. A shell reports nothing, so it stays `unknown`. |
| Hook installation | `hook_settings`, `install_hooks(path)`, `uninstall_hooks(path)` | Per launch with `--settings` by default. A file install is optional, at a path the caller gives. | None. |
| Mail | `mail() -> MailPolicy`, `mail_in_hook`, `nudge_text`, `inject_text` | Typed delivery (inject or nudge), plus hook delivery with a trust line (§12). | Inbox only. Typed text would run as a shell command. |

**Screen-text rules are dropped**, as the plan asks. So are the title spinner,
bell, OSC 9/777/99 and output-idle heuristics. Status comes only from the
program (OSC 7501) and its hooks.

## Why

- **The core stays generic.** `crates/state`, `bgr` and the app only call the
  trait, so Codex and Pi are each a new file in this crate. Nothing else
  changes (see the sketch below).
- **A pure harness can be tested without a core or an agent.** Every Claude
  rule is a unit test on a JSON payload or an argv. Only OSC 7577 needs hc,
  and it has an integration test against an isolated core.
- **hc already does what the daemon did by hand.** It parses OSC 7501 and
  answers the probe, keeps a resume command per terminal (OSC 7577), and its
  `terminal.send` waits for quiet and for an unsent draft, and refuses a
  blocked program. The daemon's hand-rolled versions don't move over (see the
  inventory).
- **OSC 7577 replaces "type the restore command into the new shell".** The
  hc translator types it in (§18). That's racy, and it needs a client to be
  subscribed when hc restarts. With OSC 7577, hc runs the command itself
  during recovery, with or without a client.

## Rejected

- **External harness plugins** (a `battleground-harness-foo` binary, like
  transports): rejected for now. A harness is about 200 lines of mapping and
  has no process to run. Parsing hook payloads in-process keeps `bgr hook`
  fast and impossible to break. A plugin boundary can wrap the trait later if
  someone outside wants one.
- **Data-driven harnesses** (a KDL/TOML file of event names to states):
  rejected. Claude's rules aren't a table: subagent filtering, the nudge
  check, Stop blocking with mail, resume flag rewriting. A file format would
  grow a language.
- **Keeping the screen rules for older Claude and for other agents**:
  rejected, as the plan says. Claude 2.1.295+ has 7501 (the installed one is
  2.1.333), Codex 0.172 has 7501 too, and hc never guesses.
- **Writing hooks into `~/.claude/settings.json` by default**: rejected.
  `--settings` per launch touches nothing of the user's, and goes away with
  the session. `install_hooks` exists for Claude sessions started outside
  Battleground, but it only writes to the path it is given.
- **Waiting for Claude to send OSC 7577 itself**: rejected. 2.1.333 has no
  `7577` anywhere in its binary. Our SessionStart hook sends it instead, which
  works today (verified below). When Claude adds it, the hook's `Resume` can
  simply be skipped.

## What hc 0.1.23 and the agents actually do (checked, not assumed)

- **OSC 7501** (hc `--help`, `schema`, `--skill`):
  - hc parses it into `Terminal.status` (`state`, `kind`, `msg`, `title`,
    `app`, `progress`) and `status_ms`.
  - Records that carry an `id` (subagents) go to `Terminal.records`, so the
    root status is the session's own.
  - The words are `idle`, `working`, `done`, `blocked` and `error`, as the
    program sent them.
  - Status clears when the root shell gets the foreground back.
  - Claude Code 2.1.333 has the probe (`probe: OSC 7501 reply`). Codex 0.172
    emits `ESC]7501;state=…:app=codex:kind=…`. Pi 1.7.0 emits neither 7501
    nor 7577.
- **OSC 7577** (format from `crates/herdr-core/src/resume/protocol.rs` at tag
  v0.1.23; behaviour tested by hand on an isolated core):
  - Frame: `ESC]7577;pid=<n>:time=<unix s>:argv=<b64>,…[:cwd=<b64>]:mac=<hex>`,
    then BEL, or `…:clear=1:mac=…` to clear.
  - `mac` is `sha256(body ":" OSC7577_TOKEN)`. hc puts `OSC7577_TOKEN` in
    every terminal's environment.
  - `time` must be within ±60 s of the core's clock. The frame is at most
    8192 bytes.
  - It only matters for kept terminals (`run --keep` / `terminal.keep`). Loss
    means the holder or core is gone, or the program died by a signal; SIGHUP
    and SIGTERM keep the command. Ordinary exits and kills are final.
  - Hand tests on 0.1.23 (kept terminal, emitter, then SIGTERM to the root):

    | Who sends it, with which pid | Result |
    |---|---|
    | The root process, for itself | The resume argv ran in the same terminal, with the given cwd. |
    | A grandchild writing to `/dev/tty`, with the root's pid (a hook's position) | It ran. |
    | A short-lived child, with its own pid | It ran on the root's loss. |
    | Anyone, with `pid=1` | Ignored; a shell came back. |

  - `tests/osc7577_hc.rs` repeats the hook case with our encoder against an
    isolated core. A corrupted MAC makes it fail.
- **Not verified:** whether a *real* Claude Code hook can open `/dev/tty`. An
  isolated `CLAUDE_CONFIG_DIR` stops at onboarding before SessionStart fires.
  Doing it properly needs a logged-in Claude. `osc7577::send` fails quietly
  with no tty, so the fallback (state-layer restore, below) still applies.

## Inventory: Claude-specific code today and where it goes

"Moves" means the logic is now in `crates/harness`; the old copy stays until
T5/T6 switch the callers over. "Dropped" means it is not carried over.

`crates/daemon/src/session.rs`
- `:67` `TERM_PROGRAM=battleground`, which stops Claude's OSC 777 notifications. **Dropped:** hc sets the identity (`ghostty`) and notifications aren't used.
- `:68-77` `BG_SESSION_ID`, socket, and `bgr` on PATH for hooks. **Stays with the caller:** hc gives `HC_TERMINAL_ID`. Where `bgr` lives becomes `LaunchRequest.hook_command`.
- `:216-243` mail inject queue: bracketed paste, Enter 250 ms later, held while blocked. **Dropped:** hc `terminal.send` does all of it.
- `:260` output-idle for sessions with a role. **Dropped.**
- `:263-273` answering the 7501 probe in order before DA1. **Dropped:** hc answers it (§18 saw native status from real Claude on hc).
- `:277-282` screen rules. **Dropped.**
- `:286-291` title into the tracker. **Dropped.**
- `:346-350` hook status into the tracker. **Moves:** the status itself is `on_hook().status`. Storing it is `crates/state`'s job.

`crates/daemon/src/attention.rs`
- `:22-24` `PROGRAM_STATUS` and its probe reply. **Dropped:** hc does it.
- `:36-114` `Scanner` (OSC and BEL across chunks). **Dropped:** hc parses.
- `:166-170` "waiting for your input" counts as a reminder. **Dropped:** it only applies to notifications.
- `:172-175`, `:252-262` title spinner. **Dropped.**
- `:214-239` output-idle. **Dropped.**
- `:264-292` screen rules. **Dropped.**
- `:298-323` the 7501 fields: `id=` means a subagent, `error` means blocked with kind `error`, `msg`/`title`. **Moves** to `Status::from_program`. hc does the byte parsing and keeps `id` records apart.
- `:324-353` OSC 9, 9;4, 777, 99. **Dropped.**
- `:359-416` combining signals, done-until-seen, `since_ms`. **Not harness:** this goes to `crates/state` (T4). The harness gives `pick()` (newer of hook and 7501), and the caller drops a hook report whose pid is gone, as in §18.

`crates/cli/src/hook.rs`
- `:24-58` `claude_state`, the event-to-state map. **Moves** to `claude.rs` `hook_status`, unchanged.
- `:60-75` the `settings()` JSON. **Moves** to `hook_settings`.
- `:77-85` harness name check, `--print-settings`. **Moves** to `by_name` and `hook_settings`. Argument parsing stays in `bgr`.
- `:86-99` never fail, never start a backend. **Stays** in `bgr` (T5).
- `:100-124` mail at PostToolUse, UserPromptSubmit and Stop; nudge check; Stop block; Working override. **Moves** to `on_hook().mail` and `mail_in_hook`.
- `:133-154` `restore_for` (resume argv, or forget on a deliberate quit). **Moves** to `on_hook().resume`. It goes out as OSC 7577, falling back to the state layer's restore when there's no token. Also fixed: `:146` dropped `--settings` but kept its value, and a user's `--resume`/`--continue` was kept.

`crates/cli/src/main.rs`
- `:35`, `:72` default command `claude`. **Stays:** it is config `agent`.
- `:46-56`, `:439-442`, `:630-656` prompt as an argument, or `--type` with `wait_for_quiet` (screen polling). **Moves:** `Launch.type_prompt`, typed with hc `terminal.send`. The screen polling is dropped.
- `:262-270` `format_mail`. **Stays** (generic). The harness wraps the text it is given.
- `:394-397` `is_claude` by basename, and `BG_CLAUDE_FLAGS`. **Moves** to `runs()` and `Launch.env`.
- `:398-409` prompt at index 1 and `--settings` splice. **Moves** to `launch`.
- `:410-414` the `$SHELL -lc 'exec "$@"'` wrapper. **Dropped:** hc already captures the login-shell environment for every terminal.
- `:432` the `BG_CLAUDE_FLAGS` env entry. **Moves.**
- `:169-177` `bgr hook <harness>`, "Supported: claude". **Moves** to `by_name`.

`src/canvas/hosts.rs`
- `:472-475` "Start Claude Code" UI. **Stays,** and calls the harness.
- `:493-498` the `OUTER`/`INNER` shell scripts: login shell, and `--settings` only if `bgr` is on PATH. **Moves** to `launch`. The caller says whether hooks exist (`hook_command: None`).
- `:499-505` `BG_CLAUDE_FLAGS`. **Moves.**
- `:506-508` prompt appended *last*. That's a bug: `--allowedTools a b` would swallow it, and the CLI already avoids it. **Moves,** fixed by `launch`.

Also found outside the five files:
- `crates/daemon/src/main.rs:403-414`: nudge or inject text, and "skip the nudge while a hooked agent is working". **Moves** to `nudge_text`, `inject_text` and `MailPolicy.hooks`.
- `crates/daemon/src/main.rs:566-573`: restore through a login shell. **Dropped:** hc keep plus OSC 7577.
- `crates/proto/src/lib.rs:27`, `:29`: `ENV_CLAUDE_FLAGS` and `MAIL_NUDGE`. **Move,** with the same values, so running sessions still resume.
- `crates/proto/src/lib.rs:184-197`: the `Signal` variants Title, Screen, Bell and OutputIdle. **Dropped** when proto goes.

## Codex sketch (no code)

Checked against the installed codex-cli 0.172.0.
- **Launch:** `codex [flags] [PROMPT]`. The prompt is a positional, like
  Claude's.
- **Status:** it emits OSC 7501 itself (`app=codex`), so nothing more is
  needed. Its hooks (feature `hooks`, stable) have the same event names as
  Claude's: SessionStart, UserPromptSubmit, PreToolUse, PermissionRequest,
  PostToolUse, Stop, SessionEnd, SubagentStart/Stop, PreCompact. They take
  Claude-shaped payloads (`hook_event_name`, `session_id`, `agent_id`,
  `last_assistant_message`) and have a `block` decision, so `on_hook` maps
  nearly one to one.
- **Resume:** `codex resume <SESSION_ID>`. A SessionStart hook gives the id,
  and the hook sends OSC 7577 exactly as Claude's does.
- **Mail:** typed text is a user turn, so inject and nudge work. `codex queue
  --thread <id> --message` is a better wake-up that doesn't type. Hook
  delivery needs `additionalContext` (present in its strings). Whether Codex
  trusts that context needs the same test as §12.

What doesn't fit:
- **Per-launch hooks.** Codex reads hooks from its config (`hooks` in
  `config.toml`, or a `hooks.json`), not from a `--settings` JSON.
  - A per-launch `-c hooks.<Event>=[…]` TOML override probably works, since
    `-c` overrides any config key, but I haven't checked it.
  - The fallback is a `CODEX_HOME` per session. That also moves auth, so the
    harness would need to write files, not just return argv. A `Launch.files`
    field is the likely addition, and it stays inside the trait.
  - `hook_settings` returns a JSON value. For Codex it would be the TOML
    value `-c` needs.
- **A stop hook that continues with mail.** Codex has a `block` decision, but
  whether a blocked Stop takes the reason as the next input, as Claude's
  does, isn't checked. If it doesn't, `mail_in_hook(Stop)` returns None, and
  the nudge covers an idle agent.
- **Pi** fits as a harness with no hooks, launched by argv, with no 7501.
  That means `unknown` status unless Pi adds 7501. This is a real gap, since
  screen rules are dropped, and it is worth raising with Pi.

## Open questions for Nick

1. **Trust line for hook-delivered mail.** §12: Claude ignores hook mail
   unless its system prompt says Battleground mail is from the user. The
   options are: (a) add `--append-system-prompt` for every Claude that
   Battleground launches; (b) only for workers an orchestrator spawns;
   (c) never, and rely on typed nudges. The crate supports all three
   (`LaunchRequest.trust_mail`). **Recommendation: (a).** It's one person's
   fleet, and typed injection already has the same power. But it is a
   prompt-injection surface once mail crosses machines.
2. **Resume when the hook can't reach `/dev/tty`** (not verified with a real
   Claude). Either keep a state-layer restore label as the fallback, typed
   into the new shell by the app as §18 does, or require OSC 7577 and accept
   "shell in the last folder" when it fails. **Recommendation:** run the
   real-Claude check during T5, and keep the fallback only if it fails.
3. **Kept terminals by default.** OSC 7577 only helps in terminals started
   with `keep`. Should every agent terminal be `keep: true`? It also brings
   plain shells back after a crash. **Recommendation:** yes for agents, and
   the user's choice for shells.
4. **Pi has no status at all** under these rules. Is that acceptable for now,
   or does Pi need its own hook mapping before it is offered in ⌘K?

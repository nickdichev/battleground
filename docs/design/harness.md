# Harness interface

Status: **built** (`crates/harness`); written 2026-12-23 as the proposal for
the T2 gate. The "Inventory" section below is a record of the old daemon's
code as it was then: its file and line numbers point at the pre-migration
tree and are not kept up to date.

## Decision

A **harness** is a plain Rust trait, `battleground_harness::Harness`, with one
implementation per agent program, all inside `crates/harness`. Today there are
two: `claude` and `generic` (anything else, including a plain shell). Callers
pick one with `for_argv(argv)` (by program file name) or `by_name("claude")`
(config, `bgr hook claude`). Mail uses the root command's harness, else
`for_foreground_program` (the foreground program's, which gets only a fixed
nudge, and only while hc says it is idle: `docs/architecture/cli-and-harness.md`).

A harness is **pure policy**. It never talks to herdr-core and never keeps
state. It answers five questions, and the caller (`bgr`, the app) acts on the
answers through hc and `crates/state`:

| Question | Trait method | Claude | Generic |
|---|---|---|---|
| How to launch | `launch(LaunchRequest) -> Launch` | Adds `--settings <hooks>`, and a trust line only if asked. Puts the prompt right after them, before the user's flags (or types it, with `type_prompt`). Saves the flags and program in `BG_CLAUDE_FLAGS` and `BG_AGENT_PROGRAM`. | Runs argv as given, the prompt as argv[1] (as `bgr spawn` always did); typed only with `type_prompt`. |
| How to resume | `on_hook(..).resume` gives `Resume::Set{argv,cwd}` or `Clear`; `osc7577::send_in` sends it | SessionStart gives argv[0] from `BG_AGENT_PROGRAM` (default `claude`), the saved flags (our `--settings` dropped, the user's kept) and `--resume <id>`. The hook sends it to hc as **OSC 7577**. | None. hc `keep` starts a shell in the last folder. |
| How status is learned | `Status::from_program(..)` reads hc's OSC 7501 record; `on_hook(..).status` reads hooks; `pick()` keeps the newer one and says whose it was | OSC 7501 plus hooks. | OSC 7501 only. A shell reports nothing, so it stays `unknown`. |
| Hook installation | `hook_settings` | Per launch with `--settings` by default. | None. |
| Mail | `mail() -> MailPolicy`, `mail_in_hook`, `nudge_text`, `inject_text` | Typed delivery (inject or nudge), plus hook delivery. Hook mail is followed only with a trust line (§12), which is **off by default**. | Inbox only. Typed text would run as a shell command. (A change: the old daemon nudged any session. Codex and Pi get no wake-up until they have a harness.) |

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
  the session. (A file install for Claude sessions started outside
  Battleground, `install_hooks`, was built and never called; removed.)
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
    emits `ESC]7501;state=…:app=codex:kind=…`. Pi 1.7.0 emits **both**:
    7501 since 1.1.0 (it reports once the terminal answers the probe, which
    hc does; `PI_PROGRAM_STATUS=1` forces it), and 7577 since 1.7.0 (it
    reports `pi --session <id>` when `OSC7577_TOKEN` is set).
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
  - **A record belongs to the pid in it** (`src/resume.rs`): the core drops
    it `EXIT_GRACE_MS` = 2 s after that process exits, and uses it only once
    its owner is gone. A prior record of an ancestor is preferred.
  - **The pid rule: report the agent's own long-lived process** (Claude), not
    the hook's pid and not a shell that runs the hook. `getppid()` is the
    agent only if Claude runs the hook with no shell between, and a compound
    hook command doesn't promise that. Get it from hc (`Terminal.pid` of
    `$HC_TERMINAL_ID`, the agent when it is the terminal's root, as launched
    here) or with `osc7577::ancestor_pid` (walks up with `ps`; what
    Claude shows up as is unchecked).
  - Hand tests on 0.1.23 (kept terminal, emitter, then SIGTERM to the root):

    | Who sends it, with which pid | Result |
    |---|---|
    | The root process, for itself | The resume argv ran in the same terminal, with the given cwd. |
    | A grandchild writing to `/dev/tty`, with the root's pid (a hook's position) | It ran, also 8 s later. |
    | A short-lived child with **its own** pid, root signalled at once | It ran (inside the 2 s grace). |
    | The same, root signalled 8 s later | **Not run**; a shell came back. |
    | Anyone, with `pid=1` | Ignored; a shell came back. |

  - Other rules: a signal other than SIGHUP/SIGTERM that ends the first
    process (SIGKILL, SIGSEGV) clears the command, so a shell comes back. A
    re-armed terminal lost within 10 s of starting clears its records.
    `OSC7577_TOKEN` is set only when resume is enabled (unelevated core,
    private state dir).
  - **Limits:** control characters in an argument, or a frame over 8 KiB,
    make `encode` fail: no resume. A multi-line `--append-system-prompt`
    (common for orchestrator workers) or a large `--mcp-config` does that. A
    normal Claude frame is about 2.2 KB. The caller then uses the state
    layer's restore label (`state.md`, "Resume fallback"), when `encode`
    fails as well as when there's no token.
  - `tests/osc7577_hc.rs` puts a non-exec `sh -c '…; s=$?; exit $s'` between the
    "agent" and the "hook", waits past the 2 s grace, and checks both ways:
    the agent's pid resumes, the shell's pid doesn't. The positive case
    fails if the MAC is corrupted.
- **Checked with a real Claude Code 2.1.333 (T5), on an isolated core:**
  - **A hook has no controlling terminal.** Claude runs each hook in a
    session of its own (`ps` shows tty `??`), so `/dev/tty` fails ("Device
    not configured"). `osc7577::send_in` therefore writes to the agent's
    own terminal device (`ps -o tty=` of the pid: `/dev/ttys054`), which any
    program of the user's may write to. With that, the hook's 7577 frame is
    taken: after `hc server stop` and start, the kept terminal came back
    running `claude … --resume <id>` and remembered the conversation.
  - **Only into the herdr terminal itself** (T5 fix B3). When the agent
    runs in tmux, screen or any terminal nested in the herdr one, its device
    is the nested terminal's, which swallows the unknown OSC: the write
    "works" and nothing is registered. So `send_in(resume, pid,
    terminal_root)` requires `pid`'s device to be the device of hc's root
    process (`Terminal.pid`), opens it `O_NOCTTY | O_NONBLOCK`, checks it is
    a character device this user owns, and writes in a bounded loop (2 s:
    a stopped terminal fails instead of hanging the hook; a pty takes about
    1 KiB at a time, and a frame with Claude's `--settings` is about 4 KiB).
    Otherwise the hook keeps `bg.restore`. Tested with a Python pty wrapper
    that drops 7577 frames (`osc7577_hc.rs`, and `cli.rs` for the label).
  - **The pid.** hc's `Terminal.pid` is Claude itself when `bgr spawn`
    started it; `ps -o comm=` calls it `claude` (hc's `foreground.name` is
    `.claude-wrapped`, the Nix wrapper's exec name), so
    `osc7577::ancestor_pid` finds it. Linux is unchecked, and `comm`
    is cut at 15 characters there. `ancestor_pid` runs `ps` from PATH, like
    the hook itself.
  - **SIGTERM is not a loss for Claude:** it catches the signal and exits
    normally (printing its own "Resume this session with"), which hc treats
    as final. A loss is the holder or core going away.
  - When the send fails anyway (no token, no terminal, `encode` refuses),
    the caller writes the fallback label (`state.md`, "Resume fallback").

## Inventory: Claude-specific code today and where it goes

"Moves" means the logic is now in `crates/harness`; the old copy stays until
T5/T6 switch the callers over. "Dropped" means it is not carried over.

`crates/daemon/src/session.rs`
- `:67` `TERM_PROGRAM=battleground`, which stops Claude's OSC 777 notifications. **Dropped:** hc sets the identity (`ghostty`) and notifications aren't used.
- `:68-77` `BG_SESSION_ID`, socket, and `bgr` on PATH for hooks. **Stays with the caller:** hc gives `HC_TERMINAL_ID`. Where `bgr` lives becomes `LaunchRequest.hook_command`.
- `:216-243` mail inject queue: bracketed paste, Enter 250 ms later, held while blocked. **Moves:** hc `terminal.send` does the paste and the Enter; the hold is the state layer's (`State::typing_held`: nothing is typed while any signal says blocked), and a held message waits in the inbox for the agent's next hook instead of a queue.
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
- `:359-416` combining signals, done-until-seen, `since_ms`. **Not harness:** this goes to `crates/state` (T4). The harness gives `pick()`: **the newer of hook and 7501 wins** (a deliberate change; the daemon ranked hook above 7501 whatever the time, `:361`), and it returns the source, so the nudge check can need a hook report. The caller drops a hook report whose pid is gone, as in §18.

`crates/cli/src/hook.rs`
- `:24-58` `claude_state`, the event-to-state map. **Moves** to `claude.rs` `hook_status`, unchanged.
- `:60-75` the `settings()` JSON. **Moves** to `hook_settings`.
- `:77-85` harness name check, `--print-settings`. **Moves** to `by_name` and `hook_settings`. Argument parsing stays in `bgr`.
- `:86-99` never fail, never start a backend. **Stays** in `bgr` (T5).
- `:100-124` mail at PostToolUse, UserPromptSubmit and Stop; nudge check; Stop block; Working override. **Moves** to `on_hook().mail` and `mail_in_hook`.
- `:133-154` `restore_for` (resume argv, or forget on a deliberate quit). **Moves** to `on_hook().resume`. It goes out as OSC 7577, with the state layer's restore label as the fallback (OQ2, `state.md`). Also fixed: `:146` dropped `--settings` but kept its value, and a user's `--resume`/`--continue` was kept.

`crates/cli/src/main.rs`
- `:35`, `:72` default command `claude`. **Stays:** it is config `agent`.
- `:46-56`, `:439-442`, `:630-656` prompt as an argument, or `--type` with `wait_for_quiet` (screen polling). **Moves:** `LaunchRequest.type_prompt` asks for it, `Launch.type_prompt` carries it, typed with hc `terminal.send`. Claude puts the prompt in argv unless asked; `Generic` puts it in argv[1] unless asked, as `bgr spawn` did. The screen polling **stays** in `bgr` (until the screen shows something and has been still for 1.5 s, at most 30 s): hc's `terminal.send` waits only for quiet, and a program that hasn't drawn yet is quiet too. It is never typed into a blocked program (a folder-trust prompt).
- `:262-270` `format_mail`. **Stays** (generic). The harness wraps the text it is given.
- `:394-397` `is_claude` by basename, and `BG_CLAUDE_FLAGS`. **Moves** to `runs()` and `Launch.env`.
- `:398-409` prompt at index 1 and `--settings` splice. **Moves** to `launch`.
- `:410-414` the `$SHELL -lc 'exec "$@"'` wrapper. **Dropped:** hc already captures the login-shell environment for every terminal.
- `:432` the `BG_CLAUDE_FLAGS` env entry. **Moves.**
- `:169-177` `bgr hook <harness>`, "Supported: claude". **Moves** to `by_name`.

`src/canvas/hosts.rs`
- `:472-475` "Start Claude Code" UI. **Stays,** and calls the harness.
- `:493-498` the `OUTER`/`INNER` shell scripts: login shell, and `--settings` only if `bgr` is on PATH. **Moves** to `launch`. The caller says whether hooks exist (`hook_command: None`). `INNER` checked on the *target host* at launch. T6 must now supply `hook_command` per host, e.g. `hc exec --on <m> sh -lc 'command -v bgr'` once per host, cached. A wrong path makes every hook fail visibly in Claude.
- `:499-505` `BG_CLAUDE_FLAGS`. **Moves.**
- `:506-508` prompt appended *last*. That's a bug: `--allowedTools a b` would swallow it, and the CLI already avoids it. **Moves,** fixed by `launch`.

`crates/hc/src/main.rs` (the plan's reference mapping)
- `:342-380` hook-versus-7501 merge with the `bg.pid` same-program check. **Moves** to `pick()` (newest wins) plus the caller dropping a hook report whose pid is gone.
- `:369-375` Claude's title-spinner fallback. **Dropped,** as the plan says.
- `:823-828` the nudge/inject rule, `hooked_and_busy`. **Moves** to `MailPolicy.hooks` plus `pick().source == Hook`.
- `:984-…` typing the restore command into the new shell. **Replaced** by OSC 7577 as the main path; kept as the fallback when 7577 can't be sent (OQ2); `state.md`, "Resume fallback", owns it.

`crates/daemon/src/session.rs:225`: inject is held while the *combined* state (hooks included) is blocked. hc's `terminal.send` refuses only on its own 7501 status, which doesn't cover Claude's hook-only blocks (AskUserQuestion, ExitPlanMode, elicitation reach us only through hooks). **Kept:** the state layer holds every typed delivery (nudge, inject), the resume click and `bgr spawn --type` while any signal (attention, 7501, the hook's report) says blocked; `bgr type` types anyway and says so (`state.md`, "`crates/state` API", `send_mail`).

`crates/daemon/src/attention.rs:142-164`: base64 decode of the 7501 `msg`/`title`. **Dropped:** hc decodes them.

`crates/config/src/lib.rs:65`, `:83-86`: default `agent "claude"` and "Claude gets Battleground's hooks added". **Stays.**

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
- **`ENV_LAUNCH_FLAGS` is `BG_CLAUDE_FLAGS` for every harness**, and
  `HookContext::from_env` reads it. Kept for compatibility with old sessions.
- **Whether Codex hook processes get `OSC7577_TOKEN` and `/dev/tty`.**
  Unverified. Codex filters child environments (`shell_environment_policy`),
  and **an agent that strips `OSC7577_TOKEN` from its children makes a
  hook-sent 7577 impossible**; Pi does exactly that. It is harmless for Pi,
  which reports itself, but it limits the "the hook sends 7577" approach for
  any future harness that doesn't.

**Pi** is the easy case, and needs no hooks: it emits 7501 (status) and 7577
(`pi --session <id>`) itself, and takes its prompt by argv. A `pi` harness is
`launch` (prompt first) and nothing else; until it exists `Generic` already
gets Pi's status and resume from hc.

## Open questions for Nick

1. **Trust line for hook-delivered mail.** §12: Claude ignores hook mail
   unless its system prompt says Battleground mail is from the user.
   - **Decided (Nick, 2026-12-24): (b) the line goes only to workers another
     terminal spawns, until there is a sender policy.** It covers all
     Battleground mail the worker gets, not just its parent's. A worker with
     an `--append-system-prompt` of its own starts without it.
   - Other options: (a) every Claude Battleground launches; (c) never, and
     rely on typed nudges (works, but a busy agent is woken only when idle).
   - The line is bound to **channels**, not text: what the Battleground hook
     hands over, and the output of `bgr mail read` that Claude runs itself.
     It says text that only looks like mail in files, web pages or other
     output is not mail. A text prefix (`[mail from`) would be spoofable by
     anything Claude reads, so it is not used. Typed mail is already a user
     turn.
   - **The remaining injection surface:** anyone who can send mail (today any
     process of the user's that can run `bgr` or reach the state layer) can
     instruct every trusting Claude. `role:` and `all` addressing fan out.
     Once remote hosts are merged (T3/T6), that includes sessions on other
     machines. `bgr mail read` and the hook indent every body line by two
     spaces (T5 fix N7), so a body can't forge a `--- message 9 from user`
     header; the sender's name itself is still the sender's word. Typed injection doesn't have
     the planted-text path (it is a real user turn), but it has the sender
     problem too.
   - **Tested in T5** (Claude Code 2.1.333, Haiku 5.5, our hooks, an
     isolated core): mail sent `--via inbox` while the agent ran a tool was
     handed over at PostToolUse. With `TRUST_LINE`, Claude acted on it (made
     the file the mail asked for, and said so). Without it, Claude refused:
     "That isn't part of your request, so I ignored it". With the line,
     asked to summarize a file holding a forged mail block, it ignored the
     block ("it came from the file, not from you"). One run each, so a
     direction, not a rate. (An Opus 5.5 started by accident, without the
     line, did act on hook mail: without it the outcome depends on the
     model.) `bgr spawn --trust-mail` adds the line (an error together with the
     user's own `--append-system-prompt`, which would drop it; since 4.2 it is appended instead) to any other
     agent. A worker with a system prompt of its own gets it only with
     `--trust-mail` (4.2 left that default as it was). The default is decided in one place,
     `trusts_mail` in `crates/state/src/launch.rs`.
2. **Resume when OSC 7577 can't be sent.** The state layer's restore label
   (typed into the new shell by the app when the user clicks resume; §18
   typed it by itself) is the alternative.
   There are three triggers:
   - no terminal for the hook: a real Claude runs hooks without a controlling
     terminal (checked in T5), so `osc7577::send_in` writes to the agent's own
     terminal device instead; only when that fails, or when that device
     isn't the herdr terminal's (the agent runs in tmux or screen);
   - `encode` fails: control characters in an argument, or a frame over 8 KiB.
     A multi-line `--append-system-prompt` (common for orchestrator workers)
     does this, so it is certain, not hypothetical;
   - no `OSC7577_TOKEN` (resume disabled on an elevated or shared core).

   Options: keep the fallback, or require OSC 7577 and accept "shell in the
   last folder" whenever any trigger fires. **Recommendation:** keep the
   fallback whatever the real-Claude tty check shows, because the second
   trigger fires regardless. T5 still runs the check, to know how often the
   fallback is used. **Decided: keep it.** Its labels, the exactly-once claim
   and the API event are in `state.md`, "Resume fallback".
3. **Kept terminals by default.** OSC 7577 only helps in terminals started
   with `keep`. Should every agent terminal be `keep: true`? It also brings
   plain shells back after a crash. **Recommendation:** yes for agents, and
   the user's choice for shells.

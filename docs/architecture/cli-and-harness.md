# `bgr`, the harness and config (`crates/cli`, `crates/harness`, `crates/config`)

`bgr` is the command line agents and the user run. It keeps no state: every
command is a short-lived process that connects to this machine's herdr-core
through the state layer. `crates/harness` holds what is specific to each
agent program (today Claude Code, plus `generic` for everything else).
`crates/config` parses `~/.config/battleground/config.kdl` and the color
schemes.

`bgr guide` is the agent-facing manual (`crates/cli/src/guide.md`, compiled
in). It matches the code. `docs/design/harness.md` has the reasoning behind
the harness.

## Files

| File | Job |
|---|---|
| `crates/cli/src/main.rs` | `main`, and `run`: the steps before a core is opened, then one call per command group |
| `crates/cli/src/cmd.rs` | The `clap` types (`Cli`, `Cmd`, `RegionCmd`, `CardCmd`, `MailCmd`, `SourceCmd`, `SyncCmd`, `ConfigCmd`), and `Cmd::start`: which start a command needs |
| `crates/cli/src/args.rs` | Parsers for argument strings (`size_of`, `rect_of`, `duration_of`, …) and `read_body` |
| `crates/cli/src/spawn.rs` | `spawn`, `browse`, and `action --open` (`open_spawn`); starting a terminal, typing its prompt |
| `crates/cli/src/terminal.rs` | `list`, `read`, `type`, `set`, `kill`, `wait`, `open`, `seen`, `whoami` |
| `crates/cli/src/declare.rs` | What a terminal says about itself: `status`, `need-user`, `waiting`, `offer`, `on-restart` |
| `crates/cli/src/mail.rs` | `mail send` and `mail read` |
| `crates/cli/src/region.rs` | `region`, and finding nodes, regions and projects by name |
| `crates/cli/src/card.rs` | `card` |
| `crates/cli/src/sync.rs` | `sync status` |
| `crates/cli/src/config.rs` | `config` |
| `crates/cli/src/ctx.rs` | `Ctx`: the connection, the `State`, the `--host` machine, "self"; error-to-exit-code mapping (`failure`) |
| `crates/cli/src/hook.rs` | `bgr hook claude`: one hook call, with a 4 s budget, that never fails |
| `crates/cli/src/out.rs` | Everything `bgr` prints: JSON shapes and text formats; cleans untrusted strings |
| `crates/cli/src/source.rs` | `source list`, and `read`/`wait`/`send`/`action` on source nodes |
| `crates/harness/src/lib.rs` | The `Harness` trait; `for_argv`, `for_foreground_program` (mail), `by_name` |
| `crates/harness/src/claude.rs` | Claude Code: launch argv, hook event map, resume argv, mail replies |
| `crates/harness/src/generic.rs` | Any other program: argv as given, no hooks, mail to the inbox only |
| `crates/harness/src/status.rs` | `State`, `Status`, `pick` (newer of hook report and program report wins) |
| `crates/harness/src/osc7577.rs` | Encode, decode and send herdr-core's resume frame |
| `crates/config/src/lib.rs`, `theme.rs` | `Config`, `parse`, `load`, `TEMPLATE`; color tokens and schemes |
| `crates/config/src/panics.rs` | The panic log: the hook the app and `bgr` install, `log_path`, `count` |

## One command, start to finish

`bgr` has no async runtime. `ctx::block` runs a future to its end on the
calling thread, so nothing runs in parallel unless a thread is started by
hand, and a call that never answers blocks the command unless it has its own
timeout.

`run` goes in four steps:

1. Commands that need nothing: `config`, `hook`, `guide`, `source list`.
2. Source nodes: if the target parses as `<source>:<kind>/<id>`, `read`,
   `wait`, `send` and `action` are handled in `source.rs` without a core.
3. Open the context. `Cmd::start` (in `cmd.rs`) says which start: commands about one terminal start **bare** (`status`,
   `need-user`, `waiting`, `on-restart`, `mail read`, `type`, `read`,
   `kill`, and `sync status`, which reads machines, not terminals); everything else starts **listed**. Bare is for speed.
4. The command's group: one module per group (`spawn::run`, `terminal::run`, `declare::run`, `mail::run`, `sync::run`, `region::region_cmd`, `card::card_cmd`), each a `match` with one arm per command.

On error `main` prints `bgr: <one line>` to stderr and exits with the code
from `ctx::failure`.

Before `run`, `main` installs the panic log (`config::panics`, see
[Panics](#panics)) for every command but `hook`: a hook must never fail and
never take over 4 s, and capturing a backtrace is slow. A panic still
prints to stderr and exits 101, as before.

For every command but `hook`, `main` then puts the default `SIGPIPE` back
(`default_sigpipe`). Rust starts a program with it ignored, so a write to a
closed pipe would fail and `println!` would panic; with the default,
`bgr list | head -1` dies quietly from the signal (shell status 141), like
`ls`, with no panic message and no log entry. `bgr hook` is left out on
purpose: it keeps Rust's ignoring, so a hook is never killed by a signal.

### Finding "self" and a target

- "self" is `$HC_TERMINAL_ID`, which herdr-core sets in every terminal.
- `Ctx::resolve` (`resolve_in`) is the one resolver, and mail uses it too
  (`mail_target`). In order: `self`; an address with a slash (`box/t7`); a
  token that is exactly the id of a terminal on the machine (written like
  an id, `hcclient::id_shaped`: `t`, a digit 1-9, then digits and
  consonants; one `terminal.get`, no listing); otherwise a **name** (a live
  terminal whose `bg.name` or hc name equals it; none or several is an
  error). A bare number is a name, not `tN`. Mail adds `role:R`, `tag:T`
  and `all` in front, and sends to the one terminal found.
- `spawn --name` and `set --name` refuse a name equal to an existing id,
  `self`, `all`, `*`, or holding `:` or `/` (`ctx::name_problem`), and warn
  on stderr when a live terminal already has the name.

### Finding a project

- `bgr whoami` adds `region` and `project` to the terminal JSON (`null`
  project is the Inbox).
- `bgr region create` puts the region in the caller's project inside a
  terminal, in the Inbox outside one; `--project NAME|id|self|inbox`
  overrides.
- `bgr region move NODE REGION` looks on the `--host` machine, then for that
  id on any machine, then for the one project with that name.

## Spawn

1. The command is what follows `--`, else the config's `agent` (default
   `claude`).
2. The harness is picked from the program's **file name**: `claude` or
   `generic`.
3. **Parent**: the calling terminal, unless `--no-parent`. hc records it once
   and it cannot change.
4. **Lifetime**: workers outlive the parent unless `--die-with-parent`.
5. **Worker note** (Claude, local, has a parent): one line added to the
   system prompt saying who the parent is and how to report. It must stay one
   line: a control character makes the OSC 7577 frame impossible. With the
   user's own `--append-system-prompt` the note (and the trust line) is
   appended to their text after a space, as one flag.
6. **Trust line**: on with `--trust-mail`, or when there is a parent and no
   own system prompt. So on for workers, off for agents the user starts. With
   the user's own `--append-system-prompt` and `--trust-mail` the line is
   appended to theirs (it used to be an error).
7. **Hooks**: for Claude, `--settings <JSON>` with Battleground's hooks. With
   the user's own `--settings` (a file path or inline JSON, `--settings X` or
   `--settings=X`) the hooks are merged into theirs: for an event both name,
   the user's hook groups come first and ours follow, so both run; every other
   key is the user's (hooks are all Battleground sets, plus
   `promptSuggestionEnabled: false` unless theirs says otherwise: Claude's dim
   suggestion text reads as typed input in `bgr read`; the setting rather than
   `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION` because it merges with theirs and
   resume re-applies it); a `hooks` value that
   is not the shape Claude expects stays theirs and ours is left out there.
   Inline JSON is passed merged, inline. A **file** is read only when the
   agent runs on this machine, a relative path from the launch's `--cwd`
   (the app: the node's directory); only a regular file of at most 1 MiB, so a
   FIFO or `/dev/stdin` can't stall the spawn. Its merge is written to a copy
   and the copy's **path** is passed, so the file's contents (an `env` block
   with secrets) never reach argv, herdr-core's record of it (`bgr list`'s
   `command`), the resume command or `ps`. The copy is
   `$XDG_STATE_HOME/battleground/settings/claude-<hash of the path>.json`
   (else under `~/.local/state`), one per settings file, mode 0600 from
   creation, replaced whole by every launch or resume that merges that file;
   nothing removes it (a later launch writes it again). What can't be merged
   (a file on another machine, one that can't be read, not a JSON object, a
   copy that can't be written) is passed as given, the agent has no hooks of
   ours (status then comes from the program's own OSC 7501 only), and
   `bgr spawn` prints one `bgr: warning:` line on stderr saying so (the app
   logs it); stdout and the exit code are unchanged. The merge happens in
   `harness.launch` (`claude::settings_value`), so `bgr spawn`, the app and a
   resume all get it. The hook command is this binary's own path.
8. **Prompt**: placed right after Battleground's flags and before the
   user's, so a flag that takes several values cannot swallow it. With
   `--type` it is typed in once the screen is still.
9. **Labels**: `bg=1`, and `bg.name`, `bg.role`, `bg.tags` when given.
10. **Keep**: agents are started "kept" so herdr-core brings them back after
    a loss; `generic` programs are not.
11. `{"id": "t7"}` is printed **before** placing and typing are checked, so
    the id is on stdout even when the exit code is 1.

## Mail

Stored in one mailbox document per terminal (`bg-mail-<id>`).

| `--via` | Claude | generic |
|---|---|---|
| `auto` (default) | Inbox, plus a typed nudge `[Battleground] New mail from X. Run \`bgr mail read\` and act on it.` | Inbox only |
| `inbox` | Inbox only | Inbox only |
| `inject` | The whole message typed in, and marked read | Inbox only |

Which column applies is picked from the **root command** when it is an
agent (`bgr spawn`: hooks, inject, the nudge naming the sender, whatever runs
in the foreground). A terminal whose root command is not an agent (a shell
node) but whose **foreground program** is one (herdr-core's `foreground`:
its `argv[0]`, else its process name; `harness::for_foreground_program`)
follows the owner's rule, "type only a fixed nudge, only at an idle (or done)
interactive Claude" (`state::mail_way`):

- It has no hooks (they need a launch through `bgr` or the app), and
  `--via inject` is never typed into it: that mail is stored, as for a
  recipient without inject, and the recipient is `inbox_only`.
- With `--via auto`, one fixed line is typed, and only while herdr-core's
  own status says `app: claude-code` and `state: idle` (the send goes with
  hc's `if: idle`, from the same foreground pid) or `done` (a turn ended and
  nobody has looked yet: the terminal is read again right before sending and,
  if still `done`, the line goes with **no `if`**, because hc's `--if` takes
  only `idle` or `working`; hc itself refuses a blocked program without
  `--force`, which Battleground never passes. Interim until herdr-core accepts
  `done`: scan entry 31). The line names no sender
  and has no other sender-chosen text, and it is inert at a shell prompt:
  byte for byte
  ``: '[Battleground] New mail from someone. Run bgr mail read and act on it.'``
  (`Harness::fixed_nudge_text`), then Enter, as hc's `terminal.send` does.
  It is the no-op builtin `:` with the notice as one single-quoted
  argument. sh, bash and zsh find `:` before any file or `PATH` entry and
  expand nothing inside single quotes: no glob (`[Battleground]` is a
  character class when unquoted), no command substitution, no history
  `!`. So at a prompt it runs nothing, creates nothing and leaves the mail
  unread (`the_fixed_nudge_runs_nothing_at_a_shell_prompt` runs it in
  each, in a directory holding an executable for each of its words). An
  alias or function named `:` would be the user's own. A `bgr spawn`-ed
  Claude still gets the nudge in the table above, naming the sender.
- Anything else (no status, as for `claude -p`, `claude mcp list` or a
  stand-in; working; blocked; another app) types nothing, and the recipient
  is `inbox_only`. A `claude` that does not read the tty leaves a typed line
  in the tty's input, and the shell runs it when `claude` exits: that is why.
- Back at the shell prompt it is generic again (hc drops a program's status
  when it leaves the foreground, seen on an isolated core with a stand-in).

**When the line lands somewhere else.** The fixed line can still reach a
shell prompt: if the user quits Claude during hc's quiet wait before typing
(about 3 s, up to 60 s while there is a draft such as a typed `/exit`), or
if hc's status is stale. hc keeps a status across the change from the
shell to a new foreground program, so an OSC 7501
`app=claude-code:state=idle` frame printed before a non-interactive
`claude -p` starts (by the shell, or by `cat` of a file) makes the line
typed into that `claude`, which does not read it; the shell reads it when
`claude` exits. Both now end with a line that does nothing at the prompt
(above). What is still true, not closed: the check trusts hc's status, so
the line can be typed at a program that is not a Claude (whatever prints
that frame) and that program reads it as input. Closing the quit race needs
herdr-core to check the foreground pid when it types. Whether the
`if: idle` check narrows it for a real Claude is not verified: no test uses
a real Claude, only stand-ins.

Nothing is typed when the recipient is working with live hooks (its next
hook hands the mail over), is blocked, or has changed program. The mail
waits in the inbox.

A recipient whose harness has neither hooks nor a nudge (generic: a plain
shell, or an agent Battleground has no harness for) is told of nothing: the
mail is stored anyway (exit 0), its JSON entry has `"inbox_only": true`, and
`bgr mail send` prints one line per such recipient on stderr:
``bgr: <address> has neither hooks nor a nudge: nothing will tell it of this
mail, which waits until it runs `bgr mail read` ``. For a generic recipient
it depends on the recipient only, not on `--via`; for an agent in the
foreground of a shell, it is true whenever the fixed nudge was not typed.

Text format: a header `--- message N from NAME`, then every body line
indented by two spaces. The indent is a security rule: a body cannot forge a
header.

## Attention

The rules live in `crates/state/src/attention.rs`. Inputs, each stored on
the terminal:

| Signal | Written by | Stored as |
|---|---|---|
| The program's own status (OSC 7501) | the program; hc parses it | `status`, `turn` on the record |
| Hook report | `bgr hook claude`, `bgr status` | label `bg.hook` |
| Turn start | `bgr hook` at `UserPromptSubmit` | label `bg.turn` |
| Declaration | `bgr need-user`, `bgr waiting` | label `bg.decl` |
| Offered files | `bgr offer` | label `bg.offer` (data only: the app fetches on the user's click) |
| Seen | the app on focus, `bgr seen` | label `bg.seen` |
| Parent | hc at start | `parent` on the record |

The hook report and the program report are merged by `harness::pick`: the
newer wins, a tie goes to the hook. A hook report counts only while its
`pid` is still the terminal's process.

What is shown, first match wins:

| Shown | When | Counts for the badge? |
|---|---|---|
| `unknown` | Not live, or nothing reported | no |
| `blocked`, kind `user` | A `bgr need-user` declaration. Beats `working` | **yes** |
| `blocked` | A permission prompt, a question, a plan to review | **yes** |
| `working` | The report is `working` | no |
| `waiting` on children | The turn ended and a child is busy, just started, or ended under 60 s ago | no |
| `waiting` on a declared thing | A `bgr waiting` declaration | no |
| `idle` | Reported `idle`, or a `done` the user has seen | no |
| `done · tN has it` | `done` and the parent is a live agent | no |
| `done`, or `blocked` kind `error` | Otherwise | **yes** |

`waiting` is never reported, only computed or declared; `bgr status waiting`
is refused. A declaration ends when the next turn begins, and a wait also at
its deadline (24 h at most).

`bgr wait T` polls attention, then prints the terminal JSON. With `--until`,
until it shows one of those states (`waiting` is not `done`). Without it
(`attention::Until::TurnEnd`), until it shows `blocked` or `done`, or a turn
that was running when the wait began, or began after, has ended, whatever it
shows then: `idle` after an interrupted turn (Esc fires no `Stop` hook, and
hc's status says `idle`), `waiting` on workers or a declaration. A turn is
seen to run by a read that shows `working`, or, for one no read caught, by
hc's `turn` going up, a newer `done` report, or a newer `bg.turn` with a
report newer than it. A newer `bg.turn` alone is a turn beginning: after an
interrupt, `UserPromptSubmit` moves it but leaves the hook's `working` as it
was, so hc's `idle` is still shown. No time is compared with the waiting
machine's clock (the report's and `bg.turn`'s are both the terminal's
machine's). An ended terminal is still an error (exit 1).

## The Claude hooks

Not installed in `~/.claude/settings.json`. `bgr spawn` and the app (its
start-agent commands) pass them per launch, through one function,
`state::launch::agent_spec` (hooks, the prompt before the user's flags, a
worker's note and trust line, the launch environment, the labels). The app
adds only a login shell around the program (for the user's `PATH`) and names
the parent itself; its hooks run the `bgr` built next to it, else `bgr` on
`PATH`. They are passed as `--settings '{"hooks":{…}}'`: eight events, each running
`<bgr path> hook claude` with a 5 s timeout. `bgr hook claude
--print-settings` prints that JSON.

One hook call:

1. Read the payload from stdin. Not in a herdr terminal, or not JSON: exit
   0.
2. If the core's socket does not accept a connection: exit 0. A hook must
   never start a stopped core.
3. Ask the harness what the payload means.
4. Open a bare context with a 3 s write budget.
5. Register or clear the resume command.
6. Mail: print the hand-over JSON on stdout **first**, then mark exactly
   those messages read. A hook that runs out of time hands the mail over
   again; it never loses it.
7. Report the status.
8. Give up after 4 s. Always exit 0.

| Event | Status | Mail | Resume |
|---|---|---|---|
| `SessionStart` | none | none | Set: `claude <saved flags> --settings <hooks> --resume <session id>` |
| `UserPromptSubmit` | `working`, new turn | Handed over as extra context (not when the prompt is the nudge line itself) | none |
| `PreToolUse` | `working`; `blocked` for `AskUserQuestion` and `ExitPlanMode` | none | none |
| `PostToolUse` | `working` | Handed over as extra context | none |
| `PermissionRequest` | `blocked`, kind `permission` | none | none |
| `Notification` | `blocked` for permission and elicitation types | none | none |
| `Stop` | `done` | Handed over by refusing to stop: Claude continues with the mail as input | none |
| `SessionEnd` | clears the report | none | Cleared only when the user quit on purpose |

Subagent events are ignored, except `PermissionRequest`.

## OSC 7577: resume after a loss

A terminal escape sequence that a program in a "kept" herdr terminal writes
to say "if I am lost, run this command here instead of a shell":

```text
ESC ] 7577 ; pid=<n>:time=<unix s>:argv=<b64>,<b64>…[:cwd=<b64>]:mac=<hex> BEL
ESC ] 7577 ; pid=<n>:time=<unix s>:clear=1:mac=<hex> BEL
```

`mac` is the SHA-256 of `<body>:<token>`, with the token from
`$OSC7577_TOKEN`. The frame is at most 8192 bytes, with no control
characters. This is herdr-core's format, not ours.

Claude Code does not send it, so the `SessionStart` hook does:

1. Find the agent's own long-lived process. **The pid in the frame must be
   the agent's**, because the core drops a record 2 s after its owner exits.
2. Write the frame to the agent's own terminal device (Claude runs hooks
   without a controlling terminal). Under tmux or screen that device is not
   the herdr terminal's, and the send is refused.
3. If the send fails, write the fallback label `bg.restore` instead; the app
   then offers a resume button. `bgr` never types it.

The resume command repeats the flags the agent was launched with, saved at
launch in `BG_CLAUDE_FLAGS` and `BG_AGENT_PROGRAM`: the user's own
`--settings` (their file's path, made absolute if it was relative, or their
inline JSON; never a merged copy), and the final `--append-system-prompt`.
Battleground's hooks are merged into the saved `--settings` again when the
SessionStart hook builds the resume argv, with the hook's own executable as
the command, so a moved `bgr` or an edited settings file is picked up. For
inline JSON the OSC 7577 argv holds the merged JSON; for a file it holds the
path of the file's merged copy, which the hook has just written again (a
resume reads that copy as the last launch or SessionStart left it).

## Exit codes

| Code | Meaning |
|---|---|
| 0 | OK. `bgr hook` always |
| 1 | Failed: not found, refused, timed out, a terminal that ended, an action a source refused |
| 2 | Usage error (from `clap`) |
| 3 | `bgr wait <source>:run/<id>`: the source removed the run |
| 75 | A **write** whose outcome is unknown. Check, then run it again |

A read that loses its line is 1, not 75: nothing changed.

## Output is an interface

Agents parse what `bgr` prints. JSON is pretty-printed on stdout; errors are
one line on stderr starting `bgr: `. The terminal object, printed by `list`,
`whoami`, `set` and `wait`:

```json
{
  "id": "t7",
  "name": "", "role": null, "tags": [], "parent": null,
  "command": "claude --settings …", "title": "", "pwd": "/src/x",
  "cols": 100, "rows": 30, "alive": true, "battleground": true,
  "attention": {
    "state": "working",
    "kind": null, "message": null,
    "signal": "hook",
    "since_ms": 1798751475387,
    "needs_user": false,
    "reports_to": null,
    "waiting_on": null
  },
  "unread": 0
}
```

`attention.state` is one of `unknown`, `working`, `waiting`, `blocked`,
`done`, `idle`. `signal` is `hook`, `program_status` or `null`.

| Command | Output |
|---|---|
| `spawn` | `{"id": "t7"}` |
| `list --every-machine` | One array: the terminal objects of this machine (`"machine": null`, as in card and region JSON) and of every machine hc has added (`"machine": "box"`, ids as `box/t7`), then one `{"machine", "error"}` entry (no `id`) per machine that can't be listed: unreachable (with hc's reason), needs a login, too old, still connecting, not answering, or too slow for hc's ~3 s wait. Exit 0 as long as this machine answered. `-H` prints the same as lines, the failures as `box   <why>`. It ignores `--host`/`BG_HOST`. Plain `list` is unchanged (this machine or `--host`'s, no `machine` key) |
| `mail send` | An array, one per recipient: `{"id", "to", "from", "from_name", "address", "delivery": "typed"\|"inbox", "nudged", "inbox_only"}` (`inbox_only`: nothing will tell it; see [Mail](#mail)) |
| `mail read --json` | An array of `{"id", "to", "from", "from_name", "address", "body", "sent_ms", "delivery", "read"}` |
| `region create` | `{"id", "name", "project"}` |
| `region list` | An array with `id`, `project`, `machine` (null for every project and workspace: each is in every machine's copy; an Inbox's machine), `name`, `color`, `rect`, `meta`, `access`, `nodes` |
| `card add` / `card list` | `{"id": N}` / an array of `{"id", "text", "color", "session", "author", "archived", "min", "machine"}` |
| `source list --json` | An array of `{"name", "transport", "where", "status", "token", …}` |
| `sync status` | `{"lib", "copies": [{"machine", "host", "core", "state", "error", "version", "v", "lib", "peer", "bytes", "base64", "ops", "lacks", "dropped"}], "peers": {"<peer>": {"machine", "host"}}}`. `state`: `ok`, `absent`, `read-only`, `other-lib`, `corrupt`, `unreadable`, `unmergeable` (the app's relay would leave it out: `relay::merge` run on the copies read, without writing), `behind` (behind the trim of the other copies' history: the relay writes the trimmed copy over it, after replaying its edits to keys nobody else changed since its last sync), `apart` (trimmed apart from the other copies, and another copy's trim is more recent: the relay writes that copy over it and drops its edits since its last sync), `unreachable`, `error`. `dropped`: `null`, or `{"at": <ms>, "ops": <n>}` from the copy's envelope, the last time the relay wrote over it and dropped that many of its ops. `ops` and `lacks` map a peer id (16 hex) to a count of ops; `null` when the copy wasn't decoded. Exit 0 whatever the copies say |

Field names with a history that callers may depend on: `attention.signal`
values, `card.session`.

## Config

- Path: `$BG_CONFIG`, else `$XDG_CONFIG_HOME/battleground/config.kdl`, else
  `~/.config/battleground/config.kdl`.
- `load()` never fails. A missing file means defaults; every mistake becomes
  a `line N: …` problem and the default is used. `bgr config check` prints
  the problems and exits 1.
- Settings: `font`, `terminal`, `shell`, `agent`, `browser`, `host`,
  `source`, `theme`, `theme-file`, `colors { }`.
- `bgr` reads only `agent` and `source` entries. `--host` names a machine
  herdr-core has added; it does not read `host` entries. The app turns
  `host` entries into hc machines.
- Source names: 1–32 of `a-z 0-9 - _`, starting with a letter, and not
  `role`, `tag`, `card`, `self`, `all`, `local` or `t`.
- Themes: five built-in schemes compiled in; the token list comes from one
  macro (`tokens!`), so a new color is one line there plus one in each
  built-in scheme. Reference: `docs/design/themes.md`.

## Panics

- Path: `$XDG_STATE_HOME/battleground/panic.log`, else
  `~/.local/state/battleground/panic.log` (`config::panics::log_path`).
- The app and `bgr` (not `bgr hook`) call `panics::install` first thing in
  `main`. Each panic appends one entry: a `---` line with the UTC time, the
  program (`app` or `bgr`), the version, the pid and the thread name; then
  `panicked at <file:line:col>:`, the message (control characters but line
  breaks and tabs replaced by `?`), and a backtrace captured whatever
  `RUST_BACKTRACE` says.
- The hook **chains**: it writes the log, then calls the hook that was
  there before (Rust's default, which prints to stderr). It never panics
  (a panic inside a panic hook aborts), ignores every write error and takes
  no lock of ours.
- Past 1 MiB the log moves to `panic.log.old` (replacing it) before the
  next entry.
- `panics::count()` is the number of panics logged so far in this process; the
  app polls it to show its notice ([app.md](app.md#panics)).

## Things that break silently

1. **The harness is picked from the program's file name.** A wrapper script
   not named `claude` is `generic`: no hooks, no mail typing, no resume. A
   shell that later runs `claude` has no hooks and no resume; mail types only
   the fixed nudge into it, only while hc says it is an idle or done `claude-code`
   ([Mail](#mail)). `bgr mail send` warns about a recipient nothing will
   tell (`inbox_only`).
2. **A user `--settings` that can't be merged turns Battleground's hooks
   off.** A missing file, text that is not a JSON object, or a file on
   another machine is passed to Claude as given and our hooks are left out;
   `bgr spawn` warns on stderr, a resume says nothing.
3. **A settings file's merged copy is not cleaned up.** One small file per
   settings path in `battleground/settings` under the state directory; a
   resume command may name it, so it is only replaced, never removed.
4. **A hook failure is invisible by design.** The only symptom is stale
   status.
5. **The hook command path is fixed at spawn time.** An agent started by
   `./target/debug/bgr` runs its hooks with that file; rebuilding while it
   runs changes its hook binary. Spawn real agents with the installed `bgr`.
6. **Wrapping an error hides it from the exit-code mapping.** `ctx::failure`
   walks the chain of causes looking for typed errors. `anyhow!("{e}")`
   quietly turns exit 75 into exit 1. Keep errors typed and add context with
   `.context(…)`.
7. **Commands handled early are listed again in the final `match`** of `run`, as
   `unreachable!("handled before connecting")`. A new early command that does not return early panics at run
   time. The group functions have no `unreachable!`: `mail::run` and `sync::run` take their own enum, and the flat groups list the other groups' commands in one arm that returns an internal error.

## Ordering rules

1. In a hook: print the mail, then mark it read.
2. In `spawn`: print the id, then report placing or typing errors.
3. In `launch`: program, Battleground's flags, prompt, the user's flags.
4. `Enter` is a separate write 150 ms after the text. Agent TUIs treat text
   that ends in a carriage return in one burst as a paste.
5. Typing is always preceded by a fresh read of the recipient and the
   blocked check. The one exception is `bgr type`, which says so on stderr.

## Names that must not change casually

- The labels in [state-layer.md](state-layer.md).
- Hook entries are recognized by the suffix ` hook claude`.
- The nudge line must start with `[Battleground] New mail from`: the
  `UserPromptSubmit` hook uses that prefix. (The fixed line typed into a Claude in a
  shell starts with `: '` instead; such a Claude has no hooks.)
- The trust line and worker note must stay free of newlines.
- The mail text format and the JSON above.

## Adding an agent program

One new file in `crates/harness/src/`, an entry in `all()` (the array length
is in the type), and `generic` must stay last because it accepts everything.

## Timeouts

`hello` to the core 5 s; first forwarded call to a `--host` machine 5 s;
pending write 10 s for commands and 3 s in a hook; whole hook 4 s against
Claude's 5 s; `spawn --type` readiness 30 s; source connect and reply 10 s
each; `wait` 600 s by default.

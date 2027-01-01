---
name: managing-worktree
description: Creates, builds in and removes battleground git worktrees with Worktrunk (wt). Use when a task should run in its own checkout, when working in parallel with other agents, or when cleaning up a worktree.
---

# Managing a battleground worktree

Worktrees are made with Worktrunk (`wt`). Project hooks live in
`.config/wt.toml`; `.worktreeinclude` lists the gitignored files a new
worktree gets from the primary checkout.

## Create

Run from a clean checkout (`git status --short` empty) whose `main` is the
base you want:

```bash
wt switch --create --base=main --no-cd --yes --format=json <branch>
```

Use the `path` field of the JSON result; by default it is
`../battleground.<branch>`. `--yes` approves the project hooks, so read
`.config/wt.toml` first if it changed since you last looked. Find existing
worktrees with `git worktree list --porcelain`, not `wt list` (it reads every
checkout's git state and gets slow).

What the new worktree has:

- `target/`, cloned from the primary (copy-on-write on APFS, no extra disk).
  Dependencies are reused; the first `cargo build` recompiles only the
  `battleground-*` crates (about 12s).
- No `.devenv/`: its cached shell holds the primary's absolute path, so it is
  not copied.

## Build and run inside it

`devenv` and `cargo` are not on PATH in an agent shell. Source the primary's
cached devenv shell, then `cd` into the worktree; cargo builds whatever the
current directory is:

```bash
bash -c 'PS1= source /Users/nick/Workspace/personal/battleground/.devenv/shell-*.sh
export PATH=$PATH:/etc/profiles/per-user/nick/bin:/usr/bin   # libtool for libghostty; hc too until the primary's cached shell is rebuilt (the dev shell pins it since 2.3)
cd <worktree-path> && cargo build'
```

If the toolchain in the worktree's `devenv.nix` differs from the primary's,
enter that worktree's own devenv shell instead.

**Never let a run reach the user's real herdr-core.** Agents run inside the
user's herdr terminals, so `HC_TERMINAL_SOCKET` is inherited and wins over
`HC_SESSION` (only an `HC_SOCKET` you set wins over it). Before running the
app, `bgr` or an `hc` core from a worktree:

- `unset HC_TERMINAL_SOCKET HC_TERMINAL_ID HC_SCOPE HC_SOCKET BG_CONFIG BG_HOSTS`
  (a `BG_CONFIG` beats `XDG_CONFIG_HOME`, and the hosts in a real config or
  in `BG_HOSTS` are machines the core would reach)
- point `XDG_STATE_HOME` and `XDG_CONFIG_HOME` at a temp dir (with an empty
  `battleground/config.kdl`), set `HC_SOCKET` to `hc.sock` in it and a unique
  `HC_SESSION`, as `Core::isolate` in `crates/cli/tests/cli.rs` does
- start the isolated core first and check its socket is under the temp dir
- `hc server stop` with the same environment when done

Parallel worktrees each need their own temp dir and `HC_SESSION`.

Screenshots: `just shot <scene>` from the worktree, in the dev shell above
(scenes are `scene_step` in `src/canvas.rs`). It makes its own temp dir,
`HC_SESSION` and core, saves to `target/shots`, and stops the core when the
scene ends or fails, so parallel worktrees don't collide. A screenshot build
started without isolation refuses to run (`src/isolation.rs`).

## Remove

Commit or hand off the work first. Then, from outside the worktree:

```bash
wt remove <branch> --yes --foreground --format=json
```

wt deletes the branch only when it is already merged into `main`; add
`--no-delete-branch` to keep it regardless. Stop any isolated `hc` core the
worktree started before removing it.

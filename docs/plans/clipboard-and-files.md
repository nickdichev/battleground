# Plan: the clipboard and files, across machines

Checked against `main` at `65e5496`, hc 0.1.23, libghostty-rs `2ebb50d`,
gpui 0.3.0.

## Goal

Copy and paste work the same for a program on any machine the core reaches
as for one on this Mac, for text, images and files. Then files move both
ways.

## The idea

There is no clipboard sync. The clipboard belongs to the Mac the user sits
at. A terminal on any machine reaches it two ways, both of which hc already
carries:

- **Out**: the program writes an escape sequence (OSC 52) into its own
  output. It rides the attach stream like any other byte.
- **In**: the user pastes. Text is typed as a paste. Anything else is sent
  with `terminal.put`, which writes a file beside the terminal on its
  machine, and the path is pasted.

File transfer is the second flow with another trigger (a drop, not ⌘V), so
it is the same code.

## Decisions already made

| Question | Decision |
|---|---|
| Which devices? | This Mac and the machines its core reaches. A second Mac already has Apple's Universal Clipboard; a phone is out of scope |
| Which terminal may write the clipboard? | Only the one with keyboard focus. Another one's attempt is dropped and named in the status line, so a background agent cannot replace what the user copied |
| May a program read the clipboard (OSC 52 `?`, OSC 5522 read)? | Never. Paste is the only way in |
| May a program clear the clipboard? | No |
| Is the clipboard ever stored in a document or label? | No. A core has no permissions: any agent on it could read it |
| Files over 8 MB (hc's cap on `terminal.put`) | Not in the first version: say "too big" plainly. Decide the route when it hurts (see "Later") |
| scp, rsync or another connection of our own | No. hc owns the line, and a machine added with `--via` has no scp |

## What is there to build on

| Piece | Fact |
|---|---|
| hc attach | Passes OSC 52 through whole (measured: a 200,000-character payload on a local core) and does not replay it to a later attach. Not yet measured across a machine line |
| libghostty | `OnClipboardWrite` gives OSC 52, OSC 1337 Copy and OSC 5522 writes as decoded MIME parts; `OnClipboardRead` is for reads and stays uninstalled |
| hc `terminal.put` | `{terminal, name, data}` (base64, at most 8 MB raw) → `{path, bytes}`. Lands in a folder of its own that is removed when the finished terminal is removed, never replaces a file, types nothing. hc splits it into pieces between cores itself |
| hc `machine.exec` | Runs a program on a machine with up to 8 MB on stdin and returns up to 8 MB of stdout. The only way to read a binary file today (`file.read` is text) |
| gpui | `ClipboardEntry::{String, Image, ExternalPaths}`; `ExternalPaths` is also what a Finder drop carries |
| `hcclient` | `exec` and `put` |

## Steps

### 1. A program copies (done in this pull request)

`src/terminal.rs` installs `OnClipboardWrite`; the handler keeps the latest
request as plain data (`CopyRequest`) and `on_output` in
`src/canvas/hosts_attach.rs` writes the clipboard. Covers Claude Code's `/copy`,
nvim and tmux on any machine.

### 2. Paste an image or copied files (done)

- `Client::put(addr, name, bytes) -> Put { path, bytes }` in
  `crates/hcclient/src/client.rs`. Over 8 MB is refused there with nothing
  sent. A put never replaces a file, so a retry after an unknown outcome
  is safe; it may leave a second copy.
- `src/canvas/transfer.rs`: ⌘V looks at the clipboard in this order:
  copied files, text, an image. Files and images are put one after
  another and the paths that come back are pasted as shell words.
- Files pasted into a terminal on this computer are already here: only
  their paths are pasted, nothing is copied.
- **The paths are pasted only if that terminal still has the keyboard**
  when the upload ends. Otherwise the status line gives them. This keeps
  rule 5 (nothing types but on the user's action) true for a slow line.
- Every file is read and checked before the first is sent: a folder, a
  file over 8 MB or more than 16 files refuses the whole paste.
- The name sent is cleaned to ASCII letters, digits, `.`, `-` and `_`,
  the extension kept. A path that comes back with a control character in
  it is never typed (it is another machine's string).
- The upload runs on gpui's background threads through `CanvasView::run`,
  as the app's other hc calls do. Quitting does not wait for it.

Measured: the files are removed when the finished terminal is removed
(`terminal.rm`), not when its program ends.

Still to confirm: Claude Code attaches an image whose path is pasted
through hc (it does for a file dragged into other terminals).

### 3. Drop files on a terminal (done)

Files dropped from Finder on a terminal (`on_file_drop` in
`src/canvas/transfer.rs`) give it the keyboard and are pasted as step 2
pastes copied files. A drop anywhere else does nothing but say so.

`just shot clipboard` runs steps 1 to 3 in the real app against a core of
its own and prints `clipboard scene: PASS` or what failed. It uses this
Mac's clipboard for a few seconds and puts it back.

### 4. Fetch a file from a machine (done)

- `bgr offer <file>...` (at most 8 files of 1 GB each, `--clear` to take
  it back) writes the label `bg.offer` on its own terminal: each file's
  real absolute path and size, the time, and the terminal's pid. A new
  offer replaces the last.
- The offer counts only while that pid is the terminal's program. The app
  shows it as a chip on the header, `↓ name · size`, with a × to dismiss.
- The chip's click saves the files to `~/Downloads`. Each is read with
  `dd` through `machine.exec`, 4 MB a call (`Client::file_piece`), into a
  hidden `.part` file, and kept only if the machine's own `cksum` of the
  file matches what arrived. It never replaces a file (`name-2.ext`).
  Then the label is cleared.
- The offer is data; only the click moves bytes. The path is the other
  machine's string: it is passed to `dd` as one argument, never through a
  shell, and the name saved here is cleaned.
- `just shot offer` runs it in the real app (needs `bgr` built) into a
  folder of its own, and prints `offer scene: PASS` or what failed.

Limits: the machine needs `dd`, `sh` and `cksum` (POSIX) and `bgr`; the
fetch shows no progress, only "Fetching…" and the result.

## Later

- **Over 8 MB.** Either pieces through `machine.exec` (works on every
  machine today; slower, and ours to maintain) or a streaming put in herdr
  (cleaner; waits on a release).
- **A durable place.** `terminal.put` files go with the terminal. Dropping
  into a program's working folder instead needs `file.write` and a rule
  about overwriting.
- **Kitty paste events (mode 5522)**, which let a program take an image
  from a paste without a file. Needs `OnClipboardRead`, answered only for a
  paste the user just made.

## Checks still owed

- OSC 52 across a real machine line (only a local core was measured).
- OSC 52 from inside tmux on a machine (`set-clipboard on`).

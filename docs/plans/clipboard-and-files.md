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
| hc `terminal.put` | `{terminal, name, data}` (base64, at most 8 MB raw) → `{path, bytes}`. Lands in a folder of its own that is removed with the terminal, never replaces a file, types nothing. hc splits it into pieces between cores itself |
| hc `machine.exec` | Runs a program on a machine with up to 8 MB on stdin and returns up to 8 MB of stdout. The only way to read a binary file today (`file.read` is text) |
| gpui | `ClipboardEntry::{String, Image, ExternalPaths}`; `ExternalPaths` is also what a Finder drop carries |
| `hcclient` | Has `exec`. Has no `put` yet |

## Steps

### 1. A program copies (done in this pull request)

`src/terminal.rs` installs `OnClipboardWrite`; the handler keeps the latest
request as plain data (`CopyRequest`) and `on_output` in
`src/canvas/hosts.rs` writes the clipboard. Covers Claude Code's `/copy`,
nvim and tmux on any machine.

### 2. Paste an image or copied files

- `Client::put(addr, name, bytes) -> Put { path, bytes }` in
  `crates/hcclient/src/client.rs`, with the usual split between "nothing
  was sent" and "it may have landed". A put never replaces a file, so a
  retry after an unknown outcome is safe; it may leave a second copy in a
  folder that goes with the terminal.
- `handle_clipboard_key` (`src/canvas.rs`): when the clipboard holds an
  image or file paths and no text, put each one and paste the paths that
  come back, space-separated and shell-quoted.
- The upload runs on a named thread (`bg-transfer`). The status line says
  what is going on.
- **The path is pasted only if that terminal still has focus** when the
  upload ends. Otherwise the status line gives the path. This keeps rule 5
  (nothing types but on the user's action) true for a slow line.
- Refused up front, with nothing sent: over 8 MB, a silent or unreachable
  machine, a finished terminal.
- The name sent is cleaned to letters, digits, `.`, `-` and `_`, keeping
  the extension.

Check before building: Claude Code attaches an image when its path is
pasted (it does for a dragged file in other terminals; confirm through hc).

### 3. Drop files on a terminal

An `ExternalPaths` drop on a terminal node calls the code of step 2. New
file `src/canvas/transfer.rs` holds both.

### 4. Fetch a file from a machine

No trigger is chosen yet. The likely one: an agent offers a file
(`bgr offer <file>`), the offer shows on its terminal, and the user's click
downloads it to `~/Downloads`. The offer is data; only the click moves
bytes. The read is `machine.exec` in 8 MB pieces with a checksum at the
end, unless herdr has grown a binary read by then.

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

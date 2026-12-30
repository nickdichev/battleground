# Themes

Every color Battleground draws comes from the color scheme on screen. A
scheme is a KDL file with one line per color; the built-ins live in
`crates/config/themes/` and are the best examples to start from.

## Choosing one

- ⌘K → **Color scheme…** lists every scheme with a swatch; ↑↓ shows one live,
  Enter keeps it, Esc puts the one before back. **Settings (⌘,) →
  Appearance** has the same list.
- The choice is saved on this computer (`bg-view` `theme`), never in
  config.kdl, and wins over the config's `theme`.
- In config.kdl:

```kdl
theme "catppuccin-mocha"                               // the default when nothing was picked in the app
theme-file "~/.config/battleground/themes/mine.kdl"    // more user schemes (repeatable)
colors {                                               // changed on top of whichever scheme is shown
    accent "#89b4fa"
    ansi-1 "#f38ba8"
    workspaces "#cba6f7" "#a6e3a1" "#fab387"
}
```

Built in: `battleground-dark` (the default), `catppuccin-mocha`,
`catppuccin-latte` (light), `tokyo-night`, `gruvbox-dark`.

User schemes are any `themes/*.kdl` beside config.kdl
(`~/.config/battleground/themes/`) plus each `theme-file`. One with a
built-in's name replaces it. Mistakes (an unknown color, a bad hex, a
missing file, an unknown `theme` or `base`) are reported like any config
problem, in the status bar and by `bgr config check`, and that line is
skipped. Config and scheme files are read when the app starts.

## Writing a scheme

```kdl
// ~/.config/battleground/themes/latte-pink.kdl
name "latte-pink"          // optional: the file's name otherwise
base "catppuccin-latte"    // optional: start from another scheme (default battleground-dark)
accent "#ea76cb"
err "#e64553"
```

Colors are `"#rrggbb"` or `"#rgb"`. Tokens left out come from `base`.

## Tokens

The app's chrome:

| token | colors |
|---|---|
| `bg` | The canvas behind everything. |
| `panel` | Panels over the canvas: sidebar, status bar, menus, palette, Settings. |
| `surface` | Node bodies and headers, chips, inputs. |
| `surface-hi` | A row under the pointer or picked; a pressed button. |
| `border` | Hairlines: node edges, panel edges, separators. |
| `border-hi` | A focused node's edge. |
| `grid` | The dot grid on the canvas. |
| `text` | Body text. |
| `text-dim` | Secondary text: details, inactive labels. |
| `text-faint` | Section labels, hints, counts, idle buttons. |
| `on-color` | Text on a filled colored chip (needs you, key chips). |
| `accent` | The one accent: selection, the palette's keys, focus. |
| `ok` | Working, connected, passed. |
| `warn` | Waiting, warnings, timeouts. |
| `err` | Needs you, errors, down, failed. |
| `info` | Done, running fleet work. |

Cards, roles and workspaces:

| token | colors |
|---|---|
| `card-yellow` | Note cards. |
| `card-blue` | Todo cards. |
| `card-red` | Blocked cards. |
| `card-green` | Done cards. |
| `role-orchestrator` | The orchestrator role's chip and links. |
| `role-worker` | The worker role. |
| `role-reviewer` | The reviewer role. |
| `role-other` | A list: other roles' colors, picked by the role's name. |
| `workspaces` | A list: new workspaces' colors, taken in turn. A workspace saved with one of any built-in scheme's workspace colors shows as the same slot of the scheme on screen. |

Terminals:

| token | colors |
|---|---|
| `foreground` | Terminal text with no color of its own. |
| `background` | Terminal background (also a fleet run's trace). |
| `cursor` | The terminal's cursor. |
| `selection-bg` | Selected terminal text's background. |
| `selection-fg` | Selected terminal text. |
| `ansi-0` … `ansi-15` | The 16 colors: black, red, green, yellow, blue, magenta, cyan, white, then the bright ones. |

The 256-color cube and gray ramp stay Ghostty's. A program's own color
changes (OSC 4/10/11/12) still win over the scheme in its terminal.

## Light schemes

Nothing assumes a dark canvas: overlays use `text` at low opacity, chips use
`on-color`, terminals use `background`. A light scheme sets `bg` light and
`text` dark, like `catppuccin-latte`.

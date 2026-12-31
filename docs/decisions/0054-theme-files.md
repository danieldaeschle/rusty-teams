---
status: proposed
date: 2026-12-17
superseded-by:
---

# ADR 0054: Theme files in the user config folder

## Context

Rusty Teams ships a fixed list of color schemes. People want their own colors (#346, #269), and desktops that keep one palette for every app (Omarchy, pywal, KDE) should be able to feed it in. A theme file is the common ground: the app defines a small format for its own color roles, and anything else is a converter that writes, or builds, the same thing.

## Decision

- A color scheme can come from a file in `~/.config/rusty-teams/themes/*.toml` (`RUSTY_TEAMS_THEMES_DIR` overrides the folder). Each file becomes one entry in Settings > Appearance > Color scheme, named after its `name` key or its file name.
- The file is flat TOML, `key = "#rrggbb"` (`#rgb` also works; a mid grey background with no `mode` gets the shade that has more contrast with text). The keys are named after what Rusty Teams uses them for:

| Key | Required | Used for |
|---|---|---|
| `background` | yes | The main surface the chat sits on. Panels and cards are derived from it. |
| `foreground` | yes | Text. Soft, muted and faint text are mixes of it with the background. |
| `accent` | no | Buttons, links, selection and the own-message bubble. Defaults to the app's orange. |
| `danger` | no | Error and alert colors. Defaults to the app's red. |
| `success` | no | Online and confirmation marks. Defaults to the app's green. |
| `warning` | no | Cautions and pending states. Defaults to the app's amber. |
| `read_tick` | no | Color of the read (double tick) marks on own messages. Defaults to the accent text color. |
| `mode` | no | `"dark"` or `"light"`. Guessed from the luminance of `background` when missing. |
| `name` | no | The name shown in Settings. |

- Unknown keys, comments and tables are ignored, so a file may carry more than this. A file without a usable `background` and `foreground` is skipped.
- Every other palette role (surfaces, borders, hover and pressed states, message bubbles, read marks) is derived from these keys, and every text role is checked for contrast against the surfaces it is drawn on and adjusted when it falls short. A theme with only `background` and `foreground` still renders every surface.
- A scheme from a file is locked to its own light or dark shade. The Light/Dark/Follow setting does not apply to it, High contrast still does, and the Theme row says so.
- The themes folder is watched, not polled. A change rebuilds the schemes and restyles the running app. The folder is watched rather than the files, because editors replace files; when the folder does not exist yet, its closest existing parent is watched until it does. The watch is set up again after every change, so a folder that is deleted and made again is followed. Events are collected for 150 ms and read once, off the UI thread.
- A scheme whose file is missing for a moment keeps its last look, and the saved choice is never overwritten. If the saved scheme's file is not there at startup, the default shows, the saved id is written back as it was, and the scheme is picked up when the file appears.
- Two files whose names give the same id (`My Theme.toml`, `my_theme.toml`) show as one entry; the first by file name wins.
- Another source builds a `ThemeSpec` in code and hands it over as a `ThemeSource`, with the same checks as a file. It is added to `read_sources` and `watch_targets` in `theme/custom.rs`. None is built in.

## Consequences

- Anyone can add a theme without a rebuild, and sources that know their own format can map it onto these roles in a small module.
- Derived palettes will not match a hand-tuned scheme on every surface. A theme file only sets the base colors.
- Each theme change leaks one small scheme for the life of the process, because schemes are `&'static`.
- Not done: a theme editor, per-theme light/dark pairs, and any desktop-specific source.

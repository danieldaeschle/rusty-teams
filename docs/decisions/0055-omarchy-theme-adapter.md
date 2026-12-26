---
status: proposed
date: 2026-12-17
superseded-by:
---

# ADR 0055: Omarchy theme adapter

## Context

[ADR 0054](0054-theme-files.md) defines theme files with our own color roles. Omarchy (a Hyprland-based Linux distribution) keeps the applied desktop theme at `~/.local/state/omarchy/current/theme/colors.toml` and replaces it when the user switches. Its users expect apps to follow. Copying the file into our themes folder would go stale on every switch, and Omarchy's key names are not our roles.

## Decision

- A small module, `theme/omarchy.rs`, is the whole adapter. It finds the file, maps the keys onto our roles in code, and names the folders to watch. The Appearance page and the theme core know nothing about Omarchy; the core only asks adapters for a `ThemeSource`, the watch folders and whether a saved id is the adapter's (so the choice survives a missing file, as for theme files).
- The mapping: `background`, `foreground` and `mode` as they are; `accent` (or `blue` when there is none) is `accent`; `red` is `danger`, `green` is `success`, `yellow` is `warning`. Every other Omarchy key is ignored, and the rest of the palette is derived as in ADR 0054.
- The entry is called "Omarchy" whichever theme is applied, has the id `omarchy`, and is offered only on Linux and only while `colors.toml` exists. The file is read in place, never copied.
- The `current` folder and its `theme` folder are watched, not the file, because Omarchy switches by replacing the `theme` folder and the watcher follows a replaced folder. Until Omarchy has run, the closest existing parent is watched. The path is `$HOME/.local/state/omarchy`, as Omarchy's own scripts use, not `$XDG_STATE_HOME`. The watcher from ADR 0054 reports changes and the app re-reads.

## Consequences

- Omarchy users get a scheme that follows the desktop without a restart.
- Another source (pywal, KDE) is another module of the same shape, added only when asked for.
- If Omarchy renames its keys, only this module changes.

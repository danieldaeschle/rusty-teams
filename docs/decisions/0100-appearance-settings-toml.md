# 0100. Local appearance settings in `settings.toml`

Date: 2026-12-27

## Context

Users who run multiple accounts (`--account <name>`) or manage dotfiles want appearance settings in one editable file rather than duplicated in each account's SQLite store.

## Decision

Local appearance settings are stored in `settings.toml` inside the platform config directory (`BaseDirs::config_dir()/rusty-teams/settings.toml`, overridable via `RUSTY_TEAMS_SETTINGS_FILE`):

- **Top-level keys** (omitted when equal to the built-in default):
  - `color_scheme`: scheme ID string (for example `"teams"`, `"rusty-teams"`, or a custom scheme ID).
  - `theme`: `"system"`, `"light"`, `"dark"`, or `"contrast"` (matching `teams setting set theme`).
  - `font`: `"system"`, `"inter"`, or `"jetbrains-mono"`.
  - `zoom`: integer percentage (for example `110` for 110%).
  - `app_icon`: `"default"` or `"light"`.
- **Per-account table**: `[accounts.<name>]` for named `--account <name>` instances, supporting `color_scheme` (and reserving `accent` for per-account accent color). The unnamed default account uses the top-level values.
- **Left out**: account data, credentials, window geometry, and demo-mode overrides (`--demo` / `--database` keep using their store).
- **Safe writes and errors**: edits re-read `settings.toml` via `toml_edit` to preserve comments and key order, write to a sibling temporary file and rename over the resolved symlink target (falling back to in-place write if the directory forbids new files), and fall back to the last stored appearance settings on startup parse errors while surfacing a notice in Settings.
- **Migration**: when `settings.toml` does not exist yet, non-default settings from the store are written once; when it already exists, a named account whose stored `color_scheme` differs from the file migrates its `color_scheme` into `[accounts.<name>]` once.

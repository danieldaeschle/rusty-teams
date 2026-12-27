---
status: accepted
date: 2026-12-27
---

# ADR 0106: Appearance settings in one `settings.toml`

## Context

Every account (`--account <name>`) has a store of its own, so the theme had to be chosen in each of them, and nobody could keep it with their dotfiles ([#904](https://github.com/danieldaeschle/rusty-teams/issues/904)). Teams has nothing like it. The file stays on this computer and never reaches the Teams account.

## Decision

One file for all accounts: `rusty-teams/settings.toml` in the configuration folder of the system (`~/.config` on Linux, `%APPDATA%` on Windows, `~/Library/Application Support` on macOS), beside the folder `themes`. `RUSTY_TEAMS_SETTINGS_FILE` names another one. `--demo` and `--database` do not read it.

| Key | Values | When it is missing |
|---|---|---|
| `theme` | `system`, `light`, `dark`, `contrast` | `system` |
| `color_scheme` | the id of a built-in or own scheme | `rusty-teams` |
| `zoom` | whole percent from 50 to 400, taken to the nearest step | 100 |
| `font` | `system` or `teams` | `system` on Linux, `teams` elsewhere |
| `[accounts.<name>]` | `color_scheme` for this account alone. `accent` is reserved ([#726](https://github.com/danieldaeschle/rusty-teams/issues/726)) | the value at the top |

- **The names are those of `teams setting`**, so there is one word for each value.
- **Defaults are left out.** A key that is in the file stays there with its comments when it goes back to the default.
- **Colours belong to an account.** An account with a name always writes to its own table, the one without a name to the top. All other values count for all accounts.
- **Changes** read the file again first and touch one value. They go to a new file that replaces the old one, with the same permissions. A link stays a link. Where the folder takes no new file, the old one is written in place.
- **Edits by hand** count at once. Only a change of this file does, not of another one in the folder.
- **First start:** without a file, the settings of the account that starts first are written. Each further account adds its colours once, when they were chosen in the app.
- **What goes wrong is shown on the settings page:** an invalid value falls back to the default and is named. A file that cannot be parsed is never written, and the last settings stay in use. With a file that cannot be written, a change lasts until the restart. Unknown keys are ignored, so an older version can read a newer file.

## Consequences

- The format cannot change any more without a migration.
- Two accounts that change something within the same milliseconds can lose one of the two changes. The time between reading and replacing is that short, so there is no lock.

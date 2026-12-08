---
status: accepted
date: 2026-12-08
superseded-by:
---

# ADR 0032: The data folder is named RustyTeams

## Context

The data folders still carry the old product name `ms-teams-linux` (`%LOCALAPPDATA%\ms-teams-linux` on Windows, plus `%APPDATA%\ms-teams-linux` where the CLI wrote its database, `~/.local/share/ms-teams-linux` and `~/.cache/ms-teams-linux` on Linux, `~/Library/Application Support/ms-teams-linux` on macOS). Help shows these paths, so users see a name the product no longer has. ADR 0013 kept the name so existing installs keep working.

## Decision

- The folder name is `RustyTeams`, `RustyTeams-<account>` for a named account (ADR 0030). `directories` lowercases it on Linux (`~/.local/share/rustyteams`). `rusty-teams` is taken on Linux: it is the install folder (`~/.local/share/rusty-teams`) and the prefix of the sign-in browser profiles, so an account named `chrome` would land in `rusty-teams-chrome`. This replaces the "no rename" line of ADR 0013; the rest of 0013 stands.
- At start, before any path is used, `store::account::move_legacy_folders` renames the old folders of the running account to the new name: the local data folder first, then the roaming data and cache folders where they are separate. An existing new folder is never overwritten.
- The move runs only when no other instance of the account runs (the single-instance socket on Linux and macOS, the named pipe on Windows) and the start is not an update relaunch. A folder that cannot move (a process still holds a file in it, or the new name is on another file system) keeps the old name for that run; the next start tries again. Until then every path resolves to the old folder. Failures are written to the diagnostics log.
- A cache or roaming folder that cannot move is built again under the new name; the old one stays and each start notes it in the diagnostics log. The same holds when both names exist (an upgrade after a downgrade): the new folder wins and the old one is logged.
- Known limit: the CLI and dev examples do not take the single-instance lock. On Linux and macOS a start while one of them holds the old database can move the folder under it.

## Consequences

- Existing installs keep their sign-in, cache and settings after the first start of this version.
- A downgrade to a version before this one finds no `ms-teams-linux` folder and starts signed out.
- The Linux install folder and sign-in browser profiles (`rusty-teams`, `rusty-teams-chrome`, `rusty-teams-firefox`) keep their names and do not move.

---
status: accepted
date: 2026-12-27
---

# ADR 0105: The `teams` command reads while the app is closed

## Context

[ADR 0096](0096-the-teams-command.md) said that the command does nothing while the app is closed. It rejected opening the database, because such a command would know nothing about the access rules. The plan in [#1236](https://github.com/danieldaeschle/rusty-teams/issues/1236) asks for reading without the app.

## Decision

This replaces these two points of ADR 0096. The rest stays.

- When the app does not answer, commands that only read stored data are answered in the program of the command. It runs the same functions as the server of the app, with the same settings, so there is one place for the rules.
- The database is opened for reading only. No migration runs: a newer `teams` beside an older app must not change a schema that only goes forward. With an older or newer schema the command ends with a message.
- The commands are on a list. Whatever writes, or needs Teams, ends with exit code 3 as before.
- Old data must not look new: one line on the error output, and `"offline": true` in `json`.

## Consequences

- A script that waited for exit code 3 to notice a closed app has to look at `teams app status` or at `offline`.
- `mcp` depends on `teams-core`, so that both programs read a message with the same function.

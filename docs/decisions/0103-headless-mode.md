---
status: accepted
date: 2026-12-27
superseded-by:
---

# ADR 0103: Running without a window (`--no-window`)

## Context

Users want to keep Rusty Teams' session, sync, and local MCP server running on an always-on machine or server without opening a GUI window ([#690](https://github.com/danieldaeschle/rusty-teams/issues/690)).

## Decision

`teams --no-window` starts the same application process with a headless platform (`current_platform(true)`), skips creating any main window, and keeps the session, sync engine, and MCP server running.

- **Same rights, no unanswerable reviews:** The settings policy from the account's store still applies, but anything that requires a review card in the UI is refused immediately with a clear error (even when "Review before sending" is off).
- **One process per account:** Starting `--no-window` while a windowed instance runs for the same account exits with a message, and starting a windowed instance while `--no-window` runs exits with a message.
- **No silent browser sign-in:** When the session expires or is signed out, `--no-window` never opens a sign-in browser on its own; `teams app status` reports `signed_in: false` and exits with code 3.

## Consequences

- Agents and scripts can read and send non-reviewed messages while no window is open, without bypassing review rules.
- Re-signing in requires quitting the `--no-window` process and starting the app normally with a window.

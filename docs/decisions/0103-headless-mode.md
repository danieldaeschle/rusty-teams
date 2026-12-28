---
status: accepted
date: 2026-12-27
---

# ADR 0103: Running without a window (`--no-window`)

## Context

Some people want the session, the sync and the local MCP server on a computer that is always on, also one without a screen ([#690](https://github.com/danieldaeschle/rusty-teams/issues/690)).

## Decision

`teams --no-window` starts the same program without a main window. It needs no X11 and no Wayland.

- **The same rights, and nothing that nobody can answer.** The access rules of the settings hold. What would need a confirmation is refused at once, also when "Review before sending" is off. So is what only makes sense with a window, such as `app open`, joining a call or starting an agent. The command ends with exit code 3.
- **Nobody is there.** The process does not register for calls, so it neither rings nor answers, and it never counts as activity, so it does not keep the status at "Available".
- **No sign-in window.** The browser is never opened for signing in. When Teams wants a new sign-in, `teams app status` says `signed_in: false` and ends with code 3.
- **One process per account.** `--no-window` ends with a message while the app runs. A start with a window ends with a message while this one runs, on the screen, because an icon has no terminal.
- **No updates and no notifications by itself.** Both belong to somebody who sees them.

## Consequences

- Sign in once with a window before, on the same computer and account.
- Changes to the notification settings by the command are saved, and count in the next start with a window.

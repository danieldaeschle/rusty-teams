---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0045: A Chromium sign-in browser talks DevTools over a pipe

## Context

On Linux and macOS the app drives its hidden sign-in browser over the DevTools protocol (ADR 0003). Chromium was started with `--remote-debugging-port`, a TCP listener on loopback without authentication. Any program on the computer, run by this user or by another one, could connect to it and control the signed-in Teams page: read its token cache, read chats, act as the user.

The options were: keep the port and check who connects (Chromium has no such check), pick a random port (it can still be found), or `--remote-debugging-pipe`, where Chromium reads commands from descriptor 3 and writes to descriptor 4 that only the starting process holds.

## Decision

Chromium on Linux and macOS starts with `--remote-debugging-pipe`. The app holds one pipe per browser. Tabs are reached through flat sessions on it (`Target.attachToTarget` with `flatten`), for the session, parking and the identity broker's sign-in interception alike.

The port stays where a pipe is not possible, and the setting says so:

- Firefox-family browsers: WebDriver BiDi has no pipe transport. Firefox allows one session and refuses every other client while the app holds it, so only the moment between browser start and that session is open. The app picks a new random port at every start of the browser, also when it wakes the browser after it slept (ADR 0059), to make that moment harder to hit; a program that scans the ports can still find it.
- WSL, which starts a Windows browser that cannot inherit Unix descriptors.
- `TEAMS_DEBUG_PORT=1` (or a port number): developer tools that attach to the port (`scripts/*.mjs`). Every account and context then gets the same port, so a second browser fails with `PortTaken`. That is expected for this opt-in.

`--endpoint` keeps connecting to a browser the user started on a port themselves.

## Consequences

- No debugging listener for the default setup, so another program on the computer can no longer take over the Teams session.
- Chromium quits when its pipe closes. The browser no longer outlives the app: a restart after a crash loads the Teams page again. Sign-in survives, since the profile keeps the session on disk.
- A browser an earlier version left running on the profile is stopped at the next launch or stop.
- Two accounts side by side (ADR 0030) need no ports on the pipe.
- A Flatpak-packaged browser that drops the inherited descriptors fails to start with its own error; there is no silent fall back to a port.

---
status: proposed
date: 2026-12-01
---

# ADR 0029: Sign out removes the account from the device on the next start

## Context

Teams has "Sign out" in the account menu. Rusty Teams had none: the only way out was to delete the sign-in browser profile and the cache by hand.

The session is the sign-in browser profile (ADR 0003): Chrome or Firefox on Linux and macOS, WebView2 on Windows. The account's chats, drafts and local settings are in the cache databases, one per org (ADR 0017). The running process holds all of them open, and the store, engine and views assume one account for the life of the process.

Options were: sign out inside the page (Teams' own sign-out or the Microsoft logout URL) and keep the files; swap the store and session under the running UI; or remove the files while nothing holds them, which means on the next start.

## Decision

- "Sign out" sits at the top right of the account card, where Teams has it. It asks first, because it also removes things only this device has (drafts, local settings).
- Confirming hangs up a call, removes the account's CalDAV passwords from the OS keyring, leaves a `sign-out-pending` marker in the data folder and restarts.
- The next start sees the marker before it opens the store, the org list or the sign-in browser. It stops a sign-in browser that is still running, then removes both browser profiles (`rusty-teams-chrome`, `rusty-teams-firefox`) and their mode files, the WebView2 folder on Windows, every org's cache database, `orgs.json`, and the image and banner caches. Then it starts like a first start and shows the sign-in.
- The marker is removed after one attempt, whatever failed. Failures go to the diagnostics log.

## Consequences

- One path for all three platforms, with no browser or WebView2 API that differs per OS.
- Removing the profile drops the Microsoft session cookies the same way Teams' sign-out does on the client. Refresh tokens are not revoked on the server; Teams does not revoke them either.
- App settings that live in the cache (theme, zoom, language, chat list options) go with the account. Logs, crash reports, call reports, sounds, call backgrounds and the sign-in browser choice stay.
- On Windows, WebView2 allows single sign-on with the OS primary account, so on a machine joined to the same tenant the next start may sign in to that account again without asking.
- A file that stays locked for 10 seconds stays on disk, and the next sign-in may then see it. A second sign-out removes it.
- In demo mode, Sign out only shows a notice.

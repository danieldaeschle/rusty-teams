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
- Confirming hangs up a call, leaves a `sign-out-pending` marker in the data folder and restarts.
- The next start sees the marker before it opens the store, the org list or the sign-in browser, and removes the account in this order:
  1. It ends the session. On Linux and macOS it stops a sign-in browser that is still running, killing it when it does not close. On Windows it renames the WebView2 folders of both contexts (`WebView2.removing`), all or none, which Windows refuses while a file in them is open. When this fails, nothing is removed, because the session would sign the app back in without its local data.
  2. It reads the CalDAV accounts of every org cache and removes their passwords from the OS keyring.
  3. It removes every org's cache database, `orgs.json`, the image and banner caches, and what held the session: both browser profiles (`rusty-teams-chrome`, `rusty-teams-firefox`) with their mode and MCAS files, or the renamed WebView2 folders. Then it starts like a first start with the sign-in.
- When the session does not end or a file cannot be removed within 10 seconds, the marker stays, the window says the sign-out did not finish, and the next start tries again, for at most three starts. When only a renamed WebView2 folder is left, the next starts remove that folder alone, so a sign-in made since then stays. Failures go to the diagnostics log.
- The cold-start prompt asks for a narrower sign-out when another work email than the signed-in account's was typed. It keeps the personal context and then signs in with the typed email ([ADR 0031](0031-teams-free-path.md)).
- Since 2026-12-23 a personal email that starts in the work window asks for it too (ADR 0031).
- Sign out is refused with a notice in demo mode and when the app runs with `--database` or `--endpoint`, whose cache or browser it does not own.

## Consequences

- One path for all three platforms, with no browser or WebView2 API that differs per OS.
- Removing the profile drops the Microsoft session cookies the same way Teams' sign-out does on the client. Refresh tokens are not revoked on the server; Teams does not revoke them either.
- App settings that live in the cache (theme, zoom, language, chat list options) go with the account. Logs, crash reports, call reports, sounds, call backgrounds, the sign-in browser choice and the Google OAuth client secret (an app setting, not an account) stay.
- On Windows, WebView2 allows single sign-on with the OS primary account, so on a machine joined to the same tenant the next start may sign in to that account again without asking.
- A file that stays locked is retried on the next starts; until then the app may still show what is left of the old account.
- The account's port is the one the rest of the browser code picks (ADR 0030), so a browser of another profile on 9222 is no longer stopped. Where the owner of the port cannot be told, a browser there that does not close within 4 seconds is killed, even one the user started with that port.
- CalDAV accounts are read by opening each cache, which migrates it first. A cache from a newer app version does not open, and its passwords stay in the keyring, as they do when the keyring does not answer within 5 seconds.

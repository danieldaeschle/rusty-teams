---
status: proposed
date: 2026-12-17
superseded-by:
---

# ADR 0050: The Firefox profile exempts the Teams sites from tracking protection

## Context

A Teams web token lasts 24 hours. MSAL renews it in a hidden `login.microsoftonline.com` frame inside the Teams page. With Enhanced Tracking Protection on (the default, and `strict` in LibreWolf), the frame runs under Firefox's third-party cookie restrictions, answers `interaction_required`, and the app asks for sign-in again every day ([#297](https://github.com/danieldaeschle/rusty-teams/issues/297) for the same case in Brave). Adding `teams.cloud.microsoft` under Settings > Privacy & Security > Enhanced Tracking Protection > Manage Exceptions fixes it.

The options were:

- `network.cookie.cookieBehavior` in `user.js`. It lifts the restrictions for every site, and when the profile has a tracking protection category set (LibreWolf sets `strict`), Firefox sets the cookie prefs back to that category on start (`ContentBlockingPrefs.updateCBCategory`), so the pref does not stick.
- `privacy.restrict3rdpartystorage.skip_list` with `*,https://login.microsoftonline.com`. It is narrower: only that frame's storage is exempt. Mozilla used the same entry until Firefox 118. Nobody has confirmed it fixes the renewal, and the login flow also loads other Microsoft hosts; the site exception is what fixed it.
- `permissions.manager.defaultsUrl` pointing at a file with the exception. LibreWolf's autoconfig, read after `user.js`, sets it to an empty string, so it does nothing there, and it replaces Firefox's own default permissions.
- Writing the exception into the profile's `permissions.sqlite` before the browser starts, the rows the Manage Exceptions dialog writes.

## Decision

Before it starts Firefox, the app adds a `trackingprotection` allow row that never expires to `permissions.sqlite` for the sites of the apps that launch opens: `teams.cloud.microsoft` and `teams.microsoft.com` with their MCAS proxy hosts for a work session, `teams.live.com` for a personal one. Rows already there stay as they are. A new profile gets Firefox's own `moz_perms` and `moz_hosts` tables at schema version 12, which Firefox upgrades on start. A database Firefox made in another shape is left alone.

## Consequences

- The exception holds whatever tracking protection category the profile has, so it does not depend on prefs that Zen or LibreWolf set differently.
- Tracking protection is off for the Teams pages in the app's profile only, as with the manual exception. Other sites keep it.
- If the user removes the exception by hand, the next start adds it again. The profile belongs to the app.
- The rows look like exceptions the user added by hand, so the app never removes them, and going back to an older app version keeps them. Removing them in Firefox's Manage Exceptions dialog undoes it.
- The app writes the rows right before it starts Firefox on its profile. On Linux and macOS a Firefox still running there keeps the database locked: the app logs a warning and adds the rows at the next launch.
- If the narrower skip list is confirmed to fix the renewal, it can replace this with one `user.js` line.

## Update 2026-12-25: Chromium browsers

Brave blocks the same frame ([#1533](https://github.com/danieldaeschle/rusty-teams/issues/1533)). Tested with Brave and Brave Origin 1.104.28 and a local server in place of both hosts: without an entry the frame gets no cookie, with it the frame gets it. Before the app starts a Chromium browser, it adds the entry "Sites allowed to use third-party cookies" would write to `Default/Preferences` of its own profile. The entry names the Microsoft sign-in site and the Teams page, so nothing else changes and Shields stays on. An entry already there stays as it is. On WSL the profile is a Windows path and gets no entry.

---
status: proposed
date: 2026-11-29
superseded-by: 0133 (for accounts added in the app)
---

# ADR 0030: Accounts run side by side, one process per account

## Context

One person can have two Microsoft accounts, for example an employer and a client. Teams on the web handles that with a second browser profile. Rusty Teams could run only one account: the single-instance lock, the data folder, the sign-in browser profile and its debug port were all fixed names, so a second start just focused the first window.

Options were: several accounts inside one process (like guest orgs, ADR 0017), or one process per account. One process per account needs no change to the store, engine or views, which all assume one account for the process.

## Decision

- `teams --account <name>` (or `--account=<name>`) starts an instance for that account. The name is 1 to 32 characters from `a-z`, `0-9`, `-` and `_`, because it ends up in folder, socket and window class names. An invalid name or an unknown argument exits with code 2 instead of opening the default account. Without the flag every name, path and port stays as it was, so existing installs keep their data (the data folder name itself changed later, ADR 0032; the default port gained fallbacks, below).
- `store::account` holds the account for the process and suffixes names with `-<name>`. It is selected first thing in `main`; selecting it after anything has read it fails. Every folder that came from `ProjectDirs` goes through it: cache database, logs, crash data, images, sounds, the font list, call backgrounds and reports, agent MCP config and `orgs.json`. The folders are siblings (`RustyTeams-work`, ADR 0032), not nested, so a support bundle of one account never contains another.
- Per account as well: the single-instance socket or pipe, the sign-in browser profile (`rusty-teams-chrome-work`, `rusty-teams-firefox-work`), the Google OAuth client secret in the keyring, the Linux window `app_id`, the tray id, the autostart entry and the name shown in window titles, tray, toasts and the version tooltip (`Rusty Teams (work)`). The in-app title bar shows the account as a pill next to the app name, beside the Demo / Read-only pill.
- The sign-in browser's debug port is one of eight consecutive ports from `9222 + 1 + FNV-1a(name) % 1000`, never the default account's 9222. At start the instance takes the one where a browser with its own profile already runs, else the first free one. A port is this account's when the process listening on it holds the account's browser profile, the same check the default account makes for 9222. A browser of another profile is never adopted, driven, closed or killed. The order is stable, so a restarted instance finds the browser it left running without stored state. The default account keeps 9222 and falls back to the seven ports below it (9221 down to 9215) only when a browser of another profile holds 9222, such as the user's Chrome with remote debugging on. It takes its own browser where it already runs on one of them, else the first free one; a listener there whose owner cannot be told is never adopted. Accounts only use ports above 9222.
- Shared on purpose: the sign-in browser choice (which browser executable to use is a machine preference), the installed binary with its menu entry and the updates staged beside it.
- Restarts keep the account: autostart writes `--account <name>` into its command, the install relaunch passes it, and the other restarts already pass all arguments through.

## Consequences

- Two accounts run at the same time, each with its own window, tray icon and toasts. `teams --account work --join <url>` reaches the work instance.
- Names that hash alike (about 1 in 1000 per pair) share their probe order: the second account moves to the next free port. The port is chosen once at start: if another account takes it while this account's browser is down, this account reports the port as taken until it restarts.
- The owner of a port can be told on Linux and macOS: for Chromium by the pid in its profile lock, for Firefox by the `--profile` argument in its command line. On Windows, WSL, without `ss` or `lsof`, or when the command line cannot be read, it cannot: a listener on one of the account's ports (9222 for the default account) is taken as the account's browser, so another service on that port keeps the account from signing in.
- The sign-in browser choice is shared. When it changes while an account's browser keeps running (after a crash or a stop that timed out), the account does not recognise that browser as its own, and it keeps its port until it exits.
- The MCP server keeps one default port and one entry name (`teams`) in the agent CLIs' config. A second account with MCP on reports the port as in use and needs its own port in Settings > MCP and CLI; installing it into an agent CLI replaces the first account's entry.
- On Wayland an account window has an `app_id` without a matching desktop file, so docks may show a generic icon. There is no menu entry per account.
- KDE toasts keep the `desktop-entry` hint `rusty-teams`, since there is no desktop file per account, so the desktop attributes both accounts' toasts to that one entry.
- On Windows the update staged beside the shared binary is swapped in by whichever account restarts first. The other keeps the old binary until it restarts, and the old binary it runs cannot be removed until then. Not tested on Windows.
- `--demo --account <name>` still creates `RustyTeams-<name>` folders for logs and the font cache, like `--demo` does for the default account.

---
status: proposed
date: 2026-11-29
---

# ADR 0026: Accounts run side by side, one process per account

## Context

One person can have two Microsoft accounts, for example an employer and a client. Teams on the web handles that with a second browser profile. Rusty Teams could run only one account: the single-instance lock, the data folder, the sign-in browser profile and its debug port were all fixed names, so a second start just focused the first window.

Options were: several accounts inside one process (like guest orgs, ADR 0017), or one process per account. One process per account needs no change to the store, engine or views, which all assume one account for the process.

## Decision

- `teams --account <name>` starts an instance for that account. The name is 1 to 32 characters from `a-z`, `0-9`, `-` and `_`, because it ends up in folder, socket and window class names. Without the flag every name, path and port stays as it was, so existing installs keep their data.
- `store::account` holds the account for the process and suffixes names with `-<name>`. Every folder that came from `ProjectDirs` goes through it: cache database, logs, crash data, images, sounds, the font list, call backgrounds and reports, agent MCP config and `orgs.json`. The folders are siblings (`ms-teams-linux-work`), not nested, so a support bundle of one account never contains another.
- Per account as well: the single-instance socket or pipe, the sign-in browser profile (`rusty-teams-chrome-work`, `rusty-teams-firefox-work`), the Google OAuth client secret in the keyring, the Linux window `app_id`, the tray id, the autostart entry and the name shown in window titles, tray and toasts (`Rusty Teams (work)`).
- The sign-in browser's debug port is `9222 + 1 + FNV-1a(name) % 1000`. It is stable, so a restarted instance finds the browser it left running, and needs no stored state.
- Shared on purpose: the sign-in browser choice (which browser executable to use is a machine preference), the installed binary with its menu entry and the updates staged beside it.
- Restarts keep the account: autostart writes `--account <name>` into its command, the install relaunch passes it, and the other restarts already pass all arguments through.

## Consequences

- Two accounts run at the same time, each with its own window, tray icon and toasts. `teams --account work --join <url>` reaches the work instance.
- Two accounts can still get the same debug port (about 1 in 1000 per pair). Letting the browser pick a port and reading it back would remove that, at the cost of a change in the browser crate.
- The MCP server keeps one default port and one entry name (`teams`) in the agent CLIs' config. A second account with MCP on reports the port as in use and needs its own port in Settings > MCP; installing it into an agent CLI replaces the first account's entry.
- On Wayland an account window has an `app_id` without a matching desktop file, so docks may show a generic icon. There is no menu entry per account.
- The in-app title bar does not show the account: Teams has no such element.

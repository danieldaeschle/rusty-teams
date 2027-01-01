---
status: accepted
date: 2026-12-30
supersedes: 0030 (for accounts added in the app)
---

# ADR 0133: One window for several accounts

## Context

ADR 0030 runs every account as a process of its own. Teams for desktop shows several accounts in one window: the profile menu lists them, a click switches, "Add another account" adds one, and notifications come from all of them. #395 asks for that. A guest org already has an engine, a cache and a state of its own in the same process (ADR 0041), so an account can be loaded the same way.

The base for this was the work of Chris Kruining (@chris-kruining) and Marco De Nittis (@mdnmdn) in #1261, and the reviews there.

## Decision

- The default start keeps a list of accounts in `accounts.json` in the default account's data folder: the folders of ADR 0030 in the order of the menu, and the account shown last. Every one of them is loaded at start, with its own session, sign-in browser, cache and presence.
- "Add another account" in the profile menu takes the first free folder `account-2`, `account-3`, ... and opens the sign-in there. A folder that exists is never taken: its logs or its session are somebody else's.
- `--account <name>` stays as it is, a process for that account alone, except for an account on the list. That one belongs to the default process, which then shows it: one cache is never open in two processes.
- `--database`, a browser of the user's own (`--endpoint`, `--chrome-approval`) and `--no-window` run one account, as before.
- The theme, devices, shortcuts, notification switches and the other settings of the app live in the first account's cache, as they do for guest orgs. Each account has agent access of its own, see ADR 0146; the agents that the app starts itself work with the first account only.
- Rings, meeting reminders, messages, the badge and mention sounds come from every account. Mutes, sounds, presence and a notification's quiet rules are the ones of the account it is for. A pause of notifications, also the weekly one, is a setting of the app and counts for every account. The tray and the taskbar menu show the meetings of the account in the window.
- Signing out signs out the account in the window and restarts the app. The account then leaves the list, unless it is the only one or its files could not be removed. When it was the first one, the next account takes over the app's settings, but not what agents were allowed to do.
- Settings > Accounts and orgs lists every account with "Sign out", and each guest org with Teams' switch "Show this org in your org list and receive notifications". An org switched off is not in the profile menu and tells nothing; if it was loaded, its sync stops. The org in the window and one in a call cannot be switched off. The choice is in the account's `orgs.json`.
- With more than one org or account, the bottom of the app bar has Teams' button "Activity in other accounts and orgs". Its number and its list are Teams': unread chats, unread channels and new activity of every org that is neither in the window nor pinned. Up to three orgs can be pinned to the app bar. An entry opens its chat in a window of its own. Source: https://learn.microsoft.com/en-us/microsoftteams/activity-in-other-accounts-orgs and the Teams web scripts of 2026-12-24. A guest org that was not opened since the start shows its unread chats only.
- A list that cannot be read is set aside as `accounts.json.unreadable` and made again from the folders that hold a cache.

## Consequences

- One call at a time across all accounts; answering in one hangs up in the other.
- Each account keeps a sign-in browser on Linux and macOS, so two accounts need the memory of two.
- Accounts started as processes of their own before (`--account work`) are not moved to the list.

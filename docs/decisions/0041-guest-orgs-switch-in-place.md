---
status: proposed
date: 2026-12-14
superseded-by:
---

# ADR 0041: Guest orgs switch in place and stay loaded

Proposed to supersede ADR 0017.

## Context

ADR 0017 opened a guest org by restarting the app on that org's cache, and named that as a deviation: Teams switches orgs in place, keeps the others live, and keeps one set of settings for the app. #395 plans several accounts in one window; that needs the same thing for orgs first.

Options were: swap the store and engine under the one `AppState`, or give every org its own `AppState` and views and let the window show one of them. ADR 0017 already turned down the swap because every view holds the store, it would lose each org's scroll positions, and the accounts step of #395 needs several states side by side anyway.

## Decision

- The home org is always loaded first. A guest org gets its own `AppState`, views and cache (`cache-<tenant id>.sqlite3`) the first time it is shown, and its sync runs on the home org's session (`Session::in_tenant`, no second sign-in). It stays loaded until the app quits. The window's root (`MainRoot`) shows the shown org's `AppShell`; `LoadedOrgs` holds the orgs and which one is shown, and `orgs.json` remembers it for the next start.
- Orgs that have not been shown keep their watch (ADR 0017). A loaded org needs none: its watch stops when it opens.
- New chat messages of a loaded org the window does not show become full toasts that name the org, with quick reply and mark as read through that org. Toasts appear when they did before; quick reply is an addition (GUARDRAILS.md, "extras only additive").
- The account menu counts, for a loaded org, its unread chats; for a watched org, the chats with new messages since the start, as before.
- App settings live in the home org's cache and a guest org's cache reads them there (`Store::take_app_settings_from`): appearance, language and regional format, notifications, devices and the other call settings, window bounds, updates, MCP and agents, startup. New Teams keeps them in one place for all orgs (`app_settings.json` of the Windows client). Data of the org itself stays in its cache: chats, folders, collapsed sections, activity, speed dial and the sync state.
- One call at a time across orgs, the rule the app already keeps within one org. While one org holds a call, the others refuse to start a call or join a meeting, with a notice; answering a ring ends the other org's call first, as answering ends the running call within one org. Calls keep the home tenant's registration, so rings and meeting reminders come from the home org; the call windows and call sounds follow the org that holds the call.
- A guest org that Microsoft refuses (e.g. MFA there) and whose sign-in does not bring tokens stops: the window shows the home org and says so, and the org gets no watch until the user opens it again. The sign-in window flow of ADR 0017 is unchanged.

## Consequences

- Switching takes no restart, and switching back finds the org's chat, scroll position and drafts. The cost is one engine, realtime socket and presence link per org that was shown in this run, instead of one socket per org.
- Settings that a guest org's cache held before are no longer read; switching to that org shows the home org's settings.
- The per-org notification toggle of Teams ("Accounts and orgs") is not built; every org notifies.
- The refused-org flow ran in unit tests only, not against a real guest tenant. Its shared headless tab now also carries the home org's session while the guest org's sign-in is on screen.
- MCP agents, agent runs and the macOS menu stay with the home org: they read and act on its chats, also while a guest org is shown.
- A guest org still has no calendar and no Outlook (ADR 0017).

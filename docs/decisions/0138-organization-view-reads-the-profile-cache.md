---
status: proposed
date: 2026-12-31
superseded-by:
---

# ADR 0138: The Organization view reads the profile cache and follows the Teams card layout

## Context

Teams shows a person's place in the organization on the Organization tab of their profile card ([#2286](https://github.com/danieldaeschle/rusty-teams/issues/2286)). Rusty Teams already asks Graph for a profile with its manager and direct reports (`Graph::user_profile`) and keeps the result in `AppState::profiles`. Since the March 2026 Teams update, the tab draws the manager chain above the centered person, then a two-column "People reporting to" grid, and a "View profile" button on the focus card. Teams opens it from the profile card's org-chart icon and from 1:1 chats; new Teams has no Organization item in the account menu (clicking the name/email in the account menu opens the own profile card instead).

## Decision

- **Data:** the chart reads `PersonProfile::manager` and `PersonProfile::direct_reports` from the profile cache and loads the manager chain on demand. No new Graph endpoint; report count is shown when a person's profile is already loaded.
- **Shape:** a full-page view in the main window using the Teams Organization tab layout: collapsible manager chain, centered focus card with View profile and direct-report count, "People reporting to {name}" two-column cards, and "Show more reports". Clicking a card re-centers the chart; the search box finds another person.
- **Entry:** the org-chart icon in the profile card header (for others and yourself), and for yourself through your name or email in the account menu opening your profile card. No separate Organization item in the account menu.

## Consequences

- A manager chain deeper than two loads as it is browsed; deeper reports are one card click away.
- A person whose profile call fails keeps a Retry action instead of disappearing.
- "Also works with" collaborators from the Teams screenshot are left out until the app has a source for them.

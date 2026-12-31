---
status: proposed
date: 2026-12-31
superseded-by:
---

# ADR 0138: The Organization view reads the profile cache and follows the Teams card layout

## Context

Teams shows a person's place in the organization on the Organization tab of their profile card ([#2286](https://github.com/danieldaeschle/rusty-teams/issues/2286)). Rusty Teams already asks Graph for a profile with its manager and direct reports (`Graph::user_profile`) and keeps the result in `AppState::profiles`. Since the March 2026 Teams update, the tab draws the manager chain above the centered person, then a two-column "People reporting to" grid, and a "View profile" button on the focus card, with Back/Forward/Home for the session history. Teams opens it from the profile card's org-chart icon. Classic Teams had an Organization tab in 1:1 chats; new Teams removed it, so no 1:1 chat tab is built. Teams has no Organization item in the account menu; clicking the name or email there opens the own profile card instead.

## Decision

- **Data:** the chart reads `PersonProfile::manager` and `PersonProfile::direct_reports` from the profile cache and loads the manager chain on demand. No new Graph endpoint; report count is shown when a person's profile is already loaded.
- **Shape:** a full-page view in the main window using the Teams Organization tab layout: collapsible manager chain, centered focus card with View profile and direct-report count, "People reporting to {name}" two-column cards, "Show more reports", and session Back/Forward/Home navigation. Clicking a card re-centers the chart; the search box finds another person.
- **Entry:** the org-chart icon in the profile card header (for others and yourself), and for yourself through your name or email in the account menu opening your profile card. No separate Organization item in the account menu, and the icon is hidden where the org has no chart (Teams Free).

## Consequences

- A manager chain deeper than two loads as it is browsed; deeper reports are one card click away.
- A failed focus keeps a Retry action; a failed manager card is marked and opens the focus failure with Retry.
- The focus card shows the direct report count, not the overall report count of the Teams screenshot: overall counts need the whole subtree and one Graph request per person, so that line is left out until there is a cheaper source.
- "Also works with" collaborators from the Teams screenshot are left out until the app has a source for them.

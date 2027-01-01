---
status: accepted
date: 2027-01-01
superseded-by:
---

# ADR 0149: Apps of a meeting open beside the stage

## Context

Teams has "Apps" in the toolbar of a meeting. An app opens in the side panel, such as Polls ([#1917](https://github.com/danieldaeschle/rusty-teams/issues/1917)). Here you had to open the meeting in the browser for it.

## Decision

- **"Apps" lists the apps of the meeting's chat that have a page for the side panel.** The rule is the one of Teams: the app names the place `MeetingSidePanel`. Tabs that somebody added come first, then the pages that an app brings along.
- **On Windows the page opens in the side panel**, where the chat and the list of people stand too, and only one of them is open. On Linux, on macOS and in a guest organization the tab opens in the browser.
- **The page learns that it stands beside a meeting, and which one.** It signs in to its services as itself, as the apps in the app bar do (ADR 0148).
- **An app that the organization allows but nobody added yet is added with the first click**, without a question, as in Teams. Everybody in the meeting has it then. Before that, Polls only shows an error.
- **Without room in the toolbar the apps are in "More".**

## Consequences

- Adding any other app still happens in Teams: "Get more apps" opens the store in the browser.
- Left out for now: an app on the stage for everybody, the recent apps and the recommended ones in the list, and "Manage apps".
- A personal account has no "Apps", and neither does a meeting in a channel: its apps belong to the channel, which these requests do not know.

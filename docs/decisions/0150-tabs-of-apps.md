---
status: accepted
date: 2027-01-01
superseded-by:
---

# ADR 0150: An app becomes a tab of a chat after its own page asked what it shows

## Context

In Teams "+" beside the tabs of a chat offers websites and apps ([#1917](https://github.com/danieldaeschle/rusty-teams/issues/1917)). An app first shows a page of its own, for example to pick a plan. Here "+" only offered a website.

## Decision

- **"+" offers "Website" and the apps that can be a tab of a chat**: those of the chat and those that you have. The app says so with a configuration page for group chats.
- **The app's page is shown in the dialog, and "Save" stays grey until the page says that it is complete**, as in Teams. The tab gets the name that the page suggests, or else the one of the app.
- **An app that the chat does not have yet is added only after you press "Add".** Everybody in the chat has it then.
- **Only on Windows**, like the other app pages. On Linux, on macOS and in a guest organization "+" goes straight to the website.

## Consequences

- The tab itself still opens in the browser, like every other tab.
- Channels still offer only a website: their apps belong to the team, which needs other requests.
- Apps that neither the chat nor you have are not in the list. They are added in Teams.

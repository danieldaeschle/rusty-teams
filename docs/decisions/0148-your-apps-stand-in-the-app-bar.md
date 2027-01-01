---
status: accepted
date: 2027-01-01
superseded-by:
---

# ADR 0148: Your apps stand in the app bar

## Context

The app bar of Teams shows the apps you pinned between Chat, Teams and Calendar, and the others under "More apps" ([#1359](https://github.com/danieldaeschle/rusty-teams/issues/1359)). Ours had only the parts of Teams itself. An app is a web page of somebody else, and only Windows can show a web page inside our windows today.

## Decision

- **The bar shows the pinned apps in the order of the account.** Pinning, moving and unpinning is saved in the account, so Teams shows the same. It needs the permission of the admin, as in Teams.
- **"More apps" lists the other installed apps** with a search field: the last used ones first, then by name. Which ones were used last is kept on this computer.
- **On Windows the page of the app takes the place of the chats.** On Linux and macOS it opens in the browser.
- **A page that cannot work in our window opens in the browser.** Planner and Copilot need it: they ask for a sign-in to other Microsoft services, which we give to no app but Microsoft's whiteboard ([ADR 0147](0147-the-whiteboard-opens-inside-the-app-on-windows.md)).
- **An app that only has a bot opens the chat with it.** Without such a chat it opens in the browser.
- **"Agents" stays ours.** It has no place in the account, so an app moves past it.

## Consequences

- Left out for now: suggested apps, the other pages of an app with several, uninstalling, a window of its own, and dragging an app. An app moves with the menu.
- A guest org shows no apps. Teams has a fixed list there.

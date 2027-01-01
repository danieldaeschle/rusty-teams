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
- **"More apps" lists the other installed apps** with a search field: the last used ones first, then by name. Teams keeps which ones were used last for the account, so the order is the same on every device.
- **On Windows the page of the app takes the place of the chats.** On Linux and macOS it opens in the browser.
- **An app signs in to its services as itself, as in Teams.** Planner and Copilot need it ("Nested App Auth"). The page names its app, and Microsoft only gives it a token when the address of the page is registered for that app. We take the address from the web view, never from the page, and refuse a page that names Teams itself.
- **A page that cannot work in our window opens in the browser**, such as one where Microsoft has to ask you something first. Teams asks in a dialog of its own, which we do not have.
- **In a guest organization app pages open in the browser**, because our page would sign in to the home organization.
- **An app that only has a bot opens the chat with it.** Without such a chat it opens in the browser.
- **An app looks like the other entries: as large as they are, one colour, and filled when it is open.** The picture of the app is an outline. We cut off its margin, make its lines as wide as those of our symbols, and fill the same shape, also where its lines have small gaps, as those of Copilot. Why: the coloured icon that we showed at first changed completely with a click, and was larger than the symbols around it, which only fill in (Daniel, 2027-01-01). Teams web has code for both, the coloured icon and a tinted outline (`useOutlineIcon` in its app bar). We did not find out which one is switched on.
- **"Agents" stays ours.** It has no place in the account, so an app moves past it.

## Consequences

- Left out for now: suggested apps, the other pages of an app with several, uninstalling, a window of its own, and dragging an app. An app moves with the menu.
- A guest org shows no apps. Teams has a fixed list there.

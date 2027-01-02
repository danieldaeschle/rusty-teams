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
- **Without room in the toolbar the apps are in "More".** Only those that open at once are there.
- **Below them stand the other apps that the organization offers for meetings**, as in Teams, under "Optimized for meetings". The ones that you have yourself stand above, with those of the chat. An app on offer first shows what it is, and is added with "Add". Then its own page asks what the tab shows (ADR 0150), and the tab opens in the side panel. Only on Windows, like the page itself.
- **The list of offers is read once, when somebody first opens the menu.** An organization can have thousands of apps: the one where this was measured has 4631, which are 42 MB and take about 6 seconds. Only the ones for meetings are kept.
- **"Manage apps" lists what is installed in a chat**, in the menu of the chat and below the apps of a meeting, as in Teams. "Uninstall" asks first, because the app goes for everybody in the chat. Guests do not see it, and neither do chats with a bot, with one person outside, or with yourself. Apps that are only hidden or only allowed in the chat are not listed.
- **The last used apps come first**, as in Teams. The order is the one that Teams keeps for the account, so it is the same in "More apps" and on every device. Opening an app here notes it there too.
- **"Start sharing" below an app shows it to everybody**, as in Teams: only for apps whose page is made for the stage, and not for attendees. It uses the same session as the whiteboard. What somebody else shares stands on our stage too, on Windows. The address comes from whoever shares it, so the page only opens on the domains of an app that the chat or the user has: it can sign in to that app.

## Consequences

- An app that is not for meetings is still added in Teams: "Get more apps" opens the store in the browser.
- Left out for now: the SDK call with which an app puts itself on the stage (switched off in Teams web), an app without a page for the stage, which Teams shares as a window, and uploading or updating an app under "Manage apps". Its details open in the browser.
- A personal account has no "Apps", and neither does a meeting in a channel: its apps belong to the channel, which these requests do not know.

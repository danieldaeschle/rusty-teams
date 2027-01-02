---
status: proposed
date: 2026-12-31
superseded-by:
---

# ADR 0140: Which alerts go to the system on macOS and Windows

## Context

ADR 0015 sends all toasts to the desktop on Linux and left macOS for later. "Use system notifications" then came to macOS and Windows for chat messages only. Reminders, calendar changes and followed statuses still came as cards of the app beside them ([#515](https://github.com/danieldaeschle/rusty-teams/issues/515)).

## Decision

- With the setting on, these go to the system: chat messages, also those of orgs that are not loaded, message reminders, invitations and other calendar changes, and followed statuses.
- Ringing calls, meeting reminders and agent cards stay cards of the app: their buttons and the time they stay are not covered by the system alerts used here.
- The alert of a message from an org that is not loaded names the org, and a click switches to it. It has no Reply and no Mark as read, like its card.
- A new message replaces the alert of the last one in its chat. Reminders, calendar changes and statuses stay until they are clicked or their chat is opened. The alert of an org that is not loaded is replaced like other messages, but otherwise stays until it is clicked or its chat is opened here: nothing tells when the chat is read elsewhere.

## Consequences

- When macOS or Windows reports that an alert failed, the app shows its own card instead. Windows may not report an alert that the user blocked in its settings; nobody has checked that.

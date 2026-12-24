---
status: accepted
date: 2026-12-18
superseded-by:
---

# ADR 0084: Notifications inside the app window

## Context

Every notification card is a window of its own, and some compositors tile such windows like any other, so a new message can reshuffle the user's layout ([#847](https://github.com/danieldaeschle/rusty-teams/issues/847)).

## Decision

- A new setting, "Show notifications inside Rusty Teams only", keeps everything in the main window. Message toasts, ring cards and meeting reminders are drawn as an overlay in the chosen corner of the window, using the same views the popup windows use. No popup windows open and no desktop notifications are published.
- Sounds and the taskbar flash still work. It is off by default. "Turn off all notifications" ([ADR 0076](0076-turn-off-all-notifications.md)) wins over it.

- The cards block clicks to the chat below them. When the stack is taller than the window, message cards are dropped first (the newest of them), then the "hide all" pill; call cards are the last to go.

## Consequences

- The cards are only seen while the main window is on screen. When it is hidden to the tray or minimised, there is no popup, only the sound and flash.
- Desktop banners published before the setting was turned on are left to the notification center, like any banner that has timed out.

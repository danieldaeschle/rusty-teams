---
status: proposed
date: 2026-12-18
superseded-by:
---

# ADR 0051: Hide the floating mini-call window until the call is restored

## Context

When the call stage window is minimized during an active call, `CallWindows` opens the floating mini-call overlay (`MiniWindowView`). Previously its hover bar only offered Mute, Camera, Back to call, and Leave, leaving no way to clear the overlay from the screen without leaving or re-expanding the call. The options were: (a) collapse the overlay to a smaller pill, or (b) hide it for the current minimize cycle.

## Decision

Add a top-right close button (`IconName::Close`, revealed on hover) to the mini-call window that sets `mini_hidden_call` on `CallWindows` and closes the mini overlay without leaving the call or restoring the call stage window. Restoring the call stage window, ending or replacing the call, switching `AppState`, or switching to speaker-only view from the share gallery resets `mini_hidden_call` so the mini overlay reappears on the next minimize.

## Consequences

Users can clear the floating mini-call overlay whenever it blocks content and still return to the call via the dock/taskbar or main window. We are not adding a separate collapsed pill or persistent setting to disable the mini overlay permanently.

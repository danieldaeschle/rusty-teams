---
status: accepted
date: 2026-12-21
---

# ADR 0056: macOS toasts use Notification Center

## Context

ADR 0015 left macOS stubbed and ADR 0020 deferred Notification Center until the shared desktop policy existed. It does now: Linux publishes `BusNotification`s from one policy layer (`desktop_payload`, `desktop_history`, `desktop_targets`). On macOS the GPUI toast popups cannot be placed (the platform hooks are stubs), so messages only showed inside the app.

## Decision

On macOS, message, ring and meeting toasts go through `UNUserNotificationCenter`. The module has the same surface as the Linux one (`DesktopNotifications`, `BusNotification`, `NotificationEvent`) and the notification center shares the same code path, behind the `desktop_toasts` cfg (Linux and macOS).

- One banner per chat: the identifier is the replace key, so a newer message replaces the old banner.
- Buttons come from categories built from the payload's actions. Reply is a text-input action.
- The app keeps playing its own tones and asks macOS for no sound.
- A ring or reminder is the banner alone, with Accept / Decline / Join / Snooze buttons. No call card opens beside it.
- The permission is asked on first start. While the question is open, the latest set is held and published once it is granted. If it is refused, `failed()` is true and the app draws its own cards, as without a notification daemon on Linux.
- A binary outside an `.app` bundle (`cargo run`) gets no notification center (the system aborts there) and keeps its own cards.

## Consequences

- Banner timing, grouping, Focus and Do Not Disturb belong to macOS. The user picks Banners or Alerts in System Settings > Notifications.
- Time Sensitive and Critical levels need entitlements this build does not have, so a ring banner is not guaranteed to break through a Focus.

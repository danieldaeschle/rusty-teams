---
status: proposed
date: 2026-12-14
---

# ADR 0043: macOS desktop toasts use UserNotifications

## Context

ADR 0015 routes Linux message toasts through `org.freedesktop.Notifications` while leaving macOS stubbed. ADR 0020 defers macOS Notification Center until the shared desktop-notification policy from Linux is in place. That shared policy (`desktop_payload`, `desktop_history`, `desktop_targets`) now exists, and macOS still falls back to application-drawn GPUI popup windows.

## Decision

On macOS, message toasts go through Apple's `UNUserNotificationCenter` (`objc2-user-notifications`), sharing the same `DesktopNotifications` interface, show/hide policy, per-conversation replacement, read-chat withdrawal (ADR 0026), and post-expiry click routing as Linux.

- The app keeps playing its own notification and ring tones via `rodio` and requests `Alert | Badge` authorization without `Sound` (and presents `Banner | List` without `Sound`).
- Clicking a notification opens the relevant chat or message and activates the app; `Mark as read` and inline `Reply` run as background `UNNotificationAction` / `UNTextInputNotificationAction` actions.
- Incoming call and meeting alerts stay on the app's floating cards (`sync_ring_cards`) and are not duplicated in Notification Center.
- `UNUserNotificationCenter::currentNotificationCenter()` throws an Objective-C exception outside a `.app` bundle. When the process is not running from a `.app` bundle with a `CFBundleIdentifier` (for example during `cargo run`), the backend logs once and returns `None`, falling back to the app's own toast windows.
- If the user denies macOS notification permission (either at the initial prompt or later in System Settings, re-checked via `getNotificationSettingsWithCompletionHandler` when the app becomes active), `DesktopNotifications::failed()` returns `true` and `NotificationCenter` falls back to the app's own toast windows so alerts are not silently lost. Re-enabling notifications in System Settings resumes native Notification Center alerts on the next window activation without restarting.

## Platform limitations

- **Focus / Do not disturb:** macOS does not expose a public API to query Focus state, so `platform::system_quiet()` remains `false`. Notification Center suppresses banners during Focus automatically, while app-played `rodio` audio follows Teams Do not disturb and notification settings.
- **Urgent interruption level:** Urgent messages request `UNNotificationInterruptionLevel::TimeSensitive`, which macOS degrades to `Active` unless the bundle is signed with the `com.apple.developer.usernotifications.time-sensitive` entitlement.
- **Banner duration:** `UNNotificationRequest` does not accept per-notification timeouts; macOS System Settings controls banner persistence.
- **Bundle requirement:** Native macOS notifications require running the `.app` bundle (`scripts/build-macos.sh`), not a bare Mach-O binary.

## Consequences

- macOS users get native Notification Center banners, Notification Center history, inline replies, mark-as-read actions, and read-chat withdrawal without duplicate in-app message popups.
- Denying macOS notification permission falls back to in-app toasts instead of dropping alerts.
- `cargo run` and `cargo test` continue to work without crashing outside a `.app` bundle.

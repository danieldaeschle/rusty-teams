---
status: proposed
date: 2026-12-17
superseded-by:
---

# ADR 0076: A switch to turn off all notifications

## Context

Notifications had a timed pause and many per-kind switches, but no single switch that turns all of them off ([#846](https://github.com/danieldaeschle/rusty-teams/issues/846)).

## Decision

- A new notification setting, "Turn off all notifications", silences everything the notification center would present: message, agent, status and own-feature toasts, desktop notifications, sounds, incoming-call ring cards and ringtones, meeting reminders and chimes (including the chime for someone entering a meeting lobby), and the taskbar flash.
- It is local to this app, stored with the other notification settings, and off by default. Unread badges and the tray stay. It is separate from the timed pause, and turning it on closes what is on screen, stops a ringtone that is playing and stops a taskbar flash that is under way.
- Not covered, on purpose: the tones of a call the user is in (joined, left, ringback), the bubbles that show chat messages in a call window, and what the user asks for with a button ("Send test" and the sound previews).

## Consequences

- With the switch on, an incoming call does not ring, flash or show a card. It stays visible as a quiet banner under the title bar of the main window with Decline and Accept, so the user can still answer it while looking at the app. Nothing tells a user who is not looking at the window. This is deliberate ("completely"), but it is the sharpest edge of the setting.
- The switch stops new output at once, but it cannot recall what was already handed on: a sound that is loading, or a desktop notification the Linux worker is already sending, can still appear in the instant the switch is turned on. Withdrawing the notifications already on screen, and the message notifications the Linux worker still keeps in the desktop's history, follows right after. A history entry the desktop refuses to close is kept and retried the next time the switch is turned on, and is still withdrawn when its conversation is read; it no longer acts on a click. The clearing pass gives up after two failed closes in a row or ten seconds, and reads the desktop's close signals as it goes so a long history is not left unanswered. Only the newest 200 history entries are tracked, so older ones are left to the desktop. Closing that window would need cancellation inside the shared sound cache and the desktop worker, which this change leaves alone.
- The switch is saved like every other notification setting: a failed write is not reported, and a desktop banner the desktop refuses to close, or one still open when the app quits right after the switch is turned on (the worker exits at once and does not apply a batch still queued), stays until the desktop expires it. Those are the existing behaviors for settings and dismissals; the switch does not add its own handling for them.

---
status: proposed
date: 2026-12-10
---

# ADR 0037: On Linux a call follows the system microphone switch

## Context

A laptop's mic-mute key does not reach the app as a key. The desktop takes it and flips the mute switch of the default source in PulseAudio or PipeWire. A call that ignores the switch shows "unmuted" while nobody hears the user, and the key that mutes every other app does nothing visible here. The report behind this change says Teams in the browser follows the key; there is no Microsoft documentation for it, so the behaviour here is an extra, not a copy.

Options were: bind the key in the app (the desktop already owns it), keep both switches in step in both directions (the call's mute button would then mute the microphone for every other app), or follow the system switch one way.

## Decision

While a call runs, a watcher reads the mute switch of the default source and the call follows it one way:

- The switch going on mutes the call.
- The switch going off unmutes the call only when the switch was what muted it. A call the user muted with the call's own button, or that push-to-talk muted, stays muted.
- The first reading of a call and a change of the default microphone only mute. Nobody pressed anything then.
- Listen-only and audio-off calls are never unmuted.
- The call's mute button does not touch the system switch.

No setting: the switch already silences the microphone, so following it only makes the call show what is true.

## Consequences

- The key's LED shows the system switch, not the call's mute state.
- The watcher follows the default source. With another microphone chosen in the call settings, the key still acts on the default one, because that is what the desktop mutes.
- Unmuting in the call while the system switch is on shows "unmuted" with a silent microphone, as before.
- A prejoin choice of "microphone on" is sent after the first reading and can leave the call shown unmuted while the switch is on.
- Demo calls and tests do not start the watcher.
- Linux only. Windows and macOS have no watcher.

---
status: proposed
date: 2026-12-21
---

# ADR 0065: On Windows a call follows the mute button of a USB headset

## Context

USB headsets and speakerphones with call controls expose a HID Telephony collection (usage page 0x0B, usage Headset 0x05). Teams on Windows syncs with it: pressing the device's mute button mutes the call in Teams. Rusty Teams ignored the collection, so a device-side mute left the call showing "unmuted" while the device had silenced the microphone.

Options were: follow the Windows endpoint mute switch (devices that mute in hardware never flip it), read the HID Phone Mute button, or implement vendor protocols (Jabra, Poly, EPOS) per brand.

## Decision

While a call runs, a watcher opens the Telephony Headset collection (0x0B/0x05) of the device that holds the call's microphone, matched by the container id that the HID interface and the audio endpoint share. It follows the device one way:

- Phone Mute (0x2F) is a one-shot control: each press toggles the call's mute through the same path as the mute button in the call window. Presses closer than 250 ms count once.
- The Off-Hook (0x17) and Mute (0x09) LEDs are written best effort while the call runs and switched off when it ends.
- Each call has a watch of its own. A press read during a consult call is dropped when the other call comes back.
- Hook switch, flash, redial and other telephony controls are ignored, so a stray report never answers or ends a call.
- A microphone picked in the call, or a new Windows default while the call uses the default, moves the watch to that device within 3 seconds. A headset that is unplugged is looked for again every 3 seconds.

## Consequences

- HID headsets with a Telephony Headset collection work without per-vendor code. Not covered: devices that only speak a vendor protocol, devices whose telephony collection is Phone (0x0B/0x01), and devices that report Phone Mute as a held on/off state instead of presses (only the switch to "on" toggles the call).
- An internal microphone shares the computer's container id, so a built-in telephony collection of the same computer would be followed as well.
- A device that keeps its own mute state and ignores the Mute LED (seen on a HiDock H1) can show the opposite of the call after a mute from the app, for example when a meeting joins muted. One more press brings them back in step, unless that press also flips the mute of the device: then the two stay apart until one of them is muted on its own.
- Demo calls and tests do not open devices.
- **Sync device buttons** in Settings > Devices turns it off, as in Teams, where it is on by default too. It counts for the running call at once, and the lights of the headset go off. It helps with devices that disagree with the call.
- Windows only. Linux follows the system microphone switch (ADR 0037); macOS has no watcher.

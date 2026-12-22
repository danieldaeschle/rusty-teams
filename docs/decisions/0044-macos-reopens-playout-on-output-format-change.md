---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0044: macOS reopens the playout when the output format changes

## Context

A Bluetooth headset on macOS changes its output format when it switches between A2DP (44.1/48 kHz stereo) and its call profile (HFP, for example 24 kHz). That happens when the microphone opens or closes, and LiveKit's WebRTC closes the microphone when every send stream is muted (`IsStopOnMuteModeEnabled()`, default `true`). libwebrtc's `AudioDeviceMac::HandleStreamFormatChange` compares the new output channel count with the recording channel count, rejects the change when they differ, and keeps the old render converter. The playout then runs at the wrong rate: voices go higher after a mute (#330), or lower and slower from the start of a call when the headset was in A2DP before the microphone opened (nleborgne in #330).

libwebrtc comes prebuilt (`webrtc-sys-build`), so `AudioDeviceMac` cannot be patched here. A first fix kept the microphone open while muted; it covered only the mute direction and left the microphone indicator on.

## Decision

On macOS, `AdmProxy` watches the stream format and the nominal sample rate of the output device the platform ADM plays to (`MacOutputFormatWatcher`, CoreAudio listeners on a private queue). The watch starts before the platform `InitPlayout` reads the format. When the format changes during platform playout, `AdmProxy` stops, re-inits and starts the platform playout on the worker thread, once the changes have been quiet for 250 ms, so that one profile switch gives one restart. `InitPlayout` reads the new format and builds a new converter; stereo playout is requested again first, because `InitPlayout` drops to mono on a one-channel device and never goes back. A failed restart is retried three times with a growing delay. libwebrtc does the same restart on a default output device change (`HandleDefaultOutputDeviceChange`). Mute keeps its default behaviour.

## Consequences

- Incoming voices keep their pitch and speed in both directions, also when another app or the system switches the headset's profile.
- Each switch gives a short gap in the incoming audio while the playout reopens. `StopPlayout` can block the worker thread for up to 2 s if the device stalls during the switch.
- A shared input/output device keeps recording during the restart: `AudioDeviceMac` keeps the IOProc running while recording.
- `AudioDeviceMac`'s own listener still runs on the HAL thread without its lock. When it accepts a change, it rebuilds the converter itself, and that can overlap with our restart. The quiet-time delay makes the overlap unlikely; it cannot be removed without patching the prebuilt library.
- Linux and Windows are unchanged: the bug was only reproduced on macOS.

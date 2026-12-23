---
status: proposed
date: 2026-12-23
superseded-by:
---

# ADR 0078: Windows converts the call audio for output formats WebRTC does not open

## Context

Every Windows output device runs in one shared format, set in the sound settings. libwebrtc's `AudioDeviceWindowsCore::InitPlayout` tries 16-bit mono and stereo at 48, 44.1, 16, 96, 32 and 8 kHz, and without a converter Windows accepts only the rate and channel count of the device's own format. With the device at 192 kHz (#1199), 88.2 kHz or 176.4 kHz, or with 5.1 or 7.1 speakers at any rate, nothing fits. `InitPlayout` fails and the whole call is silent, with no notice.

`IAudioClient::Initialize` with `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` takes any PCM format and lets Windows resample and remix. Our microphone (`mic_windows.rs`) and share sound (`loopback_windows.rs`) already use it. libwebrtc comes prebuilt (`webrtc-sys-build`), so the flag cannot be added to its playout.

## Decision

When the platform `InitPlayout` fails on Windows, `AdmProxy` opens the same device itself (`WinConvertedPlayout`): a shared-mode stream at 48 kHz stereo with `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`. It takes the call audio from the same `AudioTransport` as the platform ADM, so mixing and the echo canceller's reference signal stay the same. The next `InitPlayout` after a stop tries the platform ADM first again.

Always playing through our own stream was the other option. It would be one path instead of two, but it changes the output of every Windows user to fix a few device formats.

## Consequences

- Calls are audible whatever shared format the output device is set to. A device that another app holds in exclusive mode still cannot be opened.
- Devices that libwebrtc opens keep its playout, unchanged. The fallback runs after any failed `InitPlayout`, so a Bluetooth headset that briefly rejects the start can play through it until the output is opened again.
- Surround devices get the call on the front speakers, as Windows places stereo.
- When the device's format changes during a call, the stream ends and the call stays silent until the output is selected again, as with the platform ADM.
- The platform ADM adds its own playout delay, not this stream's, to the delay it reports with the microphone. The echo canceller estimates the delay from the signals and uses the reported one only as a hint.
- The microphone keeps libwebrtc's own format list.

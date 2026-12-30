---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0114: macOS recording tells the converter the true size of its buffer

## Context

The app crashed on Macs in the middle of meetings, on the thread that records the microphone (#1862). `AudioDeviceMac::CaptureWorkerThread` in libwebrtc computes the size of its buffer as bytes per packet times samples. For stereo that is twice what it allocated: 3840 instead of 1920 bytes. `AudioConverterFillComplexBuffer` checks the buffer by touching its last byte. That byte lies on the heap behind the buffer, and usually something is mapped there. In the report it was the first page behind a heap region, and nothing was.

libwebrtc comes prebuilt (`webrtc-sys-build`), so the line cannot be corrected here.

## Decision

`vendor/webrtc-sys` defines `AudioConverterFillComplexBuffer` itself (`mac_capture_buffer.mm`). The linker takes it for all code that is linked into the app, libwebrtc included. It lowers the announced size to what the requested packets need and calls the function of the system.

## Alternatives

- Record mono on macOS. The converter then drops the second channel, and a microphone on the second input of an audio interface would be silent.
- Build libwebrtc ourselves. Much more to maintain for one line.

## Consequences

- System frameworks keep calling the system's function: only code inside the app is redirected.
- A smaller size is correct for every caller that converts to PCM, because the converter never writes more than the packets asked for.
- When libwebrtc is updated, look at `CaptureWorkerThread`. If the size is right there, this file can go.

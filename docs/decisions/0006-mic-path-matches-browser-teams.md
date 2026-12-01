---
status: superseded
date: 2026-11-12
superseded-by: 0026-mic-gain-and-noise-suppression-are-separate.md
---

# ADR 0006: The mic path matches Teams in the browser

## Context

The remote party has to hear the same microphone treatment as Teams in the browser. A single software chain for every mode does not. Auto and Low in browser Teams use the platform audio device module. Music mode, Off, and computer-sound sharing do not.

Options were: one software pipeline for every mode, or the same split the browser uses.

## Decision

On Linux, Auto and Low send through the Pulse device track. On macOS, Auto and Low send through the CoreAudio device track. On Windows, Auto and Low send through the WASAPI device track. Music mode, Off, and computer sound use the software chain on every desktop OS.

Windows Voice Clarity (`AudioCategory_Communications`) applies only to the software WASAPI capture used by Music mode and Off. The platform device track does not request that category, so a laptop microphone array can keep more room echo in Auto and Low than the software path did.

Hangup tears the audio graph down without hanging the call task. On macOS, camera preview and send use the system camera.

## Consequences

- Mic bugs are split by mode. An Auto/Low fix does not belong in the software chain, and the reverse is also true.
- A new OS needs the same split against that OS's device module, not a new policy.

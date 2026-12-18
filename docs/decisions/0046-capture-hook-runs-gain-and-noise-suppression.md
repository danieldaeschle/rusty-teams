---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0046: The capture hook runs gain control and noise suppression

## Context

ADR 0027 gave the platform device track one WebRTC option set per combination of the two mic switches. With noise suppression on, Linux and macOS ran WebRTC noise suppression and then DeepFilterNet. With auto gain on, every OS ran WebRTC's older gain control, AGC1.

Scored offline on recorded speech (#816):

- On noisy 48 kHz speech the WebRTC noise suppression in front of DeepFilterNet cost 0.35 PESQ and about 2 dB above 8 kHz.
- AGC1 adds at most 12 dB. A microphone that is 20 dB too quiet stayed 12 dB below a normal one.

The options were to keep both, to turn off only the WebRTC noise suppression, or to run each stage once in our own order. WebRTC's newer AGC2, which Chrome uses, can run before or after DeepFilterNet.

## Decision

WebRTC's own gain control and noise suppression are off on the device track on every OS, and WebRTC only cancels the echo there. The capture hook runs the stages the two switches ask for:

| Noise suppression | Auto gain | Device track |
|---|---|---|
| on | on | WebRTC AEC, AGC2, DeepFilterNet |
| on | off | WebRTC AEC, DeepFilterNet |
| off | on | WebRTC AEC, AGC2 |
| off | off | WebRTC AEC |

WebRTC noise suppression still replaces DeepFilterNet for 16 kHz input, during warm-up and on overload.

- AGC2 runs before DeepFilterNet, because DeepFilterNet drops the speech of a quiet microphone as noise. In front of a noise suppressor AGC2 may lift noise up to -40 dBFS instead of WebRTC's -50. At -50, a quiet microphone beside a steady fan stayed 8 dB lower.
- The software chain uses the same gain stage in the same place. Its output stage behind DeepFilterNet is gone.
- DeepFilterNet keeps its limit of 30 dB. Limits of 15 to 24 dB scored worse and did not bring the treble back.

This replaces the processing column of the table in ADR 0027, its "one device track per distinct set of WebRTC options" and the software chain's output stage. The rest of 0027 stands: the two switches, the stored settings, and which path music mode and computer sound take.

## Consequences

- There is one device track, and a mic switch no longer swaps tracks during a call.
- Both paths run the same `GainStage`, so a gain bug shows up in both.
- Nothing in WebRTC covers for a hook that is not armed: the far end then gets the microphone with echo cancellation only. All calls share the hook, so only a call that sends its microphone sets it, and it sets it before its device track sends: when the call starts, on resume, on unmute, when computer sound ends, and on every pass of the call loop. A muted or held call leaves it to the call that sends.
- A quiet microphone climbs to its level in the first seconds of the first call. Later calls start at the gain the last one learned, up to 12 dB.

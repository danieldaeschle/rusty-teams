---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0117: Noise suppression on incoming voices

## Context

Teams suppresses noise where it is recorded. A participant without noise suppression, on a phone or a room device, stays noisy for everybody. [#816](https://github.com/danieldaeschle/rusty-teams/issues/816) asks for a filter on received speech, off until it is measured.

The filter can sit in three places:

| Place | Problem |
|---|---|
| Each received track | WebRTC plays the tracks itself. The app would have to play every sound on its own |
| The audio processing module's render side | It turns the speaker's sound into mono at the capture rate for everybody, also with the filter off |
| The mixer | One patch in `vendor/webrtc-sys`, and the sound is the same as before while the filter is off |

## Decision

- **Place:** the mixer's result goes through a hook. That is before the echo canceller takes its reference, so it knows what the speaker really plays.
- **Filter:** the same DeepFilterNet stage as for the microphone, with the same limit of 30 dB. WebRTC's own noise suppression replaces it while it loads, for sound that is not 48 kHz, and on a computer that is too slow. The microphone counts its slow frames on its own, so one filter does not turn off the other.
- **Silence:** when the mixed sound stops, the filter drops what it still holds. Otherwise the last 30 ms before a pause, or of a call on hold, would come out with the next sound. The count of slow frames stays.
- **Setting:** Settings > Devices > "Noise suppression for incoming voices". Off by default, because Teams has no such switch and the effect in real calls is not measured yet. It counts for a running call at once.

## Consequences

- The voices of a call come mixed, so the filter cannot be on for one person only.
- Music and computer sound that somebody shares are in the same mix. The filter takes parts of them away, and stereo becomes mono. The setting says that they suffer.
- The voices arrive 30 ms later, measured with the test voice.
- Music mode and shared computer sound run the microphone through our own chain. It takes its echo reference from the received track, so there it is the sound before the filter.
- Recordings and the voice bands of the call report hold the sound before the filter.

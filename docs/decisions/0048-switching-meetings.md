---
status: proposed
date: 2026-12-16
---

# ADR 0048: Wait for local media hold before switching meetings

## Context

Teams web has both local media hold and hold by renegotiating a call. Two
meeting connections in Rusty Teams share an audio device. Starting the second
connection as soon as we queue Hold could send audio to both meetings.
Local silence alone looks like a camera switch-off to other participants.
Teams web derives the participant's hold state from inactive media streams.

## Decision

Keep the first meeting live through the second preview. On Join or Resume,
wait for its media loop to confirm local hold before activating the other
meeting. Silence the meeting's tracks, pause its camera and stop sharing.
Renegotiate inactive media on the existing connection so the mixer can
publish the hold to other participants.
Keep both connections and use one call window to switch between them.
Only the acknowledgement for this switch can release the destination.
The first transition wins: a pending breakout move blocks a switch, and
after Join or Resume is confirmed the source ignores new room moves as
it would while parked. Keep breakout rooms active so RoomClosed can
return the participant to the main meeting.

## Consequences

Only one meeting can be held. Leaving the active meeting or failing to join
shows the other meeting on hold until the user resumes it. Screen sharing
requires a new selection. A held connection waits for the mixer's Resume
answer before restoring media. If the mixer rejects Hold, local isolation
still works and Resume can restore the tracks locally.

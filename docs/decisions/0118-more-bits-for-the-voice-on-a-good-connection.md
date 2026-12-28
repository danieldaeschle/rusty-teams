---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0118: More bits for the voice on a good connection

## Context

[#816](https://github.com/danieldaeschle/rusty-teams/issues/816) asks for 48 to 64 kbit/s for the voice we send when the bandwidth allows it. Since then the voice goes out with a fixed 48 kbit/s. The fmtp parameters that set it hold for the whole call, so a higher value there would also hit a connection that already loses packets.

## Decision

- **Raise:** the audio sender gets 64 kbit/s after ten seconds in which the other side reports at most 1 % loss for our sound and the round trip stays within 250 ms.
- **Go back:** above 3 % loss or 400 ms, or when a picture of ours lacks bandwidth, it is 48 kbit/s again at the next look (every two seconds). The picture comes first, because there the missing bits show more. After that the next raise needs a clear minute.
- **No evidence, no raise:** without a new report of the other side, as during a hold, and after a switch to a new connection, the voice stays at or starts with 48 kbit/s.
- **Limits of Teams stay:** when Teams names a bitrate or a lower playback rate for Opus, nothing is raised.

## Consequences

- Nothing in the signaled SDP changes, and Opus receivers take any bitrate. 16 kbit/s more is small beside a picture.
- With a loud noise as input the encoder sent about 28 % more bytes in a local test. How much better a voice sounds is not measured.
- The call report shows every change as "voice bitrate".

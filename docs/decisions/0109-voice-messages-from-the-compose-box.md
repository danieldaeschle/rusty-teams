---
status: accepted
date: 2026-12-27
superseded-by:
---

# ADR 0109: Voice messages are recorded in the compose box

## Context

Teams on phones records voice messages. Teams on the desktop only plays them. [#1374](https://github.com/danieldaeschle/rusty-teams/issues/1374) asks for recording here too.

## Decision

- **Where:** a microphone in the compose box of chats. Teams has no voice messages in channels, so there is none there.
- **How:** one click records, the next one sends. The bin beside the time throws the recording away. It ends by itself after 10 minutes and then waits to be sent.
- **Leaving the chat** while it records stops the microphone and drops the recording. One that could not be sent waits in its chat until the app is closed.
- **Format:** what the phones send, AAC in an MP4 file, 48 kHz mono. The crate `rusty_aac` encodes it on all systems, so ffmpeg is not needed.
- **Microphone:** the one chosen for calls, without the noise filter of the calls.

## Consequences

- A voice message cannot be edited, only deleted.

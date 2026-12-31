---
status: accepted
date: 2026-12-31
superseded-by:
---

# ADR 0142: A recorded video clip is uploaded when it is added to the message

## Context

Teams records a video clip of up to a minute from the camera, the screen or a window and puts it into the message box ([#1911](https://github.com/danieldaeschle/rusty-teams/issues/1911)). The clip goes to the media store of Teams, the message only names it.

## Decision

- **Upload on "Add":** the box then holds a finished clip, like a GIF. It survives drafts and restarts, and sending is as fast as text. Teams does the same in its newer path. A new 1:1 chat is made before the upload, because the clip belongs to the chat.
- **H.264 and AAC in an MP4 of our own:** the encoder is the OpenH264 that calls already use, so no new library. Every system can record, and Teams plays it everywhere.
- **Trimming cuts, it does not encode again:** a cut starts at the key picture before the chosen time, there is one every half second.
- **Up to 1:00**, as in Teams. The policy `allowVideoMessages` of the organization decides whether the entry is shown.
- **Playing it back:** the player of the viewer, inside the dialog.
- **Not during a call:** the entry says so, as in Teams. The call holds camera and microphone.

## Consequences

- Clips that are uploaded and then removed from the box stay in the media store, as in Teams.
- Channels are left out: posts go through Graph, which cannot carry a clip.
- Backgrounds and filters for the camera are left out.

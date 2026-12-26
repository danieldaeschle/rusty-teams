---
status: proposed
date: 2026-12-25
superseded-by:
---

# ADR 0093: MCP `write_message.images` accepts a local file path

## Context

`write_message.files` already accepts `{path}` for files on the computer that runs rusty-teams (ADR 0071), while `write_message.images` still required `data_base64` and `mime_type`. Typing large base64 payloads token by token is slow and error-prone for agents on the same computer.

## Decision

Each entry in `write_message.images` is either `{path}` alone (an absolute path on a local drive of the computer that runs rusty-teams) or `{data_base64, mime_type}` as before. `decode_images` reuses `read_local_file` with the 4 MB per-image cap so huge files are never read in full, rejects empty files, and detects the image format from the file bytes via `sniff_image` rather than the file extension. Images read by path still share the 4-image, pixel, and combined 16 MiB attachment limits with files.

As for files read by path, any message with an image read by path always waits for the user's review (`direct = false`), even when review is off or a write window is open. The draft stores the resolved path in the existing `attachment_images` row and restores it after a restart, while keeping `image-N.ext` as the outgoing name so local file names never leak to the chat. The review card shows the thumbnail with the resolved file name, folder and size as the first thing, so a long subject or text cannot hide it.

## Consequences

- Local agents can send screenshots and charts without base64 encoding, while remote or WSL agents keep using `{data_base64, mime_type}` and receive an error that points to it when a path cannot be read.
- Existing callers of `{data_base64, mime_type}` (including any that send extra fields) keep working unchanged, and old stored proposals without paths still load.
- On Edit the pictures move into the composer. As for files (ADR 0071), one that is too large to send inline is uploaded there before Send.
- Local image file names are shown only to the user on the review card and are never sent to recipients.

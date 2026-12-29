---
status: proposed
date: 2026-12-16
---

# ADR 0051: Downloads dialog and saved-file history

## Context

File downloads from chat attachments and channel files showed progress only on the file card or list row. There was no single place to see active downloads or reopen a saved file (#720). The Teams web client leaves downloads to the browser; Rusty Teams downloads with its own transport, so it needs its own surface.

Options were:

- A new rail tab or app-bar entry. That adds a primary navigation slot for a secondary task.
- A browser-style Downloads dialog opened from **Settings and more**, matching the other utility surfaces (chat list, translation, notifications, zoom).

## Decision

- The Downloads dialog opens from an item in **Settings and more**, the same menu as the other secondary panels.
- The download registry lives in `AppState` for the org and covers file attachments and channel library files. Progress and completion tasks are owned by `AppState`, not by the conversation view that started them, so closing a pop-out or the main window does not leave a download stuck.
- A saved file's name and path are written to the local account store and restored on the next start. Active and failed entries are not persisted.
- Failed downloads can be retried from the dialog while the app runs; requests are kept in memory for that, and library retries resolve a fresh download URL.
- Meeting recording and transcript downloads stay on the Recap tab's own state, and image saves stay on their viewer or menu, for now. They do not appear in the dialog yet.

- Folder ZIP downloads use separate, process-wide single-operation admission, including across organizations, to bound concurrent manifest and staging resources; per-organization admission could multiply these resources. Repeating requires a fresh selection, manifest and approved destination.
- Cancel and the archive deadline stop new source work and request that the local writer refuse publication, but cannot interrupt a filesystem call already running. A stopping archive remains active and retains its permit until the worker returns. If the atomic no-clobber publication wins the last cancellation race, report its actual saved path, not a cancellation.

## Consequences

- The stopping indicator is transient and may remain visible if the operating system does not return from filesystem I/O. There is no promise of hard cancellation time or early permit release.

- Saved downloads can be revealed after a restart; active downloads still disappear on quit.
- The dialog's empty-state text names chats and channels so it does not promise the Recap and image paths.
- Extending the registry to Recap and images later only needs their save paths routed through `AppState::start_download` or equivalent methods.

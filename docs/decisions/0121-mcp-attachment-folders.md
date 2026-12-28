---
status: accepted
date: 2026-12-28
---

# ADR 0121: Allow automatic sends from selected folders

## Context

[0071](0071-mcp-file-attachments.md) and [0093](0093-mcp-image-path.md) require a click for every local path. That protects against a misled agent but also stops unattended reports from a dedicated output folder.

## Decision

Keep that default. Allow an explicit exception for a local list of folders, shared by writers who can already send without review. Only the settings UI grants this permission. It is independent of which writer holds a temporary window. The exception applies to message attachments, including the CLI, and leaves channel file management unchanged.

Save each folder’s canonical path when selected. Compare the path of the open file against those saved components. Check every attachment together, then recheck the saved policy with the existing upload and outbox checks. Keep the snapshot and size rules of 0071 and 0093.

For automatic file uploads by path, record the drive, item and version as soon as the upload returns, before sharing the file. The transaction that queues the message removes the cleanup record. Picking the cloud copy also cancels cleanup for that version. A failed send only releases a record it still owns.

Each active send holds a shared lock on an empty file beside the database. A second app opening the same cache can release abandoned records for version-checked cleanup only when it gets the exclusive lock. This narrows the interruption window described in [0071](0071-mcp-file-attachments.md). A crash before the upload returns its identity or before the database records it can still leave a cloud copy.

## Consequences

Any program with write access can put sensitive data in an allowed folder. Rejecting hidden names, common secret locations and multiple hard links reduces risk but cannot identify sensitive contents. The warning recommends a dedicated folder. Recent confirmed sends appear only in the local settings view, using the existing bounded delivery history. Restarting clears that history and restores pending drafts for review.

---
status: proposed
date: 2026-12-19
superseded-by:
---

# ADR 0069: Library transfer and folder import

## Context

The existing channel library is extended without changing chat attachments or the separate folder-colour feature. The real-account tester reported slow uploads, no transfer progress, and a disappearing file during replacement.

## Decision

Library upload emits typed, non-identifying phases, elapsed fragment information and confirmed bytes. Keep chat upload unchanged. Use aligned 5 MiB library fragments (fall back to the existing 1.25 MiB on a retriable failure), with bounded retries, server offsets and a final version check. Reconcile 404/409/412 against a fresh path lookup; only offer creation after confirming the target parent remains accessible. A new item or changed version requires explicit choice. Do not retry an uncertain final commit without a confirmed missing range. Report 100% only after verifying the returned item identity.

Expose Move to and Copy to using Graph's existing delegated scope. Move is same-drive PATCH with If-Match, never copy-then-delete. Copy uses the documented async operation; report failure or unconfirmed completion rather than infer success from a queued response. Recheck source identity and forbid self/subtree destinations. Fail closed on target-name collision (no automatic replacement). Cross-drive copy can use the existing OneDrive and recent SharePoint site picker; cross-drive move is not supported by this Graph endpoint. Copy creates a new item and copies the latest version under the documented default; it does not promise metadata or version-history fidelity. Tenant-specific policies and cross-library constraints remain enforced by the server.

Use one Upload menu with separate native file and folder pickers, preserving both selection modes. Dropped files and directories go through the same bounded folder planner and the existing per-file conflict handling. Folder upload scans a bounded tree, skips reparse points/symlinks present during path checks. Create parents before descendants, reuse a same-named existing folder without replacing files, and use the explicit per-file upload choices. Failed folder branches are not uploaded to another location. The existing per-file size and empty-file limits still apply. Bulk/folder download uses a fresh locally selected subdirectory, unique safe leaf names, fresh item-ID lookups, bounded traversal and existing partial-file handling; a failed child does not overwrite local files or erase earlier successful downloads. Local path checks before use reduce link/junction risks; they are not atomic handle-relative filesystem operations. Navigation stops scheduling additional items (including bulk deletion) but the current submitted request can finish. New diagnostic lines exclude names, paths, response bodies, ids and credentials. No additional consent is requested.

## Sources

- https://support.microsoft.com/en-us/teams/files/move-or-copy-files-in-microsoft-teams
- https://support.microsoft.com/en-au/teams/teams-channels/add-content-and-notes-to-a-team-in-microsoft-teams
- https://support.microsoft.com/en-us/onedrive/download-files-and-folders-from-onedrive-or-sharepoint
- https://learn.microsoft.com/en-us/graph/api/driveitem-move?view=graph-rest-1.0
- https://learn.microsoft.com/en-us/graph/api/driveitem-copy
- https://learn.microsoft.com/en-us/graph/api/driveitem-createuploadsession?view=graph-rest-1.0

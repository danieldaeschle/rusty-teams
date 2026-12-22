---
status: proposed
date: 2026-12-19
superseded-by:
---

# ADR 0068: Channel library mutations and explicit upload conflicts

## Context

The channel library already lists drive items and uploads through Graph. The upload helper also serves chat attachments, where changing the name/cleanup contract would be unsafe. Teams documents file/folder rename and recycle-bin deletion from the channel Shared tab.

## Decision

Use the existing channel library and delegated Files.ReadWrite scope. Confirm deletion against a snapshot of the selected rows, check the selected item's parent, identity and current eTag, and use conditional Graph DELETE/PATCH. Provide a refresh in the current folder. Do not expose cloud deletion in the In messages view.

For library uploads, look up the exact name on the server and process each selected local file in order. Offer Replace only for a file with a usable eTag; Keep both reserves a numbered name with conflict behavior fail, and Cancel makes no write. Replace addresses the existing item ID and uses If-Match at upload-session creation. Recheck the version before the final fragment and do not retry an explicit conflict as a write. The documented session-creation condition and final GET do not guarantee an atomic condition at final commit: concurrent server changes during the final request remain a tenant-validation risk. Verify the response still has the expected drive/item identity. Leave chat attachment behavior unchanged.

Log only action, choice, count and result/HTTP status through the existing optional diagnostics logger, never file names, URLs, response payloads, identifiers or upload credentials in these new log lines.

## References

- https://support.microsoft.com/en-gb/teams/files/edit-a-file-in-microsoft-teams
- https://support.microsoft.com/en-us/teams/files/delete-and-recover-files-in-microsoft-teams
- https://learn.microsoft.com/en-us/graph/api/driveitem-update
- https://learn.microsoft.com/en-us/graph/api/driveitem-delete
- https://learn.microsoft.com/en-us/graph/api/driveitem-createuploadsession

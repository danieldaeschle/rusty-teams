---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0056: Agents change the user's own messages through the same review as reactions

## Context

ADR 0007 lets agents write messages and add reactions through the MCP server, each behind review unless review is off or a write window is open ([Write windows belong to whoever they were granted to](0043-write-windows-belong-to-who-asked.md)). Issue #872 adds editing and deleting the user's own messages and taking back the user's own reactions. These change something that is already out, so they need the same review. The options were a separate proposal kind with its own table, events and card, or to widen the per-message reaction proposal that already has a note under the message, a saved state and expiry.

## Decision

- A pending reaction, edit, delete or reaction removal is one per-message proposal with an action. A new one for the same message replaces the old one (outcome `superseded`). A run the app started, whose token proves its session, replaces only its own session's change; while another writer's change waits, its call is refused. A caller with the global token gets a new writer on every reconnect, so it replaces any writer's change.
- Review shows under the message: the reaction note gains "remove 👍" and "delete this message"; an edit shows its whole new text under the old message, with Accept and Discard.
- Accept goes through the same code as a manual edit, delete or reaction, so demo mode, personal accounts, undo for a delete and the quotes and pictures an edit keeps behave the same. In a write window, or with review off, rusty-teams does it right away.
- Only the user's own messages and reactions can be changed; the server checks the sender and the reaction before it accepts the call. There is no time limit, as in Teams.
- `reaction_resolved` stays for reactions, so existing agents keep working. The other actions report `message_change_resolved` with `action` edit, delete or unreact.

## Consequences

- One message holds one pending change: an agent that proposes an edit and then a delete for the same message leaves only the delete.
- The reaction proposal table gains `action`, `text` and `mentions` (migration 0040). Rows from before read as reactions.
- A reaction removal or a delete counts as accepted once the reaction is gone or the message is deleted, also when the user did it by hand: the result is what the agent asked for. An edit of a message that is gone expires as `stale`.

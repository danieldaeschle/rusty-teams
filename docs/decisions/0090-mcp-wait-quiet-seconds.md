---
status: proposed
date: 2026-12-25
superseded-by:
---

# ADR 0090: Quiet waiting in `wait_for_event`

## Context

`wait_for_event` returns as soon as any event arrives. When someone sends several messages in a row or starts typing again right after sending, an agent wakes up on the first event instead of waiting for the burst to settle. Issue #1019 asks for an optional `quiet_seconds` parameter so `wait_for_event` waits until a conversation has been quiet for that long.

`wait_for_event` uses a single linear sequence cursor (`since` / `next`), so returning an event from one conversation while leaving an earlier-sequence event from another conversation behind would silently skip the earlier event.

## Decision

- `Event` records `pub(crate) received_at: tokio::time::Instant` (skipped by serde) so quiet windows use local monotonic receipt time instead of skewed server timestamps (`created_at`).
- Only `new_message`, `user_typing`, and `user_sent` defer for `quiet_seconds`. Control events (`proposal_resolved`, `proposal_held`, `reaction_resolved`, `message_change_resolved`, `reaction_changed`, `free_writing_changed`, `meeting_resolved`) and ready `unseen` outcomes return immediately without dropping held events.
- `quiet_seconds` is capped at `50` seconds (`0` or omitted keeps immediate behavior). Callers should keep `quiet_seconds` less than `timeout_seconds`.
- Quietness is tracked per conversation: for each conversation, the newest `received_at` resets that conversation's quiet timer, and the pending batch is returned as soon as **any** conversation in the batch has been quiet for `quiet_seconds`. This avoids starving a quiet 1:1 chat behind a busy group chat while preserving the single linear cursor.
- Only events the agent may see and asked for ([ADR 0130](0130-mcp-event-types.md)) count. Activity in a conversation that is not allowed never extends or shortens a wait.
- If `timeout_seconds` expires before any conversation is quiet, `wait_for_event` returns `{"events": [], "next": <unchanged cursor>}`. Follow-up calls reuse each event's original `received_at` rather than restarting the quiet wait from scratch.

## Consequences

- A busy chat no longer blocks a quiet chat indefinitely, though the quiet chat's return carries the other pending events up to `next` (which the agent can handle together).
- Pinning the cursor during `quiet_seconds` keeps the existing 1000-event ring buffer (`EVENT_CAPACITY`) unchanged; a burst larger than 1000 events while waiting can still evict older buffered events without a truncation signal.
- Per-conversation independent cursors or an optional `conversation_id` filter remain possible follow-ups if agents need stricter isolation.

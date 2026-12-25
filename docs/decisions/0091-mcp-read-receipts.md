---
status: proposed
date: 2026-12-25
superseded-by:
---

# ADR 0091: Read receipts in `read_messages`

## Context

Issue #1019 asks that `read_messages` show whether the other side has read the user's last message. `teams-core` already maintains per-chat read horizons (`refresh_receipts`, `receipt_state_for`) and returns `ReceiptState::Sent`, `ReceiptState::Read { readers, total_others }`, or `ReceiptState::Unknown` (for channels, other people's messages, deleted messages, and disabled receipts).

## Decision

- `TeamsSource` gains two default methods so mock or older sources stay unchanged: `refresh_receipts(conversation_id)` (best-effort refresh, no-op by default) and `read_receipt(message)` (`Option<ReadReceiptInfo>`, `None` by default).
- `ReadReceiptInfo` mirrors `ReceiptState`: `{"status": "sent"}` or `{"status": "read", "readers": [{"name", "at"}], "total_others": N}` (`at` in RFC 3339; `total_others` excludes the user and bots). `ReceiptState::Unknown` maps to `None` and is omitted from JSON.
- `read_messages` considers receipts only for chats and meeting chats (`kind != ConversationKind::Channel`) on the newest page (`before_message_id` omitted). It locates the user's newest non-deleted message using `my_user_id` (case-insensitive, matching `teams_core::receipts::same_user`) and skips `refresh_receipts` when the page has no own messages (still refreshing once if `my_user_id` is not populated yet and a message has a `sender_id`).
- `refresh_receipts` is bounded by `min(remaining_deadline, 3s)` and ignores errors/timeouts so offline or slow receipt calls never break `read_messages`. Permission is re-checked after the await, matching older-message paging.
- `read_receipt` is queried only for that single newest own message and never falls back to an older own message or attaches to an incoming message. Older own messages, incoming messages, channel messages, paged-back requests, and `recent_messages` omit `read_receipt`.

## Consequences

- Agents see immediately whether their user's last message in a chat was read (and by whom/when) without bloating every message in the response.
- In meeting chats (`ConversationKind::Meeting`), `teams-core` falls back to `{"status": "sent"}` after refresh when Teams returns empty/403/404 horizons; if the first refresh fails with no stored horizons, `read_receipt` is omitted.
- If the user's last message is older than the requested page (`limit` / default 30), no receipt is attached and no refresh is performed.
- Disconnected or slow receipt refreshes degrade cleanly to cached `read_horizons` in the local store.

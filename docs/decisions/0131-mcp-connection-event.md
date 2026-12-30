---
status: proposed
date: 2026-12-29
superseded-by:
---

# ADR 0131: Agents hear of a lost connection and get the messages they missed

## Context

While the live connection to Teams is down, `wait_for_event` returns nothing, just as in a quiet chat. After the connect the app reads the chat list again, but not the messages: a message written during the drop gives no event until something else happens in that chat.

## Decision

- After a drop, and after Teams says that it dropped updates, the next read of the chat list is followed by a read of the allowed chats and channels whose last message is newer than their last sync and than the last push before the drop, and of the allowed chats in which any message changed since then: the chat list says when that was, so edits and deletions made during the drop are found too. Their messages come as normal `new_message` events, or as `late_message` (ADR 0130) when a newer message, such as one the user sent meanwhile, was stored first. There is no timer: the app reads the chat list after a reconnect anyway. Only a read that began after the connect counts.
- `connection_changed` tells `lost`, `restored` and `messages_missed`, for an agent that asked for this type ([ADR 0130](0130-mcp-event-types.md)). The missed messages come only to an agent that asked for `new_message` or `late_message`. `restored` and `messages_missed` come after the messages were read, or after two retries failed. The last `new_message` events can follow shortly after. The first connect after the start is no event; a first connect that fails is `lost`.
- When the read marks could not be read, the channels with new posts are not known. The next full read then looks once more, without a second event.
- After a sleep of the computer that the connection survived, the app looks for missed messages in the same way, without an event.
- It follows the live state of the home org that the app shows in its banner. It names no conversation, so `event watch --conversation` lets it through.

## Consequences

- An agent does not need to read its conversations on a timer to be sure.
- The chat list is read on as long as a page ends with newer changes, up to the usual limit of a listing. ADR 0130 says how old an edited message can be.
- An MCP Events poll with `maxAgeMs` leaves out a missed message that was written before that age, and says `truncated`: the time of a message event is when it was written.
- When Teams still refuses the messages of a chat after two retries, they are looked for once more after the next drop, or come when the chat changes.
- A chat is caught up as when it is opened: at most 10 pages of 50 messages, and one page when the app never read it before. Older missed messages give no event.
- The read messages can show desktop notifications like others that arrive, but none older than 30 minutes, so a computer that wakes up does not show those of a whole night.
- An agent that starts to wait during a drop hears only `restored`.
- An edit or deletion during the drop in a channel is reported only when the channel is read again, which a new post or opening it causes.
- A personal account has no live connection of this kind, so it gets no such event.

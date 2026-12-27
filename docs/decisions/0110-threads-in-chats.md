---
status: accepted
date: 2026-12-27
superseded-by:
---

# ADR 0110: Threads in chats use the thread pane of the channels

## Context

Teams has threads in some group chats ([#1223](https://github.com/danieldaeschle/rusty-teams/issues/1223)). The server marks these chats in the chat list with `chatModalityType: "Conversational"`. A reply names the message it answers in its `conversationLink`, as in channels.

## Decision

- **Chat:** a message with a thread shows "N replies" below it, like in a Threads channel. Its replies do not stand in the chat.
- **Thread:** it opens in the same pane beside the chat as a thread of a channel, with its own compose box.
- **Start one:** "Reply in thread" is offered only in chats the server marks. "Reply" with a quote stays.
- **A reply whose message is not loaded** stands in the chat as before, so that nothing gets lost. Teams does not show it.

## Consequences

- "Reply in thread and chat" is missing: the request for it is not known.
- A reply in a thread counts as a normal message of the chat for unread marks and notifications.

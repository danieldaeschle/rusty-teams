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
- **Thread and chat:** "Send to" above the compose box of the pane is a choice in these chats. A reply to both is the normal reply of the thread with `properties.isSharedInMain: true`, as Teams web sends it (`shareToL1`). It stands in the thread and in the chat, there with "Replied in thread" as in a Threads channel. The choice is for one message and is kept with the draft of the thread.
- **A reply whose message is not loaded** stands in the chat as before, so that nothing gets lost. Teams does not show it.

## Consequences

- In a channel "Send to" stays a text: replies go there through Graph, which has no such flag.
- A reply in a thread counts as a normal message of the chat for unread marks and notifications.

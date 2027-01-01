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
- **Thread and chat:** "Send to" above the compose box of the pane is a choice in these chats and in a Threads channel ("thread and channel" there). A reply to both is the normal reply of the thread with `properties.isSharedInMain: true`, as Teams web sends it (`shareToL1`). It stands in the thread and in the chat or channel, there with "Replied in thread". The choice is for one message and is kept with the draft of the thread.
- **New replies:** the line "N replies" is bold when somebody else replied after the chat was last read. A channel with the Threads layout does the same; in the Posts layout "New" is for a new post, not for a reply. It goes when the thread is opened, and when the chat is opened again. A reply of mine takes it away too: I saw the ones before it. A reply that stands in the chat as well is read there. Why bold and no chip: Teams web draws the line in bold while `repliesSummary.isUnread` is set (`total-replies-link`, `totalRepliesLinkUnread`) and has no chip there; until January 2027 this app showed a "New" chip.
- **The "Last read" line of the chat** (the name Teams gives it) goes above the next unread message when the first unread one shows only in its thread.
- **A reply whose message is not loaded** stands in the chat as before, so that nothing gets lost. Teams does not show it.

## Consequences

- In a channel a reply for the thread only still goes through Graph. One for thread and channel goes through the chat service, as Teams web sends it, because Graph has no such flag. Pictures and files, and a team or tag mention that only has its Graph id, are not written that way in a channel (Teams web was not seen sending them), so such a reply, quoted or not, is refused and not sent for the thread alone. A Posts channel has no thread pane and so no "Send to" line.
- **Scheduling, as in Teams:** a scheduled reply goes to the thread only. Choosing a time sets "Send to" back to the thread (Teams web does the same while its switch `enableSendToL1WithSMD` is off, as it is in production). A reply being edited or scheduled offers no choice.
- A reply in a thread counts as a normal message of the chat for the unread mark in the chat list and for notifications. Opening the chat marks both as read, so the mark on a thread lasts at most until the chat is opened again. It belongs to the window: a chat that is open in a second window keeps its own marks, and nothing is synced to other devices.

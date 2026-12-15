---
status: proposed
date: 2026-12-14
---

# ADR 0040: The chat list resync follows live updates

## Context

The sync loop read the chat list (4 requests) and the folders (3 requests) every 120 s and after every incoming message. A separate loop read the pinned chats and pinned channels every 90 s, the same two CSA documents the folder read gets. Together that was about 300 requests an hour while idle, most of it repeating what the live socket already pushes. `GUARDRAILS.md` allows different requests when the result in the account is the same.

The options were:

- keep polling every 120 s;
- stop polling while live updates work, and rely on pushes alone;
- poll rarely while live updates work, resync at once when pushes may have been missed.

## Decision

- While live updates work, the chat list and the folders are read every 10 minutes, and the chat list alone every 3 minutes. No push the app handles carries a read done on another device (`MemberConsumptionHorizonUpdate` only refreshes read receipts of open chats; a `ConversationUpdate` push may exist, but the parser drops it as `other`), so only the chat list read clears that unread mark. While live updates are off or failing, everything is read every 120 s as before.
- A read that fails, full or chat list only, is tried again after 120 s, live or not.
- A reconnect after a loss and a message loss read both at once. The first connect reads the chat list again when the first read started before it: that read may have taken its snapshot before the socket subscribed. That is about one extra chat list read per start.
- A new message, a thread change or an unknown chat reads only the chat list, after the same 2 s settle. That keeps unread marks, new chats and renames prompt.
- Pinned chats and channels come from the folder read. The pins loop is gone.

## Consequences

- About 175 fewer requests an hour while idle (about 290 down to about 115: a full read every 10 minutes, the chat list alone at 3, 6 and 9 minutes), and 3 fewer per incoming message (the folder read).
- A chat read on another device loses its unread mark here within 3 minutes (before: within 2).
- A hide or mute from another device comes with the chat list read, so it shows within about 3 minutes while live updates work (before: within 2).
- Other changes Teams never pushes reach the app up to 10 minutes late while live updates work: folder edits on another client, a new team. Before, it was up to 2 minutes.
- Pins made on another client show after the next folder read, not within 90 s.

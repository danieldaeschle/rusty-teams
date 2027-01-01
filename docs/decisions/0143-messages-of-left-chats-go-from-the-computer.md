---
status: accepted
date: 2026-12-31
superseded-by:
---

# ADR 0143: Messages of left chats go from the computer

## Context

The app keeps messages in a local database. Leaving a chat here deletes them. After leaving in another client, or after somebody removed the user, they stayed for good. Deleted text also stayed in free pages of the database file ([#1972](https://github.com/danieldaeschle/rusty-teams/issues/1972)). The issue asked for a setting with a time limit. Teams has none, so there is none here.

## Decision

- **A chat the user is no longer in keeps no message here.** The chat list says so (`lastjoinat` before `lastleaveat`), or a full read of the list no longer has the chat. Each read of the list looks again.
- **The chat itself stays as in Teams.** Teams lists a left chat and shows its history up to the departure. Opening it loads that again.
- **A chat opened since the start waits for the next start**, because it may be on screen.
- **A hidden chat keeps its messages.** It is gone from the list only.
- **Deleted text is overwritten**: `secure_delete` for the whole database and for the search indexes. A one-time run clears what earlier versions left. It waits until nobody has touched the computer for two minutes.

## Consequences

- A search of the messages on this computer no longer finds left chats. The search of Teams does.
- A left chat shows nothing without a network.
- A delete takes about half a millisecond more per message, measured with a made-up database of 116 MB. The one-time run took two seconds there, and writes wait for it.
- The sync of Teams Free accounts does not read yet which chats were left, so only the overwriting applies to them.

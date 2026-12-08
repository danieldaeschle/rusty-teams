---
status: proposed
date: 2026-12-02
superseded-by:
---

# ADR 0026: Linux withdraws the notifications of a read chat from the desktop history

## Context

ADR 0015 leaves a message notification in the desktop history after its popup times out. Docks such as Ubuntu's (`show-icons-notifications-counter`, on by default) count those entries on the app icon. The app forgot each entry's id once its toast was gone, so a read chat kept counting until the user cleared the list by hand. On Windows the taskbar badge is `taskbar_badge_count`, which follows the unread state, so it goes down when a chat is read.

Options were: drop the history (close every notification when its popup ends), keep it as it was, or keep it and withdraw the entries of chats that were read.

## Decision

The history stays, one entry per conversation: a new message replaces the conversation's entry. When a conversation that was unread reads as read, here or on another device, its entry is withdrawn with `CloseNotification`. A popup still on screen is left alone, and withdrawn once it is gone. A conversation the sidebar never marks unread (some channel replies) keeps its entry.

This refines ADR 0015; the rest of it stands.

## Consequences

- The dock count follows read state the way the Windows badge does.
- The history holds the latest message per conversation instead of every message.
- Ids are kept in memory only, at most 200. Entries from before a restart are not withdrawn.

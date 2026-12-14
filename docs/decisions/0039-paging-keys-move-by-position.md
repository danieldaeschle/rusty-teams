---
status: proposed
date: 2026-12-14
---

# ADR 0039: Page Up, Page Down, Home and End move the message list by position

## Context

Issue #501 asks for Page Up and Page Down to scroll the message list by a screen, Home to go to the oldest loaded message and End to the newest. In a chat the oldest message is at the top. In a channel's post list the newest post is at the top and older posts load at the bottom, so "oldest" and "top" point in opposite directions there.

Options were: Home and End by date (oldest, newest) in every list, or by position (top, bottom) like Page Up and Page Down and like the keys in any scrolled page.

## Decision

The keys move by position. Home goes to the top of the loaded list, End to the bottom. In a chat or thread that is the oldest loaded message and the newest one; in a channel's post list it is the newest post and the oldest loaded one. Reaching the loading row at either end loads more, as the wheel does. End in a jumped-to part of a chat goes back to the newest messages, like "Jump to newest".

They work when the list has focus and from the message box while it is empty. The inline reply box of a channel post does not hand them on, because it sits inside the list it would scroll away.

## Consequences

- Page Up, Page Down, Home and End always agree on which way is up.
- One Home in a long chat reaches the top of the loaded messages, not the start of the chat; older history loads from there, and further presses go on up.
- In a channel, Home does not take you to the oldest post; End and the older posts loading at the bottom do.
- No modifier variant (Ctrl+Page Up and so on) for a message box that holds text: the keys keep editing the text there.

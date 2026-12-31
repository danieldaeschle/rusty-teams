---
status: proposed
date: 2026-12-31
superseded-by:
---

# ADR 0144: The window of a new chat becomes the chat

## Context

Teams starts a chat in a new window with Ctrl+Shift+N, Cmd+Shift+N on a Mac ([#2013](https://github.com/danieldaeschle/rusty-teams/issues/2013), [Microsoft's list of shortcuts](https://support.microsoft.com/en-us/office/keyboard-shortcuts-for-microsoft-teams-2e8e2a70-e8d8-4a19-949b-4c36dd5292d2)). The list names the keys only. We have no source for what the window does after the first message, or when the keys are pressed again.

## Decision

- **The window goes on with the chat** after the first message, like a chat that was popped out.
- **The main window stays as it is**: its chat, and a new chat somebody started there.
- **Each press opens another window**, so two chats can be started side by side.
- **Escape does not close the window.** Closing it with a message that is not sent asks once, because no stored draft can hold a message without a chat.

## Consequences

- A chat that has a window already can be shown in two after a new chat to the same people.
- People that were picked without a text are gone when the window closes.

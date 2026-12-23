---
status: proposed
date: 2026-12-23
superseded-by:
---

# ADR 0080: Search opens with people and recent searches from this device

## Context

When search opens in Teams, it shows "Find in this chat", a row of people and suggestions before anything is typed (#1293, description and screenshots of Teams desktop on Windows, 2026-12-21). Rusty Teams showed the nine latest chats. Teams asks its server for this list. We could wait for the answer, replace our list when it comes, or show local data and only add to it.

## Decision

Local data fills the list at once, in this order: "Find in chat" or "Find in channel" when a conversation is visible in the main window, up to eight people, up to three recent searches, the latest chats and channels.

- **People** come in the order Teams gave the last time, then the partners of the latest 1:1 chats. When Teams answers, its order is saved for the next time. In the open list new people only take free places at the end. If there was no people row yet, it comes above the suggestions, or below them once the pointer or an arrow key was used, as in 0063.
- **Recent searches** are kept on this device, per account: the last ten texts of at least two characters after which a message was picked, or which were searched again from this list. The text typed to reach a person or chat is often only the start of a name ("an"), so it is not kept. Picking a recent search puts it into the search box.
- **Chats** and channels are the same nine as before, also when their person is in the people row. The highlight starts on the latest one, so Ctrl+K and Enter, or Down and Enter, open the same chat as before. In a low window the list opens scrolled to it.

The people are one stop for Up and Down. Left and Right move inside the row. Results while typing stay as in 0063.

## Consequences

- The list is there offline. When Teams answers, it only moves if there was no people row yet.
- A new order of Teams shows the next time search opens.
- Searches made in Teams itself do not show here, and ours do not show there. The answer of Teams that ranks the people may also hold the recent searches of the user. We read only the people from it and keep the searches local, because the shape of that part was not checked against a real account.
- A person can show twice: in the people row and as a chat.
- How Teams orders recent searches against chats is not known. Our order follows the list in #1293. The numbers three, eight and ten are our choice.

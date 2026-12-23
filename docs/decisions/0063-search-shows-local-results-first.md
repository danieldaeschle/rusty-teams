---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0063: Search shows local results first, then takes Teams' order

## Context

Teams ranks search on its server, and also matches mail addresses, job titles and the members of a chat (#1295). Rusty Teams answers from its local list at once, so the two orders can differ. We could wait for the server, keep the local order, or reorder the rows when the answer arrives.

## Decision

Local results show at once. When Teams answers, its order wins: the ones it names as its best matches, up to three people who have a 1:1 chat, then the other people the local search put first, then chats, channels and messages. No local chat is dropped, except a 1:1 chat that only matches by letters inside the name ("js" in "Jonas") with someone Teams did not find. The section with the best match leads the list. A chat whose title is exactly the typed text stays first of all, so Enter opens it before and after the answer.

Once the pointer moves over the rows or an arrow key is used, the rows on screen keep their place and new ones come below them. When the pointer leaves, the list takes Teams' order. After an arrow key it stays until the text changes.

A group chat that nobody named, with one other person who also has a 1:1 chat, is hidden while searching. Teams shows that person once.

Without an answer, people come before titles and titles before members. Messages are ranked by how well they match, and newer ones count more.

## Consequences

- Results are there offline and on a slow connection, and match Teams once it answers.
- The order can change once, shortly after typing.
- The limit of three people is our choice, so that chats keep some room. Teams' own limit is not known.
- Find in chat stays newest first.

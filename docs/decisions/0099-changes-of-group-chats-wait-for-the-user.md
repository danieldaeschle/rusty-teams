---
status: accepted
date: 2026-12-26
superseded-by:
---

# ADR 0099: Changes of group chats by the command always wait for the user

## Context

The `teams` command ([#1236](https://github.com/danieldaeschle/rusty-teams/issues/1236)) gets commands that rename a group chat, change who is in it and leave it. Everybody in the chat notices them, and a removed person or a left chat cannot be brought back without the others.

## Decision

- Their own right, **Change group chats**, off by default (`AgentPolicy::manage`). Write access to messages does not include it.
- Each change waits on a card in that chat, also when the review of messages is off. A write window does not open it either.
- The command names people by id. It can add only people from chats the settings allow, so it does not become a way to read the directory.
- New people do not see earlier messages. Sharing them stays in the app.
- A waiting change is not stored. When the app closes it is gone, and the command says that the result is not known.

## Consequences

- One kind of card for changes that are not messages. Later commands that others notice, such as the own status, can use it.
- Group chats only. Teams, channels and meeting chats have other rules and stay in the app for now.

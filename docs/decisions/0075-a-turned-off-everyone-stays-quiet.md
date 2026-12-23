---
status: proposed
date: 2026-12-23
superseded-by:
---

# ADR 0075: An @everyone whose setting is Off stays quiet

## Context

Teams has separate settings for "Personal @mentions" and "Everyone in chat @mentions" (`EVERYONE_MENTIONS_FIELD` in `crates/chatsvc/src/chat_settings.rs`), and an @everyone in a group chat follows its own one (`account_toasts` in `crates/ui/state/src/notify/rules.rs`). With that setting Off, the message could either stay quiet or fall back to the rule for a plain message in the chat ("Chat messages"). Microsoft's help on Teams notifications does not say which, and we found no other source.

## Decision

An @everyone whose setting is Off stays quiet: no banner and no unread mention dot, whatever "Chat messages" says. A personal mention with "Personal @mentions" Off was already handled this way. A message that also mentions me personally shows a banner when either setting asks for one.

## Consequences

With "Everyone in chat @mentions" Off, an @everyone is quieter than a plain message in the same chat. If Teams turns out to fall back to the chat rule, both kinds of mention should change together, in a new record. A changed setting applies to messages that arrive after it: a dot already lit stays until the chat is read.

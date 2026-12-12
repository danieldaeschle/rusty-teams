---
status: proposed
date: 2026-12-12
superseded-by:
---

# ADR 0039: UI preferences of the computer live in app-settings.json

## Context

Every local setting sits in the cache database of one org. A width the user drags, like the chat list column, belongs to the screen and not to an org: after an org switch the column would jump back. `orgs.json` already sits beside the caches for a similar reason.

## Decision

- App-wide UI preferences live in `app-settings.json` in the data folder, beside `orgs.json`. The first one is `chat_list_width`.
- A save reads the file again, changes one setting and replaces the file in one step. A setting the running version does not know stays in the file.
- A missing or unreadable file means the defaults.
- A sign-out keeps the file: it holds nothing about the account. A named account (ADR 0030) has its own data folder and so its own file.
- `--demo` neither reads nor writes it.
- Settings that depend on the account or org stay in the org's cache.

## Consequences

- Other preferences can move there one by one, each with its own migration from the cache.

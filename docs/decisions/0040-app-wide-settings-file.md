---
status: proposed
date: 2026-12-12
superseded-by:
---

# ADR 0040: UI preferences of the computer live in app-settings.json

## Context

Most local settings sit in the cache database of one org. A width the user drags, like the chat list column, belongs to the screen and not to an org: after an org switch the column would jump back.

Options: the cache of the home org, which other orgs would have to open; a second shared database, a lot for one number; a small file beside `orgs.json`, which is app-wide already.

## Decision

- App-wide UI preferences live in `app-settings.json` in the data folder, beside `orgs.json`. The first one is `chat_list_width`.
- A save reads the file again, changes one setting and replaces the file in one step. A setting the running version does not know stays in the file.
- A missing or broken file means the defaults, and the next save replaces it. A file that cannot be read at that moment is left alone.
- A sign-out keeps the file: it holds nothing about the account. A named account (ADR 0030) has its own data folder and so its own file.
- `--demo` neither reads nor writes it.
- Settings that depend on the account or org stay in the org's cache, and none of them go to Teams account properties.

## Consequences

- Other preferences can move there one by one, each with its own migration from the cache.
- Local settings now sit in two places, so a new one needs the question: this computer, or this org?
- Two running apps can overwrite each other's last change of the same setting. The last one wins.

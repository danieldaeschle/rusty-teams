---
status: proposed
date: 2027-01-01
superseded-by:
---

# ADR 0152: What agents read and change lives in a crate without GPUI

## Context

`AppSource` answers the MCP server and the `teams` command. It does not draw anything, but it was in `app-agents-state`, so it could only be built together with GPUI and the whole app state ([#1260](https://github.com/danieldaeschle/rusty-teams/issues/1260)).

It does call code that the window uses too: texts in the language of the app, the activity feed, the draft format, personal accounts, the options of a meeting. Options: move all of that down as well, copy it, or let the app hand it in.

## Decision

`AppSource` lives in `crates/agent-source`, and the app uses it from there. There is one copy.

- **In the crate:** what works with only the store, the sync engine and the Teams services, and is not shown in a window.
- **Not in the crate:** GPUI, the `app-*` crates, `calling` (it brings libwebrtc), texts in the language of the app, the review of drafts and proposals.
- **In between:** what the crate needs from the app is a method of the trait `AppParts`. The app implements it in `agent_api/app_parts.rs`.
- A method leaves `AppParts` when the code behind it can move to a crate without GPUI. New code that needs no window goes into the crate at once.

The browser handling and the sync and live loop can follow in the same way, one pull request each.

## Consequences

- An edit in `AppSource` can be checked without GPUI.
- A test in `crate_layers.rs` keeps GPUI and the `app-*` crates out of every crate directly in `crates/`, except `app`.
- A new need of `AppSource` from the app is one more method in `AppParts`.
- The crate is made for this app. Its interface can change at any time.

---
status: accepted
date: 2026-12-30
superseded-by:
---

# ADR 0134: The Storyline tab signs in to Viva Engage and to nothing else

## Context

Teams shows a Storyline tab in one-on-one chats ([#1920](https://github.com/danieldaeschle/rusty-teams/issues/1920)). It is a page of Viva Engage that works only inside Teams: it asks its host for a token through the Teams SDK. The app gives a page in a dialog only a token for the app's own `api://` resource ([ADR 0123](0123-app-dialogs-in-the-main-window.md)), because any other resource would hand a third party the user's Microsoft token. The Engage app is Microsoft's own and has a resource without `api://`.

## Decision

- **Page:** the address that Teams web opens, `engage.cloud.microsoft/teams-branded-exp/officeusers/{userId}/storyline`, with the other person's id, or the user's own in the notes chat. It runs on Windows in the host page of the app dialogs.
- **Token:** one fixed pair of app id and resource (`MICROSOFT_TABS` in `sdk.rs`), only for a tab, never for a dialog: the Engage app gets a token for its own service. What the page asks for does not matter, the app's manifest and this pair decide.
- **Linux and macOS:** no web view. The tab opens in Teams web in the browser.

## Consequences

- A further Microsoft tab needs an entry of its own.
- When the page cannot start, the tab opens in the browser.

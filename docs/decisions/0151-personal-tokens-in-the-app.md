---
status: accepted
date: 2027-01-01
superseded-by:
---

# ADR 0151: The access tokens of a personal account may be in the memory of the app

## Context

ADR 0031 (point 5) sends every request of a personal account from the page of `teams.live.com`, so that its tokens are never in the memory of the app. The browser can therefore never sleep. With the light page (ADR 0067) it still needs about 141 MB, where the browser of a work account sleeps and needs none ([#1162](https://github.com/danieldaeschle/rusty-teams/issues/1162)).

For a work account the app has held its access tokens in memory all along. A test outside the app showed that the chat list, the profile and the message socket of a personal account work without the page.

## Decision

1. The access tokens and the Skype token of a personal account may be in the memory of the app, as those of a work account are. This replaces the second sentence of point 5 in ADR 0031.
2. The refresh token stays in the page. The browser wakes up to renew the sign-in.
3. The tokens are never written to disk, to a log or to a diagnostics report, and go only to the hosts that Teams web sends them to.
4. Messages move first. Calls follow on their own, after tests of their own.
5. What cannot be sent from the app still goes through the page.

## Consequences

- The browser of a personal account can sleep between two renewals.
- Somebody who can read the memory of the app gets tokens that are valid for up to 8 hours. That is the same risk as with a work account.

---
status: proposed
date: 2026-11-29
superseded-by:
---

# ADR 0025: Refuse personal accounts on the work path until Teams Free exists

## Context

Work or school accounts use `teams.cloud.microsoft` with IC3, Graph and Spaces tokens. A personal Microsoft account (MSA) can complete Microsoft sign-in, but the IC3 Gateway refuses consumer tokens (`AADSTS9002332`). The app used to map that failure to `LoginRequired` and loop. Bug [#167](https://github.com/danieldaeschle/rusty-teams/issues/167) needs a clear stop. Feature [#169](https://github.com/danieldaeschle/rusty-teams/issues/169) tracks a separate Teams Free path on `teams.live.com`.

## Decision

1. On the work path, map consumer-token refusals (e.g. `AADSTS9002332`) to `UnsupportedAccount` with a clear splash and banner. Do not re-open sign-in. Retry about once a minute so a later work or school sign-in in the same browser is picked up without restarting the app.
2. Keep personal Teams Free work on [#169](https://github.com/danieldaeschle/rusty-teams/issues/169). Do not invent consumer hosts; commit them in `docs/research/internal-endpoints.md` only after a live capture.

## Consequences

- Personal users stop looping and see that a work or school account is required until #169 lands. A work sign-in in the open browser is picked up on the next minute, without quitting.
- Feature PRs for the personal path stay gated on `#169` `status: accepted`.

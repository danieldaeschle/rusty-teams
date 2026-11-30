---
status: proposed
date: 2026-11-29
superseded-by:
---

# ADR 0025: Personal Teams path (Teams Free)

## Context

Work or school accounts use `teams.cloud.microsoft` with IC3, Graph and Spaces tokens. A personal Microsoft account (MSA) can complete Microsoft sign-in, but the IC3 Gateway refuses consumer tokens (`AADSTS9002332`). The app used to map that failure to `LoginRequired` and loop. Feature [#169](https://github.com/danieldaeschle/rusty-teams/issues/169) asks for Teams Free parity on `teams.live.com`. Bug [#167](https://github.com/danieldaeschle/rusty-teams/issues/167) needs a clear stop until that path exists.

Options: keep refusing personal accounts with a clear message; add a second protocol path against the consumer web client; or wait for an official Graph API that does not exist for personal Teams chat.

Observing the lawful web client and implementing an independent interoperable client is interface research. The Microsoft Services Agreement restricts reverse engineering except where copyright law expressly allows it. Swiss URG Art. 21 / URV Art. 17 allow gathering interface information for independent interoperable software under limits. This is a product risk decision, not legal advice.

## Decision

1. Ship a work-account client that refuses personal accounts with `UnsupportedAccount` and a clear message until the personal path is ready (#167).
2. Build a separate personal path for [#169](https://github.com/danieldaeschle/rusty-teams/issues/169) against current `teams.live.com` behaviour, evidence-first. Do not invent hosts; commit them in `docs/research/internal-endpoints.md` only after a live capture.
3. Model an active context `Work | Personal`, not a permanent human label. One active Microsoft account in this feature; multi-account comes later. Storage paths use an account/context key so multi-account is not blocked later.
4. Detect context automatically (`userrealm`, then claims / origin after bootstrap login). No manual Work/Personal buttons.
5. Personal requests use page-fetch inside `teams.live.com`. `NativeHttp` stays work-only so consumer SkypeTokens and bearers are not held in Rust memory.
6. Calling, calendar join metadata and undocumented routes each need their own evidence spike. No unsafe credential replay.

## Consequences

- Personal users stop looping and see that a work or school account is required until #169 lands.
- Implementation is staged and blocked on `#169` `status: accepted` for feature PRs.
- Maintenance cost rises: two protocol stacks. Undocumented consumer endpoints can break without notice.
- Multi-account UI stays out of #169. Guest org switch remains work-only.

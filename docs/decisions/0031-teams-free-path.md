---
status: proposed
date: 2026-11-29
superseded-by:
---

# ADR 0031: Personal Teams path (Teams Free)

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

- Personal users stop looping and see that a work or school account is required until #169 lands. The banner's sign-in action lets them switch to a work account without deleting the profile.
- A sanitised capture documents chatsvc `consumer` message read/write and CSA updates on `teams.live.com` (`docs/research/internal-endpoints.md`). `chatsvc::personal` page-fetches those paths with cookies in the Personal tab. When the work path refuses a consumer token, the app persists Personal context and relaunches onto `teams.live.com` with a separate browser profile and CSA/chatsvc sync. `--personal` and `--demo-personal` also start that context.
- Implementation is staged and blocked on `#169` `status: accepted` for feature PRs.
- Maintenance cost rises: two protocol stacks. Undocumented consumer endpoints can break without notice.
- Multi-account UI stays out of #169. Guest org switch remains work-only.
- "Switch account" keeps the work profile and caches, so typing the same work email returns without signing in again, but typing another work email would silently sign back into the old account ([#567](https://github.com/danieldaeschle/rusty-teams/issues/567)). When `GetUserRealm.srf` answers `Work` and the email differs from the home org cache's `me_email`, the prompt shows the sign-out confirmation (ADR 0029) naming both accounts. Confirming removes only the work context (profile, work caches and their keyring calendar credentials, `orgs.json`, banners and shared image cache), leaves personal signed in, and signs in with the typed email in an empty profile.
  - Failed/unknown realm lookups or a missing/unreadable `me_email` skip the question. Because `me_email` is `mail` (else UPN), typing an alias of the same account also asks; cancelling leaves everything untouched.
  - The typed email travels in the `sign-out-pending` marker (`work-email <email>`) and is saved to `account-context.json` only after the removal succeeds and the marker is gone. An unfinished full sign-out is never narrowed to work-only, and an incomplete removal drops the email (`work <attempt>`) and holds the email prompt until the retry finishes or gives up (ADR 0029).
  - On Windows, the removal takes the work WebView2 folder and writes the `os-sso-refused` marker (ADR 0034) as `profile dropped` so the next work sign-in shows Microsoft's sign-in page instead of silently signing in the Windows account. Reaching `Online` clears it.

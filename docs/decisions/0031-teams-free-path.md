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
- "Switch account" keeps the work profile and the work caches, so typing the same work email again returns without a sign-in. The kept profile also signs its own account in again when another work email is typed ([#567](https://github.com/danieldaeschle/rusty-teams/issues/567)). The prompt therefore compares a work email with the `me_email` of the home org's cache. For another email it shows the sign-out question of ADR 0029 with one more line that names both accounts. A yes signs the work account out: the next start removes the work profile, every work cache with the calendar credentials it names in the OS keyring, `orgs.json`, the banners and the image cache, and then signs in with the typed email in an empty profile. Without a yes nothing is removed and the prompt takes another email.
  - Only an email that `GetUserRealm.srf` answers as work is compared. A failed lookup asks nothing, and neither does a cache that holds no `me_email` or cannot be read: in these cases the kept profile still signs its own account in.
  - The personal context stays signed in: its cache and its profile are not touched. The image cache is one folder for both contexts and goes; its pictures load again.
  - The typed email travels in the sign-out marker (`work-email <email>`) and becomes `account-context.json` only after the removal has finished and the marker is gone. A sign-out of both contexts that has not finished yet stays one: a yes then writes the ordinary marker, and the next start asks for the email again. A start that cannot finish the removal asks for an email again and leaves `work <attempt>` for the next start, so the email of the question never meets a cache or a session of the old account. An email typed after such a start is in the place of any email typed after an incomplete sign-out (ADR 0029): the next starts try the removal again and, as after any sign-out left to retry, ask for an email instead of signing in until it is done or given up (ADR 0029). A yes at such a prompt keeps the count of the starts that tried, so the limit still ends a removal that keeps failing.
  - The marker is written whole, through a staged copy. Only an empty marker or a bare attempt number removes both contexts: other text, as from a write cut short, removes the work context alone, and a marker that cannot be read, after a moment of retries for a scanner that holds it, removes nothing and stays for the next start. While a sign-out is left to retry, the start opens in the home org, where the prompt and the notice show. A data folder that cannot be listed fails the removal like a file that cannot be removed. A marker that outlives a finished removal is written again with that start counted and without the email, so a later start stops at the attempt limit instead of removing the sign-in made since. A sign-out given up the same way is counted past the limit, and a later question does not widen into a sign-out of both contexts. The typed email is saved only while no context exists: one chosen at a prompt since the question stays, a personal one included. A yes removes a context chosen before it: the latest choice is the typed email.
  - `me_email` is the account's `mail`, else its user principal name. Someone who types another name of the same account is asked too, and can say no: the question shows the name that returns without a sign-out. Storing the user principal name beside `me_email` would end that, and needs an engine change of its own.
  - The engine keeps the cached `me_user_id`, which is why the caches cannot stay for a second account.
  - On Windows the removal takes the work WebView2 folder. An empty profile would still sign the Windows account in through OS single sign-on, whatever was typed, so the start that finishes the removal, a retry included, also writes the `os-sso-refused` marker of ADR 0034, as `profile dropped`. That write is part of the removal: when it fails, the removal counts as failed and the next start tries again, and the start that failed keeps OS single sign-on off in memory. That first sign-in runs without OS single sign-on and Microsoft's page asks for the account. Reaching `Online` clears the marker, and later starts use OS single sign-on again. Someone who types the Windows account's own email signs in by hand once.

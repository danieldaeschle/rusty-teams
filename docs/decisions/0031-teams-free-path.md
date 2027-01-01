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
5. Personal requests use page-fetch inside `teams.live.com`. `NativeHttp` stays work-only so consumer SkypeTokens and bearers are not held in Rust memory. Since 2027-01-01 they may be: see ADR 0151.
6. Calling, calendar join metadata and undocumented routes each need their own evidence spike. No unsafe credential replay.

## Consequences

- Personal users stop looping and see that a work or school account is required until #169 lands. The banner's sign-in action lets them switch to a work account without deleting the profile.
- A sanitised capture documents chatsvc `consumer` message read/write and CSA updates on `teams.live.com` (`docs/research/internal-endpoints.md`). `chatsvc::personal` page-fetches those paths with cookies in the Personal tab. When the work path refuses a consumer token, the app persists Personal context and relaunches onto `teams.live.com` with a separate browser profile and CSA/chatsvc sync. `--personal` and `--demo-personal` also start that context.
- Implementation is staged and blocked on `#169` `status: accepted` for feature PRs.
- Maintenance cost rises: two protocol stacks. Undocumented consumer endpoints can break without notice.
- Multi-account UI stays out of #169. Guest org switch remains work-only.
- The app bar has "Meet" instead of Calls, as in Teams Free ([#2392](https://github.com/danieldaeschle/rusty-teams/issues/2392)). Only "Join with a meeting ID" is there, which uses the join window of work accounts. Creating a link, scheduling and the list of meetings of that page need requests that are not known yet.
- The calendar of Teams Free is shown and its meetings can be joined ([#2394](https://github.com/danieldaeschle/rusty-teams/issues/2394)). Why: Teams Free has this calendar at `teams.live.com` too (seen by the reporter of the issue), and its web client reads it with the request in `docs/research/internal-endpoints.md`. Two things differ from Teams Free for now. It is read-only, because the request bodies for creating, answering and changing a meeting are not known, and a guessed one could damage a meeting of somebody else. It loads when the calendar is opened, without reminders in the background.
- "Switch account" keeps the work profile and caches, so typing the same work email returns without signing in again. Another work email would land in the old account too ([#782](https://github.com/danieldaeschle/rusty-teams/issues/782)), so the prompt asks to sign the old one out first (ADR 0029) and names both accounts. A yes removes only the work context: profile, work caches with their calendar passwords, `orgs.json`, the banner and image caches, and work pictures opened in other apps. The next start then signs in with the typed email.
  - It asks when `GetUserRealm.srf` answers `Work` and the email differs from `me_email` in the home org's cache. The cached sign-in name (`me_upn`) counts as the same account. Another alias asks too; cancelling changes nothing. A failed lookup or an empty cache does not ask. `--account personal` and `--account personal-<name>` do not ask on Linux and macOS either: their work profile has the name of another account's personal profile (ADR 0030), so it cannot be removed alone. While a removal is unfinished, a failed lookup asks too.
  - The request is `sign-out-pending-work`, with the email and the starts that failed. Older builds ignore the file, as they do the sidecar of ADR 0058, so a downgrade never widens it to both contexts. After three failed starts it is dropped.
  - The profile goes first and the home org's cache last, so after a failed start the prompt still knows whose account is left and asks again. Nothing blocks the prompt meanwhile. A saved work context means a later sign-in owns the files, so the request is dropped without removing anything. A personal context stays while the work account goes. "Switch account" there keeps the request but forgets its email.
  - On Windows the removal also writes the `os-sso-refused` marker (ADR 0034), so Microsoft's page asks for the account instead of taking the one of Windows.
- Since 2026-12-23 the prompt tells personal emails apart, which the line above on `Work` answers did not cover ([#782](https://github.com/danieldaeschle/rusty-teams/issues/782)):
  - `GetUserRealm.srf` has no field that says "consumer". It names the domain `live.com` for outlook.com, hotmail.com, gmail.com and other personal emails, so that means Personal, and the work account stays signed in.
  - The answer for a personal account on another domain can be `Managed`, as for icloud.com, or `Unknown`. Both start in the work window and ask like another work email.
  - The kept personal profile would open its own account, whatever was typed. When the typed email is the account the personal cache was last signed in with, it opens the personal window, also after `Unknown`, and the profile has to name that account before anything syncs. When somebody else is signed in there, or the cache does not say who, a personal email starts in the work window and is handed over (ADR 0057). The handoff does not sign the earlier personal account out, so the personal window can still ask for that by hand.
  - With nobody signed in there, the typed email is only a hint: it can be another alias than the one the page reports, so it is not checked.
  - The first page of the personal window names an account as the `login_hint`, on Windows too: the handoff name, else the account the profile was last signed in with, else the typed email. Without a name `teams.live.com` stops at a page with a "Sign in" button. That page is no sign-in URL, so on Windows the window stayed hidden after a new personal email. A `--personal` start that knows no email still stops there.

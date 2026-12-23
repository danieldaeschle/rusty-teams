---
status: proposed
date: 2026-11-29
---

# ADR 0028: Linux sign-in uses the identity broker for the account it holds

## Context

Tenants with conditional access that requires a registered or compliant device let a sign-in through only when Entra sees the device. On Linux, Microsoft's Intune broker and Himmelblau hold the device's primary refresh token and offer it on the session bus as `com.microsoft.identity.broker1`. Edge, teams-for-linux and linux-entra-sso send the broker's PRT SSO cookie as the `x-ms-RefreshTokenCredential` header to `login.microsoftonline.com`. The managed sign-in browser runs with its own profile and has no such integration, so these tenants reject it.

A user can sign in to accounts the broker does not hold, on another tenant. Options were: send the cookie on every sign-in request (teams-for-linux, which picks the first broker account unless one is configured), a setting that names the broker account, or match the account signing in against the broker's accounts per request.

## Decision

When a broker answers on the session bus, the app pauses Entra sign-in documents of the managed Chromium over CDP (`Fetch`). A request to `https://login.microsoftonline.com` gets the cookie only when it names the account signing in, by the authorize request's `login_hint` or the user name the sign-in page posts (`login`, `loginfmt`), and the broker holds an account with that user name. MSAL's opaque `login_hint` stands for the account the app is signed in as, matched by object id. A request whose names disagree (a `login_hint` and a posted name for different accounts, or two different hints) gets nothing. Redirect hops keep the account of the request they came from. Every other request continues untouched. Without a broker nothing is paused. Only the app's own sign-in browser is intercepted, while the app wants it running: the browser on the debug port must hold the app's profile, and the app connects to the loopback address on that port, whatever address the port's answer names. After the app starts its browser the interception connects again at once.

The broker gets one cookie request at a time. Requests for the same account wait for the one already asked and share its answer: a cookie for five minutes, a failure for thirty seconds. Entra's `sso_nonce` gets a cookie bound to that URL, as linux-entra-sso does. The cookie is asked for with Edge's client id, as teams-for-linux and linux-entra-sso do.

## Consequences

- Device-based conditional access works for the account the broker holds, without a setting and without knowing which app profile is active.
- An account the broker does not hold signs in exactly as before; its sign-in never carries another account's cookie.
- Once the app knows its account, the Teams start URLs carry `login_hint=<user name>`, which Teams passes on to its sign-in (checked with the Teams web client), so even the first sign-in of a fresh profile names the account and gets the cookie.
- On Linux and macOS, until the first sign-in finishes, the hint is the email typed at the cold-start prompt. As soon as the sign-in window holds a signed-in session, and at the latest when the app is online, the running app forgets that email and empties it in its file: the sign-in may have ended in another account. If the file cannot be written, the next start reads the typed email once more and names it only while its cache does not know its user, until it forgets it in turn.
- A cache that knows its user, a cache that cannot be read and a guest org do not use the typed email, and Teams Free never gets it: nobody has checked that it passes a `login_hint` on.
- Earlier versions kept the typed email in the file. After an update a start may name it again when the cache is empty although the profile is signed in (a deleted cache, another `--database`), until the first successful sign-in after the update.
- The hint is part of the start URL. It shows in the machine's process list as an argument of the browser process, it goes to Teams in the query string (and to the MCAS proxy where one is used), and the profile's browsing history may retain it. With the typed email all of that holds from the first start.
- A sign-in that names no account (a first sign-in without a typed email, as after an update from a version without the prompt, before the user types a name; a `sid`-only renewal) gets no cookie until a request names one.
- Teams renews its tokens with MSAL's opaque `login_hint`, not a user name. A `login_hint` without `@` is taken as the account the app is signed in as: the broker account with the app's object id gets the cookie. Until the app knows its account, which it learns after its first sign-in, such a request gets nothing. A user name in the same request decides over the opaque hint.
- Accounts are matched by user name only. A personal Microsoft account registered with the same address as the work account the broker holds gets the work account's cookie on its sign-in to `login.microsoftonline.com`.
- Any page in the managed browser can start a sign-in that names the broker's account and so make it send the cookie to `login.microsoftonline.com`, as Edge does for every page. The cookie only goes to that host: a header added to a paused request does not follow its redirect, to the next hop or to another host (checked with Chromium). Such a page can also make Himmelblau show its PIN dialog for that account, at most once every thirty seconds.
- Another program on the debug port, such as another user's process while the app's browser is down, is never sent a cookie. A sign-in request the app's browser sends before the interception is back after a restart goes without the cookie.
- When the broker cannot mint a cookie silently, Himmelblau asks for the PIN in a dialog. The paused sign-in waits for it, about two and a half minutes at most, then continues without the cookie. A declined prompt is not asked again on every redirect hop, nor by a new sign-in within thirty seconds of it. A silent renewal (MSAL's hidden frame, `prompt=none`) waits ten seconds at most, when MSAL gives up on it anyway. The broker is still asked, so the PIN dialog can show without the user starting a sign-in; a cookie that comes later serves the next request.
- A broker the bus starts on demand gets 25 seconds to answer. While none answers, the app asks again after 2 seconds, doubling up to a minute.
- The Flatpak may talk to `com.microsoft.identity.broker1`.
- Firefox browsers are left out: BiDi interception would add every network event of the Teams page to the one shared BiDi session.
- Since 2026-12-23 it is known that Teams Free passes a `login_hint` on. ADR 0031 says which account a personal start names.

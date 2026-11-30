---
status: proposed
date: 2026-11-29
---

# ADR 0028: Linux sign-in uses the identity broker for the account it holds

## Context

Tenants with conditional access that requires a registered or compliant device let a sign-in through only when Entra sees the device. On Linux, Microsoft's Intune broker and Himmelblau hold the device's primary refresh token and offer it on the session bus as `com.microsoft.identity.broker1`. Edge, teams-for-linux and linux-entra-sso send the broker's PRT SSO cookie as the `x-ms-RefreshTokenCredential` header to `login.microsoftonline.com`. The managed sign-in browser runs with its own profile and has no such integration, so these tenants reject it.

A user can sign in to accounts the broker does not hold, on another tenant. Options were: send the cookie on every sign-in request (teams-for-linux, which picks the first broker account unless one is configured), a setting that names the broker account, or match the account signing in against the broker's accounts per request.

## Decision

When a broker answers on the session bus, the app pauses Entra sign-in documents of the managed Chromium over CDP (`Fetch`). A request to `https://login.microsoftonline.com` gets the cookie only when it names the account signing in, by the authorize request's `login_hint` or the user name the sign-in page posts (`login`, `loginfmt`), and the broker holds an account with that user name. A request whose names disagree (a `login_hint` and a posted name for different accounts, or two different hints) gets nothing. Redirect hops keep the account of the request they came from. Every other request continues untouched. Without a broker nothing is paused.

The broker gets one cookie request at a time. Requests for the same account wait for the one already asked and share its answer: a cookie for five minutes, a failure for thirty seconds. Entra's `sso_nonce` gets a cookie bound to that URL, as linux-entra-sso does.

## Consequences

- Device-based conditional access works for the account the broker holds, without a setting and without knowing which app profile is active.
- An account the broker does not hold signs in exactly as before; its sign-in never carries another account's cookie.
- A sign-in that names no account (a fresh profile before the user types a name, an opaque MSAL `login_hint`, a `sid`-only silent renewal) gets no cookie until a request names one.
- Accounts are matched by user name only. A personal Microsoft account registered with the same address as the work account the broker holds gets the work account's cookie on its sign-in to `login.microsoftonline.com`.
- Any page in the managed browser can start a sign-in that names the broker's account and so make it send the cookie to `login.microsoftonline.com`, as Edge does for every page. The cookie only goes to that host.
- When the broker cannot mint a cookie silently, Himmelblau asks for the PIN in a dialog. The paused sign-in waits for it, about two and a half minutes at most, then continues without the cookie. A declined prompt is not asked again on every redirect hop.
- A broker the bus starts on demand gets 25 seconds to answer. While none answers, the app asks again after 2 seconds, doubling up to a minute.
- The Flatpak may talk to `com.microsoft.identity.broker1`.
- Firefox browsers are left out: BiDi interception would add every network event of the Teams page to the one shared BiDi session.

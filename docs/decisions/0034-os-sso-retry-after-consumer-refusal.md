---
status: proposed
date: 2026-12-09
---

# ADR 0034: A refused consumer token retries OS single sign-on off once

## Context

On Windows, WebView2 can sign in with the OS primary account (OS single sign-on). When Windows itself is signed in with a personal Microsoft account and the device is not joined to a tenant, the work window silently signs into that account. IC3 then refuses the consumer token (`AADSTS9002332`, do not use the /consumers endpoint), the app classifies `UnsupportedAccount` and used to adopt the personal context and relaunch into the personal path. The user never got the chance to sign in with a work account (#350).

Options were: turn OS single sign-on off for everyone, pass the typed email as `login_hint` and hope the page honours it, or retry once without OS single sign-on after a refusal and show the account picker.

## Decision

- A refused consumer token on the work path writes an `os-sso-refused` marker in the data folder and relaunches the work window once. That start turns OS single sign-on off for the sign-in webview and drops the stale work WebView2 profile, so Microsoft's account picker shows.
- A sign-in that OS single sign-on started and Microsoft holds up on the updated terms of use of a personal account (`account.live.com/tou/`) counts as the same refusal (#781). It never reaches a token, so IC3 never gets to refuse it. With OS single sign-on off the page is left alone: the user chose that account.
- Only a second refusal, with the marker already set, follows the account into the personal path as before. That is the user picking the personal account in the picker.
- The sign-out for another work email at the cold-start prompt (ADR 0031) removes the marker with the work account and then writes it again, already `profile dropped`, so the next work sign-in shows Microsoft's page instead of the Windows account. A start that only retried that removal writes it too. The write is part of the removal: one that fails leaves the removal for the next start. A consumer token refused after it follows the account into the personal path at once: the page was already shown.
- Reaching `Online` clears the marker. Sign out removes it with the rest of the account, and "Switch account" removes it too: a refusal of the account switched away from does not hold for the next one.
- One relaunch per process: the sync and realtime loops can both refuse before the process quits.
- Linux and macOS keep their behaviour: the browser sign-in already follows the account, so the marker is only read on Windows.

## Consequences

- People whose Windows account is their work account keep the seamless OS single sign-on.
- People whose Windows account is personal see the Microsoft account picker once instead of being silently switched to Teams Free.
- The work WebView2 profile is dropped, so the sign-in starts over. The personal cookies it held are lost with it; that is intended, they were in the wrong profile.
- When the profile cannot be removed (files still locked), the app still starts without OS single sign-on and records it in the diagnostics log; the picker may then not appear and "Switch account" is the way out.
- A marker left by a crash is removed by the next successful connection or sign-out.

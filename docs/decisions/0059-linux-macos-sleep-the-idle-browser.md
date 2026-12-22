---
status: proposed
date: 2026-12-21
superseded-by:
---

# ADR 0059: Linux and macOS stop the idle managed browser

## Context

ADR 0022 and 0042 park the idle Teams tab on Linux and macOS with a Chromium browser. Parking unloads the Teams web app, but the managed Chrome, Brave or Firefox process stays up: a parked work session still holds a few hundred megabytes, and Firefox never parks. Windows already parks after 60 s and then sleeps after 180 s by closing WebView2, so the idle host uses no browser memory. The options were to leave the process running, to park more aggressively, or to stop the managed browser the way Windows sleeps and start it again when a request needs the page.

## Decision

On Linux and macOS, a signed-in work session stops the managed browser after it has been idle for 180 s (Windows `SLEEP_AFTER`). Chromium sleeps only after the tab is parked; Firefox has no park step and sleeps from the same idle clock. `Browser::stop` sets `wanted` to false, so the watchdog does not restart it, and the stop keeps the MSAL cache-key cookie in the profile (ADR 0003: the session lives in the profile, not as a token file).

`Transport::check` and `diagnose` do not start a sleeping browser. `open` starts it headless on the park URL (`robots.txt` of the Teams origin) so a token lookup can read the MSAL cache; behind MCAS it starts on the start URL. `wake` starts it on the Teams start URL. After sign-in, a work Chromium or Firefox session that is not on MCAS and not on a guest tenant goes headless on the park URL instead of reloading the Teams web app. Personal (`teams.live.com`, ADR 0031), a visible sign-in window, a call that holds the tab, MCAS and a guest-tenant tab do not sleep.

## Consequences

- An idle work session drops the managed browser to 0 MB until the next page-backed call. Cached `NativeHttp` traffic does not wake it.
- The first call after sleep waits for a headless start. A 24 h silent renewal, CAE or MFA still needs the browser and the profile cookies.
- Guest orgs and MCAS keep the browser running: a wake on the plain start URL would drop `tenantId`, and the park page can become a blocked download on the proxy.
- Parking (ADR 0022, 0042) stays. `Memory.simulatePressureNotification` stays Windows-only: the parked renderer is already gone.

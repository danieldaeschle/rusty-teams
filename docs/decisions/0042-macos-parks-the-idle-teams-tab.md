---
status: proposed
date: 2026-12-15
superseded-by:
---

# ADR 0042: macOS parks the idle Teams tab too

## Context

ADR 0022 parks the idle Teams tab on Linux with a Chromium browser and leaves macOS out because nobody had run it there. With a Chromium browser, macOS uses the same CDP session and park loop, so that was the only reason. Unparked, the hidden browser keeps the whole Teams web app loaded: on one account after 16 hours, the Teams renderer held 695 MB and the app and browser together held 1,311 MB. The options were to leave macOS unparked, to try Chromium memory flags, or to park as on Linux.

## Decision

macOS parks the idle Teams tab with a Chromium browser, with the same park loop, quiet period and MCAS rule as Linux (ADR 0022). On both, a tab that a guest org's sign-in moved onto that tenant does not park: a wake loads the plain start URL, which drops the tenantId. A guest-org session whose tab stays on the plain start URL still parks, since the wake brings it back to the same URL. Firefox browsers still do not park, because the park navigation goes over a raw CDP transport. Personal does not park.

## Consequences

- On that account, parking the tab of the 16-hour session took the app and browser from 1,311 MB to about 600 MB of footprint. A fresh start that parked stayed at 380 to 450 MB over 76 minutes. The Teams renderer exits after the navigation, so no memory-pressure call is needed.
- The trade-offs of ADR 0022 now hold on macOS too: a page-run write that overlaps the navigation fails with `WriteInterrupted`, and a tab on the MCAS proxy never parks.
- The browser still starts on the full Teams page. It parks about a minute after the last open or wake, once signed in, so memory peaks until then.

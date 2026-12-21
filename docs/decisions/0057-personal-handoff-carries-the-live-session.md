---
status: proposed
date: 2026-12-21
superseded-by:
---

# ADR 0057: The personal handoff carries the Teams Free session

## Context

`GetUserRealm` answers `Unknown` for a Microsoft account on a custom domain. The cold start then opens the work window (ADR 0031). After that window lands on Teams Free, the app relaunches onto the personal profile, which is empty, so the user signs in a second time. The Teams web client keeps that Microsoft session in the `live.com` and `login.microsoftonline.com` cookies.

Options: start every `Unknown` address on the personal path; copy the whole work profile; ask for the second sign-in; or copy only the live-session cookies into the personal profile.

## Decision

- Keep `Unknown` on the work path. A later work sign-in still belongs there.
- Keep the work and personal browser profiles separate. Do not copy either profile directory.
- Before the personal relaunch, read the work browser's cookies, keep the `live.com` and `login.microsoftonline.com` session, and write those cookies into the personal profile. Copy only while the work Teams Free page still names the account saved at the handoff. Session cookies get an expiry so they survive that restart. The cookies stay in the two browser profiles. Rust still does not hold consumer tokens (ADR 0031 decision 6).
- If the copy fails, put the personal profile cookies back to the snapshot taken before the write. A profile this copy created is dropped only when that restore cannot run. The personal start then asks for sign-in as before.

## Consequences

- A custom-domain personal account signs in once. The second window stays closed when the carried session is accepted.
- The personal profile holds the same Microsoft session cookies the work window just received. Sign-out still deletes both profiles.
- Windows WebView2 has no managed-browser cookie copy yet, so that handoff still signs in again.

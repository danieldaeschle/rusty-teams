---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0058: Snap Firefox keeps its profile under ~/snap; leftover holders defer only that profile

## Context

Ubuntu's confined Firefox snap cannot write a profile under `~/.local/share`. The session then fails to lock and Firefox reports that it is already running (#514). Sign-out (ADR 0029) used to erase only the app-data profiles. After the snap move it also has to stop a leftover holder and erase `~/snap/<name>/common`.

Stopping that leftover process must not block deleting account caches (or a later sign-in is wiped when the pending marker retries). Deleting the profile while the process still lives would report a finished sign-out while the session stays in memory.

## Decision

- A Firefox-family snap keeps the managed profile in `~/snap/<name>/common`, which the snap can write. Sign-out lists those folders as well as the app-data profiles.
- When `stop_leftover_profile_browsers` cannot stop a holder, only that profile is deferred. Account caches, calendar credentials and the current selection still go.
- The count-only `sign-out-pending` marker retries account files. Leftover profile paths live in `sign-out-pending-profiles`, which older builds ignore. A later sign-in that has already replaced the caches skips leftover stop and delete. The first start after "Sign out" never skips the removal, because the context saved then is its own. When a start cannot finish, the marker takes the modification time of the context that is still there; a context with another time on the next start is a later sign-in.

## Consequences

- Snap Firefox can start. Sign-out still matches ADR 0029 for the account files.
- A leftover Snap session may remain on disk until the sidecar retry succeeds, or until a later sign-in reuses that profile path.
- A downgrade that understands `sign-out-pending` but not the sidecar will not replay leftover paths as a full wipe.

---
status: proposed
date: 2026-12-21
superseded-by:
---

# ADR 0082: Nightly update channel follows the running build and never downgrades

## Context

Users testing upcoming fixes want to opt into nightly pre-release builds from Settings > General (`updates.nightly`), and later return to stable releases without manually reinstalling.

Options:
- Always default `updates.nightly` to off, even for users already running a nightly build; or default it based on the running build.
- On opt-out, immediately downgrade back to the latest stable release; or stay on the running nightly build until a newer stable release ships.

## Decision

- Until the user explicitly stores `updates.nightly`, the default follows the running build: a nightly build defaults to nightlies enabled, and a stable build defaults to nightlies disabled.
- The effective nightly choice is also stored in a `nightly-channel` file beside the shared staging folder so multiple accounts running the same executable agree on which updates to keep.
- Opting out of nightlies never downgrades the installed binary. The user stays on their current nightly version until a newer stable release is published.
- Opting out immediately discards any offered or staged pre-release (identified either by GitHub's `prerelease` flag or by a pre-release tag suffix) and closes the tracked update dialog if it belongs to that discarded update.
- When IT disables updates (`updater::updates_disabled()`), the shell poll leaves existing staged files untouched rather than deleting them.

## Consequences

- Users who explicitly install a nightly build continue to receive nightly updates without flipping a setting, while stable users stay on stable releases until they opt in.
- Opting out avoids breaking local data formats or migrations that a downgrade could hit, at the cost of running the current nightly build until the next stable tag overtakes it.
- Staged pre-releases are never silently installed after a user opts out, and IT's disable-updates switch pauses update activity without mutating the staging folder.

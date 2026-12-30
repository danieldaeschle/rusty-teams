# 0124 — Single-file Flatpak bundles check releases and open the release page

- Status: proposed
- Updates: `0014` (replaces the line saying `FLATPAK_ID` does not check and hides the settings row)

## Context

ADR `0014` suppressed release checks inside a Flatpak (`FLATPAK_ID`) on the assumption that Flatpak updates through the package repository. However, `packaging/linux/flatpak-bundle.sh` builds a single-file `.flatpak` bundle without `--repo-url`, so `flatpak update` finds nothing and users stay silently on older releases (missing security fixes as well).

## Decision

- Remove the `FLATPAK_ID` early return from `linux_update::checks_releases()`.
- Keep `updater::self_update_allowed()` returning `false` inside a Flatpak (`linux_desktop::Layout::current()` returns `None` when `FLATPAK_ID` is set), so `linux_update::check()` always takes the notice-only path (`check_notice`), showing the update dialog and opening the release page without downloading or replacing `/app/bin/teams`.

## Consequences

- Single-file Flatpak users are notified of new releases and can update manually from the release page until the app is published on a Flatpak repository (e.g. Flathub).
- ADR `0014` stays intact as the historical record of the original shipped decision.

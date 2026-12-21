---
status: proposed
date: 2026-12-15
---

# ADR 0052: The Linux UI font follows the desktop by default

## Context

Every platform drew the UI in the bundled Google Sans Flex. On Linux this made the app the one window on the desktop that ignored the user's UI and monospace font. Options were: keep the bundled font everywhere, add an opt-in "System font" setting, or follow the desktop by default with a setting to go back.

## Decision

On Linux the default is "System font". The UI font comes from GNOME's `font-name` or, without it, fontconfig's `sans-serif`; the monospace font comes from `monospace-font-name` or fontconfig's `monospace`. A family the text system does not know is ignored and the bundled font stays. Settings > Appearance > Font offers "Teams font" to go back to the bundled Google Sans Flex. Windows and macOS keep the bundled font and show no setting.

Icons stay the bundled glyphs: a screen must keep the same meaning of icons as the Teams web client (`GUARDRAILS.md`), and the system icon theme has no equivalent for many Teams icons.

## Consequences

- Existing Linux installs switch to the system font on update, as they have no saved choice.
- The text size stays the app's own; it does not follow the desktop's font size.
- The fonts are read once at start and when the user picks "System font", not when the desktop setting changes later.
- Text metrics differ between desktops, so layouts have to cope with a different font.

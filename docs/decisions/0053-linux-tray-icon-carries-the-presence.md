---
status: proposed
date: 2026-12-17
superseded-by:
---

# ADR 0053: The Linux tray icon carries the presence

## Context

ADR 0036 made the tray item name a one-colour glyph the panel recolours, in two versions: plain, and with a red dot for unread mentions. Teams puts the presence on its notification-area icon instead and leaves unread activity to the taskbar count badge. [#827](https://github.com/danieldaeschle/rusty-teams/issues/827) asked for the same and carries the ruling.

A one-colour glyph cannot carry a presence. The host paints the whole glyph in one colour, so green, amber and red come out the same. GTK does recolour the `success`, `warning` and `error` classes separately, and Plasma has `ColorScheme-PositiveText` and its siblings, but then the panel theme picks the presence colours. Available has to read as the green Teams uses, not as whatever a theme calls success, and not every icon theme defines those classes at all.

## Decision

The tray icon shows your own presence as a dot in its corner, in the colours `status_glyph` uses in the app: green for Available, amber for Away, red for Busy and Do not disturb, magenta for Out of office, grey for Offline. The colours are one fixed set of constants beside the tray, the dark scheme's values. `theme` would answer from the tray's thread, but it answers for the app's window, and the panel the icon is drawn into has a shade of its own.

A presence the app does not know yet shows no dot, and that is the one case the item still names the symbolic glyph. With any other presence the item sends an empty `IconName`, so the host takes the coloured pixmap. Only the plain glyph goes into the user's `hicolor` now; an unread glyph an earlier version left there is deleted.

Unread mentions leave the Linux tray icon. The Windows and macOS icons still carry them, and the count stays on the taskbar badge.

## Consequences

- Proposed to supersede ADR 0036. A signed-in user sees the coloured pixmap, so the icon no longer follows the panel's text colour.
- A theme that does not recolour symbolic icons no longer shows a washed-out glyph on a light panel: the glyph is only used before the presence arrives.
- The presence is readable without opening the app.
- The dot matches the one on your own avatar on the default scheme only. Switching the app to
  Light, Teams or High contrast moves the avatar's green, amber and red and leaves the tray's
  where they are. High contrast is the one that smarts, since it exists for legibility. Fixing
  it means re-rendering the icon on an appearance change, which nothing does today.
- Unread mentions have no mark on the Linux tray icon at all. The count badge is the Unity
  `LauncherEntry` interface, which only Unity-compatible docks implement, so on a panel
  without one a closed window shows no unread anywhere. That follows the ruling in #827;
  reopen it there if the badge turns out to be too thin a fallback.
- The Windows taskbar overlay icon, the other half of #827, is unchanged.

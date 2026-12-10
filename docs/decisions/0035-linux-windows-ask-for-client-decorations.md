---
status: proposed
date: 2026-12-10
---

# ADR 0035: Linux windows ask for client decorations, call cards use the layer shell

## Context

The app draws its own title bar with window buttons, and its ring and meeting cards are bare popups. GPUI asks the compositor for server decorations unless told otherwise. GNOME has none and falls back to the client side, so the app looked right there. KWin grants them: the main and call windows got a KDE title bar above the app's own, and every popup got a title bar too.

A Wayland client also cannot place its own window, so ring and meeting cards opened wherever the compositor put them, not in the notification corner (ADR 0015 covers message toasts, which go through the notification service).

Options were: keep server decorations and hide the app's title bar on KDE (two layouts to keep), ask for client decorations everywhere, and for the cards: leave them floating, force XWayland, or use `zwlr_layer_shell_v1` where the compositor has it.

## Decision

Every window the app opens on Linux asks for client decorations. A fixed-size window gets no client frame (shadow, border, resize band) from the vendored `window_border`, so popups stay bare.

On Wayland, ring and meeting cards open as layer-shell surfaces on the overlay layer, anchored to the notification corner at the stack's margins, without keyboard focus. A compositor without layer shell (GNOME) and X11 keep the floating window. A layer surface cannot be moved, so a card whose slot changes is closed and opened again in the new slot.

## Consequences

- One title bar on KDE and on X11 with a compositor; the window buttons are the ones the app draws in the desktop's style.
- Cards sit in the corner on KDE and wlroots compositors and show above fullscreen windows, like the topmost card on Windows.
- The compositor picks the output of a card, normally the focused one, not the main window's.
- A user who prefers the desktop's own title bar has no setting for it.
- X11 without a compositor still falls back to server decorations.

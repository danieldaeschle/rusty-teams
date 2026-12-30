---
status: accepted
date: 2026-12-30
superseded-by:
---

# ADR 0136: The interface is turned around in GPUI, not in every view

## Context

Teams lays the whole interface out from the right for Arabic ([#2075](https://github.com/danieldaeschle/rusty-teams/issues/2075)). GPUI has no reading direction. Several hundred places in the app say `left`, `right`, `pl` or `mr`, and a new view would forget it.

## Decision

- **One place:** `left` means the side where reading starts. Our GPUI copy lays everything out as ever, and `TaffyLayoutEngine::layout_bounds` turns each box around inside its parent. Borders, corners, text alignment, popovers without a position and icons that point sideways follow (`vendor/gpui-pre/src/mirror.rs`).
- **When:** `apply_locale` switches it with the language (`ar`, and `he`, `fa`, `ur` once they exist). It is one switch for the whole app.
- **What stays:** pictures, shared screens, players, code and time fields are wrapped in `left_to_right(..)`. The window buttons of macOS stay on the left.
- **Text:** a message keeps the direction of its own first letter, as `dir="auto"` in Teams.

## Consequences

- A place that calculates with the pointer or with measured bounds uses `Bounds::from_start` instead of `x - left`, and a list that takes the arrow keys uses `reading_key`.
- An element that is placed at a window position (`anchored().position(..)`, `prepaint_as_root`) is not turned around: its position is already the real one.
- Tests that hold a language with `locale_test_lock` get its direction too, so the layout guard checks Arabic from the right.

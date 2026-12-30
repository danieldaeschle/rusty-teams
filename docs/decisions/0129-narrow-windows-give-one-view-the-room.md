---
status: accepted
date: 2026-12-30
---

# ADR 0129: In a narrow window one view takes the whole room

## Context

Two views were lost in a small window: the thread pane covered part of the messages (#2142), and speed dial disappeared from the calls page (#2141). How Teams arranges both at these widths is not checked.

## Decision

- The thread pane takes the whole width when the messages have no room beside it. Its close button brings them back. The width the user chose for a bigger window is kept.
- On the calls page a "Speed dial" button shows speed dial in place of the dial pad.

## Consequences

- If a look at Teams shows another arrangement, that one replaces this record.

---
status: accepted
date: 2027-01-01
superseded-by:
---

# ADR 0147: The whiteboard opens inside the app on Windows

## Context

Teams shows a shared whiteboard in the call window, ready to draw on, and lets you share one ([#1892](https://github.com/danieldaeschle/rusty-teams/issues/1892)). The board is a web page of Microsoft that only works with tokens from its host. Only Windows can show a web page inside our windows today.

## Decision

- **On Windows the board stands on the stage of the call**, and "Microsoft Whiteboard" is in the share panel under "More", as in Teams.
- **On Linux and macOS the board opens in the browser.** "Whiteboard" stays in the "More" menu of the call there. Teams has it in the share panel only.
- **Every meeting chat has a "Whiteboard" tab**, after "Recap" and before "Storyline", as in Teams. On Windows the board stands in the chat, on Linux and macOS the tab opens the browser.
- **The page gets tokens only for the Whiteboard app, and only on a whiteboard host.** The address comes from other people in the meeting.
- **The page is loaded while a board is shared or its tab is open, not before.** Teams loads it ahead. We save the memory.

## Consequences

- A board takes a few seconds to appear.
- When the page does not load, a board of somebody else can still be opened in the browser. An own board stops being shared, so the others do not wait for an empty one.

---
status: proposed
date: 2026-12-11
---

# ADR 0039: A faint bar stands in for a chat list line that is being looked up

## Context

A listed chat whose last message has no readable line (a call or event with nothing cached before it, a file or card the listing has no text for) gets its line after the sidebar sync, from one read of its newest messages. Until then the row has no line.

Teams shows no loading state for a list line. The user asked for one, so a row waiting for its line does not look like a chat without messages.

Options were: show nothing until the line arrives (as Teams does), an animated shimmer, or a static placeholder.

## Decision

- A row whose line is being looked up shows a faint static bar where the line goes. A row known to have no line shows nothing, as before.
- The bar does not animate: a waiting row costs no frames, and reduced motion needs no special case.
- The fill tells the chat list about filled lines at most every 2 seconds and once at the end of a run, not once per chat.
- The demo shows the bar on one chat, statically.

## Consequences

- This is a deliberate deviation from "same states" in `GUARDRAILS.md`, taken at the user's request. It is local and visual only: nothing is sent, and no Teams data changes.
- Rows fill in small batches rather than one by one.
- If the request is withdrawn, removing `Preview::Loading` and the bar restores Teams' look; the fill itself stays.

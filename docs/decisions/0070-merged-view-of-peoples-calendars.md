---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0070: People's calendars can share one grid

## Context

Teams shows each ticked colleague in an own block of days beside the user's calendar. With several people the blocks scroll out of view, and a free slot for everyone is hard to spot. Outlook can also lay the calendars over each other; Teams has no such switch.

## Decision

Side by side stays the default, as in Teams. A Merge button in the calendar header, shown while a colleague is ticked in Day, Work week or Week, puts everyone in one grid. Each entry has its person's colour and name. The choice stays in the local calendar preferences: Teams does not know this setting.

"Automatic" colours come from Teams' own 15 swatches and skip the ones picked for somebody else, so people stay apart in the merged grid.

## Consequences

- A meeting the user shares with a colleague appears once per calendar, as in Outlook.
- Month has one grid either way, so the button is hidden there.
- "Automatic" colours can change when a person is added, removed or gets a colour, not when the list is sorted.

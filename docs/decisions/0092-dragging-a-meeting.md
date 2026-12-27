---
status: proposed
date: 2026-12-25
---

# ADR 0092: Dragging a meeting saves it like an edit

## Context

A meeting I organize can be dragged to another time in the week and day grids ([#1716](https://github.com/danieldaeschle/rusty-teams/issues/1716)). Outlook does the same ([MC1457230](https://mc.merill.net/message/MC1457230)). It replaces the "no drag to move a meeting" line of [ADR 0072](0072-editing-a-meeting-sends-only-the-changes.md).

## Decision

- The same meetings as Edit can be dragged, and only in the user's own calendars. The drop is saved through the edit's PATCH, with the new start and end and nothing else.
- When people are invited, or the meeting is online, the drop first asks with the new time and "Send update", so a slip of the mouse tells nobody. An occurrence of a series asks "This occurrence" or "Entire series" instead. An appointment without other people moves at once.
- "Entire series" moves the time of day only, so it is offered when the drop stays on the same day. The series master keeps its date and takes the dropped time of day, in the zone the series was made in, so it keeps its wall-clock time across clock changes.
- Dragging the bottom edge changes only the end, with the same question. It is at least one grid step long and ends before midnight. An occurrence offers only "This occurrence": the series move keeps each length.

## Consequences

- People invited get the update after "Send update" or the choice for the series.
- "Entire series" moves past occurrences too.
- Outlook may reset occurrences that were changed one by one when the series time changes.

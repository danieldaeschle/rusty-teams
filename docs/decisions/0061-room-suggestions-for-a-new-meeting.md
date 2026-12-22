---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0061: Which rooms a new meeting suggests, and how all of them are listed

## Context

The new meeting form of the Teams web client suggests three rooms with their availability and seats, and has "Browse all rooms". We have no source for how Teams ranks the suggestions, or for what its list of all rooms looks like.

## Decision

- Suggestions are ordered by availability first: free, unknown, taken. Within each, rooms that seat everybody come first. Taken rooms fill the three places when nothing better is left, marked "Unavailable", so the field is not empty in a fully booked building.
- "Browse all rooms" lists every room in the same popup, filtered while typing. It does not open a view of its own.
- Availability is asked for in batches of at most 140 rooms, for the rooms in view, and again while scrolling.

## Consequences

- Both can differ from Teams. A source for the Teams behaviour replaces this record.
- A room can still decline. Outlook reports that by mail and in the event, as for any invitation; the form does not wait for the answer.

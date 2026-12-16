---
status: proposed
date: 2026-12-17
---

# ADR 0044: MCP calendar details have their own permission

## Context

`list_meetings` returned only titles, times, the organizer display name, join links and meeting chat ids. Agents syncing an external calendar need the iCalendar UID, attendees, description and location, plus recurrence and cancellation fields. Descriptions and attendee lists are more sensitive than a title and a time, and a description is untrusted text written by the meeting organizer (#808).

Options were:

- Return the extra fields under the existing **Calendar and meetings** permission.
- Add a separate permission, off by default, next to the existing calendar and transcripts permissions.

## Decision

- Add a **Calendar details** toggle under Settings > MCP, off by default (`AgentPolicy::calendar_details`).
- With the toggle off, `list_meetings` keeps its existing output and omits cancelled events.
- With the toggle on, `list_meetings` also returns `id`, `ical_uid`, `event_type`, `series`, `series_master_id`, `is_series_master`, `cancelled`, `last_modified`, `time_zone`, `show_as`, `sensitivity`, `location`, plain-text `description`, and `attendees` (name, address, response, required). Cancelled events are included with `cancelled: true`.
- Missing body or attendee details are filled from the event's existing detail endpoint when the toggle is on; one failed detail request keeps the list fields for that event.
- The tool description and server instructions warn that descriptions and attendee names are untrusted content.

## Consequences

- Syncs can match events across runs by `ical_uid` and see deletions through cancelled events without joining the shared calendar as a separate source.
- Enabling the permission adds one detail request per visible non-cancelled event while listing meetings.
- The shared calendar permission alone does not expose attendee details or message bodies to agents.

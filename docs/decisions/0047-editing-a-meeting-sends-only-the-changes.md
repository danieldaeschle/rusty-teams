---
status: proposed
date: 2026-12-14
---

# ADR 0047: Editing a meeting sends only the changes

## Context

Teams lets the organizer edit a meeting and send the update ([Schedule a meeting in Teams](https://support.microsoft.com/en-us/office/schedule-a-meeting-in-microsoft-teams-943507a9-8583-4c58-b5d2-8ec8265e04e5): "opening the meeting details, choosing a new time, and selecting Send update"). Rusty Teams opens the New meeting form on the meeting and saves with a Graph `PATCH /me/events/{id}`. The form only knows part of an event (no attendee types, no rooms, no rich body, one date), so writing the whole form back would lose data. Choices on the table:

- send the whole form, or only the fields that changed;
- where the body's Teams join block and the attendee roles come from: the copy the form opened with, or the server;
- what an edit of a recurring meeting changes: the occurrence or the series;
- which meetings get Edit at all.

## Decision

- Only changed fields go into the PATCH. Unchanged fields (body, attendees, series pattern) are never written.
- Right before the PATCH the event is read again from Graph. Edited details replace only the organizer's own text: the body is split at the line of underscores that opens Teams' join block, and the server's block is put back unchanged. A changed people list is applied to the server's attendee list: kept and unseen entries (rooms, optional attendees, entries without an address) stay exactly as they are, removed people go, new people come in as required.
- Edit opens the form only after the meeting has been read with its full body and attendees, never from the list preview.
- Times go to Graph in UTC. The form's local times come from the system zone, which can differ from the mailbox zone.
- An occurrence of a series is edited as that occurrence only; Repeat is hidden. The id lookup by iCalUId is skipped for occurrences because it finds the series master.
- Edit is shown to the organizer of a one-day, not all-day Outlook meeting. The form has one date and two times.

## Consequences

- The organizer's details are edited as plain text: links and formatting in their own part become plain text when they change it. The join block keeps its formatting.
- No "edit the series" yet, no Edit for all-day, multi-day, Google or CalDAV meetings, and no drag to move a meeting in the grid.
- Every save costs one extra GET, which keeps the join block and attendee roles current even if the meeting changed elsewhere since the form opened.

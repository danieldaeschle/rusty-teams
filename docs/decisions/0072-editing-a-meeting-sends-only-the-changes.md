---
status: proposed
date: 2026-12-14
---

# ADR 0072: Editing a meeting sends only the changes

## Context

Teams lets the organizer edit a meeting and send the update ([Schedule a meeting in Teams](https://support.microsoft.com/en-us/office/schedule-a-meeting-in-microsoft-teams-943507a9-8583-4c58-b5d2-8ec8265e04e5): "opening the meeting details, choosing a new time, and selecting Send update"). Rusty Teams opens the New meeting form on the meeting and saves with a Graph `PATCH /me/events/{id}`. The form only knows part of an event (no attendee types, no rooms, no rich body, one date), so writing the whole form back would lose data. Choices on the table:

- send the whole form, or only the fields that changed;
- where the body's Teams join block and the attendee roles come from: the copy the form opened with, or the server;
- what an edit of a recurring meeting changes: the occurrence or the series;
- which meetings get Edit at all.

## Decision

- Only changed fields go into the PATCH. Unchanged fields (body, attendees, series pattern) are never written.
- Right before the PATCH the event is read again from Graph, under the id the PATCH goes to. Edited details replace only the organizer's own text: the body is split at the line of underscores that opens Teams' join block, the last one before the first join link (or at the bare join link a meeting created in several calendars ends with), and the join part is put back. A meeting created without details has no such line: its body is only the join block, and the edit adds the line. A changed people list is applied to the server's attendee list: kept and unseen entries (booked rooms, entries without an address) stay exactly as they are, removed people go, new people come in with the role of their field, and somebody moved between the two fields changes the role.
- The location is shown as text and written only when it was changed. A room can be added; a booked room is not taken away here, whatever the text says.
- All day, Teams meeting and Private are not offered: the form cannot tell all of them from what it reads. Someone removed elsewhere meanwhile stays removed.
- Nothing is written when that read cannot back the change: no attendee list, no readable body, an online meeting without a join part, a join link anywhere outside the join part, or a text that is no longer the one the form opened with. The form stays open with a message.
- Times the user did not touch are never sent, even when the form cannot show them exactly (seconds, the repeated hour when clocks go back).
- Edit opens the form only after the meeting has been read with its full body and attendees, never from the list preview.
- Times go to Graph like those of a new meeting: in the mailbox zone when that gives the same moment, else in UTC. A meeting that starts to repeat gets both times again in the mailbox zone, because a series repeats in the zone of its start.
- An occurrence of a series is edited as that occurrence only; Repeat is hidden. The id lookup by iCalUId is skipped for occurrences because it finds the series master.
- Edit is shown to the organizer of an Outlook meeting that is not all-day. It may run over several days, since the form has an end date (#1516). A meeting that also has a Google or CalDAV copy gets no Edit: the PATCH reaches only Outlook, and [ADR 0002](0002-optional-calendars-beside-outlook.md)'s single entry would split in two.

## Consequences

- The organizer's details are edited as plain text: links and formatting in their own part become plain text when they change it. The join block keeps its formatting.
- No "edit the series" yet, no Edit for all-day, Google or CalDAV meetings, and no drag to move a meeting in the grid.
- Every save costs one extra GET, which keeps the join block and attendee roles current even if the meeting changed elsewhere since the form opened. A change in the moment between that GET and the PATCH can still be overwritten.
- A Google or CalDAV copy is only known while that calendar is shown. With it switched off, an edit moves the Outlook copy alone and the other one has to be moved by hand.

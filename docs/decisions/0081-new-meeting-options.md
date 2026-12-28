---
status: proposed
date: 2026-12-23
superseded-by:
---

# ADR 0081: What the new meeting form sends when an option is left alone

## Context

The event form of the Teams web client has a reminder menu with "15 minutes before" checked, and a menu for optional attendees. Graph has no endpoint for the default reminder of a mailbox, and we do not know whether Teams shows that default or a fixed value.

## Decision

- The reminder starts with "15 minutes before" checked, as in the Teams form, and is always sent. The menu has only the choices of Teams.
- "Add optional attendee", the wording of the Teams scheduler, opens a second people field below the first. Somebody in both fields is invited once, as required.
- An all-day event covers one day and is sent as midnights in the mailbox time zone, never converted from the computer's zone.
- "All day" changes Show as from Busy to Free, as Teams does. Something the user picked stays, and switching "All day" off goes back to Busy. We have no source for these two.
- Google and CalDAV get what they know: all day, optional people, private and the reminder. They have no Outlook categories, so the form offers categories only when an Outlook calendar gets the event.

## Consequences

- A user with another default reminder in Outlook has to pick it in the form. A way to read that default replaces the fixed value.
- An all-day event runs from the start date to the end date of the form, both included. Graph, Google and iCalendar get the midnight after the last day.
- Without a Teams link, the copies in several calendars are matched by the UID that Outlook gives the event. Google keeps it in a private property of the organizer's copy, not as the event's UID, so guests do not get one UID from two organizers.
- The app's own toast follows the reminders of a Google event, "Don't remind me" included. A CalDAV event without an alarm still gets the toast: "off" and "never set" look the same there.

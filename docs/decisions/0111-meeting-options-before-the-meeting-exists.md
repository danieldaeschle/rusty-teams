---
status: accepted
date: 2026-12-27
superseded-by:
---

# ADR 0111: Options of a new meeting are set right after it is created

## Context

The New meeting form of Teams lets the organizer pick the meeting options before the meeting is sent ([#1516](https://github.com/danieldaeschle/rusty-teams/issues/1516)). Teams loads that form from Outlook, and its requests are not known. The options service the app already uses (`meetings/v1/options`) needs the join link, so it can neither read nor write anything before the meeting exists.

## Decision

- **Form:** "Meeting options" beside the Teams meeting switch opens the options in place of the form. It is offered for a new meeting with Teams on.
- **Default:** an option nobody touched says "Default" and is not written. The organization's policy decides it, and the app cannot read that before the meeting exists.
- **Save:** the meeting is created first, then the picked options that differ from what the meeting got are written with the requests of the options dialog. This takes at most 20 seconds. With Outlook the invitation is out by then; where the app creates the Teams link itself, the options are set before the calendars are written.
- **Not set:** the meeting stays, and a warning says that not all options were set. It is not an error, because sending the form again would create a second meeting.

## Consequences

- With Outlook as the calendar, the invitation goes out a moment before the options are set.
- The form cannot show what the organization's default is.

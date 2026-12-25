---
status: proposed
date: 2026-12-24
superseded-by:
---

# ADR 0089: How a new meeting repeats

## Context

The event form of the Teams web client has "Recurring" with "Repeat every" (a number and day, week, month or year), round buttons for the weekdays, "On day 20" or "On the third Sunday" for months and years, an end date and a sentence that sums it up. We know it from screenshots of December 2026. They do not show what happens when the day of the first meeting is taken off, the sentence for "every 2 weeks", or how far the list of numbers goes.

## Decision

- "Recurring" starts with every week on the day of the meeting. A daily series ends after 3 months, a weekly one after 6, a monthly one after 12, a yearly one has no end. For day, month and year the screenshots show exactly that. For a week they show June 13 and June 22 for a series from December 20; we read both as 6 months after the date the form was opened with, which is not confirmed.
- The end date is set when the unit is picked. It is set again only when the first meeting would come after it. A yearly series keeps the picked end, and saving says that it is too early.
- The first meeting is always a day of the series, because Google and CalDAV count it as an extra meeting otherwise. Taking its weekday off moves the date to the next day of the series, and picking another date switches its weekday on. The last weekday cannot be taken off.
- Taking a weekday off "every day" makes the series weekly.
- The day of a month comes from the date of the first meeting. The fifth Sunday of a month is sent as the last one, because not every month has a fifth.
- The week starts on the first day of the user's region, and the rule says so. It decides which days belong together in "every 2 weeks".
- Weekdays and the end date are the user's. They are moved to the date of the zone each calendar gets the times in: the mailbox for Outlook, the picked or the computer's zone for Google, UTC for CalDAV. Without a known mailbox zone Outlook gets UTC too.
- "On day 31" falls on the last day of a shorter month in every calendar. Outlook does so on its own, as its own form tells the user (we did not try it on an account); Google and CalDAV get a rule that says it, because they leave such months out otherwise.
- The weekday buttons are hidden for "every 2 days" and more, where they would say nothing.
- The number goes up to 99. We have no source for that, nor for the sentences with a number above 1.

## Consequences

- A series by month or year is worked out from the date in the zone of the calendar. When that is another date than the user's, some meetings land on a wrong day: "the first Tuesday" at 1:00 in Tehran is a Monday evening in UTC, and around the end of a month even another week. This concerns CalDAV, which gets UTC, for meetings near midnight, and Outlook when the mailbox has another zone than the user. Series by day and week are right. Sending CalDAV the zone of the user would solve it, in a change of its own.
- CalDAV gets its times in UTC, so a series there moves by an hour when the clocks change, as before.
- The form has no "Event | Series" switch in its toolbar, and the suggested times look at the first meeting only.
- An existing series still cannot be edited as a whole.

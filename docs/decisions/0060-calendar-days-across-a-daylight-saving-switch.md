---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0060: Calendar days across a daylight saving switch

## Context

The calendar grid's rows are the wall clock: a 10:00 meeting sits in the 10:00 row on every date, each date with its own offset (#1409). On the day of a daylight saving switch the wall clock skips an hour or repeats one, so some rows have no instant and some instants have two rows. A block picked on the grid (ADR 0023) and a meeting drawn on it need an answer for those times. The options were:

- a time the switch skips: read it with the offset before the gap, as RFC 5545 reads a DATE-TIME (02:30 in Rome on 28 March 2027 becomes 03:30), or move it to the minute the clock resumes (03:00);
- a meeting across the repeated hour: draw it by its wall-clock rows, or by its real length, which can be longer than its rows and, when its end reads no later than its start, the only length it has;
- a day whose midnight the switch skips: start it at UTC midnight, at the first quarter hour that exists, or at the instant the clock jumps.

## Decision

- A grid time the switch skips moves to the minute the clock resumes, never later. A block's start and end move on their own: 02:00 to 03:15 in Rome on 28 March 2027 becomes 03:00 to 03:15, and 01:30 to 02:30 becomes 01:30 to 03:00. Only a block left without time, its whole span in the skipped hour, keeps its length from that minute: 02:00 to 02:30 and 02:30 to 03:00 both become 03:00 to 03:30. A shortened end (Outlook's "end meetings early") is used only when it stays within the picked times, so it never passes the end that was picked. Where the switch skips the end of the evening (23:00 in Nuuk on 28 March 2026), the date ends at the last minute before it, as it ends at 23:59 elsewhere: a block in the skipped time moves before it and keeps its length.
- A meeting covers its wall-clock rows, as the hour labels read, also across the repeated hour: 01:30 summer time to 02:30 winter time covers 01:30 to 02:30, though two hours pass. Only a meeting whose end reads no later than its start (02:45 summer time to 02:15 winter time, or 02:30 to 02:30) takes its real length from its wall-clock start, as it has no rows of its own. Drawing every such meeting by its real length would run it into the rows of the meetings after it.
- A day whose midnight the switch skips starts at the instant the clock jumps: midnight read with the offset before the switch, however long the skipped stretch.

## Consequences

- New meeting never opens at a time that does not exist, which the form could not save, except on a date the switch skips whole (Samoa's 30 December 2011), which has no time at all. It ends no later than the picked block, except a block whose whole span the switch skips, which keeps its length from when the clock resumes.
- A block picked across the skipped hour can open shorter than its rows show: 01:30 to 03:00 on that day is half an hour.
- A meeting at a skipped local time made elsewhere comes from the server as an instant and is drawn where that instant falls; this note is about the grid's own times.
- Other views that format meeting times with today's offset (the 7-day agenda, recaps, shared files) are not covered here.

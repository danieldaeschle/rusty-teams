---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0060: Calendar days across a daylight saving switch

## Context

The calendar grid's rows are the wall clock: a 10:00 meeting sits in the 10:00 row on every date, each date with its own offset (#1409). On the day of a daylight saving switch the wall clock skips an hour or repeats one, so some rows have no instant and some instants have two rows. A block picked on the grid (ADR 0023) and a meeting drawn on it need an answer for those times. The options were:

- a time the switch skips: read it with the offset before the gap, as RFC 5545 reads a DATE-TIME (02:30 in Rome on 28 March 2027 becomes 03:30), or move it to the minute the clock resumes (03:00);
- a meeting across the repeated hour, whose end reads earlier than its start: draw it by its wall-clock rows, or by its real length;
- a day whose midnight the switch skips: start it at UTC midnight, at the first quarter hour that exists, or at the instant the clock jumps.

## Decision

- A grid time the switch skips moves to the minute the clock resumes, never later. A block that starts there keeps its length from that minute; a block that ends there ends when the clock resumes. A shortened end (Outlook's "end meetings early") in the skipped hour therefore never passes the end that was picked.
- A meeting across the repeated hour keeps its real length, starting at its wall-clock start.
- A day whose midnight the switch skips starts at the instant the clock jumps: midnight read with the offset before the switch, however long the skipped stretch.

## Consequences

- New meeting never opens at a time that does not exist, which the form could not save, and never ends after the picked block.
- A block picked across the skipped hour can open shorter than its rows show: 01:30 to 03:00 on that day is half an hour.
- A meeting at a skipped local time made elsewhere comes from the server as an instant and is drawn where that instant falls; this note is about the grid's own times.
- Other views that format meeting times with today's offset (the 7-day agenda, recaps, shared files) are not covered here.

---
status: accepted
date: 2026-12-27
---

# ADR 0101: One strip shows a second time zone for the whole week

## Context

Outlook can show a second time zone beside the hours, Teams cannot, so this is an addition of our own, off until somebody picks a zone ([#1719](https://github.com/danieldaeschle/rusty-teams/issues/1719)). The strip of hours stands once beside all days. When one of the two zones changes its clocks inside the week, no single strip is right for every day.

## Decision

- The strip describes today when the week shows it, otherwise the first day shown.
- Its hours are what the other zone's clock shows at each full hour of that day, so they stay right on the day the clocks change.
- The zone is saved on this device, not in the mailbox.

## Consequences

- In a week with a clock change the second column can be an hour off for days on the other side of the change. The day view is always right.

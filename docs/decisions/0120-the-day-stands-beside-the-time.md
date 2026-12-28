---
status: accepted
date: 2026-12-28
superseded-by:
---

# ADR 0120: The day of a past message stands beside its time in the bubble

## Context

Teams writes the day and the time above each group of messages: "Tuesday 12:37" ([#1875](https://github.com/danieldaeschle/rusty-teams/issues/1875)). Here the time stands inside the bubble. The day alone above every group looked like a repeated separator and took a line of its own.

## Decision

The first message of a group from a past day shows the day in front of its time, inside the bubble: "Yesterday 11:14", "Wed 11:14", "12/21 11:14". Nothing is added today, or right below the line that already names the day. This differs from Teams in the place only.

## Consequences

- The information is the same as in Teams, without an extra line.
- The room kept free for the time at the end of the text follows the longer label.

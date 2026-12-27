---
status: accepted
date: 2026-12-27
---

# ADR 0100: The first day of the week picks how weeks are numbered

## Context

Teams shows no week numbers, so this is an addition of our own, off by default ([#1784](https://github.com/danieldaeschle/rusty-teams/issues/1784)). There is more than one way to number weeks, and Outlook has a setting of its own for it.

## Decision

- When weeks start on Monday, the numbers follow ISO 8601: week 1 is the week with the first Thursday of the year.
- With any other first day, week 1 is the week with 1 January, as Outlook's default "Starts on Jan 1".
- There is no second setting. ISO weeks start on Monday, so the first day already says which numbers people in that region use.

## Consequences

- Changing "First day of week" can change the numbers.
- Somebody who set another rule in Outlook can see other numbers there.

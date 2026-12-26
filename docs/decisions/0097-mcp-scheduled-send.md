---
status: proposed
date: 2026-12-26
superseded-by:
---

# ADR 0097: Scheduled send through `write_message`

## Context

Issue #1019 asks for `write_message` with `send_at`, using Teams' scheduled send with the same review. The composer already schedules through `SyncEngine::schedule_message_with_extras`, with Teams' limits: at most a week ahead, no images, no post subject, not in the notes chat. Files work there, but `write_message` leaves them out for now. A proposal can wait for review across a restart, and the time can pass while it waits.

## Decision

`send_at` is an optional RFC 3339 time on `write_message`, checked against the composer's limits when the agent writes. It rides on the proposal (stored in `agent_proposals.send_at`) and on a revision, so the review card shows the time and a rewrite can keep it. Accepting, or writing in a free-writing window, creates the Teams scheduled draft instead of queueing an outbox row; the proposal resolves `sent` only once Teams holds the draft. If the time has passed by then, or Teams refuses, the draft comes back to its card as failed instead of going out right away.

## Consequences

Outcome `sent` for a scheduled draft means Teams holds it for `send_at`, not that anyone has seen it. The card of a scheduled draft has no Edit, because the compose box sends at once and would lose the time: the user asks for changes instead. A draft discarded while Teams is taking it has its scheduled draft cancelled again. If the app dies after Teams accepted the draft but before the proposal resolves, the card returns on restart and scheduling again would duplicate it, the same window the composer has. The `teams` command does not grow a flag for this yet.

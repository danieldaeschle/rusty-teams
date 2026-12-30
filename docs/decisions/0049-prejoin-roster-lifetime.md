---
status: proposed
date: 2026-12-15
---

# ADR 0049: Tie the meeting preview roster to the pending join

## Context

Teams can send a roster before a media call. We could hand that subscription
to call setup or give the preview its own subscription.

## Decision

Give the preview its own participant ID and callback route. The pending join
owns the receiver. Closing, replacing or confirming the preview drops it and
the engine leaves the roster-only conversation.

## Consequences

Join now can proceed even if the preview request is slow or fails. A late
update cannot reach another meeting. Joining costs an extra subscription
because call setup still obtains its own controller and callbacks.

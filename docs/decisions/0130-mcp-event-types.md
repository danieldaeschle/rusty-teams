---
status: proposed
date: 2026-12-30
superseded-by:
---

# ADR 0130: An agent names the events it waits for

## Context

`wait_for_event` tells an agent about new messages of others and about reactions. It says nothing when a message is edited or deleted, when the user writes from another client, or when a message is stored after a newer one, for example after a lost connection. An agent that needs this has to read the conversations again and again.

Sending these events to every agent would wake agents that do not expect them, and an agent could answer its own message. The same goes for the events there were before: an agent that waits for a message was also woken when somebody typed.

## Decision

- Four new events: `message_edited`, `message_deleted`, `own_message`, `late_message`. In MCP Events each is a type of its own.
- `wait_for_event` has a required list `types`, and `teams event watch` a required `--type`, for the old events as well as the new ones. A call without a type, or with an unknown one, gets an error that names all types.
- An event that was not asked for neither wakes the call nor counts for `quiet_seconds`. Of the new ones asked for, a deletion returns at once; the others wait for `quiet_seconds` like new messages, because they are part of the same talk.
- The bridge finds them like changed reactions: it keeps the last known state of the newest 100 messages of each allowed conversation and compares when the engine says a conversation changed. There is no timer.
- An edit or deletion counts when the message was known without it. An edit from before the start of the app is left out by its time. A deletion has no time, so one made while the app was closed can be reported after the start.
- What became of the agent's own writes is not lost when its type was not asked for: it comes as `your_outcomes` with the next answer of any tool, `wait_for_event` included, without ending the wait. `proposal_held` and `message_batch` are events only, so the texts name them beside `proposal_resolved`.
- `message_deleted` carries ids and the sender, never the text. When the deletion is undone, the message comes again as `message_edited` with its text.
- Access is checked when the event is delivered, as for `new_message`. The state of a conversation is dropped when the user takes the access away.

## Consequences

- An edit or deletion of an older message is not reported. When more than 100 messages of a conversation are stored after a newer one, only the newest of them come as `late_message`.
- Agents and scripts that call `wait_for_event` or `event watch` without types get an error until they name them.
- The cursor also moves past events that were not asked for, so an agent that asks for more types later does not get the earlier ones.
- The new events share the ring buffer of 1000 events with the others, so a client that waits long between calls loses old events sooner.
- A personal account has no state from the start, so an edit or deletion is reported only in a chat that changed before.
- Teams sometimes lists messages for a while without their edit and deletion marks. A message listed with nothing left in it counts as deleted, everywhere in the app; a post that keeps its subject does not, so it can be reported as back, and as deleted again when the mark returns. A reported edit is not reported again when the marks are back, except when the app restarted within 2 minutes of the edit, or the user took the access away and gave it back, while the marks were missing. An edit in that time is reported when the conversation is read again with the marks.
- After a restart of the app `new_message` can come again for the last 2 minutes, as before this change. The `message_id` tells it.

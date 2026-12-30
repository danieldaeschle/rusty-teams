---
status: proposed
date: 2026-12-29
superseded-by:
---

# ADR 0132: `event watch` goes on from a cursor and can end after an event

## Context

An agent that runs commands is woken when a command ends. `event watch` never ends, so such an agent needs a program of its own around it. It also always starts at now: what happened while the agent was busy is lost, and nothing says so. `wait_for_event` can go on from a number, but an agent cannot tell that the number is from before a restart of the app.

## Decision

- Each event of `event watch` has a `cursor`, and `--since CURSOR` goes on after it. These are the cursors of the MCP Events poll: they name the run of the app and do not show how many events were left out.
- When events after the cursor are gone, because the app was restarted or more than 1000 came, the first event is `events_missing`. Then come all events the app still has. The events themselves are not stored, because the messages since a time can be listed.
- So a list has to be whole. `message list --since` and `recent_messages` wait until the app read the chat list once after its start, and the command loads the newer messages of all conversations, not only of the first 10. What could not be loaded in time makes the list `incomplete`, and so does a lost connection or a sleep of the computer until the chat list was read again, or a sign-in that Teams asks for.
- `--once` ends the watch after the first event, `--quiet SECONDS` waits until nothing more came for that long. Only events the watch asked for count, and it ends after a minute at the latest, so a busy chat does not hold it back.
- A watch whose connection breaks asks again a few times. An app that was closed is then exit code 3, as for every other command.
- `wait_for_event` also returns `run`, which changes with a restart, and `events_missing` when its number is unknown or too old.

## Consequences

- An agent can wait with the command alone: watch once, act, watch again from the last cursor.
- `events_missing` tells that more than 1000 events came, also when they were of conversations the agent may not read. The MCP Events poll says the same with `truncated`.
- A chat with many new messages is read back until the asked time, up to a limit; beyond it the list is `incomplete`. A channel lists its posts by their newest reply, so nothing tells that older ones are missing there.
- The app reads the 200 chats with the newest messages. When more changed while it was closed, a list lacks the older ones without saying so.
- A conversation that Teams refuses keeps the list `incomplete`.
- A message written while the connection was down gives an event after the reconnect ([ADR 0131](0131-mcp-connection-event.md)). A list has it as well.
- After a restart it has to list messages itself. Edits, deletions and reactions from before the restart are not listed.

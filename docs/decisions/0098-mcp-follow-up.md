---
status: proposed
date: 2026-12-26
superseded-by:
---

# ADR 0098: Follow up after no reply through `follow_up`

## Context

Issue #1019 step 5 asks for `follow_up(conversation_id, after, prompt)`: when nobody replied after the given time, rusty-teams starts an agent run with the prompt, shown and cancellable in the Agents view, dropped when a reply comes. `schedule_wakeup` already resumes a session rusty-teams started after a delay, survives a restart, and is refused when the agent cannot be resumed.

## Decision

`follow_up` mirrors `schedule_wakeup`: only sessions rusty-teams started, refused at once when the agent cannot be resumed or may not read the conversation. `after_seconds` is a duration of silence (60 to 86400, clamped like a wake-up), counted from the user's latest message in that conversation while nobody has answered it, else from the call (never sooner than the minimum delay from the call); the user's own later message restarts the count, anybody else writing drops the follow-up, and a reaction does not count as a reply. One pending follow-up per conversation and session; a new call replaces it. Pending follow-ups are stored next to the wake-ups (`agents.follow_ups`) and re-armed on restart. The Agents view shows each pending follow-up on its session's latest run with a cancel button. When one comes due, readability is checked again; if the conversation may no longer be read, nothing starts and the run carries a note, and if the session is gone nothing starts either (there is no run left to carry a note). Resuming sends nothing by itself: what the agent writes goes through the normal review or write window.

## Consequences

A follow-up whose session was dismissed or stopped is cancelled with it, like a wake-up. The live message path drops a follow-up early when a reply arrives, and firing first loads the newest messages of the conversation and then checks the store for anybody else's message after the base message, which catches replies that landed while the app was closed. Without a connection a due follow-up waits. A reply created before the base message does not drop it. Two sessions can follow up the same conversation; uniqueness is per session, like wake-ups. The prompt is replayed as untrusted data from an earlier turn, like a wake-up reminder.

---
status: proposed
date: 2026-12-23
superseded-by:
---

# ADR 0081: Every screen share ends the same way

## Context

One person presents in a call at a time. A share can end because somebody else takes over, because the user stops it, because the call goes on hold, or because the other side or the server refuses it. Each of these had its own cleanup, and each forgot something else: a queued source came back by itself, computer sound ran on, or the microphone was open for a moment while the user was muted.

The two call types learn about the end in different ways. A meeting runs through a mixer: the roster, the shared content and the answers to our `updateMediaDescriptions` requests tell who presents. In a 1:1 call the other side changes the share line in a new SDP offer.

Options were:

1. One detector and one cleanup for both call types. The signals have nothing in common, and the meeting side needs request IDs that a 1:1 call does not have.
2. A detector and a cleanup per call type. This is what drifted apart.
3. A detector per call type and one cleanup.

## Decision

We take option 3. `share_takeover.rs` detects the end in meetings, `stop_direct_share_after_offer` in 1:1 calls. Both hand a reason to `end_share` in `share_end.rs`: takeover, stop, hold or refusal.

- After a takeover, a stop or a hold, a queued source is dropped, so it cannot take the presentation back. After a refusal it stays.
- Computer sound ends with the share. The microphone returns to what the user, a hold or a listen-only call says, and is silenced before its track goes back on the line.
- A meeting share whose first request the server refuses ends with the refusal notice. Nobody sees such a share.
- Nothing starts a share again by itself after a takeover or a refusal. Two clients that retry would take the presentation from each other in a loop.
- The question "Present instead?" lives in the UI, which knows who presents. The engine takes over whenever it is told to start, and decides at that moment whether there is somebody to replace.

## Consequences

- A new way for a share to end adds a reason, not another cleanup.
- The call report names the reason of a takeover in both call types.
- In a 1:1 call our capture stops before Teams has accepted our answer to the takeover. If that answer is refused, the user has to share again.
- A presenter who leaves while the question is open needs no special case: the share then starts as a normal one.

---
status: proposed
date: 2026-12-20
superseded-by:
---

# ADR 0062: A meeting join answer that lists only the joiner is partial

## Context

[ADR 0047](0047-meeting-media-recovery.md) treats the participant list of a conversation answer as the full roster. Some channel meeting answers list only the person joining while `participantCounts.totalParticipants` counts more, so people already in the meeting never showed in People. What `totalParticipants` counts is not documented: it may include people a roster never lists (phone, overflow, streaming). The only recorded answer (`crates/calling/tests/fixtures/meeting_join_answer.json`) lists all four people its total counts.

## Decision

An answer is partial when it lists at most one active person while `totalParticipants` is higher, or when it was given to someone waiting in the lobby. An answer that lists other people is never partial because of the total, and a `MultiPartyEndpoint` push never is. A partial answer given in the meeting removes nobody it leaves out and keeps its sequence floor only for the people it lists (`snapshot_is_partial` and `floor_listed` in `crates/calling/src/roster.rs`). A newer answer, partial or complete, applies to the people it lists even when their own version is below an older answer's floor, including someone an older answer showed as gone, and moves their floor to its own sequence number (`lift_listed_floors`).

An answer given while you wait in the lobby does not take that path. It keeps everyone already in the meeting, drops lobby guests it leaves out (remembering their version, so an older update does not bring them back) and records its sequence as the lobby floor (`waiting_sequence`).

## Consequences

People the answer leaves out come in from their own updates. Someone who left before a partial answer and whose departure never arrives can stay listed until a complete answer, such as the reconnect refresh of ADR 0047, removes them. With only the joiner listed and a total that counts unlisted people (you plus one dial-in caller), the answer is still taken as partial; the call report line says when that happened.

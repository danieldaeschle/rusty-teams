---
status: proposed
date: 2026-12-10
---

# ADR 0033: Speaker activity for agents uses the transcripts permission

## Context

`get_speaker_activity` tells a local MCP client who is speaking in the meeting the user is in, from the same RTP contributing sources and signaling events that light the speaking ring. It needs a permission. Options were a new "Live speaker activity" switch in Settings > MCP, or the existing "Meeting transcripts" switch.

A separate switch would let a client read names and speaking times without any spoken text. But it adds a settings row for data that is a subset of what transcripts access already shares: transcript turns and live captions carry speaker names and times too.

## Decision

Speaker activity is readable when MCP is on, "Meeting transcripts" is on and the meeting chat is allowed for agents. The switch text says that it also shares who is speaking. The log lives in memory only and is cleared when the call ends or the permission is taken back.

## Consequences

- No new settings row; one switch covers everything agents learn about spoken meeting content.
- A client cannot get speaker activity without also being allowed transcript text. If that need comes up, a separate switch can be added later without changing the tool.

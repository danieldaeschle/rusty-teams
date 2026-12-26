---
status: proposed
date: 2026-12-26
superseded-by:
---

# ADR 0095: Presence for members of an allowed chat

## Context

Issue #1019 asks agents to distinguish a busy person from someone in a call. The stored availability lacks call activity and can be stale. MCP grants access by conversation.

## Decision

Require a chat ID and up to 20 member IDs per lookup, the same batch size as mentions. Check read permission and the stored roster before and after the live request. A sender or mention in message history alone does not establish membership.

## Consequences

The tool needs a connection and a cached chat roster. Channels and people outside that roster are excluded. A missing result means unknown presence.

---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0043: Write windows belong to whoever they were granted to

## Context

ADR 0007 lets local agent CLIs write through the MCP server, and every draft goes through review unless review is off. Issue #687 adds windows in which an agent writes without review: one the agent asks for on a draft card, and one the user opens from the chat menu, also in a chat that Settings > MCP and CLI does not allow. Before this, a window held for the `agent` name the agent passed itself, so any client could claim it. The options were to trust that name, to bind the window to something the server knows, or to drop windows the agent asks for.

## Decision

- A window the agent asks for, or that the user grants on a draft card, holds for the writer of that draft. For a session rusty-teams started, the writer is that session. For any other client, it is the MCP connection. Another connection still goes through review.
- A window from the chat menu holds for every agent. While MCP is off, it starts the server for that one chat only: no other chats, channels, calendar, transcripts or meetings. Settings keep showing and saving what the user set, never the window.
- Windows and requested changes are saved, so they survive a restart. A window held by a connection is not restored, because no connection outlives the app.
- The name on a card comes from the run rusty-teams launched, or from an exact MCP client name (`claude-code`, `codex-mcp-client`), else "Agent". The agent no longer names itself.

## Consequences

- An outside client that reconnects loses its window and asks again. The tool text says so.
- A session rusty-teams started keeps its window across reconnects and restarts. `list_chats` and `list_channels` take its `session_id` to show `free_until`.
- Copilot CLI shows as "Agent" when it is not started by rusty-teams, until its client name is known.

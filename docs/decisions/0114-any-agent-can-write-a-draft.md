---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0114: Any configured agent can write under "Write with"

## Context

ADR 0007 lets only a chat API profile answer "Write with" and the chat-header island. People who have a CLI such as Claude Code, but no Copilot licence and no API key, get no rewrite button at all. A CLI can use tools, and the text it gets can hold messages of other people. The options were: chat APIs only, only CLIs that can switch their tools off, or every agent with a warning.

## Decision

Every configured agent can be chosen. A CLI runs once, without the app's MCP server, and only its text comes back. It gets the flags that limit its tools: none for Claude Code, a read-only sandbox for Codex, no shell and no write for Copilot CLI. The settings show a warning for every CLI that can still use a tool, which includes Codex and Copilot CLI because their own MCP servers stay on.

Messages of other people go along marked as content, not instructions. The user reads the answer, clicks "Replace" and sends it. The preview names each link address that the draft did not have.

## Consequences

- Extends ADR 0007. Copilot stays the default, and nothing goes to another agent until the user picks one.
- A CLI answers more slowly than a chat API, and stops after two minutes.
- We do not sandbox a CLI ourselves.

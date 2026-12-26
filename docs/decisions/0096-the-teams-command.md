---
status: accepted
date: 2026-12-25
superseded-by:
---

# ADR 0096: The app's own executable is also a command line client

## Context

Scripts need to read chats, for example to export one ([#1236](https://github.com/danieldaeschle/rusty-teams/issues/1236)). Agents already read them over the local MCP server. The options were:

- A program of its own beside the app, as `teams-probe` is for developers. It has to be installed, signed and updated separately.
- A command that opens the app's database. It works while the app is closed, but knows nothing about access rules that the app enforces, and cannot load older messages.
- A command that is an MCP client. The tools are written for language models: they answer with text for an agent, and each new one costs every agent context.

## Decision

`teams <noun> <verb>` in the app's executable asks the running app over the local server, on a route of its own (`/command/v1`), with the same port, token and access rules as MCP. Both routes call the same functions. The command reads the port and the token from the app's database, opened read-only, and never opens the sign-in browser.

Arguments that are no command start the app as before. The interface (nouns, verbs, flags, exit codes, JSON fields) is the one in #1236.

## Consequences

- What the settings allow holds for agents and the command alike, so an agent with a shell gains nothing by using it.
- The command does nothing while the app is closed or local access is off. It says so with exit code 3.
- A file goes through the app's `agent-files` folder first, so the limit of 50 MB for agents holds here too.
- On Windows the app is a windowed program, and a shell does not wait for those. The app writes a small console program, `teams.com`, beside `teams.exe`, which starts it, waits and hands on its output and exit code. Shells look for `.com` before `.exe`.
- The JSON fields are a contract: they are added, and not renamed or removed without a release note.

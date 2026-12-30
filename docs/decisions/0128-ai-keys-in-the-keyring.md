---
status: accepted
date: 2026-12-29
---

# ADR 0128: The keys of AI providers are in the keyring, the MCP token is not

Follows ADR 0019, which put the calendar passwords there.

## Context

The API keys of AI providers and the MCP access token were in clear text in the local database (#1975). Only the user can read the file, but it is in backups and in copies of the folder.

## Decision

- An API key is in the keyring under a random id. The settings hold that id. A key from an older version moves at the next start, and the old copy is cleared from the file.
- Without a keyring the key stays in the database, as before. The settings page says so.
- The key is read when a request needs it, not at the start: a locked keyring asks for its password only when somebody uses the agent.
- The MCP token stays in the database. The `teams` command line reads it there while the app does not run, and agents have it in their own config files. In the keyring it would be no safer, and it only opens the local server of this user.

## Consequences

- An older version of the app does not find a moved key and asks for it again.
- Sign-out and deleting the agent delete the key from the keyring.

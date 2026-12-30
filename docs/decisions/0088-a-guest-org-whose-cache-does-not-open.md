---
status: proposed
date: 2026-12-24
---

# ADR 0088: A guest org whose cache does not open leaves the window as it is

## Context

Every guest org has its own cache file. When it could not be opened (damaged, locked, from a newer version), the app waited on the window's thread and then ended, and again at every start while that org was the last one shown.

The options were:

- set the broken file aside and start with an empty cache;
- open the org without a cache;
- keep the shown org and say why the other one did not open.

## Decision

- The shown org stays, at a start the home org, with a notice that names the org and the reason. The file is not touched: it can hold drafts that exist nowhere else.
- While the app runs, the cache is opened once. Choosing the org again tries again.
- At a start the open is tried again for up to 20 times, because the process before a restart may still hold the file. A damaged file or one from a newer version is not tried again.
- The home org's cache still has to open.

## Consequences

- A damaged guest cache stays unusable until the user removes the file or signs out.
- The guest org stays the saved one, so the next start tries it again.
- A lock can still hold the window for some seconds: SQLite waits up to 5 s for each step.

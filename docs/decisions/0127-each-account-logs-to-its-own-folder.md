---
status: accepted
date: 2026-12-29
---

# ADR 0127: Each account logs to its own folder

Prepares several accounts in one window (#395) and adds to ADR 0030 and ADR 0013.

## Context

ADR 0030 runs one process per account, so one log per process was one log per account. With several accounts in one process that mixes them: a support package made for one account would hold lines of the other, with its chats and people.

## Decision

- Every account session has a `SessionDiagnostics`. It writes to `diagnostics.log` in the data folder of that account. Code that works for an account takes it as a value; there is no "current account" to look up, since a task can outlive a switch.
- What belongs to no account goes to `app.log` of the process: start, windows, graphics, wake-up, tray, updates, account changes and sign-out.
- A support package holds the log of its account and `app.log`.
- The size limits and the redaction of ADR 0013 hold for both files.

## Consequences

- A new function that logs for an account needs the log as a parameter. That is more to type than a global, and a missing one shows at compile time.
- Lines of one problem can be in two files. Both carry the time.

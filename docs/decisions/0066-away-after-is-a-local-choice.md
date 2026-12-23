---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0066: The time before Away is a local choice, Never included

## Context

Teams turns a user Away after five minutes without keyboard or mouse input and offers no setting for it. Issue #774 (accepted) asks for a longer time or none, for people who work on several machines or in remote sessions and are still reachable.

Presence is something others see (GUARDRAILS "What others see"). A longer time, and above all Never, shows coworkers Available while the user may be gone: the app has no lock or sleep detection, so a locked screen only turns Away through the idle time.

Options: keep five minutes; offer longer times only; offer longer times and Never.

## Decision

Settings > General offers "Show me as Away after": 5, 15, 30, 60 or 120 minutes, or Never. Five minutes stays the default. The choice is one value per account for every org, as there is one input tracker per app, and the running presence picks it up at its next sample.

Only the switch to Away for lack of input changes: the app reports active or inactive in the same format as before and sets no status of its own. The setting's text says that Never keeps the user Available while the app runs, also when the screen is locked.

## Consequences

- Users who are reachable away from this machine are no longer shown Away after five minutes.
- With a long time or Never, coworkers can see Available for someone who is not there. That is the user's choice, stated next to it.
- Not done here: turning Away when the screen locks or the machine sleeps. If it comes, Never would no longer cover a locked screen.

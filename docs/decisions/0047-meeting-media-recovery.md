---
status: proposed
date: 2026-12-16
---

# ADR 0047: Recover meeting media within the existing call

An accepted ICE restart on the original peer can leave media disconnected
after a route change. A full meeting rejoin changes the participant roster.

For an active mixer meeting, use the existing new-peer negotiation and switch
when the replacement connects. Keep the original recovery deadline and the
manual Rejoin action on timeout. Direct calls and held meetings keep the
same-peer restart so their layout and hold directions are preserved.

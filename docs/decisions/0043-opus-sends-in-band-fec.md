---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0043: Our Opus encoder sends in-band FEC

## Context

libwebrtc switches on Opus in-band FEC only when the remote fmtp says `useinbandfec=1`. Teams answers Opus with `usedtx=1` at most, to Teams web as well, so Chrome in Teams web sends no FEC. Lost packets then become concealment clicks for the people we talk to. The options were to keep the Teams web behaviour or to switch FEC on in the fmtp we hand our own encoder.

## Decision

We add `useinbandfec=1` to the Opus fmtp of the remote description we give libwebrtc, unless Teams sets the parameter itself. Nothing in the signaled SDP changes, the Opus stream stays standard, and FEC only costs bits while the receiver reports loss.

## Consequences

Other people get a better chance of hearing us through packet loss than from Teams web. The extra protection is invisible in signaling, so `GUARDRAILS.md` "what others see" still holds. We do not send RED: libwebrtc only uses it when RED comes before Opus, and Teams web does not do that either.

---
status: proposed
date: 2026-12-23
superseded-by:
---

# ADR 0080: A direct call sends at most 12 connection candidates

## Context

WebRTC gathers up to five candidates for every network interface, and each container bridge or virtual adapter is one. A computer with 69 interfaces answered a 1:1 call with 64 candidates. Teams rejected the answer (406/4122 `FinalAnswerError`) and the call ended. With 12 candidates the same calls connected (#1526). The exact limit is unknown.

## Decision

An offer or answer in a direct call has at most 12 candidates. With 12 or fewer nothing changes. Over the limit the places go to, in this order:

1. One relay over UDP and one over TCP or TLS. Without a relay a call can be accepted and then have no media.
2. The direct UDP candidates of the network the system reaches the internet through.
3. One direct UDP candidate of each other network in turn, so a LAN beside a VPN keeps its direct path.
4. TCP candidates and further relays.

Taking whole networks one after the other was the other option. It is simpler, but a VPN and one bridge can then push out the LAN.

## Consequences

- With very many interfaces, a second LAN cannot be told apart from a container bridge, and may get no direct path. The call then uses a relay. Leaving virtual adapters out while gathering would solve that.

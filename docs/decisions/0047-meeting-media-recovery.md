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
Keep the latest media answer's acknowledgement tag on the peer that sent
it. Promotion then retires the original's outstanding acknowledgement along
with the original peer, before it can overwrite the replacement's links.

Teams web calling bundle 344777 (`sendToUpdateConversationLinks`,
`processConversationServiceResponse`, `handleRosterUpdate`) requests Delta
callbacks but treats the participant list in the response as a full roster.
MultiPartyEndpoint callbacks also cover the entire list. After a meeting
reconnect, if the response has no list, repeat only the conversation request
once after two seconds. Even a newer full callback can have been queued
before the gap, so it updates the roster without cancelling the retry. An
earlier heartbeat only cancels the retry if it supplies a usable list. This delay and
retry are local choices. The service may still return no list; keep applying
participant deltas without joining again or replacing working media.

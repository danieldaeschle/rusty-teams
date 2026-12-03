# Screen share in 1:1 calls: SDP renegotiation and the share transceiver

## Problem

Starting screen share in a 1:1 direct call failed with:

```
sharing could not start: webrtc: video line is stopped
```

The error was thrown by `ensure_send_direction` in `video_send.rs` when the share
transceiver's direction was `Stopped`.

## How Teams structures the SDP

In a conference call Teams assigns a dedicated m-line to screen sharing.
That m-line carries `a=label:applicationsharing-video`. Evidence: fixture
`crates/calling/tests/fixtures/teams_answer.sdp` (mid `11`) and
`crates/calling/tests/fixtures/teams_offer.sdp` (mid `18`), both captured from
the Teams web client.

The session-level attribute `a=x-mediabw:applicationsharing-video send=8100;recv=8100`
in `teams_answer.sdp` further shows that Teams declares application-sharing
bandwidth as a named stream type.

In 1:1 calls our client pre-allocates the share transceiver as mid `"2"` with
`SendRecv` direction (`add_one_to_one_lines` in `video_layout.rs`). The Teams
server does not label this line `applicationsharing-video` in every re-offer
it sends; it may send an ICE-restart re-offer (e.g. after a topology change)
where only the ICE credentials are updated and no content label is present.

## Why the transceiver was stopped

`answer_offer_with` in `peer_sdp.rs` runs a cleanup loop over all existing video
transceivers. It marks a transceiver "unused" when:
- its mid is not in `kept_share_mids` (mids whose `a=label` is
  `applicationsharing-video` in the incoming offer), and
- it is not the `sending_share_mid` (the mid we are actively sharing).

Before this fix, the loop stopped every unused video transceiver. For a 1:1
re-offer that does not include `a=label:applicationsharing-video` on mid `"2"`,
that mid is absent from `kept_share_mids`. The user is not sharing yet, so
`sending_share_mid` is `None`. The transceiver was therefore stopped.

A stopped transceiver cannot be restarted (WebRTC spec, RFC 8829 §4.1.4).
When the user then pressed "Share screen", `start_share` called
`ensure_send_direction`, which checked `direction() == Stopped` and returned
the error above.

## Sources

- Captured SDP fixtures in `crates/calling/tests/fixtures/`: real offers and
  answers from the Teams web client used by existing unit tests.
- Closed PR danieldaeschle/rusty-teams#100 (matteolomba, Nov 2026): commit
  `8cb4e6b` states "In direct 1:1 calls Teams answers the screen-share m-line
  with port 0, so WebRTC stops that transceiver" — independent confirmation that
  Teams-triggered transceiver stops are a known class of failure in 1:1 calls.
- WebRTC specification (RFC 8829 §4.1.4): once a transceiver is `Stopped` it
  cannot be reused; a new transceiver must be added with a new SDP offer.
- Code analysis: `signaling_loop.rs` passes `sending_share_mid` to the cleanup;
  `sdp.rs::share_mids()` collects only mids with `role == ScreenShare`; and
  `sdp.rs::role_of_teams_line()` assigns `ScreenShare` only when the label
  attribute is exactly `applicationsharing-video`.

## Fix

**`peer_sdp.rs`** – the cleanup loop now skips any transceiver whose
`direction()` is not `RecvOnly`. Gallery receive slots are always `RecvOnly`;
the 1:1 share line is `SendRecv`. Stopping `RecvOnly` slots is correct (they
represent remote participants' slots that the server no longer offers us).

**`video_send.rs`** – `has_share_line()` now returns `false` when the share
transceiver is `Stopped`. This makes the caller in `commands.rs` attach a fresh
share line instead of trying to send on a dead transceiver. This is a
defence-in-depth measure: with the `peer_sdp.rs` fix the transceiver should
never reach `Stopped` via the cleanup loop, but Teams may still send port-0
answers (see PR #100 above) in some scenarios.

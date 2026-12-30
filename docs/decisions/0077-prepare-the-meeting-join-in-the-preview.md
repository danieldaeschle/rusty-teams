---
status: proposed
date: 2026-12-23
---

# ADR 0077: Prepare the meeting join in the preview, connect media with the click

## Context

Teams web joins a meeting while the join preview is still open: it sends the
join with `preheatProperties` 1, connects its media, and turns it into a real
join with `preheatProperties` 0 on the click. The other participants do not
see a prepared endpoint. Rusty Teams did everything after the click, which
took about 2.4 s. The options were to stay with that, to copy Teams web fully,
or to prepare only the signaling.

## Decision

Prepare the signaling when the preview opens and connect media with the click.
The setup stops after the join request. The answer from Teams waits in the
queue until the click. Before the click no media connection exists, so nothing
can be heard and nothing can be sent.

The prepared join has one owner, the pending preview. Closing it, 10 s without
a click or an end from Teams takes the join back with a normal leave. The click
then joins the normal way.

Until 0.12.0 the limit was 90 s, as in Teams web. Teams web can wait that long
because its media is connected. Without media, Teams drops its side of the
connection: a click 21 s or later after the preview opened failed four times
out of four, at most 12 s worked six times out of six (measured 2026-12-30,
Meet now, nobody else in the meeting).

## Consequences

The media connects about 0.9 s after the click. After more than 10 s in the
preview the click takes the normal way, about 2.4 s. Teams web is still faster there, because its media is already
connected. Opening a preview now sends the join to Teams, as Teams web does. A
second meeting next to a running one and a direct join are not prepared.

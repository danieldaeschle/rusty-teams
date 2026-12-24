---
status: proposed
date: 2026-12-14
superseded-by:
---

# ADR 0060: Call video is requested at the size of the drawn tile

## Context

In a meeting each remote camera is subscribed with a `controlVideoStreaming` request whose `fmtParams` cap the frame size (`max-fs`). We send three sets: 920 (about 360p), 3600 (720p) and 8160 (1080p). Gallery pages of up to four people and the speaker asked for 8160. Windows decodes H.264 in software in our WebRTC build, and every remote picture was then shrunk to 640 px, so most decoded pixels were thrown away.

No source in this repo says how the Teams web client picks a size per tile. The options were: always ask for 360p (cheap, a large speaker stays soft); size by the number of tiles (what we had); or size by the tile as drawn.

## Decision

Each remote tile asks for the smallest of the three sets that fills its drawn width in device pixels, allowing an upscale of at most 4/3: widths are rounded up to a multiple of 16, so up to 848 px is 360p, up to 1696 px is 720p, wider is 1080p. Those widths are for 16:9 pictures. `max-fs` limits the area, so a picture of another shape counts by the area it is drawn at: an upright phone picture that fills a gallery tile is 360p up to about 475 px of tile width and 720p up to about 950 px, while one shown whole (the speaker, or "Fit to frame") needs less. Until the first picture arrives, 16:9 is assumed. A tile steps up as soon as it crosses a step and steps down only below 0.85 of that step, so resizing the window around a step sends one request, not one per frame. 1080p is asked for only with the 1080p quality setting; with Auto or 720p the largest request is 720p. Filmstrip and share-strip tiles always ask for 360p. A stage that is not on screen (minimized, mini window, another view) asks for 360p. The picture handed to the UI is no wider than the tile as drawn and no wider than the request. Shared screens keep their own request (8160 at 15 fps) and picture size.

## Consequences

Small tiles decode a 360p stream instead of 1080p. Large tiles get a sharper picture than the old 640 px one at a lower decode cost. The UI converts more pixels for large tiles than before, which is why 1080p stays behind the 1080p setting. The 4/3 and 0.85 factors are our own choice, not taken from Teams; revisit them if a Teams source turns up. The request format and its three value sets are unchanged.

---
status: accepted
date: 2026-12-31
superseded-by:
---

# ADR 0139: The app finds and cleans up a whiteboard in front of the camera with plain image processing

## Context

Desktop Teams shares a whiteboard or a sheet of paper from the camera: it finds the edges, straightens the picture and makes it readable ([#2146](https://github.com/danieldaeschle/rusty-teams/issues/2146)). Teams does not document how. A model for it would be one more download.

## Decision

- **No model:** the biggest bright area with four sides, between 12 and 97 percent of the picture, is the content. Its corners move only after two equal looks, and are given up after about three seconds without one, so a hand in front changes nothing.
- **Nothing found:** the whole picture is shared, still cleaned up. As in Teams, the user can share anyway.
- **Readable:** the light of the empty paper is measured in tiles and evened out. A whiteboard gets strong strokes, a document keeps greys and colours for photos. "Video" changes nothing.
- **Ten pictures a second** for a whiteboard or document. "Video" keeps the speed of the camera.
- **A screen share for the others:** the content goes out as the shared screen, as in Teams. The own video ends when the page opens, because most cameras do one thing at a time.

## Consequences

- A white sheet on a white table is not found.
- Dark boards are not found, and are shared as the whole picture.
- Finding needs no graphics card and works on every system.

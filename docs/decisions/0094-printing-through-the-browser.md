---
status: proposed
date: 2026-12-25
superseded-by:
---

# ADR 0094: Printing goes through the browser

## Context

The event form of the Teams web client has Print: a preview with the title, location, start, end, Show as and the attendees, and a "Show all attendees" check box. GPUI has no printing. The print dialog of each system would need its own code on Linux, macOS and Windows, and something that draws pages.

## Decision

- The app shows the preview. "Print" opens the same content as a page in the browser chosen in Settings, or in the one of the system when that does not start, like every link, and the page opens the print dialog.
- The page comes from a loopback address with a random path. It is served once, within two minutes: the address is on the command line of the browser, which other users of the computer may see. For the same reason only a connection of the user who runs the app gets it: Linux and macOS tell whose connection it is, and on Windows other users cannot read the command line. It is not a file: a browser in a Snap or Flatpak cannot read temporary files, and a file would leave the meeting on the disk.
- The page has no links and loads nothing. Its policy allows only its own style and script.
- Without "Show all attendees" the first five people of each group are named, then "+2 more". The check box is there only when it changes something. The issue names the check box, but we have no source for what Teams shows without it.
- A time zone picked in the form is printed beside the times. We have no source for that either.

## Consequences

- Printing needs a browser, and its tab stays open afterwards. A reload finds nothing.
- Of a series the first meeting is printed, without how it repeats.

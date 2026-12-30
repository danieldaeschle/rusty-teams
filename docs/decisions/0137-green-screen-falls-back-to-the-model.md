---
status: accepted
date: 2026-12-30
superseded-by:
---

# ADR 0137: Without the green screen in the picture, the model finds the person

## Context

Desktop Teams can replace the colour of a real green screen instead of finding the person ([#2252](https://github.com/danieldaeschle/rusty-teams/issues/2252)). The switch stays on after the meeting. Teams documents nothing about a camera that shows no screen, for example a laptop taken home. A key that finds no screen would leave the whole room in the picture although a virtual background is chosen.

## Decision

- **Only with a picture:** as in Teams, the key replaces the screen when a picture is the background. Blur always uses the model.
- **Share of the frame:** the key counts from 10 percent of the frame on, and stays until less than 5 percent has the colour. Below that the model finds the person as without a green screen, and the picture covers everything until its first mask.
- **Colour, not brightness:** the distance is measured in the two colour channels, as a share of the screen's own saturation, so folds and shadows go too. A white or grey screen has no saturation, there the brightness counts as well.

## Consequences

- What stands beside the screen shows, as in Teams.
- Somebody who covers more than 95 percent of the screen is found by the model.
- Clothes in the colour of the screen become transparent.

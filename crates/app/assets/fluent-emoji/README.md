# Fluent Emoji 3D

The 3D pictures of the emoji that Microsoft Teams has no picture of its own for, drawn in message text in place of the color emoji font.

- Source: https://github.com/microsoft/fluentui-emoji, commit `1ffb34c752ecf5d402f04cfb4b392c77f57c54bc` (2026-08-24), `assets/<name>/3D/*_3d.png` (the `Default` skin tone where there are several).
- Changes: scaled from 256 to 96 px and stripped of metadata.
- Licence: MIT, Copyright (c) Microsoft Corporation, see `LICENSE` in this folder.
- File names: the emoji's code points in hex, joined by `-`, without the variation selector U+FE0F, taken from each `metadata.json`'s `unicode` field.
- Only the default (yellow) skin tone is bundled; an emoji with a skin tone keeps the color emoji font.
- The notice ships in Linux packages as `LICENSE-fluent-emoji` (`packaging/env.sh`).

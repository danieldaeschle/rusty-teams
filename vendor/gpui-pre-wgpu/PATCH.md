# gpui-pre-wgpu 0.3.8 patches

Upstream: crates.io `gpui-pre-wgpu 0.3.8`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/cosmic_text_system.rs` | `add_fonts` removes installed faces whose family a bundled face also has | Fedora ships Noto Color Emoji as COLRv1 only, which swash cannot draw; the bundled CBDT face of the same family must win the fallback (GitHub issue 8) |
| `src/cosmic_text_system.rs` | `layout_line` adds the shaper's `x_offset` and `y_offset` to each glyph position, and puts the marks of a cluster after its letter (`keep_marks_right_of_their_base`) | Upstream drops the offsets. Noto Sans Arabic, the fallback for Arabic text, draws the dots of ن, ت, ش and most other letters as marks placed by offset, so they sat beside or inside the letter. `bidi_rows.rs` in `gpui-pre` measures a row from its first glyph, which must not be a moved mark |

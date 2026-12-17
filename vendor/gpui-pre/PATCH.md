# gpui-pre 0.3.8 patches

Upstream: crates.io `gpui-pre 0.3.8`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. `examples/`, `tests/` and `docs/` are left out; their `[[example]]` and `[[test]]` targets are removed from `Cargo.toml`.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/text_system/line.rs` | `paint_line` and `paint_line_background` place each wrapped line from its leftmost glyph (`segment_left_edges`) instead of its first glyph | Right-to-left runs come back from shaping in visual order over the unwrapped line, so a wrapped Arabic line started off its own right edge and overflowed (GitHub issue 64) |
| `src/elements/div.rs` | `ActiveTooltip`, `set_tooltip_on_window` and `register_tooltip_mouse_handlers` are `pub` instead of `pub(crate)` | The message text elements in `app-ui-kit` show a link's URL in a tooltip on hover, with the same delay and hide rules as `InteractiveText` |
| `src/elements/div.rs` | the wheel listener of a scroll area clamps the new offset to the scroll range of the last layout (`Interactivity::scroll_max`), never further out than the offset already is, and so does not notify at an edge | Upstream adds the delta unclamped and clamps only in the next prepaint, so a wheel past an edge re-rendered the view. `app-ui-kit`'s `with_top_edge` swallowed such wheel events in the capture phase to avoid that, which also kept them from every scroll area inside (the prompt field in Settings > Agents > Actions did not scroll with the wheel) |
| `src/text_system/line.rs` | `paint_line` skips a color emoji glyph whose run color is fully transparent | Color glyphs are drawn without the run color, so text hidden with a transparent color still showed its emoji; the message text in `app-ui-kit` hides emoji it draws again at picture size |
| `src/text_system/line_wrapper.rs`, `src/text_system/line_layout.rs` | `LineWrapper::wrap_line`, `LineWrapper::truncate_wrapped_line` and `LineLayout::compute_wrap_boundaries` take no break point right after a no-break space, a narrow no-break space or a non-breaking hyphen (`LineWrapper::is_glue_char`). `wrap_line` keeps its own flag for this, because its previous character is one behind on the first character after a boundary. Text without one of the three characters wraps as before | A non-word character counted as a break point even after a no-break space, so French punctuation (`vendredi ?`) could land alone on the next line. |
| `src/text_system/line_wrapper.rs` | `LineWrapper::is_word_char` counts `?` as a word character, like `!` | `?` never starts a line (UAX #14 LB13), so a question mark right after a word (`independently?`) no longer lands alone on the next line |
| `src/platform.rs` | `GraphicalEnvironment::apply_to` removes the `VK_LOADER_DRIVERS_DISABLE` that `app_base::linux_gpu` set | Links and files open in other programs, which need the drivers of every graphics chip |

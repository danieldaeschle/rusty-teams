# xim-ctext 0.3.0 patches

Upstream: crates.io `xim-ctext 0.3.0`, used by `zed-xim 0.4.0-zed` (the X11 input method client of `gpui-pre-linux`). Wired in via `[patch.crates-io]` in the root `Cargo.toml`. All changes sit in `src/lib.rs` and carry a `rusty-teams patch` comment.

## Changed parts of `src/lib.rs`

| Part | Change | Why |
|---|---|---|
| `compound_text_to_utf8`, `decode_escaped`, `iso_8859` | The decoder never returns an error. It splits the text at each ESC and decodes each segment by its escape sequence: text before the first escape as UTF-8, or ISO-8859-1 when that fails; `ESC % G` as UTF-8 (lossy); `ESC - F` with the ISO-8859 part `F`; `ESC $ ( F` and `ESC $ ) F` as GB 2312, JIS X 0208 or KS C 5601 through their EUC form. Anything else is decoded lossily | `zed-xim` calls `expect` on every result, so any error closed the app on a key press. A dead key on the US international layout under IBus sends `´` as the bare ISO-8859-1 byte `0xB4`, which upstream decoded as UTF-8 only. Upstream also failed on every escape except `ESC % G` and `ESC $ ( B`, and panicked on a UTF-8 segment shorter than 3 bytes (`left.len() - 3`). Upstream `main` splits at each escape too, but still returns errors and has no release |
| `decode!` macro | Removed | Only the old decoder used it |
| `tests` module | Tests for the dead key byte, short and unterminated UTF-8, ISO-8859 parts, multibyte sets in GL and GR, and every 4-byte mix of escape bytes | |

The root workspace excludes `vendor/`, so `cargo test` in CI does not run these tests. Run them with `cargo test --manifest-path vendor/xim-ctext/Cargo.toml`.

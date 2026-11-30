# nokhwa-bindings-macos 0.2.4 patches

Upstream: crates.io `nokhwa-bindings-macos 0.2.4`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. All changes sit in `src/lib.rs` and carry a `rusty-teams patch` comment.

## Changed parts of `src/lib.rs`

| Part | Change | Why |
|---|---|---|
| `raw_fcc_to_frameformat` | Knows `BGRA` too. Every known device format maps to `YUYV` | The output always asks AVFoundation for `yuvs`, so frames arrive as YUYV whatever the device format is. Upstream rejected `BGRA`, the only format of camera extensions such as OBS Virtual Camera, and mapped `jpeg` to MJPEG, which then asked the output for compressed frames |
| `known_device_formats`, `supported_formats_raw`, `set_all` | Skip formats with an unknown FourCC | Upstream failed the whole device ("Unknown FourCharCode") when one format was unknown, so the camera could not be opened at all |
| `pack_yuyv`, frame callback | Hand out tight `width * 2` byte YUYV rows: drop row padding of `yuvs`, reorder `2vuy`, convert `BGRA` (BT.601 limited range) | Upstream copied the whole pixel buffer with its row padding, which skews frames whose rows are padded. `2vuy` and `BGRA` cover the case that AVFoundation ignores the `yuvs` request |
| `tests` module | Tests for the mapping and the packing | |
| crate attributes | `allow(deprecated, unexpected_cfgs)` | A path dependency does not cap lints, upstream code prints 188 warnings |

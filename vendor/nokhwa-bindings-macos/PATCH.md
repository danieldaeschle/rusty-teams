# nokhwa-bindings-macos 0.2.4 patches

Upstream: crates.io `nokhwa-bindings-macos 0.2.4`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. All changes sit in `src/lib.rs` and carry a `rusty-teams patch` comment.

## Changed parts of `src/lib.rs`

| Part | Change | Why |
|---|---|---|
| `raw_fcc_to_frameformat` | Knows `BGRA` too. Every known device format maps to `YUYV` | The output always asks AVFoundation for `yuvs`, so frames arrive as YUYV whatever the device format is. Upstream rejected `BGRA`, the only format of camera extensions such as OBS Virtual Camera, and mapped `jpeg` to MJPEG, which then asked the output for compressed frames |
| `known_device_formats`, `supported_formats_raw`, `set_all` | Skip formats with an unknown FourCC | Upstream failed the whole device ("Unknown FourCharCode") when one format was unknown, so the camera could not be opened at all |
| `try_ns_arr_to_vec` | `allow(dead_code)` | No longer used after the change above; kept to keep the diff small |
| `pack_yuyv`, frame callback | Hand out tight `width * 2` byte YUYV rows: drop row padding of `yuvs`, reorder `2vuy`, convert `BGRA` (BT.601 limited range). Frames in any other layout, with an odd width or a too short buffer are dropped | Upstream copied the whole pixel buffer with its row padding, which skews padded rows. `2vuy` and `BGRA` cover the case that AVFoundation ignores the `yuvs` request. A frame in another layout would be read as YUYV and show as noise |
| `core_media` externs | Declare `CVPixelBufferGetBytesPerRow`, `CVPixelBufferGetWidth`, `CVPixelBufferGetHeight`, `CVPixelBufferIsPlanar` | Needed by the packing above |
| `locked_bytes`, frame callback | Drop a sample without an image buffer or whose pixel buffer has no base address; unlock the buffer before returning | Upstream built a slice from a null pointer, which is undefined behaviour |
| frame callback | The sender `Arc` is wrapped in `ManuallyDrop` | Upstream dropped the borrowed `Arc` when `send` failed, one reference per failed frame, until the sender was freed while its owner still used it |
| `set_all` | The frame rate range comes from the format that is set | Upstream could pair a range of one format with another format of the same size, which AVFoundation rejects with an exception |
| `tests` module | Tests for the mapping and the packing | |
| crate attributes | `allow(deprecated, unexpected_cfgs)` | A path dependency does not cap lints, upstream code prints 188 warnings |

## Known and left as is

`lock()` never sets `locked`, so `unlock()` never calls `unlockForConfiguration` and the device stays locked for configuration while it is open. Fixing it changes when AVFoundation may reset the active format and frame duration (on `startRunning`), which needs a test with a real camera.

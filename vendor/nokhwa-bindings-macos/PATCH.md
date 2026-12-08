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
| `rounded_rate`, `supported_formats` | Frame rates round to the nearest whole number | Upstream cut the fraction, so 29.97 fps was listed as 29 and missed a 30 fps request |
| `listed_rates`, `AVCaptureDeviceFormat::try_from` | A frame rate range lists 30 fps too when 30 lies strictly inside it. Otherwise as upstream: both bounds, only the top for a range from 0 or 1 fps | Upstream listed a 1..60 range as 60 only, so a 30 fps request could not pick that format. Other rates inside a range stay unlisted |
| `rate_in_range`, `set_all` | A requested rate matches the top or the bottom of a range (within 0.999 fps), or lies inside it. Across all formats of the size, a top match wins over a bottom match and a bottom match over an inside match; among equal matches the first format wins (`best_rate_match`). The range's own `minFrameDuration` (top) or `maxFrameDuration` (bottom) is set, a rate inside gets `1 / fps` | A range with a minimum other than 0 or 1 is listed with both bounds, but upstream matched only the top: a 30..60 range rejected 30 |
| `set_all`, `longer_than` | Sets `activeVideoMinFrameDuration` and `activeVideoMaxFrameDuration` with the `CMTime` setters instead of key-value coding. A duration longer than the current maximum sets the maximum first | The bottom and inside rates need a duration the range does not hand out as an object. The order keeps min duration <= max duration at every step |
| `active_format`, `active_rate`, `rate_of_duration` | Reports the rate of `activeVideoMinFrameDuration`, the top rate only when that duration is not numeric (no `kCMTimeFlags_Valid`, or infinite or indefinite) | Upstream always reported the top rate of the active format, so `open_stream` set a 30 fps pick to 60 and every frame reported the wrong rate |
| `tests` module | Tests for the mapping, the packing and the frame rate helpers | |
| crate attributes | `allow(deprecated, unexpected_cfgs)` | A path dependency does not cap lints, upstream code prints 188 warnings |

## Known and left as is

`lock()` never sets `locked` (it takes `&self`), so `unlock()` never calls `unlockForConfiguration` and the device stays locked for configuration while it is open.

The frame rate patches depend on this bug. `set_all` sets `activeFormat` and the frame durations inside `beginConfiguration`, before `commitConfiguration` and `startRunning`. AVFoundation may reset the active format and the frame durations to the session preset's defaults on commit or start, unless the device is still locked for configuration. The device stays locked only because of the bug, so the picked rate (30 in a 30..60 format) survives the start. `open_stream` in `vendor/nokhwa` reads the active format back once after the start, so a reset would show as a wrong label, not stay hidden.

Fixing the lock bug alone would unlock the device at the end of `set_all` and can bring back 60 fps for a 30 fps pick. A fix needs one of:

- set the session preset to `AVCaptureSessionPresetInputPriority` before `set_all`, so the session keeps the device's format and durations, or
- keep the device locked until after `startRunning` and unlock it then (Apple's documented pattern for a custom format).

Either needs a test with a real camera.

`set_all` also returns early without `unlock()` when no format of the size matches the asked rate. That is harmless today, because `unlock()` does nothing while `locked` is never set. A fix of the lock bug must unlock on this path too, or the device stays locked for configuration after a failed pick.

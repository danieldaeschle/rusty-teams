# nokhwa-bindings-windows 0.4.6 patches

Upstream: crates.io `nokhwa-bindings-windows 0.4.6`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. All changes sit in `src/lib.rs` and carry a `rusty-teams patch` comment.

## Changed parts of `src/lib.rs`

| Part | Change | Why |
|---|---|---|
| `format_refreshed`, `rounded_rate` | The current frame rate is the numerator over the denominator | Upstream returned the low 32 bits of `MF_MT_FRAME_RATE`, which is the denominator: a camera at 30/1 fps read back as 1 fps. `crates/calling/src/camera.rs` accepts only formats that read back at 30 fps, so it refused every one of them, opened the camera again and again for about 10 s and ended on the largest format (2026-12-15: 2560x1440 "@1", 15 fps). Same bug in upstream's main branch |
| `compatible_format_list`, `set_format`, `native_rate` | One rate per media type, its `MF_MT_FRAME_RATE`, rounded (30000/1001 is 30) | Upstream dropped every rate whose denominator is not 1, so such formats were not listed and could not be set. It also listed the bounds of a type's rate range, so a type that runs at 15 fps could be picked as a 30 fps one |
| `MediaFoundationDevice`, its `drop` | The source reader is released before `MFShutdown` and `CoUninitialize` | Releasing the reader is what shuts the camera down. As a plain field it was released after both, against Media Foundation's rules |
| `raw_bytes` | One `ReadSample` per call. The end-of-stream and error flags, and a read without a sample, return `ReadFrameError` | Upstream read again until a sample came. After the end of the stream each read returns at once without one, so the capture thread looped forever, never saw its stop flag and never reported the camera as lost |
| `raw_bytes`, `stream_ended` | No further `ReadSample` after the reader reported an error or the end of the stream | It cannot return a frame any more. `nokhwa` still asks for the current format before each read, and `drop` still flushes |
| `raw_bytes` | `ReadSample` gets an empty slot | Upstream put a new `IMFSample` there, which `ReadSample` overwrites without releasing it: one lost object per frame |
| crate attributes | `allow(warnings, clippy::all, clippy::pedantic)` | A path dependency does not cap lints |

## Test

The crate is outside the workspace, so CI does not run its tests: `cargo test --manifest-path vendor/nokhwa-bindings-windows/Cargo.toml`.

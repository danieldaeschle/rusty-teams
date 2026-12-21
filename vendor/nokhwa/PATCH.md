# nokhwa 0.10.11 patches

Upstream: crates.io `nokhwa 0.10.11`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. Changes carry a `rusty-teams patch` comment.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/backends/capture/avfoundation.rs` | `frame` and `frame_raw` wait at most 500 ms (`FRAME_WAIT`) for the next frame, then return `ReadFrameError` | Upstream waited with `recv()` forever. When the device stopped delivering (seen after camera restarts in a call on macOS), the capture thread hung, never saw its stop flag, never stopped the `AVCaptureSession`, and kept the call's video sink and update channel alive, so the call report was never written |
| `src/backends/capture/avfoundation.rs` | `compatible_list_by_resolution` keeps the formats of the asked FourCC (`==`), not every other one (`!=`), and lists each frame rate of a size once, sorted (`resolutions_of`, with tests) | Our `nokhwa-bindings-macos` patch reports every device format as YUYV, so `compatible_fourcc` returns only YUYV and the inverted filter left `compatible_camera_formats` empty. `pick_format` in `crates/calling/src/camera.rs` then found nothing, and `open_camera` opened one capture session per probe format. Same bug upstream in crates.io 0.10.11 |
| `src/backends/capture/avfoundation.rs` | `open_stream` no longer calls `refresh_camera_format` before `set_all`; after `start` it reads the active format back and keeps the requested format only when that read fails | Upstream refreshed first, and the bindings' `active_format` reported the top frame rate of the format, which `set_all` then set: a 30 fps pick in a format with 30 and 60 fps ran at 60, and the call report still said 30. The requested format is now set as it is, and `camera_format` after the open reports what the device runs at |
| `src/backends/capture/avfoundation.rs` | `frame` no longer calls `refresh_camera_format` | Upstream read the active format through several Objective-C getters on every frame. The capture thread has no autorelease pool, so their autoreleased objects piled up over a call. `open_stream` already reads the format back once, after the start |
| `src/backends/capture/msmf_backend.rs` | `compatible_fourcc` returns every pixel format | Upstream stopped after two. A camera that lists MJPEG third looked as if it had none, so `pick_format` took a smaller picture |
| `src/lib.rs` | `allow(warnings, clippy::all, clippy::pedantic)` | A path dependency does not cap lints; upstream code would fill the build output |

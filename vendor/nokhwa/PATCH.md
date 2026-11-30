# nokhwa 0.10.11 patches

Upstream: crates.io `nokhwa 0.10.11`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. Changes carry a `rusty-teams patch` comment.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/backends/capture/avfoundation.rs` | `frame` and `frame_raw` wait at most 500 ms (`FRAME_WAIT`) for the next frame, then return `ReadFrameError` | Upstream waited with `recv()` forever. When the device stopped delivering (seen after camera restarts in a call on macOS), the capture thread hung, never saw its stop flag, never stopped the `AVCaptureSession`, and kept the call's video sink and update channel alive, so the call report was never written |
| `src/backends/capture/avfoundation.rs` | `compatible_list_by_resolution` keeps the formats of the asked FourCC (`==`), not every other one (`!=`), and lists each frame rate of a size once, sorted (`resolutions_of`, with tests) | Our `nokhwa-bindings-macos` patch reports every device format as YUYV, so `compatible_fourcc` returns only YUYV and the inverted filter left `compatible_camera_formats` empty. `pick_format` in `crates/calling/src/camera.rs` then found nothing, and `open_camera` opened one capture session per probe format. Same bug upstream in crates.io 0.10.11 |
| `src/lib.rs` | `allow(warnings, clippy::all, clippy::pedantic)` | A path dependency does not cap lints; upstream code would fill the build output |

# nokhwa 0.10.11 patches

Upstream: crates.io `nokhwa 0.10.11`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`. Changes carry a `rusty-teams patch` comment.

## Changed files

| File | Change | Why |
|---|---|---|
| `src/backends/capture/avfoundation.rs` | `frame` and `frame_raw` wait at most 500 ms (`FRAME_WAIT`) for the next frame, then return `ReadFrameError` | Upstream waited with `recv()` forever. When the device stopped delivering (seen after camera restarts in a call on macOS), the capture thread hung, never saw its stop flag, never stopped the `AVCaptureSession`, and kept the call's video sink and update channel alive, so the call report was never written |
| `src/lib.rs` | `allow(warnings, clippy::all, clippy::pedantic)` | A path dependency does not cap lints; upstream code would fill the build output |

# nokhwa-bindings-linux 0.1.4 patches

The root `Cargo.toml` uses this copy of the crates.io release via
`[patch.crates-io]`. Look for `rusty-teams patch` in `src/lib.rs`.

## Open a camera set to H264

The Insta360 Link 2C can start in H264 and still offer MJPEG. Upstream
tries to map H264 to a `FrameFormat` before switching to MJPEG. That
fails inside `V4LCaptureDevice::new`, before the app gets a camera.

`configure_format` compares the raw V4L2 format code and dimensions.
It checks the frame rate after the switch because the driver can reset it.
The final check still requires the requested format, size and frame rate.

Only `no-arena-buffer` needs the `Stream` import. Gating it avoids a warning.

## Test on Linux

Run `cargo test -p nokhwa-bindings-linux negotiation_tests`. The tests use a
simulated camera. The default workspace test run skips vendor crates.

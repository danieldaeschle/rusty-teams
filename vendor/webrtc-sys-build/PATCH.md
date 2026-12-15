# webrtc-sys-build 0.3.19 patches

Upstream: crates.io `webrtc-sys-build 0.3.19` (livekit/rust-sdks), the build dependency of `vendor/webrtc-sys`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

| File | Change | Why |
|---|---|---|
| `Cargo.toml` | `zip` 0.6 -> 9.0.5 | GHSA alerts for `zip` < 9.0.5 (Zip Cloaking, AES HMAC bypass). The build script unpacks the prebuilt WebRTC archive with it. A newer `webrtc-sys-build` would fix it too, but 0.3.22 also moves `WEBRTC_TAG` to another WebRTC build, which `webrtc-sys 0.3.48` is not built against |

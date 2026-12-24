# webrtc-sys-build 0.3.19 patches

Upstream: crates.io `webrtc-sys-build 0.3.19` (livekit/rust-sdks), the build dependency of `vendor/webrtc-sys`. Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

| File | Change | Why |
|---|---|---|
| `Cargo.toml` | `zip` 0.6 -> 9.0.5 | GHSA alerts for `zip` < 9.0.5 (Zip Cloaking, AES HMAC bypass). The build script unpacks the prebuilt WebRTC archive with it. A newer `webrtc-sys-build` would fix it too, but 0.3.22 also moves `WEBRTC_TAG` to another WebRTC build, which `webrtc-sys 0.3.48` is not built against |
| `Cargo.toml`, `src/lib.rs` | add `sha2`; pin SHA-256 of each prebuilt libwebrtc archive and verify the download against it | Upstream extracts the LiveKit release zip with no integrity check and trusts any pre-existing shared cache dir. A swapped or corrupted asset would be linked into the app. `download_webrtc` now hashes the download against a pinned table (`expected_sha256`), fails the build on mismatch or when no hash is pinned, and only reuses a cached extraction that carries a matching verification stamp |
| `src/lib.rs` | add `_HAS_EXCEPTIONS` to `IGNORE_DEFINES` | Prebuilt Windows `webrtc.ninja` defines `-D_HAS_EXCEPTIONS=0`, while `webrtc-sys` compiles with `/EHsc` and throws `std::runtime_error(std::string)` across `cxx`. Under MSVC STL with `_HAS_EXCEPTIONS=0`, `std::exception` aliases `stdext::exception` (16 bytes, non-owning `const char*` with no copy), violating ODR against `cxx.cc` (24-byte `std::exception`) and causing a use-after-free when `cxx` reads `e.what()` after stack unwinding destroys the temporary `std::string` — corrupting serialized `RtcError` headers on Windows |

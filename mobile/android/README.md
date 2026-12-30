# Rusty Teams Mobile — Android (Experimental)

Experimental, strictly opt-in Android build track for **Part of #791**.

This directory is **intentionally excluded** from the root desktop `Cargo.toml`
workspace so it has zero impact on Windows, Linux, or macOS builds and CI while
the mobile platform layer is evaluated.

## Goals

- Reuse existing Rusty Teams logic crates (`session`, `chatsvc`, `graph`,
  `store`, `teams-core`) so auth, sync, caching, settings, and Teams parity stay
  shared across every platform.
- Evaluate [`longbridge/gpui-mobile`](https://github.com/longbridge/gpui-mobile)
  (`gpui-pre-mobile`, Vulkan/NDK via `gpui_wgpu` + `cosmic-text`) against the
  desktop `gpui-kit` stack.
- Deliver a minimal vertical slice before broader UI work:
  1. Sign-in
  2. Chat list
  3. Read & reply

## Current Compatibility Findings

- `crates/session`: pure Rust (`reqwest` + `rustls`/`ring` + `tokio` +
  `tokio-tungstenite`) — ready for Android.
- `crates/store`: uses bundled `rusqlite` and `keyring-core`; needs a
  `cfg(not(target_os = "android"))` guard so `zbus-secret-service-keyring-store`
  is not pulled in on Android (where `target_os = "android"` matches
  `all(unix, not(target_os = "macos"))`).
- **GPUI version alignment:** desktop currently pins `gpui-pre = 0.3.8`
  (`gpui-kit = 0.7.1`), whereas `gpui-pre-mobile 0.1.0` targets `gpui-pre 0.3.4`
  and `gpui-mobile` `main` targets `gpui-pre 0.3.10`. Aligning these versions is
  the first integration milestone before linking the full shared UI layer.

## Prerequisites (local Android build)

- Rust Android target: `rustup +1.100.1 target add aarch64-linux-android`
- Android SDK (`platform-tools`, `build-tools;37.0.0`, `platforms;android-37.2`) + NDK `30.0.16248370` (`ANDROID_HOME` / `ANDROID_NDK_HOME`)
- Java 21 (JDK) + `adb`
- [`cargo-ndk`](https://github.com/nickelc/cargo-ndk) `4.1.2`: `cargo install cargo-ndk`

## Build & Install

```bash
bash mobile/android/build-apk.sh --install
```

---
status: proposed
date: 2026-12-10
---

# ADR 0038: In-app video clips use libmpv, loaded at runtime

## Context

Clicking a chat video clip downloaded it and handed the file to the system player. The Teams web client plays the clip in the app, in a viewer over the chat (#409). The app needs a decoder that handles what phones send (H.264, HEVC, rotation metadata) with seeking and audio, on Linux, macOS and Windows.

Options were:

- Link FFmpeg or GStreamer at build time. That adds large C dependencies to every build and to CI on three platforms. We would also have to do A/V sync and audio output ourselves.
- Use the platform's own player: WebView2 on Windows (as `inline_video.rs` does for SharePoint embeds), AVFoundation on macOS, and something else on Linux. That means three backends, each with different controls and codecs.
- Load libmpv at runtime with `dlopen` and draw its frames ourselves.

## Decision

- Chat clips play in a modal viewer that matches the image viewer. libmpv is loaded at runtime with `libloading` and gated on API version 2.1 (mpv 0.36+). It is not a build or link dependency:
  - **Linux**: `libmpv.so.2` / `libmpv.so` via the dynamic linker. `packaging/linux/nfpm.yaml` recommends `libmpv2` (deb), `libmpv.so.2()(64bit)` (rpm, provided by `mpv-libs` / `libmpv2`) and `mpv` (Arch); `flake.nix` adds `mpv-unwrapped` to `runtimeLibraries`.
  - **macOS**: absolute paths only (`Contents/Frameworks/libmpv.2.dylib` relative to the executable, `/opt/homebrew/lib/libmpv.2.dylib`, `/usr/local/lib/libmpv.2.dylib`, `/opt/local/lib/libmpv.2.dylib`) so unsigned or ad-hoc signed builds never search the current working directory.
  - **Windows**: `libmpv-2.dll` / `mpv-2.dll` loaded with `LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`. Because `PATH` and the current directory are intentionally excluded, the DLL must sit next to `teams.exe` (or in `System32`).
- libmpv's software render API (`hwdec=auto-copy`) decodes frames directly into BGRA buffers on a worker thread. Each frame is shown as a GPUI `RenderImage`. libmpv does decoding, audio and A/V sync, and seeking.
- Rotation is turned off in libmpv (`video-rotate=no`) and applied as a `transpose` filter from the track's rotation metadata. libmpv 0.41 leaves rotation to the render backend, and the software renderer cannot rotate, so a portrait phone clip aborts the whole process.
- Untrusted clip isolation: user config, built-in scripts, external autoloading and references are turned off (`config=no`, `load-scripts=no`, `ytdl=no`, `access-references=no`, `ordered-chapters=no`, `autoload-files=no`, `cover-art-auto=no`, `audio-file-auto=no`, `sid=no`, `sub-auto=no`, `load-stats-overlay=no`, `load-osd-console=no`, `load-console=no`, `load-auto-profiles=no`, `load-select=no`, `load-positioning=no`, `load-commands=no`, `load-context-menu=no`, `osd-font-provider=none`, `sub-font-provider=none`). Mandatory isolation and rotation options fail closed at startup; FFmpeg's `demuxer-lavf-o` restricts `protocol_whitelist=none` and a container `format_whitelist` (blocking `sdp`, `ffconcat`, and network manifests), and an `on_load` hook plus `MPV_END_FILE_REASON_REDIRECT` check ensure only the single downloaded clip file ever opens.
- Only the newest frame is kept, so a slow UI skips frames instead of buffering them. Frames are decoded at most 1280 pixels on the long edge.
- When libmpv cannot be loaded, clicking a clip opens it in the system player as before. **Open externally** in the viewer keeps that path available.
- All `unsafe` code is in `crates/app-viewers/src/video_player/mpv_ffi.rs`.
- One clip plays at a time across all windows.

## Consequences

- No new build dependency. Users on Linux packages (deb, rpm, Arch, Nix), macOS (`brew install mpv`) or Windows (with `libmpv-2.dll` next to `teams.exe`) get in-app playback. Everyone else keeps the system player.
- Software rendering costs CPU and a GPU texture upload per frame, though `hwdec=auto-copy` and direct rendering into the output buffer keep the copy overhead down. That is fine for short chat clips, not for long or 4K video; a GPU render path (`MPV_RENDER_API_TYPE_OPENGL`) can replace it later without changing the viewer.
- The Flatpak and AppImage packages do not bundle libmpv yet, so they fall back to the system player until a package adds it.
- Tests that need libmpv skip when it is missing. Set `REQUIRE_LIBMPV=1` to make them fail instead.

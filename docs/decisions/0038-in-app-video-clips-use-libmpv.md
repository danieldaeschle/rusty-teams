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

- Chat clips play in a modal viewer that matches the image viewer. libmpv is loaded at runtime with `libloading` (`libmpv.so.2` on Linux, `libmpv.2.dylib` on macOS, `libmpv-2.dll` on Windows) and gated on API version 2.1 (mpv 0.36+). It is not a build or link dependency.
- libmpv's software render API decodes frames into BGRA buffers on a worker thread. Each frame is shown as a GPUI `RenderImage`. libmpv does decoding, audio and A/V sync, and seeking.
- Rotation is turned off in libmpv (`video-rotate=no`) and applied as a `transpose` filter from the track's rotation metadata. libmpv 0.41 leaves rotation to the render backend, and the software renderer cannot rotate, so a portrait phone clip aborts the whole process.
- Font providers for OSD and subtitles are turned off (`osd-font-provider=none`, `sub-font-provider=none`, `sid=no`, `sub-auto=no`, `config=no`, `load-scripts=no`), so `libass` never stalls frame rendering scanning fonts or user config.
- Only the newest frame is kept, so a slow UI skips frames instead of buffering them. Frames are decoded at most 1280 pixels on the long edge.
- When libmpv cannot be loaded, clicking a clip opens it in the system player as before. **Open externally** in the viewer keeps that path available.
- All `unsafe` code is in `crates/app/src/video_player/mpv_ffi.rs`.
- One clip plays at a time across all windows.

## Consequences

- No new build dependency. Users who have mpv installed (most Linux desktops, `brew install mpv`, an mpv build on Windows) get in-app playback. Everyone else keeps the system player.
- Software rendering costs CPU and a GPU texture upload per frame. That is fine for short chat clips, but not for long or 4K video. A GPU render path (`MPV_RENDER_API_TYPE_OPENGL`) can replace it later without changing the viewer.
- The Flatpak, AppImage and Nix packages do not bundle libmpv yet, so they fall back to the system player until a package adds it.
- Tests that need libmpv skip when it is missing. Set `REQUIRE_LIBMPV=1` to make them fail instead.

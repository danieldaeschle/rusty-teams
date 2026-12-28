---
status: proposed
date: 2026-12-24
---

# Linux PipeWire cameras via the XDG Camera portal

## Context

On Linux, Rusty Teams previously enumerated cameras only through `nokhwa` (V4L2 `/dev/video*`) and filtered out media-controller-centric raw ISP nodes (`V4L2_CAP_IO_MC`) such as Intel IPU6/IPU7. On laptops with MIPI/libcamera webcams, those cameras are exposed to applications through PipeWire rather than standalone V4L2 capture nodes, leaving no built-in camera available.

## Decision

1. **Keep V4L2 (`nokhwa`) as the primary backend and add PipeWire alongside it on Linux**, following the same multi-backend pattern used for DirectShow on Windows (`camera_dshow.rs`).
2. **Connect directly to PipeWire outside a sandbox, and use `org.freedesktop.portal.Camera` in Flatpak**:
   - Outside Flatpak, both camera listing and camera opening connect directly to PipeWire (`pw_context_connect`) so listing never triggers a permission prompt.
   - Inside Flatpak, camera listing only checks `IsCameraPresent` (no prompt), and `AccessCamera` + `OpenPipeWireRemote` are called only when opening the PipeWire camera.
3. **Load `libpipewire-0.3.so.0` dynamically via `dlopen`** in a small C helper (`pipewire_camera.c`), preserving zero new `DT_NEEDED` runtime library dependencies.
4. **Keep both V4L2 and PipeWire entries with label disambiguation**: when a PipeWire node also has a V4L2 entry (by `api.v4l2.path` or matching name), keep both so the user can choose between the V4L2 node and the PipeWire feed, appending ` (PipeWire)` to the PipeWire entry's display name.

## Consequences

- MIPI/libcamera webcams appear in the camera list and work in calls and previews without `v4l2loopback`.
- Systems without `libpipewire-0.3.so.0` at runtime still launch and use V4L2 cameras normally.
- Listing cameras never triggers a desktop camera permission prompt.

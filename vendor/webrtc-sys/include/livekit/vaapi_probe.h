#pragma once

#include "rust/cxx.h"

namespace livekit_ffi {

// Returns true when `drm_device_path` (e.g. "/dev/dri/renderD128") resolves via
// sysfs to an NVIDIA PCI GPU (vendor 0x10de). Linux NVIDIA VA-API drivers are
// decode-only, so the VA-API encoder skips them before calling vaInitialize().
bool IsNvidiaDrmRenderNode(const char* drm_device_path);

// Checks once per process whether opening VA-API on `drm_device_path` succeeds
// without crashing. When the host app registers an out-of-process probe hook
// via `webrtc_sys::vaapi_probe::set_drm_probe_hook`, the probe runs in a
// short-lived child process so a crashing VA-API driver (e.g. libva-vdpau-driver)
// cannot bring down the main process.
bool IsVaapiDrmNodeSafe(const char* drm_device_path);

// In-process VA-API DRM probe called by the helper child process.
bool probe_vaapi_drm_node_in_process(rust::Str drm_device_path);

}  // namespace livekit_ffi

#ifndef VAAPI_DMABUF_VPP_H_
#define VAAPI_DMABUF_VPP_H_

#include <va/va.h>
#include <va/va_vpp.h>

#include <cstdint>
#include <string>
#include <vector>

#include "api/scoped_refptr.h"
#include "api/video/i420_buffer.h"
#include "livekit/linux_dmabuf_video_frame_buffer.h"

namespace livekit_ffi {

// Returns true when LK_DISABLE_VAAPI_DMABUF is set to a truthy value.
bool IsVaapiDmaBufDisabledByEnv();

// Process-wide cached check for VA-API VPP (VAEntrypointVideoProc) +
// VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 support on a safe non-NVIDIA DRM
// render node. Consistent before and after encoder InitEncode().
bool IsVaapiDmaBufVppSupported();

// Returns the DRM render node path verified by IsVaapiDmaBufVppSupported(),
// or an empty string if unsupported.
std::string GetVaapiDmaBufRenderNodePath();

// Maps a DRM FourCC to its VA-API fourcc and RT format.
// Sets *is_rgb to true for packed RGB32 formats and false for YUV420 (NV12).
bool MapDrmFourccToVa(uint32_t drm_fourcc,
                      uint32_t* out_va_fourcc,
                      uint32_t* out_rt_format,
                      bool* out_is_rgb);

// Imports a LinuxDmaBufVideoFrameBuffer into `va_dpy` using
// VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2. Caller must destroy `*out_surface`
// with `vaDestroySurfaces` after GPU operations referencing it have synced.
bool ImportDmaBufToVaSurface(VADisplay va_dpy,
                             const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf,
                             VASurfaceID* out_surface);

// Submits a VA-API VPP pass converting & cropping/scaling `src_surface` into
// `dst_surface` (region 0,0..dst_width,dst_height with black background fill,
// BT.601 reduced range output). Does NOT call vaSyncSurface so the caller can
// pipeline H.264 encode directly and destroy `src_surface` after encode sync.
bool SubmitVaapiVppConvert(VADisplay va_dpy,
                           VAContextID vpp_context_id,
                           VASurfaceID src_surface,
                           const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf,
                           VASurfaceID dst_surface,
                           int dst_width,
                           int dst_height);

// Probes candidate DRM modifiers for `drm_fourcc` on the active VA-API render
// node by allocating a 16x16 GBM BO (via dlopen'd libgbm.so.1), importing it
// via DRM_PRIME_2, and running a 16x16 VPP pass.
// If `explicit_candidates` is nullptr, discovers candidates via dlopen'd
// libEGL.so.1 (`eglQueryDmaBufModifiersEXT`) plus LINEAR fallback and caches
// the verified list per fourcc.
std::vector<uint64_t> ProbeVaapiDmaBufModifiers(
    uint32_t drm_fourcc,
    const std::vector<uint64_t>* explicit_candidates = nullptr);

// Converts any VA-API-importable LinuxDmaBufVideoFrameBuffer (including tiled
// modifiers) to an I420Buffer via VA-API VPP + vaDeriveImage/vaGetImage.
webrtc::scoped_refptr<webrtc::I420BufferInterface> VaapiDmaBufToI420(
    const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf);

}  // namespace livekit_ffi

#endif  // VAAPI_DMABUF_VPP_H_

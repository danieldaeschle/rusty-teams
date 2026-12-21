#include "vaapi_dmabuf_vpp.h"

#include <dlfcn.h>
#include <fcntl.h>
#include <unistd.h>
#include <va/va_drm.h>
#include <va/va_drmcommon.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <mutex>
#include <string>
#include <string_view>
#include <unordered_map>
#include <unordered_set>
#include <vector>

#include "rtc_base/logging.h"
#include "third_party/libyuv/include/libyuv/convert.h"
#include "vaapi_display_drm.h"

namespace livekit_ffi {

namespace {

constexpr char kDisableVaapiDmaBufEnvVar[] = "LK_DISABLE_VAAPI_DMABUF";

// Minimal self-contained GBM ABI declarations (loaded via dlopen("libgbm.so.1"),
// zero compile-time <gbm.h> header or DT_NEEDED dependency).
struct gbm_device;
struct gbm_bo;

constexpr uint32_t kGbmBoUseRendering = 1u << 2;
constexpr uint32_t kGbmBoUseLinear = 1u << 4;

struct GbmApi {
  void* handle = nullptr;
  gbm_device* (*create_device)(int fd) = nullptr;
  void (*device_destroy)(gbm_device* gbm) = nullptr;
  gbm_bo* (*bo_create)(gbm_device* gbm,
                       uint32_t width,
                       uint32_t height,
                       uint32_t format,
                       uint32_t flags) = nullptr;
  gbm_bo* (*bo_create_with_modifiers)(gbm_device* gbm,
                                      uint32_t width,
                                      uint32_t height,
                                      uint32_t format,
                                      const uint64_t* modifiers,
                                      unsigned int count) = nullptr;
  gbm_bo* (*bo_create_with_modifiers2)(gbm_device* gbm,
                                       uint32_t width,
                                       uint32_t height,
                                       uint32_t format,
                                       const uint64_t* modifiers,
                                       unsigned int count,
                                       uint32_t flags) = nullptr;
  void (*bo_destroy)(gbm_bo* bo) = nullptr;
  int (*bo_get_plane_count)(gbm_bo* bo) = nullptr;
  int (*bo_get_fd)(gbm_bo* bo) = nullptr;
  int (*bo_get_fd_for_plane)(gbm_bo* bo, int plane) = nullptr;
  uint32_t (*bo_get_stride)(gbm_bo* bo) = nullptr;
  uint32_t (*bo_get_stride_for_plane)(gbm_bo* bo, int plane) = nullptr;
  uint32_t (*bo_get_offset)(gbm_bo* bo, int plane) = nullptr;
  uint64_t (*bo_get_modifier)(gbm_bo* bo) = nullptr;
};

const GbmApi* GetGbmApi() {
  static std::once_flag once;
  static GbmApi* api = nullptr;
  std::call_once(once, [] {
    void* handle = dlopen("libgbm.so.1", RTLD_LAZY | RTLD_LOCAL);
    if (!handle) {
      RTC_LOG(LS_INFO) << "VA-API DMA-BUF modifier probe: libgbm.so.1 not found";
      return;
    }
    auto loaded = std::make_unique<GbmApi>();
    loaded->handle = handle;
    loaded->create_device =
        reinterpret_cast<decltype(loaded->create_device)>(
            dlsym(handle, "gbm_create_device"));
    loaded->device_destroy =
        reinterpret_cast<decltype(loaded->device_destroy)>(
            dlsym(handle, "gbm_device_destroy"));
    loaded->bo_create = reinterpret_cast<decltype(loaded->bo_create)>(
        dlsym(handle, "gbm_bo_create"));
    loaded->bo_create_with_modifiers =
        reinterpret_cast<decltype(loaded->bo_create_with_modifiers)>(
            dlsym(handle, "gbm_bo_create_with_modifiers"));
    loaded->bo_create_with_modifiers2 =
        reinterpret_cast<decltype(loaded->bo_create_with_modifiers2)>(
            dlsym(handle, "gbm_bo_create_with_modifiers2"));
    loaded->bo_destroy = reinterpret_cast<decltype(loaded->bo_destroy)>(
        dlsym(handle, "gbm_bo_destroy"));
    loaded->bo_get_plane_count =
        reinterpret_cast<decltype(loaded->bo_get_plane_count)>(
            dlsym(handle, "gbm_bo_get_plane_count"));
    loaded->bo_get_fd = reinterpret_cast<decltype(loaded->bo_get_fd)>(
        dlsym(handle, "gbm_bo_get_fd"));
    loaded->bo_get_fd_for_plane =
        reinterpret_cast<decltype(loaded->bo_get_fd_for_plane)>(
            dlsym(handle, "gbm_bo_get_fd_for_plane"));
    loaded->bo_get_stride = reinterpret_cast<decltype(loaded->bo_get_stride)>(
        dlsym(handle, "gbm_bo_get_stride"));
    loaded->bo_get_stride_for_plane =
        reinterpret_cast<decltype(loaded->bo_get_stride_for_plane)>(
            dlsym(handle, "gbm_bo_get_stride_for_plane"));
    loaded->bo_get_offset = reinterpret_cast<decltype(loaded->bo_get_offset)>(
        dlsym(handle, "gbm_bo_get_offset"));
    loaded->bo_get_modifier =
        reinterpret_cast<decltype(loaded->bo_get_modifier)>(
            dlsym(handle, "gbm_bo_get_modifier"));

    if (!loaded->create_device || !loaded->device_destroy ||
        !loaded->bo_create || !loaded->bo_destroy || !loaded->bo_get_fd ||
        !loaded->bo_get_stride) {
      dlclose(handle);
      return;
    }
    api = loaded.release();
  });
  return api;
}

// Minimal self-contained EGL ABI declarations (loaded via dlopen("libEGL.so.1"),
// zero compile-time <EGL/egl.h> header or DT_NEEDED dependency).
using EglDisplay = void*;
using EglBoolean = unsigned int;
using EglInt = int32_t;
using EglEnum = unsigned int;
using EglAttrib = intptr_t;
using EglUint64 = uint64_t;

constexpr EglEnum kEglPlatformGbmKhr = 0x31D7;

struct EglApi {
  void* handle = nullptr;
  EglDisplay (*get_platform_display)(EglEnum platform,
                                     void* native_display,
                                     const EglAttrib* attrib_list) = nullptr;
  EglDisplay (*get_platform_display_ext)(EglEnum platform,
                                         void* native_display,
                                         const EglInt* attrib_list) = nullptr;
  EglBoolean (*initialize)(EglDisplay dpy,
                           EglInt* major,
                           EglInt* minor) = nullptr;
  EglBoolean (*terminate)(EglDisplay dpy) = nullptr;
  void* (*get_proc_address)(const char* procname) = nullptr;
  EglBoolean (*query_dmabuf_modifiers_ext)(EglDisplay dpy,
                                           EglInt format,
                                           EglInt max_modifiers,
                                           EglUint64* modifiers,
                                           EglBoolean* external_only,
                                           EglInt* num_modifiers) = nullptr;
};

const EglApi* GetEglApi() {
  static std::once_flag once;
  static EglApi* api = nullptr;
  std::call_once(once, [] {
    void* handle = dlopen("libEGL.so.1", RTLD_LAZY | RTLD_LOCAL);
    if (!handle) {
      return;
    }
    auto loaded = std::make_unique<EglApi>();
    loaded->handle = handle;
    loaded->get_platform_display =
        reinterpret_cast<decltype(loaded->get_platform_display)>(
            dlsym(handle, "eglGetPlatformDisplay"));
    loaded->initialize = reinterpret_cast<decltype(loaded->initialize)>(
        dlsym(handle, "eglInitialize"));
    loaded->terminate = reinterpret_cast<decltype(loaded->terminate)>(
        dlsym(handle, "eglTerminate"));
    loaded->get_proc_address =
        reinterpret_cast<decltype(loaded->get_proc_address)>(
            dlsym(handle, "eglGetProcAddress"));
    if (loaded->get_proc_address) {
      loaded->get_platform_display_ext =
          reinterpret_cast<decltype(loaded->get_platform_display_ext)>(
              loaded->get_proc_address("eglGetPlatformDisplayEXT"));
      loaded->query_dmabuf_modifiers_ext =
          reinterpret_cast<decltype(loaded->query_dmabuf_modifiers_ext)>(
              loaded->get_proc_address("eglQueryDmaBufModifiersEXT"));
    }
    if ((!loaded->get_platform_display && !loaded->get_platform_display_ext) ||
        !loaded->initialize || !loaded->terminate ||
        !loaded->query_dmabuf_modifiers_ext) {
      dlclose(handle);
      return;
    }
    api = loaded.release();
  });
  return api;
}

std::string FormatHex(uint64_t value) {
  char buf[32];
  std::snprintf(buf, sizeof(buf), "0x%llx",
                static_cast<unsigned long long>(value));
  return std::string(buf);
}

bool HasLibvaRuntime() {
  void* libva = dlopen("libva.so.2", RTLD_LAZY | RTLD_LOCAL);
  if (!libva) {
    return false;
  }
  dlclose(libva);

  void* libva_drm = dlopen("libva-drm.so.2", RTLD_LAZY | RTLD_LOCAL);
  if (!libva_drm) {
    return false;
  }
  dlclose(libva_drm);
  return true;
}

bool CheckVppAndDrmPrime2Support(VADisplay va_dpy) {
  const int max_entrypoints = vaMaxNumEntrypoints(va_dpy);
  if (max_entrypoints <= 0) {
    return false;
  }
  std::vector<VAEntrypoint> entrypoints(static_cast<size_t>(max_entrypoints));
  int num_entrypoints = max_entrypoints;
  if (vaQueryConfigEntrypoints(va_dpy, VAProfileNone, entrypoints.data(),
                               &num_entrypoints) != VA_STATUS_SUCCESS) {
    return false;
  }
  num_entrypoints = std::min(num_entrypoints, max_entrypoints);
  bool has_vpp = false;
  for (int i = 0; i < num_entrypoints; ++i) {
    if (entrypoints[i] == VAEntrypointVideoProc) {
      has_vpp = true;
      break;
    }
  }
  if (!has_vpp) {
    return false;
  }

  VAConfigID vpp_config = VA_INVALID_ID;
  if (vaCreateConfig(va_dpy, VAProfileNone, VAEntrypointVideoProc, nullptr, 0,
                     &vpp_config) != VA_STATUS_SUCCESS) {
    return false;
  }

  unsigned int num_attribs = 0;
  VAStatus status =
      vaQuerySurfaceAttributes(va_dpy, vpp_config, nullptr, &num_attribs);
  bool has_drm_prime_2 = false;
  if (status == VA_STATUS_SUCCESS && num_attribs > 0) {
    std::vector<VASurfaceAttrib> attribs(num_attribs);
    status = vaQuerySurfaceAttributes(va_dpy, vpp_config, attribs.data(),
                                      &num_attribs);
    if (status == VA_STATUS_SUCCESS) {
      const unsigned int count =
          std::min<unsigned int>(num_attribs, static_cast<unsigned int>(attribs.size()));
      for (unsigned int i = 0; i < count; ++i) {
        if (attribs[i].type == VASurfaceAttribMemoryType &&
            attribs[i].value.type == VAGenericValueTypeInteger) {
          if ((static_cast<uint32_t>(attribs[i].value.value.i) &
               VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2) != 0) {
            has_drm_prime_2 = true;
            break;
          }
        }
      }
    }
  }

  vaDestroyConfig(va_dpy, vpp_config);
  return has_drm_prime_2;
}

struct VaapiDmaBufCapability {
  bool supported = false;
  std::string drm_device_path;
};

const VaapiDmaBufCapability& CachedCapability() {
  static std::once_flag once;
  static const VaapiDmaBufCapability* cached = nullptr;
  std::call_once(once, [] {
    auto cap = std::make_unique<VaapiDmaBufCapability>();
    if (HasLibvaRuntime()) {
      VaapiDisplayDrm display;
      if (display.Open()) {
        if (CheckVppAndDrmPrime2Support(display.display())) {
          cap->supported = true;
          cap->drm_device_path = display.device_path();
          RTC_LOG(LS_INFO)
              << "VA-API VPP + DRM_PRIME_2 supported on "
              << cap->drm_device_path;
        } else {
          RTC_LOG(LS_INFO)
              << "VA-API VPP + DRM_PRIME_2 not supported on "
              << display.device_path();
        }
        display.Close();
      }
    }
    cached = cap.release();
  });
  return *cached;
}

std::vector<uint64_t> QueryEglModifiersForGbm(gbm_device* gbm,
                                              uint32_t drm_fourcc) {
  std::vector<uint64_t> out;
  const EglApi* egl = GetEglApi();
  if (!egl || !gbm) {
    return out;
  }

  EglDisplay dpy = nullptr;
  if (egl->get_platform_display) {
    dpy = egl->get_platform_display(kEglPlatformGbmKhr, gbm, nullptr);
  } else if (egl->get_platform_display_ext) {
    dpy = egl->get_platform_display_ext(kEglPlatformGbmKhr, gbm, nullptr);
  }
  if (!dpy) {
    return out;
  }

  EglInt major = 0;
  EglInt minor = 0;
  if (!egl->initialize(dpy, &major, &minor)) {
    return out;
  }

  EglInt count = 0;
  if (egl->query_dmabuf_modifiers_ext(dpy, static_cast<EglInt>(drm_fourcc), 0,
                                      nullptr, nullptr, &count) &&
      count > 0) {
    std::vector<EglUint64> mods(static_cast<size_t>(count));
    std::vector<EglBoolean> ext_only(static_cast<size_t>(count));
    EglInt actual = 0;
    if (egl->query_dmabuf_modifiers_ext(dpy, static_cast<EglInt>(drm_fourcc),
                                        count, mods.data(), ext_only.data(),
                                        &actual) &&
        actual > 0) {
      actual = std::min(actual, count);
      out.assign(mods.begin(), mods.begin() + actual);
    }
  }

  egl->terminate(dpy);
  return out;
}

bool TestSingleModifierWith16x16GbmAndVpp(const GbmApi* gbm_api,
                                         gbm_device* gbm,
                                         VADisplay va_dpy,
                                         VAContextID vpp_ctx,
                                         VASurfaceID nv12_dst,
                                         uint32_t drm_fourcc,
                                         uint64_t modifier) {
  constexpr uint32_t kProbeSize = 16;
  gbm_bo* bo = nullptr;
  if (modifier == livekit::kDrmFormatModLinear) {
    if (gbm_api->bo_create_with_modifiers2) {
      bo = gbm_api->bo_create_with_modifiers2(gbm, kProbeSize, kProbeSize,
                                              drm_fourcc, &modifier, 1,
                                              kGbmBoUseLinear);
    }
    if (!bo && gbm_api->bo_create_with_modifiers) {
      bo = gbm_api->bo_create_with_modifiers(gbm, kProbeSize, kProbeSize,
                                             drm_fourcc, &modifier, 1);
    }
    if (!bo) {
      bo = gbm_api->bo_create(gbm, kProbeSize, kProbeSize, drm_fourcc,
                              kGbmBoUseRendering | kGbmBoUseLinear);
    }
  } else {
    if (gbm_api->bo_create_with_modifiers2) {
      bo = gbm_api->bo_create_with_modifiers2(gbm, kProbeSize, kProbeSize,
                                              drm_fourcc, &modifier, 1, 0);
    }
    if (!bo && gbm_api->bo_create_with_modifiers) {
      bo = gbm_api->bo_create_with_modifiers(gbm, kProbeSize, kProbeSize,
                                             drm_fourcc, &modifier, 1);
    }
  }
  if (!bo) {
    return false;
  }

  const uint64_t actual_mod =
      gbm_api->bo_get_modifier ? gbm_api->bo_get_modifier(bo) : modifier;
  if (actual_mod != modifier && actual_mod != livekit::kDrmFormatModInvalid) {
    gbm_api->bo_destroy(bo);
    return false;
  }

  int plane_count =
      gbm_api->bo_get_plane_count ? gbm_api->bo_get_plane_count(bo) : 1;
  if (plane_count <= 0 ||
      plane_count > static_cast<int>(livekit::kLinuxDmaBufMaxPlanes)) {
    gbm_api->bo_destroy(bo);
    return false;
  }

  livekit::LinuxDmaBufPlaneSpec specs[livekit::kLinuxDmaBufMaxPlanes];
  int opened_fds[livekit::kLinuxDmaBufMaxPlanes] = {-1, -1, -1, -1};
  int num_opened = 0;

  bool extracted = true;
  for (int p = 0; p < plane_count; ++p) {
    int fd = -1;
    if (gbm_api->bo_get_fd_for_plane) {
      fd = gbm_api->bo_get_fd_for_plane(bo, p);
    } else if (p == 0) {
      fd = gbm_api->bo_get_fd(bo);
    } else {
      fd = opened_fds[0];
    }
    if (fd < 0) {
      extracted = false;
      break;
    }
    if (gbm_api->bo_get_fd_for_plane || p == 0) {
      opened_fds[num_opened++] = fd;
    }
    const uint32_t stride = gbm_api->bo_get_stride_for_plane
                                ? gbm_api->bo_get_stride_for_plane(bo, p)
                                : gbm_api->bo_get_stride(bo);
    const uint32_t offset =
        gbm_api->bo_get_offset ? gbm_api->bo_get_offset(bo, p) : 0;
    specs[p].fd = fd;
    specs[p].offset = offset;
    specs[p].stride = stride;
    specs[p].size = 0;
  }

  webrtc::scoped_refptr<livekit::LinuxDmaBufVideoFrameBuffer> dmabuf;
  if (extracted) {
    dmabuf = livekit::LinuxDmaBufVideoFrameBuffer::Create(
        kProbeSize, kProbeSize, 0, 0, kProbeSize, kProbeSize, kProbeSize,
        kProbeSize, drm_fourcc, modifier, specs,
        static_cast<uint32_t>(plane_count));
  }

  for (int i = 0; i < num_opened; ++i) {
    if (opened_fds[i] >= 0) {
      close(opened_fds[i]);
    }
  }
  gbm_api->bo_destroy(bo);

  if (!dmabuf) {
    return false;
  }

  VASurfaceID imported = VA_INVALID_SURFACE;
  if (!ImportDmaBufToVaSurface(va_dpy, *dmabuf, &imported)) {
    return false;
  }

  bool ok = SubmitVaapiVppConvert(va_dpy, vpp_ctx, imported, *dmabuf, nv12_dst,
                                  kProbeSize, kProbeSize);
  if (ok) {
    ok = (vaSyncSurface(va_dpy, nv12_dst) == VA_STATUS_SUCCESS);
  }
  vaDestroySurfaces(va_dpy, &imported, 1);
  return ok;
}

std::vector<uint64_t> ProbeModifiersUncached(
    uint32_t drm_fourcc,
    const std::vector<uint64_t>* explicit_candidates) {
  std::vector<uint64_t> verified;
  if (!IsVaapiDmaBufVppSupported()) {
    return verified;
  }
  const GbmApi* gbm_api = GetGbmApi();
  if (!gbm_api) {
    return verified;
  }

  const std::string node_path = GetVaapiDmaBufRenderNodePath();
  if (node_path.empty()) {
    return verified;
  }

  const int gbm_fd = open(node_path.c_str(), O_RDWR | O_CLOEXEC);
  if (gbm_fd < 0) {
    return verified;
  }
  gbm_device* gbm = gbm_api->create_device(gbm_fd);
  if (!gbm) {
    close(gbm_fd);
    return verified;
  }

  std::vector<uint64_t> candidates;
  if (explicit_candidates) {
    candidates = *explicit_candidates;
  } else {
    candidates = QueryEglModifiersForGbm(gbm, drm_fourcc);
    if (std::find(candidates.begin(), candidates.end(),
                  livekit::kDrmFormatModLinear) == candidates.end()) {
      candidates.push_back(livekit::kDrmFormatModLinear);
    }
  }

  // Deduplicate candidates while preferring non-linear modifiers first and
  // LINEAR last (unless explicit_candidates order was requested).
  std::vector<uint64_t> ordered;
  std::unordered_set<uint64_t> seen;
  bool saw_linear = false;
  for (uint64_t mod : candidates) {
    if (mod == livekit::kDrmFormatModInvalid || !seen.insert(mod).second) {
      continue;
    }
    if (!explicit_candidates && mod == livekit::kDrmFormatModLinear) {
      saw_linear = true;
      continue;
    }
    ordered.push_back(mod);
  }
  if (!explicit_candidates && saw_linear) {
    ordered.push_back(livekit::kDrmFormatModLinear);
  }

  if (ordered.empty()) {
    gbm_api->device_destroy(gbm);
    close(gbm_fd);
    return verified;
  }

  VaapiDisplayDrm va_display;
  if (!va_display.Open()) {
    gbm_api->device_destroy(gbm);
    close(gbm_fd);
    return verified;
  }
  VADisplay va_dpy = va_display.display();

  VAConfigID vpp_cfg = VA_INVALID_ID;
  VAContextID vpp_ctx = VA_INVALID_ID;
  VASurfaceID nv12_dst = VA_INVALID_SURFACE;
  constexpr unsigned int kProbeSize = 16;

  if (vaCreateConfig(va_dpy, VAProfileNone, VAEntrypointVideoProc, nullptr, 0,
                     &vpp_cfg) == VA_STATUS_SUCCESS &&
      vaCreateSurfaces(va_dpy, VA_RT_FORMAT_YUV420, kProbeSize, kProbeSize,
                       &nv12_dst, 1, nullptr, 0) == VA_STATUS_SUCCESS &&
      vaCreateContext(va_dpy, vpp_cfg, kProbeSize, kProbeSize, VA_PROGRESSIVE,
                      &nv12_dst, 1, &vpp_ctx) == VA_STATUS_SUCCESS) {
    for (uint64_t mod : ordered) {
      if (TestSingleModifierWith16x16GbmAndVpp(gbm_api, gbm, va_dpy, vpp_ctx,
                                               nv12_dst, drm_fourcc, mod)) {
        verified.push_back(mod);
      } else {
        RTC_LOG(LS_INFO) << "VA-API DMA-BUF probe rejected modifier "
                         << FormatHex(mod) << " for fourcc "
                         << FormatHex(drm_fourcc);
      }
    }
  }

  if (vpp_ctx != VA_INVALID_ID) {
    vaDestroyContext(va_dpy, vpp_ctx);
  }
  if (nv12_dst != VA_INVALID_SURFACE) {
    vaDestroySurfaces(va_dpy, &nv12_dst, 1);
  }
  if (vpp_cfg != VA_INVALID_ID) {
    vaDestroyConfig(va_dpy, vpp_cfg);
  }
  va_display.Close();
  gbm_api->device_destroy(gbm);
  close(gbm_fd);
  return verified;
}

class VppReadbackContext {
 public:
  VppReadbackContext() = default;
  ~VppReadbackContext() { Reset(); }

  webrtc::scoped_refptr<webrtc::I420BufferInterface> ConvertToI420(
      const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf) {
    std::lock_guard<std::mutex> lock(mutex_);
    if (!IsVaapiDmaBufVppSupported()) {
      return nullptr;
    }
    const int dst_w = dmabuf.width();
    const int dst_h = dmabuf.height();
    if (dst_w <= 0 || dst_h <= 0) {
      return nullptr;
    }

    if (!EnsureTarget(dst_w, dst_h)) {
      return nullptr;
    }

    VADisplay va_dpy = display_.display();
    VASurfaceID imported = VA_INVALID_SURFACE;
    if (!ImportDmaBufToVaSurface(va_dpy, dmabuf, &imported)) {
      return nullptr;
    }

    const bool submitted = SubmitVaapiVppConvert(
        va_dpy, vpp_ctx_, imported, dmabuf, dst_surface_, dst_w, dst_h);
    VAStatus sync_status = VA_STATUS_ERROR_OPERATION_FAILED;
    if (submitted) {
      sync_status = vaSyncSurface(va_dpy, dst_surface_);
    }
    vaDestroySurfaces(va_dpy, &imported, 1);
    if (!submitted || sync_status != VA_STATUS_SUCCESS) {
      return nullptr;
    }

    VAImage image = {};
    bool derived = true;
    VAStatus img_status = vaDeriveImage(va_dpy, dst_surface_, &image);
    if (img_status == VA_STATUS_SUCCESS &&
        image.format.fourcc != VA_FOURCC_NV12 &&
        image.format.fourcc != VA_FOURCC_I420 &&
        image.format.fourcc != VA_FOURCC_IYUV) {
      vaDestroyImage(va_dpy, image.image_id);
      image = {};
      img_status = VA_STATUS_ERROR_UNSUPPORTED_RT_FORMAT;
    }
    if (img_status != VA_STATUS_SUCCESS) {
      derived = false;
      bool created = false;
      const int max_formats = vaMaxNumImageFormats(va_dpy);
      if (max_formats > 0) {
        std::vector<VAImageFormat> formats(static_cast<size_t>(max_formats));
        int num_formats = max_formats;
        if (vaQueryImageFormats(va_dpy, formats.data(), &num_formats) ==
                VA_STATUS_SUCCESS &&
            num_formats > 0) {
          num_formats = std::min(num_formats, max_formats);
          constexpr uint32_t kPreferredFourccs[] = {
              VA_FOURCC_NV12,
              VA_FOURCC_I420,
              VA_FOURCC_IYUV,
          };
          for (uint32_t preferred : kPreferredFourccs) {
            for (int i = 0; i < num_formats; ++i) {
              if (formats[i].fourcc != preferred) {
                continue;
              }
              VAImageFormat fmt = formats[i];
              image = {};
              if (vaCreateImage(va_dpy, &fmt, dst_w, dst_h, &image) ==
                  VA_STATUS_SUCCESS) {
                created = true;
                break;
              }
            }
            if (created) {
              break;
            }
          }
        }
      }
      if (!created) {
        VAImageFormat fmt = {};
        fmt.fourcc = VA_FOURCC_NV12;
        fmt.byte_order = VA_LSB_FIRST;
        fmt.bits_per_pixel = 12;
        image = {};
        if (vaCreateImage(va_dpy, &fmt, dst_w, dst_h, &image) !=
            VA_STATUS_SUCCESS) {
          return nullptr;
        }
      }
      if (vaGetImage(va_dpy, dst_surface_, 0, 0,
                     static_cast<unsigned int>(dst_w),
                     static_cast<unsigned int>(dst_h),
                     image.image_id) != VA_STATUS_SUCCESS) {
        vaDestroyImage(va_dpy, image.image_id);
        return nullptr;
      }
    }

    auto plane_within_image = [&](uint32_t plane_idx, uint32_t row_bytes,
                                  int rows) -> bool {
      if (plane_idx >= 3 || plane_idx >= image.num_planes || rows <= 0 ||
          image.pitches[plane_idx] < row_bytes ||
          image.pitches[plane_idx] >
              static_cast<uint32_t>(std::numeric_limits<int>::max())) {
        return false;
      }
      const uint64_t end =
          static_cast<uint64_t>(image.offsets[plane_idx]) +
          static_cast<uint64_t>(rows - 1) *
              static_cast<uint64_t>(image.pitches[plane_idx]) +
          static_cast<uint64_t>(row_bytes);
      return image.data_size == 0 || end <= image.data_size;
    };

    void* mapped = nullptr;
    if (vaMapBuffer(va_dpy, image.buf, &mapped) != VA_STATUS_SUCCESS ||
        !mapped) {
      vaDestroyImage(va_dpy, image.image_id);
      return nullptr;
    }

    auto i420 = webrtc::I420Buffer::Create(dst_w, dst_h);
    int conv_ret = -1;
    const auto* base = static_cast<const uint8_t*>(mapped);
    const int chroma_w = (dst_w + 1) / 2;
    const int chroma_h = (dst_h + 1) / 2;
    if (i420) {
      if (image.format.fourcc == VA_FOURCC_NV12 && image.num_planes >= 2 &&
          plane_within_image(0, static_cast<uint32_t>(dst_w), dst_h) &&
          plane_within_image(1, static_cast<uint32_t>(chroma_w * 2),
                             chroma_h)) {
        conv_ret = libyuv::NV12ToI420(
            base + image.offsets[0], static_cast<int>(image.pitches[0]),
            base + image.offsets[1], static_cast<int>(image.pitches[1]),
            i420->MutableDataY(), i420->StrideY(), i420->MutableDataU(),
            i420->StrideU(), i420->MutableDataV(), i420->StrideV(), dst_w,
            dst_h);
      } else if ((image.format.fourcc == VA_FOURCC_I420 ||
                  image.format.fourcc == VA_FOURCC_IYUV) &&
                 image.num_planes >= 3 &&
                 plane_within_image(0, static_cast<uint32_t>(dst_w), dst_h) &&
                 plane_within_image(1, static_cast<uint32_t>(chroma_w),
                                    chroma_h) &&
                 plane_within_image(2, static_cast<uint32_t>(chroma_w),
                                    chroma_h)) {
        conv_ret = libyuv::I420Copy(
            base + image.offsets[0], static_cast<int>(image.pitches[0]),
            base + image.offsets[1], static_cast<int>(image.pitches[1]),
            base + image.offsets[2], static_cast<int>(image.pitches[2]),
            i420->MutableDataY(), i420->StrideY(), i420->MutableDataU(),
            i420->StrideU(), i420->MutableDataV(), i420->StrideV(), dst_w,
            dst_h);
      }
    }

    vaUnmapBuffer(va_dpy, image.buf);
    vaDestroyImage(va_dpy, image.image_id);
    (void)derived;
    return conv_ret == 0 ? i420 : nullptr;
  }

 private:
  void Reset() {
    if (display_.isOpen()) {
      VADisplay va_dpy = display_.display();
      if (vpp_ctx_ != VA_INVALID_ID) {
        vaDestroyContext(va_dpy, vpp_ctx_);
      }
      if (dst_surface_ != VA_INVALID_SURFACE) {
        vaDestroySurfaces(va_dpy, &dst_surface_, 1);
      }
      if (vpp_cfg_ != VA_INVALID_ID) {
        vaDestroyConfig(va_dpy, vpp_cfg_);
      }
      display_.Close();
    }
    vpp_cfg_ = VA_INVALID_ID;
    vpp_ctx_ = VA_INVALID_ID;
    dst_surface_ = VA_INVALID_SURFACE;
    surface_w_ = 0;
    surface_h_ = 0;
  }

  bool EnsureTarget(int width, int height) {
    const int aligned_w = (width + 15) & ~15;
    const int aligned_h = (height + 15) & ~15;
    if (display_.isOpen() && vpp_ctx_ != VA_INVALID_ID &&
        dst_surface_ != VA_INVALID_SURFACE && surface_w_ == aligned_w &&
        surface_h_ == aligned_h) {
      return true;
    }

    if (!display_.isOpen()) {
      if (!display_.Open()) {
        return false;
      }
      if (vaCreateConfig(display_.display(), VAProfileNone,
                         VAEntrypointVideoProc, nullptr, 0,
                         &vpp_cfg_) != VA_STATUS_SUCCESS) {
        Reset();
        return false;
      }
    }

    VADisplay va_dpy = display_.display();
    if (vpp_ctx_ != VA_INVALID_ID) {
      vaDestroyContext(va_dpy, vpp_ctx_);
      vpp_ctx_ = VA_INVALID_ID;
    }
    if (dst_surface_ != VA_INVALID_SURFACE) {
      vaDestroySurfaces(va_dpy, &dst_surface_, 1);
      dst_surface_ = VA_INVALID_SURFACE;
    }

    if (vaCreateSurfaces(va_dpy, VA_RT_FORMAT_YUV420,
                         static_cast<unsigned int>(aligned_w),
                         static_cast<unsigned int>(aligned_h), &dst_surface_, 1,
                         nullptr, 0) != VA_STATUS_SUCCESS) {
      Reset();
      return false;
    }
    if (vaCreateContext(va_dpy, vpp_cfg_, aligned_w, aligned_h, VA_PROGRESSIVE,
                        &dst_surface_, 1, &vpp_ctx_) != VA_STATUS_SUCCESS) {
      Reset();
      return false;
    }
    surface_w_ = aligned_w;
    surface_h_ = aligned_h;
    return true;
  }

  std::mutex mutex_;
  VaapiDisplayDrm display_;
  VAConfigID vpp_cfg_ = VA_INVALID_ID;
  VAContextID vpp_ctx_ = VA_INVALID_ID;
  VASurfaceID dst_surface_ = VA_INVALID_SURFACE;
  int surface_w_ = 0;
  int surface_h_ = 0;
};

}  // namespace

bool IsVaapiDmaBufDisabledByEnv() {
  const char* value = std::getenv(kDisableVaapiDmaBufEnvVar);
  return value && value[0] != '\0' && std::string_view(value) != "0";
}

bool IsVaapiDmaBufVppSupported() {
  if (IsVaapiDmaBufDisabledByEnv()) {
    return false;
  }
  return CachedCapability().supported;
}

std::string GetVaapiDmaBufRenderNodePath() {
  if (IsVaapiDmaBufDisabledByEnv()) {
    return {};
  }
  return CachedCapability().drm_device_path;
}

bool MapDrmFourccToVa(uint32_t drm_fourcc,
                      uint32_t* out_va_fourcc,
                      uint32_t* out_rt_format,
                      bool* out_is_rgb) {
  switch (drm_fourcc) {
    case livekit::kDrmFormatXrgb8888:
      *out_va_fourcc = VA_FOURCC_BGRX;
      *out_rt_format = VA_RT_FORMAT_RGB32;
      *out_is_rgb = true;
      return true;
    case livekit::kDrmFormatArgb8888:
      *out_va_fourcc = VA_FOURCC_BGRA;
      *out_rt_format = VA_RT_FORMAT_RGB32;
      *out_is_rgb = true;
      return true;
    case livekit::kDrmFormatXbgr8888:
      *out_va_fourcc = VA_FOURCC_RGBX;
      *out_rt_format = VA_RT_FORMAT_RGB32;
      *out_is_rgb = true;
      return true;
    case livekit::kDrmFormatAbgr8888:
      *out_va_fourcc = VA_FOURCC_RGBA;
      *out_rt_format = VA_RT_FORMAT_RGB32;
      *out_is_rgb = true;
      return true;
    case livekit::kDrmFormatNv12:
      *out_va_fourcc = VA_FOURCC_NV12;
      *out_rt_format = VA_RT_FORMAT_YUV420;
      *out_is_rgb = false;
      return true;
    default:
      return false;
  }
}

bool ImportDmaBufToVaSurface(VADisplay va_dpy,
                             const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf,
                             VASurfaceID* out_surface) {
  if (!va_dpy || !out_surface) {
    return false;
  }
  *out_surface = VA_INVALID_SURFACE;

  uint32_t va_fourcc = 0;
  uint32_t rt_format = 0;
  bool is_rgb = false;
  if (!MapDrmFourccToVa(dmabuf.drm_fourcc(), &va_fourcc, &rt_format, &is_rgb)) {
    RTC_LOG(LS_WARNING) << "Unsupported DMA-BUF DRM fourcc for VA-API import: "
                        << FormatHex(dmabuf.drm_fourcc());
    return false;
  }

  const uint32_t num_objects = dmabuf.num_objects();
  const uint32_t num_planes = dmabuf.num_planes();
  if (num_objects == 0 || num_objects > livekit::kLinuxDmaBufMaxPlanes ||
      num_planes == 0 || num_planes > livekit::kLinuxDmaBufMaxPlanes) {
    return false;
  }

  VADRMPRIMESurfaceDescriptor desc = {};
  // VADRMPRIMESurfaceDescriptor requires VA_FOURCC_* on desc.fourcc and
  // DRM_FORMAT_* on layers[0].drm_format.
  desc.fourcc = va_fourcc;
  desc.width = static_cast<uint32_t>(dmabuf.source_width());
  desc.height = static_cast<uint32_t>(dmabuf.source_height());
  desc.num_objects = num_objects;
  for (uint32_t i = 0; i < num_objects; ++i) {
    const auto& obj = dmabuf.object(i);
    if (obj.fd < 0 || obj.size == 0) {
      return false;
    }
    desc.objects[i].fd = obj.fd;
    desc.objects[i].size = obj.size;
    desc.objects[i].drm_format_modifier = dmabuf.drm_modifier();
  }

  desc.num_layers = 1;
  desc.layers[0].drm_format = dmabuf.drm_fourcc();
  desc.layers[0].num_planes = num_planes;
  for (uint32_t p = 0; p < num_planes; ++p) {
    const auto& plane = dmabuf.plane(p);
    desc.layers[0].object_index[p] = plane.object_index;
    desc.layers[0].offset[p] = plane.offset;
    desc.layers[0].pitch[p] = plane.stride;
  }

  VASurfaceAttrib attribs[2] = {};
  attribs[0].type = VASurfaceAttribMemoryType;
  attribs[0].flags = VA_SURFACE_ATTRIB_SETTABLE;
  attribs[0].value.type = VAGenericValueTypeInteger;
  attribs[0].value.value.i = VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2;

  attribs[1].type = VASurfaceAttribExternalBufferDescriptor;
  attribs[1].flags = VA_SURFACE_ATTRIB_SETTABLE;
  attribs[1].value.type = VAGenericValueTypePointer;
  attribs[1].value.value.p = &desc;

  VASurfaceID surface = VA_INVALID_SURFACE;
  const VAStatus status = vaCreateSurfaces(
      va_dpy, rt_format, static_cast<unsigned int>(dmabuf.source_width()),
      static_cast<unsigned int>(dmabuf.source_height()), &surface, 1, attribs,
      2);
  if (status != VA_STATUS_SUCCESS || surface == VA_INVALID_SURFACE) {
    RTC_LOG(LS_WARNING) << "vaCreateSurfaces(DRM_PRIME_2) failed: "
                        << vaErrorStr(status) << " (fourcc="
                        << FormatHex(dmabuf.drm_fourcc()) << ", modifier="
                        << FormatHex(dmabuf.drm_modifier()) << ")";
    return false;
  }

  *out_surface = surface;
  return true;
}

bool SubmitVaapiVppConvert(VADisplay va_dpy,
                           VAContextID vpp_context_id,
                           VASurfaceID src_surface,
                           const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf,
                           VASurfaceID dst_surface,
                           int dst_width,
                           int dst_height) {
  if (!va_dpy || vpp_context_id == VA_INVALID_ID ||
      src_surface == VA_INVALID_SURFACE || dst_surface == VA_INVALID_SURFACE ||
      dst_width <= 0 || dst_height <= 0 ||
      dst_width > std::numeric_limits<uint16_t>::max() ||
      dst_height > std::numeric_limits<uint16_t>::max() ||
      dmabuf.crop_x() < 0 || dmabuf.crop_y() < 0 ||
      dmabuf.crop_width() <= 0 || dmabuf.crop_height() <= 0 ||
      dmabuf.crop_x() > std::numeric_limits<int16_t>::max() ||
      dmabuf.crop_y() > std::numeric_limits<int16_t>::max() ||
      dmabuf.crop_width() > std::numeric_limits<uint16_t>::max() ||
      dmabuf.crop_height() > std::numeric_limits<uint16_t>::max()) {
    return false;
  }

  uint32_t va_fourcc = 0;
  uint32_t rt_format = 0;
  bool is_rgb = true;
  if (!MapDrmFourccToVa(dmabuf.drm_fourcc(), &va_fourcc, &rt_format, &is_rgb)) {
    return false;
  }

  VARectangle src_region = {};
  src_region.x = static_cast<int16_t>(dmabuf.crop_x());
  src_region.y = static_cast<int16_t>(dmabuf.crop_y());
  src_region.width = static_cast<uint16_t>(dmabuf.crop_width());
  src_region.height = static_cast<uint16_t>(dmabuf.crop_height());

  VARectangle dst_region = {};
  dst_region.x = 0;
  dst_region.y = 0;
  dst_region.width = static_cast<uint16_t>(dst_width);
  dst_region.height = static_cast<uint16_t>(dst_height);

  VAProcPipelineParameterBuffer pipeline_param = {};
  pipeline_param.surface = src_surface;
  pipeline_param.surface_region = &src_region;
  pipeline_param.output_region = &dst_region;
  // Fill any macroblock padding outside [0..dst_width, 0..dst_height] black.
  pipeline_param.output_background_color = 0xff000000;
  pipeline_param.surface_color_standard =
      is_rgb ? VAProcColorStandardSRGB : VAProcColorStandardBT601;
  // Match libyuv BT.601 studio range and H.264 streams without SPS VUI.
  pipeline_param.output_color_standard = VAProcColorStandardBT601;
  pipeline_param.input_color_properties.color_range =
      is_rgb ? VA_SOURCE_RANGE_FULL : VA_SOURCE_RANGE_REDUCED;
  pipeline_param.output_color_properties.color_range = VA_SOURCE_RANGE_REDUCED;
  pipeline_param.filter_flags = VA_FILTER_SCALING_HQ;

  VABufferID param_buf = VA_INVALID_ID;
  VAStatus status = vaCreateBuffer(va_dpy, vpp_context_id,
                                   VAProcPipelineParameterBufferType,
                                   sizeof(pipeline_param), 1, &pipeline_param,
                                   &param_buf);
  if (status != VA_STATUS_SUCCESS || param_buf == VA_INVALID_ID) {
    RTC_LOG(LS_WARNING) << "VPP vaCreateBuffer failed: " << vaErrorStr(status);
    return false;
  }

  status = vaBeginPicture(va_dpy, vpp_context_id, dst_surface);
  if (status != VA_STATUS_SUCCESS) {
    RTC_LOG(LS_WARNING) << "VPP vaBeginPicture failed: " << vaErrorStr(status);
    vaDestroyBuffer(va_dpy, param_buf);
    return false;
  }

  status = vaRenderPicture(va_dpy, vpp_context_id, &param_buf, 1);
  if (status != VA_STATUS_SUCCESS) {
    RTC_LOG(LS_WARNING) << "VPP vaRenderPicture failed: " << vaErrorStr(status);
    vaEndPicture(va_dpy, vpp_context_id);
    vaDestroyBuffer(va_dpy, param_buf);
    return false;
  }

  status = vaEndPicture(va_dpy, vpp_context_id);
  vaDestroyBuffer(va_dpy, param_buf);
  if (status != VA_STATUS_SUCCESS) {
    RTC_LOG(LS_WARNING) << "VPP vaEndPicture failed: " << vaErrorStr(status);
    return false;
  }

  return true;
}

std::vector<uint64_t> ProbeVaapiDmaBufModifiers(
    uint32_t drm_fourcc,
    const std::vector<uint64_t>* explicit_candidates) {
  if (explicit_candidates) {
    return ProbeModifiersUncached(drm_fourcc, explicit_candidates);
  }

  static std::mutex cache_mutex;
  static auto* cache = new std::unordered_map<uint32_t, std::vector<uint64_t>>();
  {
    std::lock_guard<std::mutex> lock(cache_mutex);
    auto it = cache->find(drm_fourcc);
    if (it != cache->end()) {
      return it->second;
    }
  }

  std::vector<uint64_t> probed = ProbeModifiersUncached(drm_fourcc, nullptr);

  {
    std::lock_guard<std::mutex> lock(cache_mutex);
    auto [it, _] = cache->emplace(drm_fourcc, probed);
    return it->second;
  }
}

webrtc::scoped_refptr<webrtc::I420BufferInterface> VaapiDmaBufToI420(
    const livekit::LinuxDmaBufVideoFrameBuffer& dmabuf) {
  static auto* ctx = new VppReadbackContext();
  return ctx->ConvertToI420(dmabuf);
}

}  // namespace livekit_ffi

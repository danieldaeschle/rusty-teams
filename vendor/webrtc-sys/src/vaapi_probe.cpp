#include "livekit/vaapi_probe.h"

#include "webrtc-sys/src/vaapi_probe.rs.h"

#if defined(__linux__)
#include <cctype>
#include <dlfcn.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#include <condition_variable>
#include <fstream>
#include <mutex>
#include <string>
#include <unordered_map>
#include <unordered_set>

#include "rtc_base/logging.h"
#endif

#if defined(USE_VAAPI_VIDEO_CODEC) && defined(__linux__)
#ifdef IN_LIBVA
#include "va/drm/va_drm.h"
#include "va/va.h"
#else
#include <va/va.h>
#include <va/va_drm.h>
#endif
#endif

namespace livekit_ffi {

#if defined(USE_VAAPI_VIDEO_CODEC) && defined(__linux__)
namespace {

bool HasLibvaRuntimeForProbe() {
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

}  // namespace
#endif

bool IsNvidiaDrmRenderNode(const char* drm_device_path) {
#if defined(__linux__)
  if (!drm_device_path || drm_device_path[0] == '\0') {
    return false;
  }
  struct stat st {};
  if (stat(drm_device_path, &st) != 0 || !S_ISCHR(st.st_mode)) {
    return false;
  }

  const std::string vendor_path =
      "/sys/dev/char/" + std::to_string(major(st.st_rdev)) + ":" +
      std::to_string(minor(st.st_rdev)) + "/device/vendor";
  std::ifstream vendor_file(vendor_path);
  if (!vendor_file.is_open()) {
    return false;
  }
  std::string vendor;
  if (!(vendor_file >> vendor)) {
    return false;
  }
  for (char& ch : vendor) {
    ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  }
  return vendor == "0x10de";
#else
  (void)drm_device_path;
  return false;
#endif
}

bool IsVaapiDrmNodeSafe(const char* drm_device_path) {
#if defined(__linux__)
  if (!drm_device_path || drm_device_path[0] == '\0') {
    return false;
  }
  const std::string key(drm_device_path);
  struct ProbeCache {
    std::mutex mutex;
    std::condition_variable cv;
    std::unordered_map<std::string, bool> results;
    std::unordered_set<std::string> in_flight;
  };
  static auto* cache = new ProbeCache();

  {
    std::unique_lock<std::mutex> lock(cache->mutex);
    for (;;) {
      auto it = cache->results.find(key);
      if (it != cache->results.end()) {
        return it->second;
      }
      if (cache->in_flight.insert(key).second) {
        break;
      }
      cache->cv.wait(lock);
    }
  }

  struct InFlightGuard {
    ProbeCache* cache;
    const std::string* key;
    bool active = true;
    ~InFlightGuard() {
      if (!active) {
        return;
      }
      std::lock_guard<std::mutex> lock(cache->mutex);
      cache->in_flight.erase(*key);
      cache->cv.notify_all();
    }
  } guard{cache, &key};

  // Skip nonexistent or inaccessible render nodes without spawning a helper
  // and without waking a runtime-suspended GPU via open().
  if (access(drm_device_path, R_OK | W_OK) != 0) {
    return false;
  }

  const uint8_t probe_result =
      vaapi_probe_drm_node(rust::Str(key.data(), key.size()));

  {
    std::lock_guard<std::mutex> lock(cache->mutex);
    if (probe_result != 2) {
      cache->results.emplace(key, probe_result == 1);
    }
    cache->in_flight.erase(key);
    cache->cv.notify_all();
    guard.active = false;
  }

  if (probe_result == 2) {
    // No out-of-process probe hook registered (e.g. direct unit tests): allow
    // in-process probing without poisoning the cache for later hook installs.
    return true;
  }

  const bool safe = (probe_result == 1);
  if (!safe) {
    RTC_LOG(LS_WARNING) << "VA-API DRM safety probe failed for " << key
                        << "; skipping hardware VA-API on this node";
  }
  return safe;
#else
  (void)drm_device_path;
  return true;
#endif
}

bool probe_vaapi_drm_node_in_process(rust::Str drm_device_path) {
#if defined(USE_VAAPI_VIDEO_CODEC) && defined(__linux__)
  std::string path(drm_device_path.data(), drm_device_path.size());
  if (!HasLibvaRuntimeForProbe()) {
    return false;
  }
  const int fd = open(path.c_str(), O_RDWR | O_CLOEXEC);
  if (fd < 0) {
    return false;
  }
  VADisplay va_dpy = vaGetDisplayDRM(fd);
  if (!va_dpy) {
    close(fd);
    return false;
  }
  vaSetErrorCallback(va_dpy, nullptr, nullptr);
  vaSetInfoCallback(va_dpy, nullptr, nullptr);

  int major_ver = 0;
  int minor_ver = 0;
  const VAStatus status = vaInitialize(va_dpy, &major_ver, &minor_ver);
  vaTerminate(va_dpy);
  close(fd);
  return status == VA_STATUS_SUCCESS;
#else
  (void)drm_device_path;
  return false;
#endif
}

}  // namespace livekit_ffi

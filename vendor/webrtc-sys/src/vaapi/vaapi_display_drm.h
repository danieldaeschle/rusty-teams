#ifndef VAAPI_DISPLAY_DRM_H_
#define VAAPI_DISPLAY_DRM_H_

#include <stdio.h>
#include <va/va.h>

#include <string>

namespace livekit_ffi {

// VAAPI drm display wrapper class
class VaapiDisplayDrm {
 public:
  VaapiDisplayDrm() = default;
  VaapiDisplayDrm(const VaapiDisplayDrm&) = delete;
  ~VaapiDisplayDrm();

  // Initialize the VAAPI display
  bool Open();

  // Check if the VAAPI display is open
  bool isOpen() const;

  // Close the VAAPI display
  void Close();

  // Get the VAAPI display handle
  VADisplay display() const { return va_display_; }

  // Get the opened DRM render node path (empty if closed).
  const std::string& device_path() const { return drm_device_path_; }

 private:
  VADisplay va_display_ = nullptr;
  int drm_fd_ = -1;
  std::string drm_device_path_;
};

}  // namespace livekit_ffi

#endif  // VAAPI_DISPLAY_DRM_H_

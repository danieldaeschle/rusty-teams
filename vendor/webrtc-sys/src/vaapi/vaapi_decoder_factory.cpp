#include "vaapi_decoder_factory.h"

#include <dlfcn.h>
#include <fcntl.h>
#include <unistd.h>
#include <va/va.h>
#include <va/va_drm.h>

#include <algorithm>
#include <cstdlib>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <vector>

#include "absl/strings/match.h"
#include "api/video_codecs/av1_profile.h"
#include "api/video_codecs/h264_profile_level_id.h"
#include "livekit/vaapi_probe.h"
#include "media/base/media_constants.h"
#include "modules/video_coding/codecs/av1/av1_svc_config.h"
#include "modules/video_coding/codecs/h264/include/h264.h"
#include "modules/video_coding/codecs/vp9/include/vp9.h"
#include "rtc_base/logging.h"
#include "vaapi_video_decoder_impl.h"

namespace webrtc {

namespace {

constexpr char kDisableVaapiDecEnvVar[] = "LK_DISABLE_VAAPI_DEC";
constexpr char kEnableVaapiH264DecEnvVar[] = "LK_ENABLE_VAAPI_H264_DEC";

constexpr const char* kDrmRenderNodes[] = {
    "/dev/dri/renderD128",
    "/dev/dri/renderD129",
    "/dev/dri/renderD130",
    "/dev/dri/renderD131",
};

struct VaapiDecodeProbeResult {
  bool supported = false;
  std::string drm_device_path;
  bool h264_constrained_baseline = false;
  bool h264_main = false;
  bool av1_profile0 = false;
  bool vp9_profile0 = false;
};

bool IsVaapiDecodeDisabledByEnv() {
  const char* value = std::getenv(kDisableVaapiDecEnvVar);
  if (!value || value[0] == '\0' || std::string_view(value) == "0") {
    return false;
  }
  static std::once_flag log_once;
  std::call_once(log_once, [] {
    RTC_LOG(LS_INFO) << "VA-API video decoding disabled because "
                     << kDisableVaapiDecEnvVar << " is set.";
  });
  return true;
}

bool IsVaapiH264EnabledByEnv() {
  const char* value = std::getenv(kEnableVaapiH264DecEnvVar);
  return value && value[0] != '\0' && std::string_view(value) != "0";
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

bool ProfileSupportsVld(VADisplay va_dpy,
                        VAProfile profile,
                        std::vector<VAEntrypoint>& entrypoints) {
  int num_entrypoints = static_cast<int>(entrypoints.size());
  if (vaQueryConfigEntrypoints(va_dpy, profile, entrypoints.data(),
                               &num_entrypoints) != VA_STATUS_SUCCESS) {
    return false;
  }
  num_entrypoints =
      std::min(num_entrypoints, static_cast<int>(entrypoints.size()));
  for (int i = 0; i < num_entrypoints; ++i) {
    if (entrypoints[i] == VAEntrypointVLD) {
      return true;
    }
  }
  return false;
}

VaapiDecodeProbeResult ProbeVaapiDecode() {
  VaapiDecodeProbeResult result;
  if (IsVaapiDecodeDisabledByEnv()) {
    return result;
  }
  if (!HasLibvaRuntime()) {
    RTC_LOG(LS_INFO) << "VA-API decode unavailable: libva/libva-drm not found";
    return result;
  }

  const VaapiFfmpegApi* ffmpeg = GetVaapiFfmpegApi();
  if (!ffmpeg) {
    return result;
  }

  // H.264 VA-API copy-back currently costs more CPU than software decoding on
  // fast CPUs until zero-copy DMA-BUF rendering lands, so keep H.264 opt-in
  // via LK_ENABLE_VAAPI_H264_DEC=1 while enabling AV1 and VP9 by default.
  const bool h264_opt_in = IsVaapiH264EnabledByEnv();
  const bool ffmpeg_h264 =
      h264_opt_in && VaapiFfmpegSupportsCodec(ffmpeg, "h264");
  const bool ffmpeg_av1 = VaapiFfmpegSupportsCodec(ffmpeg, "av1");
  const bool ffmpeg_vp9 = VaapiFfmpegSupportsCodec(ffmpeg, "vp9");
  if (!ffmpeg_h264 && !ffmpeg_av1 && !ffmpeg_vp9) {
    RTC_LOG(LS_INFO) << "VA-API decode unavailable: loaded libavcodec exposes "
                        "no enabled VA-API decoder (av1/vp9"
                     << (h264_opt_in ? "/h264)" : ")");
    return result;
  }

  for (const char* path : kDrmRenderNodes) {
    if (!livekit_ffi::IsVaapiDrmNodeSafe(path)) {
      continue;
    }
    const int fd = open(path, O_RDWR | O_CLOEXEC);
    if (fd < 0) {
      continue;
    }

    VADisplay va_dpy = vaGetDisplayDRM(fd);
    if (!va_dpy) {
      close(fd);
      continue;
    }
    vaSetErrorCallback(va_dpy, nullptr, nullptr);
    vaSetInfoCallback(va_dpy, nullptr, nullptr);

    int major_ver = 0;
    int minor_ver = 0;
    if (vaInitialize(va_dpy, &major_ver, &minor_ver) != VA_STATUS_SUCCESS) {
      vaTerminate(va_dpy);
      close(fd);
      continue;
    }

    const int max_entrypoints = vaMaxNumEntrypoints(va_dpy);
    VaapiDecodeProbeResult candidate;
    if (max_entrypoints > 0) {
      std::vector<VAEntrypoint> entrypoints(max_entrypoints);
      if (ffmpeg_h264) {
        candidate.h264_constrained_baseline = ProfileSupportsVld(
            va_dpy, VAProfileH264ConstrainedBaseline, entrypoints);
        candidate.h264_main =
            ProfileSupportsVld(va_dpy, VAProfileH264Main, entrypoints);
      }
#if VA_CHECK_VERSION(1, 8, 0)
      if (ffmpeg_av1) {
        candidate.av1_profile0 =
            ProfileSupportsVld(va_dpy, VAProfileAV1Profile0, entrypoints);
      }
#endif
      if (ffmpeg_vp9) {
        candidate.vp9_profile0 =
            ProfileSupportsVld(va_dpy, VAProfileVP9Profile0, entrypoints);
      }
    }

    vaTerminate(va_dpy);
    close(fd);

    const bool any_codec = candidate.h264_constrained_baseline ||
                           candidate.h264_main || candidate.av1_profile0 ||
                           candidate.vp9_profile0;
    if (!any_codec) {
      continue;
    }

    if (!VaapiFfmpegProbeDevice(ffmpeg, path)) {
      continue;
    }

    candidate.supported = true;
    candidate.drm_device_path = path;
    RTC_LOG(LS_INFO) << "VA-API hardware decoding supported on " << path
                     << " (VA-API " << major_ver << "." << minor_ver
                     << ", h264="
                     << (candidate.h264_constrained_baseline ||
                         candidate.h264_main)
                     << ", av1=" << candidate.av1_profile0
                     << ", vp9=" << candidate.vp9_profile0 << ")";
    return candidate;
  }

  return result;
}

const VaapiDecodeProbeResult& CachedProbe() {
  static std::once_flag probe_once;
  static const VaapiDecodeProbeResult* cached = nullptr;
  std::call_once(probe_once,
                 [] { cached = new VaapiDecodeProbeResult(ProbeVaapiDecode()); });
  return *cached;
}

}  // namespace

VAAPIVideoDecoderFactory::VAAPIVideoDecoderFactory(bool allow_h264_sw_fallback)
    : allow_h264_sw_fallback_(allow_h264_sw_fallback) {}

VAAPIVideoDecoderFactory::~VAAPIVideoDecoderFactory() = default;

void VAAPIVideoDecoderFactory::EnsureInitialized() const {
  std::call_once(init_once_, [this] {
    if (IsVaapiDecodeDisabledByEnv()) {
      return;
    }
    const VaapiDecodeProbeResult& probe = CachedProbe();
    if (!probe.supported) {
      return;
    }

    drm_device_path_ = probe.drm_device_path;

    if (probe.h264_constrained_baseline) {
      supported_formats_.push_back(CreateH264Format(
          H264Profile::kProfileBaseline, H264Level::kLevel3_1, "1"));
      supported_formats_.push_back(CreateH264Format(
          H264Profile::kProfileBaseline, H264Level::kLevel3_1, "0"));
      supported_formats_.push_back(CreateH264Format(
          H264Profile::kProfileConstrainedBaseline, H264Level::kLevel3_1, "1"));
      supported_formats_.push_back(CreateH264Format(
          H264Profile::kProfileConstrainedBaseline, H264Level::kLevel3_1, "0"));
    }
    if (probe.h264_main) {
      supported_formats_.push_back(CreateH264Format(
          H264Profile::kProfileMain, H264Level::kLevel3_1, "1"));
      supported_formats_.push_back(CreateH264Format(
          H264Profile::kProfileMain, H264Level::kLevel3_1, "0"));
    }
    if (probe.av1_profile0) {
      supported_formats_.push_back(
          SdpVideoFormat(SdpVideoFormat::AV1Profile0(),
                         LibaomAv1EncoderSupportedScalabilityModes()));
    }
    if (probe.vp9_profile0) {
      for (const SdpVideoFormat& vp9_fmt : SupportedVP9DecoderCodecs()) {
        auto it = vp9_fmt.parameters.find("profile-id");
        if (it == vp9_fmt.parameters.end() || it->second == "0") {
          supported_formats_.push_back(vp9_fmt);
        }
      }
    }
  });
}

bool VAAPIVideoDecoderFactory::IsSupported() {
  if (IsVaapiDecodeDisabledByEnv()) {
    return false;
  }
  return CachedProbe().supported;
}

std::vector<SdpVideoFormat> VAAPIVideoDecoderFactory::GetSupportedFormats()
    const {
  EnsureInitialized();
  return supported_formats_;
}

bool VAAPIVideoDecoderFactory::MatchesSupportedFormat(
    const SdpVideoFormat& format) const {
  for (const auto& supported : supported_formats_) {
    if (supported.IsSameCodec(format)) {
      return true;
    }
  }
  return false;
}

VideoDecoderFactory::CodecSupport VAAPIVideoDecoderFactory::QueryCodecSupport(
    const SdpVideoFormat& format,
    bool reference_scaling) const {
  EnsureInitialized();
  if (drm_device_path_.empty() || !MatchesSupportedFormat(format)) {
    return {/*is_supported=*/false, /*is_power_efficient=*/false};
  }
  if (reference_scaling) {
    const VideoCodecType codec = PayloadStringToCodecType(format.name);
    if (codec != kVideoCodecVP9 && codec != kVideoCodecAV1) {
      return {/*is_supported=*/false, /*is_power_efficient=*/false};
    }
    return {/*is_supported=*/true, /*is_power_efficient=*/false};
  }
  return {/*is_supported=*/true, /*is_power_efficient=*/true};
}

std::unique_ptr<VideoDecoder> VAAPIVideoDecoderFactory::Create(
    const Environment& /*env*/,
    const SdpVideoFormat& format) {
  EnsureInitialized();
  if (drm_device_path_.empty() || !MatchesSupportedFormat(format)) {
    return nullptr;
  }

  if (absl::EqualsIgnoreCase(format.name, kH264CodecName)) {
    return std::make_unique<VaapiVideoDecoderImpl>(
        kVideoCodecH264, drm_device_path_, allow_h264_sw_fallback_);
  }
  if (absl::EqualsIgnoreCase(format.name, kAv1CodecName)) {
    return std::make_unique<VaapiVideoDecoderImpl>(kVideoCodecAV1,
                                                   drm_device_path_, true);
  }
  if (absl::EqualsIgnoreCase(format.name, kVp9CodecName)) {
    return std::make_unique<VaapiVideoDecoderImpl>(kVideoCodecVP9,
                                                   drm_device_path_, true);
  }
  return nullptr;
}

}  // namespace webrtc

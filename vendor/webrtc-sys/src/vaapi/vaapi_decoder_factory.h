#ifndef VAAPI_VIDEO_DECODER_FACTORY_H_
#define VAAPI_VIDEO_DECODER_FACTORY_H_

#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "api/environment/environment.h"
#include "api/video_codecs/sdp_video_format.h"
#include "api/video_codecs/video_decoder_factory.h"

namespace webrtc {

class VAAPIVideoDecoderFactory : public VideoDecoderFactory {
 public:
  explicit VAAPIVideoDecoderFactory(bool allow_h264_sw_fallback = true);
  ~VAAPIVideoDecoderFactory() override;

  static bool IsSupported();

  std::vector<SdpVideoFormat> GetSupportedFormats() const override;
  CodecSupport QueryCodecSupport(const SdpVideoFormat& format,
                                 bool reference_scaling) const override;
  std::unique_ptr<VideoDecoder> Create(const Environment& env,
                                       const SdpVideoFormat& format) override;

 private:
  void EnsureInitialized() const;
  bool MatchesSupportedFormat(const SdpVideoFormat& format) const;

  const bool allow_h264_sw_fallback_;
  mutable std::once_flag init_once_;
  mutable std::string drm_device_path_;
  mutable std::vector<SdpVideoFormat> supported_formats_;
};

}  // namespace webrtc

#endif  // VAAPI_VIDEO_DECODER_FACTORY_H_

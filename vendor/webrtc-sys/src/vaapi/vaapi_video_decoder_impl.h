#ifndef WEBRTC_VAAPI_VIDEO_DECODER_IMPL_H_
#define WEBRTC_VAAPI_VIDEO_DECODER_IMPL_H_

#include <cstdint>
#include <optional>
#include <string>

#include "api/video/video_codec_type.h"
#include "api/video_codecs/video_decoder.h"
#include "common_video/h264/h264_bitstream_parser.h"
#include "common_video/include/video_frame_buffer_pool.h"

namespace webrtc {

// Runtime-loaded FFmpeg (libavcodec + libavutil) bindings for VA-API hardware
// decoding. Loaded via dlopen so webrtc-sys has no build-time or link-time
// dependency on system FFmpeg.
struct VaapiFfmpegApi;

// Returns the process-wide FFmpeg API table if a supported libavcodec/libavutil
// pair can be loaded and passes ABI layout self-checks, or nullptr otherwise.
const VaapiFfmpegApi* GetVaapiFfmpegApi();

// Returns true if the loaded FFmpeg decoder for `codec_name` ("h264", "av1",
// "vp9") advertises VA-API HW_DEVICE_CTX support.
bool VaapiFfmpegSupportsCodec(const VaapiFfmpegApi* api,
                              const char* codec_name);

// Probes whether FFmpeg can open a VA-API hardware device context on
// `drm_device_path` (e.g. "/dev/dri/renderD128").
bool VaapiFfmpegProbeDevice(const VaapiFfmpegApi* api,
                            const char* drm_device_path);

class VaapiVideoDecoderImpl : public VideoDecoder {
 public:
  VaapiVideoDecoderImpl(VideoCodecType codec_type,
                        std::string drm_device_path,
                        bool allow_sw_fallback = true);
  VaapiVideoDecoderImpl(const VaapiVideoDecoderImpl&) = delete;
  VaapiVideoDecoderImpl& operator=(const VaapiVideoDecoderImpl&) = delete;
  ~VaapiVideoDecoderImpl() override;

  bool Configure(const Settings& settings) override;
  int32_t Decode(const EncodedImage& input_image,
                 bool missing_frames,
                 int64_t render_time_ms) override;
  int32_t RegisterDecodeCompleteCallback(
      DecodedImageCallback* callback) override;
  int32_t Release() override;
  DecoderInfo GetDecoderInfo() const override;

 private:
  const char* FfmpegCodecName() const;
  bool OpenCodec(bool use_hardware);
  bool FallbackToInternalSoftware();
  int32_t RecordDecodeError(int32_t error_code);
  int32_t DrainFrames(const EncodedImage& input_image,
                      int64_t decode_start_us,
                      std::optional<uint8_t> qp,
                      bool* received_any);

  const VideoCodecType codec_type_;
  const std::string drm_device_path_;
  const bool allow_sw_fallback_;
  const VaapiFfmpegApi* api_ = nullptr;

  void* hw_device_ctx_ = nullptr;
  bool owns_shared_device_ref_ = false;
  void* codec_ctx_ = nullptr;
  void* hw_frame_ = nullptr;
  void* sw_frame_ = nullptr;
  void* packet_ = nullptr;

  DecodedImageCallback* decoded_complete_callback_ = nullptr;
  VideoFrameBufferPool buffer_pool_;
  H264BitstreamParser h264_bitstream_parser_;
  int consecutive_errors_ = 0;
  bool can_map_hwframe_ = true;
  bool sw_fallback_active_ = false;
};

}  // namespace webrtc

#endif  // WEBRTC_VAAPI_VIDEO_DECODER_IMPL_H_

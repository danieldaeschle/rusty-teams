/*
 * Copyright 2025 LiveKit, Inc.
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

#include "livekit/linux_dmabuf.h"

#include <algorithm>
#include <memory>
#include <mutex>
#include <utility>
#include <vector>

#include "livekit/linux_dmabuf_video_frame_buffer.h"
#include "livekit/video_encoder_factory.h"
#include "webrtc-sys/src/linux_dmabuf.rs.h"

#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
#include "api/environment/environment_factory.h"
#include "api/video/video_frame.h"
#include "api/video_codecs/video_codec.h"
#include "api/video_codecs/video_encoder.h"
#include "modules/video_coding/include/video_error_codes.h"
#include "vaapi/vaapi_dmabuf_vpp.h"
#include "vaapi/vaapi_encoder_factory.h"
#endif

namespace livekit_ffi {

bool is_vaapi_dmabuf_encoder_active() {
#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
  if (IsVaapiDmaBufDisabledByEnv()) {
    return false;
  }
  return IsVaapiPrimaryH264Encoder() && IsVaapiDmaBufVppSupported();
#else
  return false;
#endif
}

bool is_pipewire_runtime_available() {
  return IsPipeWireRuntimeAvailable();
}

rust::Vec<uint64_t> probe_vaapi_dmabuf_modifiers(uint32_t drm_fourcc) {
  rust::Vec<uint64_t> out;
#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
  for (uint64_t mod : ProbeVaapiDmaBufModifiers(drm_fourcc, nullptr)) {
    out.push_back(mod);
  }
#else
  (void)drm_fourcc;
#endif
  return out;
}

rust::Vec<uint64_t> filter_vaapi_dmabuf_modifiers(
    uint32_t drm_fourcc,
    rust::Slice<const uint64_t> candidates) {
  rust::Vec<uint64_t> out;
#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
  std::vector<uint64_t> list(candidates.begin(), candidates.end());
  for (uint64_t mod : ProbeVaapiDmaBufModifiers(drm_fourcc, &list)) {
    out.push_back(mod);
  }
#else
  (void)drm_fourcc;
  (void)candidates;
#endif
  return out;
}

std::unique_ptr<VideoFrameBuffer> new_linux_dmabuf_buffer(
    int32_t source_width,
    int32_t source_height,
    int32_t crop_x,
    int32_t crop_y,
    int32_t crop_width,
    int32_t crop_height,
    int32_t target_width,
    int32_t target_height,
    uint32_t drm_fourcc,
    uint64_t drm_modifier,
    rust::Slice<const LinuxDmaBufPlane> planes,
    rust::Box<LinuxDmaBufCallbacks> callbacks) {
  if (planes.empty() || planes.size() > livekit::kLinuxDmaBufMaxPlanes) {
    return nullptr;
  }
  livekit::LinuxDmaBufPlaneSpec specs[livekit::kLinuxDmaBufMaxPlanes];
  for (size_t i = 0; i < planes.size(); ++i) {
    specs[i].fd = planes[i].fd;
    specs[i].offset = planes[i].offset;
    specs[i].stride = planes[i].stride;
    specs[i].size = planes[i].size;
  }

  struct CallbackHolder {
    std::mutex mutex;
    rust::Box<LinuxDmaBufCallbacks> box;
    explicit CallbackHolder(rust::Box<LinuxDmaBufCallbacks> b)
        : box(std::move(b)) {}
  };
  auto holder = std::make_shared<CallbackHolder>(std::move(callbacks));

  auto on_release = [holder]() {
    std::lock_guard<std::mutex> lock(holder->mutex);
    holder->box->invoke_release();
  };
  auto on_vpp_failure = [holder](uint64_t modifier) {
    std::lock_guard<std::mutex> lock(holder->mutex);
    holder->box->invoke_vpp_failure(modifier);
  };

  auto buf = livekit::LinuxDmaBufVideoFrameBuffer::Create(
      source_width, source_height, crop_x, crop_y, crop_width, crop_height,
      target_width, target_height, drm_fourcc, drm_modifier, specs,
      static_cast<uint32_t>(planes.size()), std::move(on_release),
      std::move(on_vpp_failure));
  if (!buf) {
    return nullptr;
  }
  return std::make_unique<VideoFrameBuffer>(std::move(buf));
}

std::unique_ptr<VideoFrameBuffer> crop_and_scale_video_frame_buffer(
    const VideoFrameBuffer& buffer,
    int32_t offset_x,
    int32_t offset_y,
    int32_t crop_width,
    int32_t crop_height,
    int32_t scaled_width,
    int32_t scaled_height) {
  auto inner = buffer.get();
  if (!inner) {
    return nullptr;
  }
  auto cropped = inner->CropAndScale(offset_x, offset_y, crop_width,
                                     crop_height, scaled_width, scaled_height);
  if (!cropped) {
    return nullptr;
  }
  return std::make_unique<VideoFrameBuffer>(std::move(cropped));
}

std::unique_ptr<PipeWireDmaBufStream> new_pipewire_dmabuf_stream(
    int32_t pw_fd,
    uint32_t node_id,
    uint32_t initial_fps,
    uint32_t max_macroblocks,
    rust::Slice<const FormatModifierSet> formats,
    rust::Box<PipeWireStreamCallbacks> callbacks) {
  std::vector<PipeWireFormatModifiers> format_list;
  format_list.reserve(formats.size());
  for (const auto& entry : formats) {
    PipeWireFormatModifiers item;
    item.drm_fourcc = entry.drm_fourcc;
    item.modifiers.assign(entry.modifiers.begin(), entry.modifiers.end());
    format_list.push_back(std::move(item));
  }

  struct StreamCallbackHolder {
    std::mutex mutex;
    rust::Box<PipeWireStreamCallbacks> box;
    explicit StreamCallbackHolder(rust::Box<PipeWireStreamCallbacks> b)
        : box(std::move(b)) {}
  };
  auto holder = std::make_shared<StreamCallbackHolder>(std::move(callbacks));

  auto on_frame =
      [holder](webrtc::scoped_refptr<webrtc::VideoFrameBuffer> frame_buf) {
        if (!frame_buf) {
          return;
        }
        std::lock_guard<std::mutex> lock(holder->mutex);
        holder->box->invoke_frame(
            std::make_unique<VideoFrameBuffer>(std::move(frame_buf)));
      };
  auto on_ended = [holder](bool had_error, const std::string& detail) {
    std::lock_guard<std::mutex> lock(holder->mutex);
    holder->box->invoke_ended(had_error, rust::Str(detail.data(), detail.size()));
  };

  return PipeWireDmaBufStream::Start(
      pw_fd, node_id, initial_fps, max_macroblocks, std::move(format_list),
      std::move(on_frame), std::move(on_ended));
}

VaapiEncoderNativeInfo vaapi_h264_encoder_native_info_before_init() {
  VaapiEncoderNativeInfo info{false, false, false};
#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
  if (!webrtc::VAAPIVideoEncoderFactory::IsSupported()) {
    return info;
  }
  webrtc::VAAPIVideoEncoderFactory factory;
  auto formats = factory.GetSupportedFormats();
  if (formats.empty()) {
    return info;
  }
  const webrtc::Environment env = webrtc::CreateEnvironment();
  auto encoder = factory.Create(env, formats[0]);
  if (!encoder) {
    return info;
  }
  const auto enc_info = encoder->GetEncoderInfo();
  info.available = true;
  info.supports_native_handle = enc_info.supports_native_handle;
  info.prefers_native =
      !enc_info.preferred_pixel_formats.empty() &&
      enc_info.preferred_pixel_formats[0] ==
          webrtc::VideoFrameBuffer::Type::kNative;
#endif
  return info;
}

int32_t vaapi_h264_encode_buffer_once(int32_t width,
                                      int32_t height,
                                      const VideoFrameBuffer& buffer) {
#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
  if (!buffer.get()) {
    return WEBRTC_VIDEO_CODEC_ERR_PARAMETER;
  }
  if (!webrtc::VAAPIVideoEncoderFactory::IsSupported()) {
    return WEBRTC_VIDEO_CODEC_UNINITIALIZED;
  }
  webrtc::VAAPIVideoEncoderFactory factory;
  auto formats = factory.GetSupportedFormats();
  if (formats.empty()) {
    return WEBRTC_VIDEO_CODEC_UNINITIALIZED;
  }

  class NoopEncodedCallback final : public webrtc::EncodedImageCallback {
   public:
    Result OnEncodedImage(
        const webrtc::EncodedImage& encoded_image,
        const webrtc::CodecSpecificInfo* /*codec_specific_info*/) override {
      bytes_encoded += encoded_image.size();
      return Result(Result::OK);
    }
    void OnFrameDropped(uint32_t /*rtp_timestamp*/,
                        int /*spatial_id*/,
                        bool /*is_end_of_temporal_unit*/) override {}
    size_t bytes_encoded = 0;
  } callback;

  const webrtc::Environment env = webrtc::CreateEnvironment();
  auto encoder = factory.Create(env, formats[0]);
  if (!encoder) {
    return WEBRTC_VIDEO_CODEC_UNINITIALIZED;
  }

  encoder->RegisterEncodeCompleteCallback(&callback);

  webrtc::VideoCodec codec{};
  codec.codecType = webrtc::kVideoCodecH264;
  codec.width = static_cast<uint16_t>(width);
  codec.height = static_cast<uint16_t>(height);
  codec.maxFramerate = 15;
  codec.startBitrate = 2000;
  codec.maxBitrate = 4000;
  codec.minBitrate = 300;
  codec.numberOfSimulcastStreams = 0;

  const webrtc::VideoEncoder::Settings settings(
      webrtc::VideoEncoder::Capabilities(false), 1, 1200);
  const int32_t init_res = encoder->InitEncode(&codec, settings);
  if (init_res != WEBRTC_VIDEO_CODEC_OK) {
    return init_res;
  }

  webrtc::VideoFrame frame = webrtc::VideoFrame::Builder()
                                 .set_video_frame_buffer(buffer.get())
                                 .set_rotation(webrtc::kVideoRotation_0)
                                 .set_timestamp_us(1000)
                                 .build();
  const std::vector<webrtc::VideoFrameType> types = {
      webrtc::VideoFrameType::kVideoFrameKey};
  const int32_t encode_res = encoder->Encode(frame, &types);
  encoder->Release();
  return encode_res;
#else
  (void)width;
  (void)height;
  (void)buffer;
  return -1;
#endif
}

}  // namespace livekit_ffi

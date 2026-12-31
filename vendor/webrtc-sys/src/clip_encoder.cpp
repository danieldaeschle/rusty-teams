#include "livekit/clip_encoder.h"

#include <utility>

#include "api/environment/environment_factory.h"
#include "api/video/i420_buffer.h"
#include "api/video/video_bitrate_allocation.h"
#include "api/video/video_frame.h"
#include "api/video_codecs/sdp_video_format.h"
#include "api/video_codecs/video_codec.h"
#include "livekit/video_encoder_factory.h"
#include "modules/video_coding/include/video_error_codes.h"
#include "webrtc-sys/src/clip_encoder.rs.h"

namespace livekit_ffi {

namespace {
// Of the RTP clock that encoded frames carry.
constexpr uint32_t kTicksPerMs = 90;
}  // namespace

ClipEncoder::ClipEncoder(webrtc::Environment env,
                         std::unique_ptr<webrtc::VideoEncoder> encoder)
    : env_(std::move(env)), encoder_(std::move(encoder)) {
  encoder_->RegisterEncodeCompleteCallback(this);
}

ClipEncoder::~ClipEncoder() {
  encoder_->Release();
  encoder_->RegisterEncodeCompleteCallback(nullptr);
}

bool ClipEncoder::encode(rust::Slice<const uint8_t> y,
                         rust::Slice<const uint8_t> u,
                         rust::Slice<const uint8_t> v,
                         uint32_t stride_y,
                         uint32_t stride_uv,
                         uint32_t width,
                         uint32_t height,
                         uint32_t time_ms,
                         bool key) {
  const size_t chroma = size_t{stride_uv} * ((height + 1) / 2);
  if (stride_y < width || stride_uv < (width + 1) / 2 ||
      y.size() < size_t{stride_y} * height || u.size() < chroma ||
      v.size() < chroma) {
    return false;
  }
  auto buffer =
      webrtc::I420Buffer::Copy(width, height, y.data(), stride_y, u.data(),
                               stride_uv, v.data(), stride_uv);
  auto frame = webrtc::VideoFrame::Builder()
                   .set_video_frame_buffer(buffer)
                   .set_rtp_timestamp(time_ms * kTicksPerMs)
                   .set_timestamp_us(int64_t{time_ms} * 1000)
                   .build();
  const std::vector<webrtc::VideoFrameType> types = {
      key ? webrtc::VideoFrameType::kVideoFrameKey
          : webrtc::VideoFrameType::kVideoFrameDelta};
  return encoder_->Encode(frame, &types) >= WEBRTC_VIDEO_CODEC_OK;
}

rust::Vec<ClipFrame> ClipEncoder::take() {
  std::vector<Finished> finished;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    finished.swap(finished_);
  }
  rust::Vec<ClipFrame> frames;
  for (const auto& one : finished) {
    ClipFrame frame;
    frame.time_ms = one.time_ms;
    frame.key = one.key;
    frame.data.reserve(one.data.size());
    for (uint8_t byte : one.data) {
      frame.data.push_back(byte);
    }
    frames.push_back(std::move(frame));
  }
  return frames;
}

webrtc::EncodedImageCallback::Result ClipEncoder::OnEncodedImage(
    const webrtc::EncodedImage& image,
    const webrtc::CodecSpecificInfo* info) {
  (void)info;
  std::lock_guard<std::mutex> lock(mutex_);
  finished_.push_back(
      Finished{image.RtpTimestamp() / kTicksPerMs,
               image.FrameType() == webrtc::VideoFrameType::kVideoFrameKey,
               std::vector<uint8_t>(image.data(), image.data() + image.size())});
  return Result(Result::OK, image.RtpTimestamp());
}

std::unique_ptr<ClipEncoder> new_clip_encoder(uint32_t width,
                                              uint32_t height,
                                              uint32_t fps,
                                              uint32_t kilobits) {
  webrtc::Environment env = webrtc::EnvironmentFactory().Create();
  // The software encoder where there is one: it answers at once and needs no
  // share of the graphics card.
  webrtc::SdpVideoFormat format(
      "H264", {{"profile-level-id", "42e01f"},
               {"packetization-mode", "1"},
               {"level-asymmetry-allowed", "1"},
               {"x-livekit-video-encoder-backend", "software"}});
  VideoEncoderFactory factory;
  auto encoder = factory.Create(env, format);
  if (!encoder) {
    return nullptr;
  }

  webrtc::VideoCodec codec;
  codec.codecType = webrtc::kVideoCodecH264;
  codec.width = static_cast<uint16_t>(width);
  codec.height = static_cast<uint16_t>(height);
  codec.startBitrate = kilobits;
  codec.maxBitrate = kilobits;
  codec.minBitrate = 30;
  codec.maxFramerate = fps;
  codec.active = true;
  codec.qpMax = 51;
  codec.numberOfSimulcastStreams = 0;
  codec.mode = webrtc::VideoCodecMode::kRealtimeVideo;
  *codec.H264() = webrtc::VideoEncoder::GetDefaultH264Settings();
  codec.H264()->keyFrameInterval = static_cast<int>(fps * 2);
  codec.SetFrameDropEnabled(false);

  const webrtc::VideoEncoder::Settings settings(
      webrtc::VideoEncoder::Capabilities(/*loss_notification=*/false),
      /*number_of_cores=*/2, /*max_payload_size=*/0);
  if (encoder->InitEncode(&codec, settings) != WEBRTC_VIDEO_CODEC_OK) {
    return nullptr;
  }
  webrtc::VideoBitrateAllocation bitrate;
  bitrate.SetBitrate(0, 0, kilobits * 1000);
  encoder->SetRates(webrtc::VideoEncoder::RateControlParameters(
      bitrate, static_cast<double>(fps)));
  return std::make_unique<ClipEncoder>(std::move(env), std::move(encoder));
}

}  // namespace livekit_ffi

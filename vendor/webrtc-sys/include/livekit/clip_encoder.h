#pragma once

#include <cstdint>
#include <memory>
#include <mutex>
#include <vector>

#include "api/environment/environment.h"
#include "api/video/encoded_image.h"
#include "api/video_codecs/video_encoder.h"
#include "rust/cxx.h"

namespace livekit_ffi {

struct ClipFrame;

// An H.264 encoder without a peer connection, for a clip that becomes a file.
class ClipEncoder : public webrtc::EncodedImageCallback {
 public:
  ClipEncoder(webrtc::Environment env,
              std::unique_ptr<webrtc::VideoEncoder> encoder);
  ~ClipEncoder() override;

  bool encode(rust::Slice<const uint8_t> y,
              rust::Slice<const uint8_t> u,
              rust::Slice<const uint8_t> v,
              uint32_t stride_y,
              uint32_t stride_uv,
              uint32_t width,
              uint32_t height,
              uint32_t time_ms,
              bool key);

  // What is finished by now. A hardware encoder hands a frame over later.
  rust::Vec<ClipFrame> take();

  Result OnEncodedImage(
      const webrtc::EncodedImage& image,
      const webrtc::CodecSpecificInfo* info) override;

  // The picture before it just stands a little longer in the clip.
  void OnFrameDropped(uint32_t, int, bool) override {}

 private:
  struct Finished {
    uint32_t time_ms;
    bool key;
    std::vector<uint8_t> data;
  };

  const webrtc::Environment env_;
  std::mutex mutex_;
  std::vector<Finished> finished_;
  // Last, so that it is gone before what its callback writes to.
  std::unique_ptr<webrtc::VideoEncoder> encoder_;
};

// Null when nothing on this machine encodes H.264 in this size.
std::unique_ptr<ClipEncoder> new_clip_encoder(uint32_t width,
                                              uint32_t height,
                                              uint32_t fps,
                                              uint32_t kilobits);

}  // namespace livekit_ffi

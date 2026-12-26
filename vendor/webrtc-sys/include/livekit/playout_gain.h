#pragma once

#include <atomic>
#include <cstddef>
#include <cstdint>
#include <optional>

#include "modules/audio_device/include/audio_device_defines.h"

namespace livekit_ffi {

// Sits between WebRTC and the output device and scales what is played. The echo canceller has
// already seen the sound at full level then, and adapts as it does to the system volume.
class PlayoutGain : public webrtc::AudioTransport {
 public:
  void SetTransport(webrtc::AudioTransport* transport) { transport_ = transport; }

  // 0 is silence, 1 leaves the sound as it is.
  void set_gain(float gain);
  float gain() const { return gain_; }

  int32_t RecordedDataIsAvailable(const void* audio_samples,
                                  size_t samples,
                                  size_t bytes_per_sample,
                                  size_t channels,
                                  uint32_t samples_per_sec,
                                  uint32_t total_delay_ms,
                                  int32_t clock_drift,
                                  uint32_t current_mic_level,
                                  bool key_pressed,
                                  uint32_t& new_mic_level) override;
  int32_t RecordedDataIsAvailable(const void* audio_samples,
                                  size_t samples,
                                  size_t bytes_per_sample,
                                  size_t channels,
                                  uint32_t samples_per_sec,
                                  uint32_t total_delay_ms,
                                  int32_t clock_drift,
                                  uint32_t current_mic_level,
                                  bool key_pressed,
                                  uint32_t& new_mic_level,
                                  std::optional<int64_t> capture_time_ns) override;
  int32_t NeedMorePlayData(size_t samples,
                           size_t bytes_per_sample,
                           size_t channels,
                           uint32_t samples_per_sec,
                           void* audio_samples,
                           size_t& samples_out,
                           int64_t* elapsed_time_ms,
                           int64_t* ntp_time_ms) override;
  void PullRenderData(int bits_per_sample,
                      int sample_rate,
                      size_t channels,
                      size_t frames,
                      void* audio_data,
                      int64_t* elapsed_time_ms,
                      int64_t* ntp_time_ms) override;

 private:
  void Scale(int16_t* data, size_t frames, size_t channels);

  std::atomic<webrtc::AudioTransport*> transport_{nullptr};
  std::atomic<float> gain_{1.0f};
  // Only the thread that plays reads and writes it.
  float applied_ = 1.0f;
};

}  // namespace livekit_ffi

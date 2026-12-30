#include "livekit/playout_gain.h"

#include <algorithm>
#include <cstring>

namespace livekit_ffi {

void PlayoutGain::set_gain(float gain) {
  gain_ = std::clamp(gain, 0.0f, 1.0f);
}

int32_t PlayoutGain::RecordedDataIsAvailable(const void* audio_samples,
                                             size_t samples,
                                             size_t bytes_per_sample,
                                             size_t channels,
                                             uint32_t samples_per_sec,
                                             uint32_t total_delay_ms,
                                             int32_t clock_drift,
                                             uint32_t current_mic_level,
                                             bool key_pressed,
                                             uint32_t& new_mic_level) {
  return RecordedDataIsAvailable(audio_samples, samples, bytes_per_sample, channels,
                                 samples_per_sec, total_delay_ms, clock_drift, current_mic_level,
                                 key_pressed, new_mic_level, std::nullopt);
}

int32_t PlayoutGain::RecordedDataIsAvailable(const void* audio_samples,
                                             size_t samples,
                                             size_t bytes_per_sample,
                                             size_t channels,
                                             uint32_t samples_per_sec,
                                             uint32_t total_delay_ms,
                                             int32_t clock_drift,
                                             uint32_t current_mic_level,
                                             bool key_pressed,
                                             uint32_t& new_mic_level,
                                             std::optional<int64_t> capture_time_ns) {
  webrtc::AudioTransport* transport = transport_;
  if (!transport) {
    return -1;
  }
  return transport->RecordedDataIsAvailable(
      audio_samples, samples, bytes_per_sample, channels, samples_per_sec, total_delay_ms,
      clock_drift, current_mic_level, key_pressed, new_mic_level, capture_time_ns);
}

int32_t PlayoutGain::NeedMorePlayData(size_t samples,
                                      size_t bytes_per_sample,
                                      size_t channels,
                                      uint32_t samples_per_sec,
                                      void* audio_samples,
                                      size_t& samples_out,
                                      int64_t* elapsed_time_ms,
                                      int64_t* ntp_time_ms) {
  webrtc::AudioTransport* transport = transport_;
  if (!transport) {
    std::memset(audio_samples, 0, samples * channels * sizeof(int16_t));
    samples_out = samples;
    return -1;
  }
  int32_t result =
      transport->NeedMorePlayData(samples, bytes_per_sample, channels, samples_per_sec,
                                  audio_samples, samples_out, elapsed_time_ms, ntp_time_ms);
  Scale(static_cast<int16_t*>(audio_samples), samples, channels);
  return result;
}

void PlayoutGain::PullRenderData(int bits_per_sample,
                                 int sample_rate,
                                 size_t channels,
                                 size_t frames,
                                 void* audio_data,
                                 int64_t* elapsed_time_ms,
                                 int64_t* ntp_time_ms) {
  webrtc::AudioTransport* transport = transport_;
  if (!transport) {
    std::memset(audio_data, 0, frames * channels * sizeof(int16_t));
    return;
  }
  transport->PullRenderData(bits_per_sample, sample_rate, channels, frames, audio_data,
                            elapsed_time_ms, ntp_time_ms);
  Scale(static_cast<int16_t*>(audio_data), frames, channels);
}

void PlayoutGain::Scale(int16_t* data, size_t frames, size_t channels) {
  const float wanted = gain_;
  if (frames == 0 || (wanted == 1.0f && applied_ == 1.0f)) {
    return;
  }
  // A step in the level is heard as a click, so it moves over the block.
  const float step = (wanted - applied_) / static_cast<float>(frames);
  float gain = applied_;
  for (size_t frame = 0; frame < frames; ++frame) {
    gain += step;
    for (size_t channel = 0; channel < channels; ++channel, ++data) {
      *data = static_cast<int16_t>(std::clamp(static_cast<float>(*data) * gain, -32768.0f, 32767.0f));
    }
  }
  applied_ = wanted;
}

}  // namespace livekit_ffi

#include "livekit/playout_hook.h"

#include "api/audio/audio_frame.h"
#include "api/make_ref_counted.h"
#include "modules/audio_mixer/audio_mixer_impl.h"
#include "rust/cxx.h"
#include "webrtc-sys/src/playout_hook.rs.h"

namespace livekit_ffi {

namespace {

class HookedMixer : public webrtc::AudioMixer {
 public:
  bool AddSource(Source* audio_source) override {
    return mixer_->AddSource(audio_source);
  }

  void RemoveSource(Source* audio_source) override {
    mixer_->RemoveSource(audio_source);
  }

  void Mix(size_t number_of_channels, webrtc::AudioFrame* frame) override {
    mixer_->Mix(number_of_channels, frame);
    if (frame->muted()) {
      if (!silent_) {
        silent_ = true;
        playout_mixed(rust::Slice<int16_t>(), frame->num_channels());
      }
      return;
    }
    silent_ = false;
    playout_mixed(
        rust::Slice<int16_t>(frame->mutable_data(),
                             frame->samples_per_channel() * frame->num_channels()),
        frame->num_channels());
  }

 private:
  const webrtc::scoped_refptr<webrtc::AudioMixer> mixer_ =
      webrtc::AudioMixerImpl::Create();
  // Only `Mix` uses it, and WebRTC never runs that twice at once.
  bool silent_ = true;
};

}  // namespace

webrtc::scoped_refptr<webrtc::AudioMixer> create_hooked_mixer() {
  return webrtc::make_ref_counted<HookedMixer>();
}

}  // namespace livekit_ffi

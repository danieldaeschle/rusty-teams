#pragma once

#include "api/audio/audio_mixer.h"
#include "api/scoped_refptr.h"

namespace livekit_ffi {

/// WebRTC's mixer, whose result goes through the Rust playout hook. That is before the echo
/// canceller takes its reference, so it still knows exactly what the speaker plays.
webrtc::scoped_refptr<webrtc::AudioMixer> create_hooked_mixer();

}  // namespace livekit_ffi

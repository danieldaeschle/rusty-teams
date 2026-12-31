#pragma once

#include <memory>

#include "pc/media_factory.h"

namespace livekit_ffi {

/// A factory whose calls take an audio send stream out of `AudioState` before they delete it.
///
/// After a renegotiation WebRTC starts a send stream before it has a source, which puts it in the
/// list of the recording thread. When a `NativeAudioSource` arrives, `external_source` becomes
/// true, and from then on `AudioSendStream::Stop()` leaves the list alone.
std::unique_ptr<webrtc::MediaFactory> create_send_stream_guard(
    std::unique_ptr<webrtc::MediaFactory> media_factory);

}  // namespace livekit_ffi

/*
 * Copyright 2026 LiveKit, Inc.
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

#pragma once

#if defined(WEBRTC_MAC) && !defined(WEBRTC_IOS)

#include <CoreAudio/CoreAudio.h>

#include <functional>
#include <memory>
#include <optional>

namespace livekit_ffi {

// Watches the output stream format (sample rate, channel count) of the device the platform ADM
// plays to, and calls on_change when it changes.
//
// AudioDeviceMac::HandleStreamFormatChange rejects an output format change whose channel count
// differs from the recording channel count, and keeps the old render converter. A Bluetooth
// headset changes both rate and channels when it switches between A2DP and its call profile
// (HFP), so the playout then runs at the wrong rate (#330). AdmProxy restarts the playout on
// on_change, and InitPlayout reads the new format (ADR 0044).
//
// on_change runs on a private serial queue, never on the caller's thread. It must not block on
// the thread that calls Watch, Stop or the destructor: those wait for that queue.
class MacOutputFormatWatcher {
 public:
  explicit MacOutputFormatWatcher(std::function<void()> on_change);
  // Stops watching and waits until no on_change call is running or queued.
  ~MacOutputFormatWatcher();

  MacOutputFormatWatcher(const MacOutputFormatWatcher&) = delete;
  MacOutputFormatWatcher& operator=(const MacOutputFormatWatcher&) = delete;

  // Watches device, or the system default output device when device is nullopt; that one follows
  // the default when it changes. The format when a device starts being watched is the
  // reference, and only a later change calls on_change. Watching the same target again keeps the
  // reference, so call this before the ADM reads the format.
  void Watch(std::optional<AudioObjectID> device);

  // Stops watching. on_change is not called for changes after this returns.
  void Stop();

 private:
  struct State;
  std::unique_ptr<State> state_;
};

}  // namespace livekit_ffi

#endif  // defined(WEBRTC_MAC) && !defined(WEBRTC_IOS)

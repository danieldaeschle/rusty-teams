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

#pragma once

#include <cstdint>
#include <functional>
#include <memory>
#include <string>
#include <vector>

#include "api/scoped_refptr.h"
#include "api/video/video_frame_buffer.h"

namespace livekit_ffi {

struct PipeWireFormatModifiers {
  uint32_t drm_fourcc = 0;
  std::vector<uint64_t> modifiers;
};

// Returns true when libpipewire-0.3.so.0 can be dlopened and all required
// symbols resolve.
bool IsPipeWireRuntimeAvailable();

// PipeWire screen-capture stream that preserves DMA-BUF fds in a
// LinuxDmaBufVideoFrameBuffer (zero-copy to VA-API VPP + H.264) and falls back
// cleanly to MemFd/MemPtr I420 when DMA-BUF is unavailable, buffer count < 3,
// or all GPU modifiers are rejected at runtime.
class PipeWireDmaBufStream {
 public:
  using FrameCallback =
      std::function<void(webrtc::scoped_refptr<webrtc::VideoFrameBuffer>)>;
  using EndedCallback =
      std::function<void(bool had_error, const std::string& detail)>;

  static std::unique_ptr<PipeWireDmaBufStream> Start(
      int pw_fd,
      uint32_t node_id,
      uint32_t initial_fps,
      uint32_t max_macroblocks,
      std::vector<PipeWireFormatModifiers> formats,
      FrameCallback on_frame,
      EndedCallback on_ended);

  ~PipeWireDmaBufStream();

  void SetMaxFps(uint32_t fps);
  void Stop();

  void set_max_fps(uint32_t fps) { SetMaxFps(fps); }
  void stop() { Stop(); }

 private:
  struct Impl;
  explicit PipeWireDmaBufStream(std::shared_ptr<Impl> impl);
  std::shared_ptr<Impl> impl_;
};

}  // namespace livekit_ffi

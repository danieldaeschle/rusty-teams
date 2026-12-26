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

#include <atomic>
#include <cstdint>
#include <functional>
#include <memory>

#include "api/video/i420_buffer.h"
#include "api/video/video_frame_buffer.h"

namespace livekit {

constexpr uint32_t MakeDrmFourcc(char a, char b, char c, char d) {
  return static_cast<uint32_t>(static_cast<uint8_t>(a)) |
         (static_cast<uint32_t>(static_cast<uint8_t>(b)) << 8) |
         (static_cast<uint32_t>(static_cast<uint8_t>(c)) << 16) |
         (static_cast<uint32_t>(static_cast<uint8_t>(d)) << 24);
}

// Self-contained DRM FourCC / modifier ABI constants (no <drm_fourcc.h>
// compile-time dependency).
constexpr uint32_t kDrmFormatXrgb8888 = MakeDrmFourcc('X', 'R', '2', '4');
constexpr uint32_t kDrmFormatArgb8888 = MakeDrmFourcc('A', 'R', '2', '4');
constexpr uint32_t kDrmFormatXbgr8888 = MakeDrmFourcc('X', 'B', '2', '4');
constexpr uint32_t kDrmFormatAbgr8888 = MakeDrmFourcc('A', 'B', '2', '4');
constexpr uint32_t kDrmFormatBgrx8888 = MakeDrmFourcc('B', 'X', '2', '4');
constexpr uint32_t kDrmFormatBgra8888 = MakeDrmFourcc('B', 'A', '2', '4');
constexpr uint32_t kDrmFormatRgbx8888 = MakeDrmFourcc('R', 'X', '2', '4');
constexpr uint32_t kDrmFormatRgba8888 = MakeDrmFourcc('R', 'A', '2', '4');
constexpr uint32_t kDrmFormatNv12 = MakeDrmFourcc('N', 'V', '1', '2');

constexpr uint64_t kDrmFormatModLinear = 0ULL;
constexpr uint64_t kDrmFormatModInvalid = 0x00ffffffffffffffULL;

constexpr uint32_t kLinuxDmaBufMaxPlanes = 4;

struct LinuxDmaBufPlaneSpec {
  int fd = -1;
  uint32_t offset = 0;
  uint32_t stride = 0;
  uint32_t size = 0;
};

// A VideoFrameBuffer backed by Linux DRM PRIME DMA-BUF file descriptor(s) with
// explicit DRM fourcc, modifier, multi-plane layout, owned duplicated fds, lazy
// crop/scale views, and safe release / VPP-failure callbacks.
//
// Kept separate from Jetson's DmaBufVideoFrameBuffer so Jetson MMAPI remains
// untouched.
class LinuxDmaBufVideoFrameBuffer : public webrtc::VideoFrameBuffer {
 public:
  struct Object {
    int fd = -1;
    uint32_t size = 0;
  };

  struct Plane {
    uint32_t object_index = 0;
    uint32_t offset = 0;
    uint32_t stride = 0;
  };

  struct Backing {
    int source_width = 0;
    int source_height = 0;
    uint32_t drm_fourcc = 0;
    uint64_t drm_modifier = kDrmFormatModInvalid;
    uint32_t num_objects = 0;
    uint32_t num_planes = 0;
    Object objects[kLinuxDmaBufMaxPlanes];
    Plane planes[kLinuxDmaBufMaxPlanes];
    std::function<void()> on_release;
    std::function<void(uint64_t)> on_vpp_failure;
    std::atomic<bool> failure_notified{false};

    ~Backing();
  };

  // Creates a LinuxDmaBufVideoFrameBuffer by duplicating each unique input
  // plane fd with F_DUPFD_CLOEXEC. Returns nullptr if any parameter is invalid
  // or fd duplication fails.
  //
  // If `on_release` is provided and creation succeeds, it will be invoked once
  // when the last view referencing the backing is destroyed (after the dup'd
  // fds are closed). If creation fails, `on_release` is NOT invoked.
  static webrtc::scoped_refptr<LinuxDmaBufVideoFrameBuffer> Create(
      int source_width,
      int source_height,
      int crop_x,
      int crop_y,
      int crop_width,
      int crop_height,
      int target_width,
      int target_height,
      uint32_t drm_fourcc,
      uint64_t drm_modifier,
      const LinuxDmaBufPlaneSpec* planes,
      uint32_t num_planes,
      std::function<void()> on_release = nullptr,
      std::function<void(uint64_t)> on_vpp_failure = nullptr);

  ~LinuxDmaBufVideoFrameBuffer() override = default;

  // webrtc::VideoFrameBuffer
  Type type() const override;
  int width() const override;
  int height() const override;
  webrtc::scoped_refptr<webrtc::I420BufferInterface> ToI420() override;
  webrtc::scoped_refptr<webrtc::VideoFrameBuffer> CropAndScale(
      int offset_x,
      int offset_y,
      int crop_width,
      int crop_height,
      int scaled_width,
      int scaled_height) override;

  int source_width() const { return backing_->source_width; }
  int source_height() const { return backing_->source_height; }
  int crop_x() const { return crop_x_; }
  int crop_y() const { return crop_y_; }
  int crop_width() const { return crop_width_; }
  int crop_height() const { return crop_height_; }
  uint32_t drm_fourcc() const { return backing_->drm_fourcc; }
  uint64_t drm_modifier() const { return backing_->drm_modifier; }
  uint32_t num_objects() const { return backing_->num_objects; }
  uint32_t num_planes() const { return backing_->num_planes; }
  const Object& object(uint32_t index) const { return backing_->objects[index]; }
  const Plane& plane(uint32_t index) const { return backing_->planes[index]; }

  // Invokes the optional VPP failure callback at most once for this backing.
  void NotifyVppFailure() const;

  // Safe downcast from a generic VideoFrameBuffer.
  static LinuxDmaBufVideoFrameBuffer* FromNative(
      webrtc::VideoFrameBuffer* buffer);
  static const LinuxDmaBufVideoFrameBuffer* FromNative(
      const webrtc::VideoFrameBuffer* buffer);

 protected:
  LinuxDmaBufVideoFrameBuffer(std::shared_ptr<Backing> backing,
                              int crop_x,
                              int crop_y,
                              int crop_width,
                              int crop_height,
                              int width,
                              int height);

 private:
  std::shared_ptr<Backing> backing_;
  int crop_x_;
  int crop_y_;
  int crop_width_;
  int crop_height_;
  int width_;
  int height_;
};

}  // namespace livekit

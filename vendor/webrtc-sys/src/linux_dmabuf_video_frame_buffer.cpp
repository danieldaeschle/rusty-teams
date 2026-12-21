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

#include "livekit/linux_dmabuf_video_frame_buffer.h"

#include <algorithm>
#include <cerrno>
#include <cstdint>
#include <limits>
#include <utility>

#include "api/make_ref_counted.h"
#include "rtc_base/logging.h"

#if defined(__linux__)
#include <fcntl.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#include "third_party/libyuv/include/libyuv/convert.h"
#include "third_party/libyuv/include/libyuv/scale.h"
#endif

#if defined(__linux__) && defined(USE_VAAPI_VIDEO_CODEC)
#include "vaapi/vaapi_dmabuf_vpp.h"
#endif

namespace livekit {

namespace {

constexpr int kMaxDmaBufDimension = 16384;

#if defined(__linux__)
// Self-contained <linux/dma-buf.h> sync ABI (avoids extra kernel-header
// dependency assumptions while staying ABI-identical on Linux).
struct LinuxDmaBufSync {
  uint64_t flags;
};

constexpr unsigned long kDmaBufIoctlSync =
    _IOW('b', 0, LinuxDmaBufSync);
constexpr uint64_t kDmaBufSyncRead = 1ULL << 0;
constexpr uint64_t kDmaBufSyncStart = 0ULL << 2;
constexpr uint64_t kDmaBufSyncEnd = 1ULL << 2;

void DmaBufSyncCpu(int fd, uint64_t flags) {
  LinuxDmaBufSync sync{flags};
  int ret;
  do {
    ret = ioctl(fd, kDmaBufIoctlSync, &sync);
  } while (ret == -1 && (errno == EINTR || errno == EAGAIN));
}

uint32_t ResolveFdSize(int fd, uint32_t fallback_min_size) {
  const off_t end = lseek(fd, 0, SEEK_END);
  if (end > 0) {
    (void)lseek(fd, 0, SEEK_SET);
    if (static_cast<uint64_t>(end) > std::numeric_limits<uint32_t>::max()) {
      return std::numeric_limits<uint32_t>::max();
    }
    return static_cast<uint32_t>(end);
  }
  if (end == 0) {
    (void)lseek(fd, 0, SEEK_SET);
  }
  return fallback_min_size;
}

bool ComputePlaneRequiredEnd(uint32_t offset,
                             uint32_t stride,
                             uint32_t row_bytes,
                             int rows,
                             uint64_t* out_end) {
  if (rows <= 0 || stride < row_bytes) {
    return false;
  }
  const uint64_t span =
      static_cast<uint64_t>(rows - 1) * static_cast<uint64_t>(stride) +
      static_cast<uint64_t>(row_bytes);
  if (span > std::numeric_limits<uint64_t>::max() - offset) {
    return false;
  }
  *out_end = static_cast<uint64_t>(offset) + span;
  return true;
}

bool IsRgb32Fourcc(uint32_t drm_fourcc) {
  switch (drm_fourcc) {
    case kDrmFormatXrgb8888:
    case kDrmFormatArgb8888:
    case kDrmFormatXbgr8888:
    case kDrmFormatAbgr8888:
    case kDrmFormatBgrx8888:
    case kDrmFormatBgra8888:
    case kDrmFormatRgbx8888:
    case kDrmFormatRgba8888:
      return true;
    default:
      return false;
  }
}

webrtc::scoped_refptr<webrtc::I420BufferInterface> LinearDmaBufToI420(
    const LinuxDmaBufVideoFrameBuffer::Backing& backing,
    int crop_x,
    int crop_y,
    int crop_w,
    int crop_h,
    int target_w,
    int target_h) {
  if (backing.drm_modifier != kDrmFormatModLinear) {
    return nullptr;
  }
  if (crop_w <= 0 || crop_h <= 0 || target_w <= 0 || target_h <= 0) {
    return nullptr;
  }

  webrtc::scoped_refptr<webrtc::I420Buffer> cropped =
      webrtc::I420Buffer::Create(crop_w, crop_h);
  if (!cropped) {
    return nullptr;
  }

  if (IsRgb32Fourcc(backing.drm_fourcc)) {
    if (backing.num_planes < 1) {
      return nullptr;
    }
    const auto& plane = backing.planes[0];
    if (plane.object_index >= backing.num_objects) {
      return nullptr;
    }
    const auto& obj = backing.objects[plane.object_index];
    if (obj.fd < 0 || obj.size == 0) {
      return nullptr;
    }
    if (plane.stride > static_cast<uint32_t>(std::numeric_limits<int>::max())) {
      return nullptr;
    }
    uint64_t required_end = 0;
    const uint64_t row_bytes_u64 =
        (static_cast<uint64_t>(crop_x) + static_cast<uint64_t>(crop_w)) * 4u;
    if (row_bytes_u64 > std::numeric_limits<uint32_t>::max()) {
      return nullptr;
    }
    const uint32_t row_bytes = static_cast<uint32_t>(row_bytes_u64);
    if (!ComputePlaneRequiredEnd(plane.offset, plane.stride, row_bytes,
                                 crop_y + crop_h, &required_end) ||
        required_end > obj.size) {
      RTC_LOG(LS_ERROR) << "Linear DMA-BUF RGB32 plane bounds exceed object "
                           "size ("
                        << required_end << " > " << obj.size << ")";
      return nullptr;
    }

    void* mapped = mmap(nullptr, obj.size, PROT_READ, MAP_SHARED, obj.fd, 0);
    if (mapped == MAP_FAILED) {
      RTC_LOG(LS_ERROR) << "Linear DMA-BUF mmap failed: errno=" << errno;
      return nullptr;
    }

    DmaBufSyncCpu(obj.fd, kDmaBufSyncStart | kDmaBufSyncRead);

    const uint8_t* src_base =
        static_cast<const uint8_t*>(mapped) + plane.offset +
        static_cast<size_t>(crop_y) * plane.stride +
        static_cast<size_t>(crop_x) * 4u;
    const int src_stride = static_cast<int>(plane.stride);
    int conv_ret = -1;
    switch (backing.drm_fourcc) {
      case kDrmFormatXrgb8888:
      case kDrmFormatArgb8888:
        // Little-endian bytes B,G,R,A -> libyuv::ARGBToI420
        conv_ret = libyuv::ARGBToI420(
            src_base, src_stride, cropped->MutableDataY(), cropped->StrideY(),
            cropped->MutableDataU(), cropped->StrideU(),
            cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);
        break;
      case kDrmFormatXbgr8888:
      case kDrmFormatAbgr8888:
        // Little-endian bytes R,G,B,A -> libyuv::ABGRToI420
        conv_ret = libyuv::ABGRToI420(
            src_base, src_stride, cropped->MutableDataY(), cropped->StrideY(),
            cropped->MutableDataU(), cropped->StrideU(),
            cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);
        break;
      case kDrmFormatBgrx8888:
      case kDrmFormatBgra8888:
        // Little-endian bytes A,R,G,B -> libyuv::BGRAToI420
        conv_ret = libyuv::BGRAToI420(
            src_base, src_stride, cropped->MutableDataY(), cropped->StrideY(),
            cropped->MutableDataU(), cropped->StrideU(),
            cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);
        break;
      case kDrmFormatRgbx8888:
      case kDrmFormatRgba8888:
        // Little-endian bytes A,B,G,R -> libyuv::RGBAToI420
        conv_ret = libyuv::RGBAToI420(
            src_base, src_stride, cropped->MutableDataY(), cropped->StrideY(),
            cropped->MutableDataU(), cropped->StrideU(),
            cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);
        break;
      default:
        break;
    }

    DmaBufSyncCpu(obj.fd, kDmaBufSyncEnd | kDmaBufSyncRead);
    munmap(mapped, obj.size);

    if (conv_ret != 0) {
      return nullptr;
    }
  } else if (backing.drm_fourcc == kDrmFormatNv12) {
    if (backing.num_planes < 2) {
      return nullptr;
    }
    const auto& y_plane = backing.planes[0];
    const auto& uv_plane = backing.planes[1];
    if (y_plane.object_index >= backing.num_objects ||
        uv_plane.object_index >= backing.num_objects) {
      return nullptr;
    }
    const auto& y_obj = backing.objects[y_plane.object_index];
    const auto& uv_obj = backing.objects[uv_plane.object_index];
    if (y_obj.fd < 0 || y_obj.size == 0 || uv_obj.fd < 0 || uv_obj.size == 0) {
      return nullptr;
    }

    if (y_plane.stride > static_cast<uint32_t>(std::numeric_limits<int>::max()) ||
        uv_plane.stride > static_cast<uint32_t>(std::numeric_limits<int>::max())) {
      return nullptr;
    }
    // Align NV12 crop origin to even coordinates for 4:2:0 subsampling.
    const int aligned_x = crop_x & ~1;
    const int aligned_y = crop_y & ~1;
    uint64_t y_end = 0;
    uint64_t uv_end = 0;
    const uint64_t y_row_bytes_u64 =
        static_cast<uint64_t>(aligned_x) + static_cast<uint64_t>(crop_w);
    const uint64_t uv_row_bytes_u64 =
        ((y_row_bytes_u64 + 1u) / 2u) * 2u;
    if (y_row_bytes_u64 > std::numeric_limits<uint32_t>::max() ||
        uv_row_bytes_u64 > std::numeric_limits<uint32_t>::max()) {
      return nullptr;
    }
    const uint32_t uv_row_bytes = static_cast<uint32_t>(uv_row_bytes_u64);
    const int uv_rows = (aligned_y + crop_h + 1) / 2;
    if (!ComputePlaneRequiredEnd(y_plane.offset, y_plane.stride,
                                 static_cast<uint32_t>(y_row_bytes_u64),
                                 aligned_y + crop_h, &y_end) ||
        y_end > y_obj.size ||
        !ComputePlaneRequiredEnd(uv_plane.offset, uv_plane.stride, uv_row_bytes,
                                 uv_rows, &uv_end) ||
        uv_end > uv_obj.size) {
      return nullptr;
    }

    void* y_map = mmap(nullptr, y_obj.size, PROT_READ, MAP_SHARED, y_obj.fd, 0);
    if (y_map == MAP_FAILED) {
      return nullptr;
    }
    void* uv_map = y_map;
    const bool separate_uv_map = (uv_plane.object_index != y_plane.object_index);
    if (separate_uv_map) {
      uv_map = mmap(nullptr, uv_obj.size, PROT_READ, MAP_SHARED, uv_obj.fd, 0);
      if (uv_map == MAP_FAILED) {
        munmap(y_map, y_obj.size);
        return nullptr;
      }
    }

    DmaBufSyncCpu(y_obj.fd, kDmaBufSyncStart | kDmaBufSyncRead);
    if (separate_uv_map) {
      DmaBufSyncCpu(uv_obj.fd, kDmaBufSyncStart | kDmaBufSyncRead);
    }

    const uint8_t* src_y =
        static_cast<const uint8_t*>(y_map) + y_plane.offset +
        static_cast<size_t>(aligned_y) * y_plane.stride +
        static_cast<size_t>(aligned_x);
    const uint8_t* src_uv =
        static_cast<const uint8_t*>(uv_map) + uv_plane.offset +
        static_cast<size_t>(aligned_y / 2) * uv_plane.stride +
        static_cast<size_t>(aligned_x);

    const int conv_ret = libyuv::NV12ToI420(
        src_y, static_cast<int>(y_plane.stride), src_uv,
        static_cast<int>(uv_plane.stride), cropped->MutableDataY(),
        cropped->StrideY(), cropped->MutableDataU(), cropped->StrideU(),
        cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);

    if (separate_uv_map) {
      DmaBufSyncCpu(uv_obj.fd, kDmaBufSyncEnd | kDmaBufSyncRead);
      munmap(uv_map, uv_obj.size);
    }
    DmaBufSyncCpu(y_obj.fd, kDmaBufSyncEnd | kDmaBufSyncRead);
    munmap(y_map, y_obj.size);

    if (conv_ret != 0) {
      return nullptr;
    }
  } else {
    return nullptr;
  }

  if (target_w == crop_w && target_h == crop_h) {
    return cropped;
  }

  webrtc::scoped_refptr<webrtc::I420Buffer> scaled =
      webrtc::I420Buffer::Create(target_w, target_h);
  if (!scaled) {
    return nullptr;
  }
  const int scale_ret = libyuv::I420Scale(
      cropped->DataY(), cropped->StrideY(), cropped->DataU(),
      cropped->StrideU(), cropped->DataV(), cropped->StrideV(), crop_w, crop_h,
      scaled->MutableDataY(), scaled->StrideY(), scaled->MutableDataU(),
      scaled->StrideU(), scaled->MutableDataV(), scaled->StrideV(), target_w,
      target_h, libyuv::kFilterBilinear);
  if (scale_ret != 0) {
    return nullptr;
  }
  return scaled;
}
#endif  // defined(__linux__)

}  // namespace

LinuxDmaBufVideoFrameBuffer::Backing::~Backing() {
#if defined(__linux__)
  for (uint32_t i = 0; i < num_objects && i < kLinuxDmaBufMaxPlanes; ++i) {
    if (objects[i].fd >= 0) {
      close(objects[i].fd);
      objects[i].fd = -1;
    }
  }
#endif
  if (on_release) {
    on_release();
  }
}

webrtc::scoped_refptr<LinuxDmaBufVideoFrameBuffer>
LinuxDmaBufVideoFrameBuffer::Create(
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
    std::function<void()> on_release,
    std::function<void(uint64_t)> on_vpp_failure) {
#if defined(__linux__)
  if (source_width <= 0 || source_height <= 0 || target_width <= 0 ||
      target_height <= 0 || source_width > kMaxDmaBufDimension ||
      source_height > kMaxDmaBufDimension ||
      target_width > kMaxDmaBufDimension ||
      target_height > kMaxDmaBufDimension || !planes || num_planes == 0 ||
      num_planes > kLinuxDmaBufMaxPlanes) {
    return nullptr;
  }
  if (crop_x < 0 || crop_y < 0 || crop_width <= 0 || crop_height <= 0 ||
      crop_x > source_width || crop_y > source_height ||
      crop_width > source_width - crop_x ||
      crop_height > source_height - crop_y) {
    return nullptr;
  }

  auto backing = std::make_shared<Backing>();
  backing->source_width = source_width;
  backing->source_height = source_height;
  backing->drm_fourcc = drm_fourcc;
  backing->drm_modifier = drm_modifier;
  backing->num_planes = num_planes;

  int orig_fds[kLinuxDmaBufMaxPlanes] = {-1, -1, -1, -1};
  uint32_t object_min_sizes[kLinuxDmaBufMaxPlanes] = {0, 0, 0, 0};

  for (uint32_t p = 0; p < num_planes; ++p) {
    if (planes[p].fd < 0 || planes[p].stride == 0) {
      return nullptr;
    }

    uint32_t obj_idx = backing->num_objects;
    for (uint32_t o = 0; o < backing->num_objects; ++o) {
      if (orig_fds[o] == planes[p].fd) {
        obj_idx = o;
        break;
      }
    }

    if (obj_idx == backing->num_objects) {
      const int duped = fcntl(planes[p].fd, F_DUPFD_CLOEXEC, 0);
      if (duped < 0) {
        RTC_LOG(LS_ERROR) << "LinuxDmaBufVideoFrameBuffer: F_DUPFD_CLOEXEC "
                             "failed for fd="
                          << planes[p].fd << ", errno=" << errno;
        return nullptr;
      }
      orig_fds[obj_idx] = planes[p].fd;
      backing->objects[obj_idx].fd = duped;
      backing->objects[obj_idx].size = planes[p].size;
      backing->num_objects++;
    } else if (planes[p].size > backing->objects[obj_idx].size) {
      backing->objects[obj_idx].size = planes[p].size;
    }

    backing->planes[p].object_index = obj_idx;
    backing->planes[p].offset = planes[p].offset;
    backing->planes[p].stride = planes[p].stride;

    const int plane_height =
        (drm_fourcc == kDrmFormatNv12 && p > 0) ? (source_height + 1) / 2
                                                : source_height;
    const uint64_t est =
        static_cast<uint64_t>(planes[p].offset) +
        static_cast<uint64_t>(planes[p].stride) *
            static_cast<uint64_t>(plane_height);
    const uint32_t clamped_est =
        est > std::numeric_limits<uint32_t>::max()
            ? std::numeric_limits<uint32_t>::max()
            : static_cast<uint32_t>(est);
    if (clamped_est > object_min_sizes[obj_idx]) {
      object_min_sizes[obj_idx] = clamped_est;
    }
  }

  for (uint32_t o = 0; o < backing->num_objects; ++o) {
    if (backing->objects[o].size == 0) {
      backing->objects[o].size =
          ResolveFdSize(backing->objects[o].fd, object_min_sizes[o]);
    }
  }

  // Attach callbacks only once creation is guaranteed to succeed so failed
  // Create() calls never invoke on_release.
  backing->on_release = std::move(on_release);
  backing->on_vpp_failure = std::move(on_vpp_failure);

  return webrtc::scoped_refptr<LinuxDmaBufVideoFrameBuffer>(
      new webrtc::RefCountedObject<LinuxDmaBufVideoFrameBuffer>(
          std::move(backing), crop_x, crop_y, crop_width, crop_height,
          target_width, target_height));
#else
  (void)source_width;
  (void)source_height;
  (void)crop_x;
  (void)crop_y;
  (void)crop_width;
  (void)crop_height;
  (void)target_width;
  (void)target_height;
  (void)drm_fourcc;
  (void)drm_modifier;
  (void)planes;
  (void)num_planes;
  (void)on_release;
  (void)on_vpp_failure;
  return nullptr;
#endif
}

LinuxDmaBufVideoFrameBuffer::LinuxDmaBufVideoFrameBuffer(
    std::shared_ptr<Backing> backing,
    int crop_x,
    int crop_y,
    int crop_width,
    int crop_height,
    int width,
    int height)
    : backing_(std::move(backing)),
      crop_x_(crop_x),
      crop_y_(crop_y),
      crop_width_(crop_width),
      crop_height_(crop_height),
      width_(width),
      height_(height) {}

webrtc::VideoFrameBuffer::Type LinuxDmaBufVideoFrameBuffer::type() const {
  return Type::kNative;
}

int LinuxDmaBufVideoFrameBuffer::width() const {
  return width_;
}

int LinuxDmaBufVideoFrameBuffer::height() const {
  return height_;
}

webrtc::scoped_refptr<webrtc::I420BufferInterface>
LinuxDmaBufVideoFrameBuffer::ToI420() {
#if defined(__linux__)
  if (!backing_) {
    return nullptr;
  }
  if (backing_->drm_modifier == kDrmFormatModLinear) {
    auto linear = LinearDmaBufToI420(*backing_, crop_x_, crop_y_, crop_width_,
                                     crop_height_, width_, height_);
    if (linear) {
      return linear;
    }
  }
#if defined(USE_VAAPI_VIDEO_CODEC)
  auto vpp = livekit_ffi::VaapiDmaBufToI420(*this);
  if (vpp) {
    return vpp;
  }
#endif
  NotifyVppFailure();
  return nullptr;
#else
  return nullptr;
#endif
}

webrtc::scoped_refptr<webrtc::VideoFrameBuffer>
LinuxDmaBufVideoFrameBuffer::CropAndScale(int offset_x,
                                          int offset_y,
                                          int crop_width,
                                          int crop_height,
                                          int scaled_width,
                                          int scaled_height) {
  if (!backing_ || width_ <= 0 || height_ <= 0 || crop_width <= 0 ||
      crop_height <= 0 || scaled_width <= 0 || scaled_height <= 0) {
    return webrtc::scoped_refptr<webrtc::VideoFrameBuffer>(this);
  }

  const int clamped_ox = std::clamp(offset_x, 0, width_ - 1);
  const int clamped_oy = std::clamp(offset_y, 0, height_ - 1);
  const int clamped_cw = std::clamp(crop_width, 1, width_ - clamped_ox);
  const int clamped_ch = std::clamp(crop_height, 1, height_ - clamped_oy);

  const int new_crop_x =
      crop_x_ + static_cast<int>((static_cast<int64_t>(clamped_ox) *
                                  static_cast<int64_t>(crop_width_)) /
                                 width_);
  const int new_crop_y =
      crop_y_ + static_cast<int>((static_cast<int64_t>(clamped_oy) *
                                  static_cast<int64_t>(crop_height_)) /
                                 height_);
  int new_crop_w = static_cast<int>((static_cast<int64_t>(clamped_cw) *
                                     static_cast<int64_t>(crop_width_)) /
                                    width_);
  int new_crop_h = static_cast<int>((static_cast<int64_t>(clamped_ch) *
                                     static_cast<int64_t>(crop_height_)) /
                                    height_);

  const int safe_x = std::clamp(new_crop_x, 0, backing_->source_width - 1);
  const int safe_y = std::clamp(new_crop_y, 0, backing_->source_height - 1);
  new_crop_w = std::clamp(new_crop_w, 1, backing_->source_width - safe_x);
  new_crop_h = std::clamp(new_crop_h, 1, backing_->source_height - safe_y);

  return webrtc::scoped_refptr<webrtc::VideoFrameBuffer>(
      new webrtc::RefCountedObject<LinuxDmaBufVideoFrameBuffer>(
          backing_, safe_x, safe_y, new_crop_w, new_crop_h, scaled_width,
          scaled_height));
}

void LinuxDmaBufVideoFrameBuffer::NotifyVppFailure() const {
  if (!backing_ || !backing_->on_vpp_failure) {
    return;
  }
  if (!backing_->failure_notified.exchange(true, std::memory_order_acq_rel)) {
    backing_->on_vpp_failure(backing_->drm_modifier);
  }
}

LinuxDmaBufVideoFrameBuffer* LinuxDmaBufVideoFrameBuffer::FromNative(
    webrtc::VideoFrameBuffer* buffer) {
  if (!buffer || buffer->type() != webrtc::VideoFrameBuffer::Type::kNative) {
    return nullptr;
  }
  return dynamic_cast<LinuxDmaBufVideoFrameBuffer*>(buffer);
}

const LinuxDmaBufVideoFrameBuffer* LinuxDmaBufVideoFrameBuffer::FromNative(
    const webrtc::VideoFrameBuffer* buffer) {
  if (!buffer || buffer->type() != webrtc::VideoFrameBuffer::Type::kNative) {
    return nullptr;
  }
  return dynamic_cast<const LinuxDmaBufVideoFrameBuffer*>(buffer);
}

}  // namespace livekit

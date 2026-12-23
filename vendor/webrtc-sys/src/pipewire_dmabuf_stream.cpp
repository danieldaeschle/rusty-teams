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

#include "livekit/pipewire_dmabuf_stream.h"

#if defined(__linux__) && defined(USE_PIPEWIRE_DMABUF)

#include <dlfcn.h>
#include <pipewire/pipewire.h>
#include <spa/buffer/meta.h>
// Ubuntu 22.04 (the release build) has PipeWire 0.3.48: no buffers.h yet, param.h
// declares SPA_PARAM_BUFFERS_*. Newer versions moved them to buffers.h.
#if __has_include(<spa/param/buffers.h>)
#include <spa/param/buffers.h>
#else
#include <spa/param/param.h>
#endif
#include <spa/param/video/format-utils.h>
#include <spa/pod/builder.h>
#include <spa/pod/iter.h>
#include <sys/mman.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <cerrno>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <limits>
#include <mutex>
#include <thread>
#include <unordered_set>
#include <utility>
#include <vector>

#include "api/video/i420_buffer.h"
#include "livekit/linux_dmabuf_video_frame_buffer.h"
#include "rtc_base/logging.h"
#include "third_party/libyuv/include/libyuv/convert.h"
#include "third_party/libyuv/include/libyuv/scale.h"

#if defined(USE_VAAPI_VIDEO_CODEC)
#include "vaapi/vaapi_dmabuf_vpp.h"
#endif

namespace livekit_ffi {

namespace {

constexpr uint32_t kMaxNegotiatedDimension = 16384;

struct PipeWireApi {
  void* handle = nullptr;
  void (*pw_init)(int* argc, char** argv[]) = nullptr;
  struct pw_thread_loop* (*pw_thread_loop_new)(
      const char* name,
      const struct spa_dict* props) = nullptr;
  int (*pw_thread_loop_start)(struct pw_thread_loop* loop) = nullptr;
  void (*pw_thread_loop_stop)(struct pw_thread_loop* loop) = nullptr;
  void (*pw_thread_loop_lock)(struct pw_thread_loop* loop) = nullptr;
  void (*pw_thread_loop_unlock)(struct pw_thread_loop* loop) = nullptr;
  void (*pw_thread_loop_destroy)(struct pw_thread_loop* loop) = nullptr;
  bool (*pw_thread_loop_in_thread)(struct pw_thread_loop* loop) = nullptr;
  struct pw_loop* (*pw_thread_loop_get_loop)(
      struct pw_thread_loop* loop) = nullptr;
  struct pw_context* (*pw_context_new)(struct pw_loop* main_loop,
                                       struct pw_properties* props,
                                       size_t user_data_size) = nullptr;
  struct pw_core* (*pw_context_connect_fd)(struct pw_context* context,
                                           int fd,
                                           struct pw_properties* properties,
                                           size_t user_data_size) = nullptr;
  void (*pw_context_destroy)(struct pw_context* context) = nullptr;
  int (*pw_core_disconnect)(struct pw_core* core) = nullptr;
  struct pw_properties* (*pw_properties_new)(const char* key, ...) = nullptr;
  struct pw_stream* (*pw_stream_new)(struct pw_core* core,
                                     const char* name,
                                     struct pw_properties* props) = nullptr;
  void (*pw_stream_add_listener)(struct pw_stream* stream,
                                 struct spa_hook* listener,
                                 const struct pw_stream_events* events,
                                 void* data) = nullptr;
  int (*pw_stream_connect)(struct pw_stream* stream,
                           enum pw_direction direction,
                           uint32_t target_id,
                           enum pw_stream_flags flags,
                           const struct spa_pod** params,
                           uint32_t n_params) = nullptr;
  int (*pw_stream_disconnect)(struct pw_stream* stream) = nullptr;
  void (*pw_stream_destroy)(struct pw_stream* stream) = nullptr;
  int (*pw_stream_update_params)(struct pw_stream* stream,
                                 const struct spa_pod** params,
                                 uint32_t n_params) = nullptr;
  struct pw_buffer* (*pw_stream_dequeue_buffer)(
      struct pw_stream* stream) = nullptr;
  int (*pw_stream_queue_buffer)(struct pw_stream* stream,
                                struct pw_buffer* buffer) = nullptr;
};

template <typename Fn>
bool LoadSym(void* handle, const char* name, Fn* out) {
  *out = reinterpret_cast<Fn>(dlsym(handle, name));
  return *out != nullptr;
}

const PipeWireApi* GetPipeWireApi() {
  static std::once_flag once;
  static PipeWireApi* api = nullptr;
  std::call_once(once, [] {
    void* handle = dlopen("libpipewire-0.3.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (!handle) {
      RTC_LOG(LS_INFO) << "PipeWire DMA-BUF: libpipewire-0.3.so.0 not found";
      return;
    }
    auto loaded = std::make_unique<PipeWireApi>();
    loaded->handle = handle;
    const bool ok =
        LoadSym(handle, "pw_init", &loaded->pw_init) &&
        LoadSym(handle, "pw_thread_loop_new", &loaded->pw_thread_loop_new) &&
        LoadSym(handle, "pw_thread_loop_start", &loaded->pw_thread_loop_start) &&
        LoadSym(handle, "pw_thread_loop_stop", &loaded->pw_thread_loop_stop) &&
        LoadSym(handle, "pw_thread_loop_lock", &loaded->pw_thread_loop_lock) &&
        LoadSym(handle, "pw_thread_loop_unlock",
                &loaded->pw_thread_loop_unlock) &&
        LoadSym(handle, "pw_thread_loop_destroy",
                &loaded->pw_thread_loop_destroy) &&
        LoadSym(handle, "pw_thread_loop_in_thread",
                &loaded->pw_thread_loop_in_thread) &&
        LoadSym(handle, "pw_thread_loop_get_loop",
                &loaded->pw_thread_loop_get_loop) &&
        LoadSym(handle, "pw_context_new", &loaded->pw_context_new) &&
        LoadSym(handle, "pw_context_connect_fd",
                &loaded->pw_context_connect_fd) &&
        LoadSym(handle, "pw_context_destroy", &loaded->pw_context_destroy) &&
        LoadSym(handle, "pw_core_disconnect", &loaded->pw_core_disconnect) &&
        LoadSym(handle, "pw_properties_new", &loaded->pw_properties_new) &&
        LoadSym(handle, "pw_stream_new", &loaded->pw_stream_new) &&
        LoadSym(handle, "pw_stream_add_listener",
                &loaded->pw_stream_add_listener) &&
        LoadSym(handle, "pw_stream_connect", &loaded->pw_stream_connect) &&
        LoadSym(handle, "pw_stream_disconnect",
                &loaded->pw_stream_disconnect) &&
        LoadSym(handle, "pw_stream_destroy", &loaded->pw_stream_destroy) &&
        LoadSym(handle, "pw_stream_update_params",
                &loaded->pw_stream_update_params) &&
        LoadSym(handle, "pw_stream_dequeue_buffer",
                &loaded->pw_stream_dequeue_buffer) &&
        LoadSym(handle, "pw_stream_queue_buffer",
                &loaded->pw_stream_queue_buffer);
    if (!ok) {
      RTC_LOG(LS_WARNING)
          << "PipeWire DMA-BUF: missing required symbols in libpipewire-0.3.so.0";
      dlclose(handle);
      return;
    }
    loaded->pw_init(nullptr, nullptr);
    api = loaded.release();
  });
  return api;
}

uint32_t SpaFormatToDrmFourcc(uint32_t spa_format) {
  switch (spa_format) {
    case SPA_VIDEO_FORMAT_BGRx:
      return livekit::kDrmFormatXrgb8888;
    case SPA_VIDEO_FORMAT_BGRA:
      return livekit::kDrmFormatArgb8888;
    case SPA_VIDEO_FORMAT_RGBx:
      return livekit::kDrmFormatXbgr8888;
    case SPA_VIDEO_FORMAT_RGBA:
      return livekit::kDrmFormatAbgr8888;
    case SPA_VIDEO_FORMAT_NV12:
      return livekit::kDrmFormatNv12;
    default:
      return 0;
  }
}

uint32_t DrmFourccToSpaFormat(uint32_t drm_fourcc) {
  switch (drm_fourcc) {
    case livekit::kDrmFormatXrgb8888:
      return SPA_VIDEO_FORMAT_BGRx;
    case livekit::kDrmFormatArgb8888:
      return SPA_VIDEO_FORMAT_BGRA;
    case livekit::kDrmFormatXbgr8888:
      return SPA_VIDEO_FORMAT_RGBx;
    case livekit::kDrmFormatAbgr8888:
      return SPA_VIDEO_FORMAT_RGBA;
    case livekit::kDrmFormatNv12:
      return SPA_VIDEO_FORMAT_NV12;
    default:
      return SPA_VIDEO_FORMAT_UNKNOWN;
  }
}

uint32_t Even(uint32_t value) {
  return value & ~1u;
}

uint32_t Macroblocks(uint32_t width, uint32_t height) {
  return ((width + 15u) / 16u) * ((height + 15u) / 16u);
}

std::pair<uint32_t, uint32_t> FitShareSize(uint32_t width,
                                           uint32_t height,
                                           uint32_t max_fs) {
  width = Even(width);
  height = Even(height);
  if (width < 2 || height < 2 || max_fs == 0 ||
      Macroblocks(width, height) <= max_fs) {
    return {width, height};
  }
  double scale =
      std::sqrt(static_cast<double>(Macroblocks(width, height)) / max_fs);
  uint32_t target_w =
      std::max<uint32_t>(Even(static_cast<uint32_t>(width / scale)), 2u);
  uint32_t target_h =
      std::max<uint32_t>(Even(static_cast<uint32_t>(height / scale)), 2u);
  while (Macroblocks(target_w, target_h) > max_fs && target_w > 2 &&
         target_h > 2) {
    scale *= 1.05;
    target_w =
        std::max<uint32_t>(Even(static_cast<uint32_t>(width / scale)), 2u);
    target_h =
        std::max<uint32_t>(Even(static_cast<uint32_t>(height / scale)), 2u);
  }
  return {target_w, target_h};
}

// Appends a single SPA_PARAM_EnumFormat video/raw object to `builder`.
// If `modifiers` is non-empty:
//   - when `fixated` is true: writes a single mandatory scalar modifier.
//   - when `fixated` is false: writes a mandatory DONT_FIXATE enum of modifiers.
const struct spa_pod* BuildVideoFormatPod(
    struct spa_pod_builder* builder,
    uint32_t spa_format,
    uint32_t max_fps,
    const std::vector<uint64_t>& modifiers,
    bool fixated) {
  struct spa_pod_frame obj_frame;
  spa_pod_builder_push_object(builder, &obj_frame, SPA_TYPE_OBJECT_Format,
                              SPA_PARAM_EnumFormat);
  spa_pod_builder_prop(builder, SPA_FORMAT_mediaType, 0);
  spa_pod_builder_id(builder, SPA_MEDIA_TYPE_video);
  spa_pod_builder_prop(builder, SPA_FORMAT_mediaSubtype, 0);
  spa_pod_builder_id(builder, SPA_MEDIA_SUBTYPE_raw);
  spa_pod_builder_prop(builder, SPA_FORMAT_VIDEO_format, 0);
  spa_pod_builder_id(builder, spa_format);

  if (!modifiers.empty()) {
    if (fixated) {
      spa_pod_builder_prop(builder, SPA_FORMAT_VIDEO_modifier,
                           SPA_POD_PROP_FLAG_MANDATORY);
      spa_pod_builder_long(builder, static_cast<int64_t>(modifiers[0]));
    } else {
      spa_pod_builder_prop(
          builder, SPA_FORMAT_VIDEO_modifier,
          SPA_POD_PROP_FLAG_MANDATORY | SPA_POD_PROP_FLAG_DONT_FIXATE);
      struct spa_pod_frame choice_frame;
      spa_pod_builder_push_choice(builder, &choice_frame, SPA_CHOICE_Enum, 0);
      // Element 0 is the default/preferred choice in SPA_CHOICE_Enum.
      spa_pod_builder_long(builder, static_cast<int64_t>(modifiers[0]));
      for (uint64_t mod : modifiers) {
        spa_pod_builder_long(builder, static_cast<int64_t>(mod));
      }
      spa_pod_builder_pop(builder, &choice_frame);
    }
  }

  // Resolution range
  spa_pod_builder_prop(builder, SPA_FORMAT_VIDEO_size, 0);
  {
    struct spa_pod_frame size_choice;
    spa_pod_builder_push_choice(builder, &size_choice, SPA_CHOICE_Range, 0);
    spa_pod_builder_rectangle(builder, 1920, 1080);
    spa_pod_builder_rectangle(builder, 16, 16);
    spa_pod_builder_rectangle(builder, 8192, 8192);
    spa_pod_builder_pop(builder, &size_choice);
  }

  // Prefer variable framerate (0/1) while still negotiating cleanly with
  // fixed-rate producers (e.g., 60/1) via SPA_CHOICE_Range.
  spa_pod_builder_prop(builder, SPA_FORMAT_VIDEO_framerate, 0);
  {
    struct spa_pod_frame rate_choice;
    spa_pod_builder_push_choice(builder, &rate_choice, SPA_CHOICE_Range, 0);
    spa_pod_builder_fraction(builder, 0, 1);
    spa_pod_builder_fraction(builder, 0, 1);
    spa_pod_builder_fraction(builder, 1000, 1);
    spa_pod_builder_pop(builder, &rate_choice);
  }

  const uint32_t clamped_fps = std::max<uint32_t>(max_fps, 1u);
  spa_pod_builder_prop(builder, SPA_FORMAT_VIDEO_maxFramerate, 0);
  {
    struct spa_pod_frame fps_choice;
    spa_pod_builder_push_choice(builder, &fps_choice, SPA_CHOICE_Range, 0);
    spa_pod_builder_fraction(builder, clamped_fps, 1);
    spa_pod_builder_fraction(builder, 0, 1);
    spa_pod_builder_fraction(builder, clamped_fps, 1);
    spa_pod_builder_pop(builder, &fps_choice);
  }

  return static_cast<const struct spa_pod*>(
      spa_pod_builder_pop(builder, &obj_frame));
}

std::vector<uint64_t> ExtractModifiersFromProp(
    const struct spa_pod_prop* prop) {
  std::vector<uint64_t> result;
  if (!prop) {
    return result;
  }
  const struct spa_pod* value = &prop->value;
  if (value->type == SPA_TYPE_Long) {
    int64_t v = 0;
    if (spa_pod_get_long(value, &v) == 0) {
      result.push_back(static_cast<uint64_t>(v));
    }
    return result;
  }
  if (value->type == SPA_TYPE_Choice) {
    const auto* choice = reinterpret_cast<const struct spa_pod_choice*>(value);
    if (choice->body.child.type != SPA_TYPE_Long ||
        choice->body.child.size != sizeof(int64_t) ||
        value->size < sizeof(struct spa_pod_choice_body)) {
      return result;
    }
    const uint32_t n_vals =
        (value->size - sizeof(struct spa_pod_choice_body)) / sizeof(int64_t);
    const auto* vals = reinterpret_cast<const int64_t*>(
        SPA_POD_CHOICE_VALUES(choice));
    // In SPA_CHOICE_Enum, index 0 is the default value (often duplicated at
    // index 1); collect all unique values preserving order.
    std::unordered_set<uint64_t> seen;
    for (uint32_t i = 0; i < n_vals; ++i) {
      const uint64_t mod = static_cast<uint64_t>(vals[i]);
      if (seen.insert(mod).second) {
        result.push_back(mod);
      }
    }
  }
  return result;
}

webrtc::scoped_refptr<webrtc::I420Buffer> ConvertCpuFrameToI420(
    const uint8_t* base,
    uint32_t stride,
    uint32_t drm_fourcc,
    int crop_x,
    int crop_y,
    int crop_w,
    int crop_h,
    int target_w,
    int target_h) {
  if (!base || stride == 0 || crop_w <= 0 || crop_h <= 0 || target_w <= 0 ||
      target_h <= 0) {
    return nullptr;
  }
  auto cropped = webrtc::I420Buffer::Create(crop_w, crop_h);
  if (!cropped) {
    return nullptr;
  }
  const uint8_t* src = base + static_cast<size_t>(crop_y) * stride +
                       static_cast<size_t>(crop_x) * 4u;
  int conv_ret = -1;
  switch (drm_fourcc) {
    case livekit::kDrmFormatXrgb8888:
    case livekit::kDrmFormatArgb8888:
      conv_ret = libyuv::ARGBToI420(
          src, static_cast<int>(stride), cropped->MutableDataY(),
          cropped->StrideY(), cropped->MutableDataU(), cropped->StrideU(),
          cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);
      break;
    case livekit::kDrmFormatXbgr8888:
    case livekit::kDrmFormatAbgr8888:
      conv_ret = libyuv::ABGRToI420(
          src, static_cast<int>(stride), cropped->MutableDataY(),
          cropped->StrideY(), cropped->MutableDataU(), cropped->StrideU(),
          cropped->MutableDataV(), cropped->StrideV(), crop_w, crop_h);
      break;
    default:
      return nullptr;
  }
  if (conv_ret != 0) {
    return nullptr;
  }
  if (target_w == crop_w && target_h == crop_h) {
    return cropped;
  }
  auto scaled = webrtc::I420Buffer::Create(target_w, target_h);
  if (!scaled) {
    return nullptr;
  }
  if (libyuv::I420Scale(
          cropped->DataY(), cropped->StrideY(), cropped->DataU(),
          cropped->StrideU(), cropped->DataV(), cropped->StrideV(), crop_w,
          crop_h, scaled->MutableDataY(), scaled->StrideY(),
          scaled->MutableDataU(), scaled->StrideU(), scaled->MutableDataV(),
          scaled->StrideV(), target_w, target_h,
          libyuv::kFilterBilinear) != 0) {
    return nullptr;
  }
  return scaled;
}

struct BufferToken {
  std::mutex mutex;
  bool valid = true;
  struct pw_buffer* buf = nullptr;
};

}  // namespace

struct PipeWireDmaBufStream::Impl
    : public std::enable_shared_from_this<PipeWireDmaBufStream::Impl> {
  const PipeWireApi* api = nullptr;
  uint32_t max_macroblocks = 8160;
  uint32_t max_fps = 15;
  std::vector<PipeWireFormatModifiers> formats;
  std::unordered_set<uint64_t> blacklisted_modifiers;
  bool force_memfd = false;

  FrameCallback on_frame;
  EndedCallback on_ended;
  std::atomic<bool> ended_notified{false};

  // Lock hierarchy (strictly acyclic):
  //   A: lifecycle_mutex
  //   B: pw_thread_loop_lock(thread_loop)
  //   C: token->mutex
  std::mutex lifecycle_mutex;
  bool loop_running = false;
  std::atomic<bool> stopped{false};
  std::atomic<std::thread::id> pw_thread_id{};

  struct pw_thread_loop* thread_loop = nullptr;
  struct pw_context* context = nullptr;
  struct pw_core* core = nullptr;
  struct spa_hook core_listener = {};
  bool core_listener_attached = false;
  struct pw_stream* stream = nullptr;
  struct spa_hook stream_listener = {};

  // Protected by pw_thread_loop lock (only touched from PW callbacks or while
  // holding pw_thread_loop_lock).
  bool ever_connecting = false;
  bool ever_connected = false;
  uint32_t negotiated_spa_format = SPA_VIDEO_FORMAT_UNKNOWN;
  uint32_t negotiated_drm_fourcc = 0;
  uint32_t negotiated_width = 0;
  uint32_t negotiated_height = 0;
  uint64_t negotiated_modifier = livekit::kDrmFormatModInvalid;
  bool negotiated_has_modifier = false;
  int active_buffer_count = 0;

  void NotifyEnded(bool had_error, const std::string& detail) {
    if (!ended_notified.exchange(true, std::memory_order_acq_rel) && on_ended) {
      on_ended(had_error, detail);
    }
  }

  // Must be called while holding pw_thread_loop_lock.
  void BuildEnumFormatParamsLocked(std::vector<uint8_t>& storage,
                                   std::vector<const struct spa_pod*>& out_pods,
                                   uint32_t fixate_spa_format,
                                   uint64_t fixate_modifier) {
    storage.assign(16384, 0);
    out_pods.clear();
    struct spa_pod_builder builder =
        SPA_POD_BUILDER_INIT(storage.data(), static_cast<uint32_t>(storage.size()));

    if (!force_memfd && fixate_spa_format != SPA_VIDEO_FORMAT_UNKNOWN &&
        fixate_modifier != livekit::kDrmFormatModInvalid &&
        blacklisted_modifiers.count(fixate_modifier) == 0) {
      std::vector<uint64_t> single{fixate_modifier};
      if (const auto* pod = BuildVideoFormatPod(&builder, fixate_spa_format,
                                                max_fps, single, true)) {
        out_pods.push_back(pod);
      }
    } else if (!force_memfd) {
      for (const auto& entry : formats) {
        const uint32_t spa_fmt = DrmFourccToSpaFormat(entry.drm_fourcc);
        if (spa_fmt == SPA_VIDEO_FORMAT_UNKNOWN) {
          continue;
        }
        std::vector<uint64_t> allowed;
        for (uint64_t mod : entry.modifiers) {
          if (mod != livekit::kDrmFormatModInvalid &&
              blacklisted_modifiers.count(mod) == 0) {
            allowed.push_back(mod);
          }
        }
        if (!allowed.empty()) {
          if (const auto* pod = BuildVideoFormatPod(&builder, spa_fmt, max_fps,
                                                    allowed, false)) {
            out_pods.push_back(pod);
          }
        }
      }
    }

    // Always append non-modifier fallback formats so MemFd/MemPtr negotiation
    // works both initially (for compositors without DMA-BUF) and on fallback.
    constexpr uint32_t kFallbackSpaFormats[] = {
        SPA_VIDEO_FORMAT_BGRx,
        SPA_VIDEO_FORMAT_BGRA,
        SPA_VIDEO_FORMAT_RGBx,
        SPA_VIDEO_FORMAT_RGBA,
    };
    const std::vector<uint64_t> no_mods;
    for (uint32_t spa_fmt : kFallbackSpaFormats) {
      if (const auto* pod = BuildVideoFormatPod(&builder, spa_fmt, max_fps,
                                                no_mods, false)) {
        out_pods.push_back(pod);
      }
    }
  }

  bool HasRemainingDmaBufModifiersLocked() const {
    if (force_memfd) {
      return false;
    }
    for (const auto& entry : formats) {
      for (uint64_t mod : entry.modifiers) {
        if (mod != livekit::kDrmFormatModInvalid &&
            blacklisted_modifiers.count(mod) == 0) {
          return true;
        }
      }
    }
    return false;
  }

  void UpdateFormatParamsLocked(uint32_t fixate_spa_format,
                                uint64_t fixate_modifier) {
    if (!stream) {
      return;
    }
    std::vector<uint8_t> storage;
    std::vector<const struct spa_pod*> pods;
    BuildEnumFormatParamsLocked(storage, pods, fixate_spa_format,
                                fixate_modifier);
    if (!pods.empty()) {
      api->pw_stream_update_params(stream, pods.data(),
                                   static_cast<uint32_t>(pods.size()));
    }
  }

  void UpdateBufferAndMetaParamsLocked() {
    if (!stream) {
      return;
    }
    uint8_t storage[4096];
    struct spa_pod_builder builder =
        SPA_POD_BUILDER_INIT(storage, sizeof(storage));
    const struct spa_pod* params[3];
    uint32_t n_params = 0;

    // SPA_PARAM_Buffers: negotiate CHOICE_RANGE(4, 2, 8) to tolerate
    // FrameCadenceAdapter Zero-Hertz caching + pipelined encode.
    {
      struct spa_pod_frame obj;
      spa_pod_builder_push_object(&builder, &obj, SPA_TYPE_OBJECT_ParamBuffers,
                                  SPA_PARAM_Buffers);
      spa_pod_builder_prop(&builder, SPA_PARAM_BUFFERS_buffers, 0);
      {
        struct spa_pod_frame choice;
        spa_pod_builder_push_choice(&builder, &choice, SPA_CHOICE_Range, 0);
        spa_pod_builder_int(&builder, 4);
        spa_pod_builder_int(&builder, 2);
        spa_pod_builder_int(&builder, 8);
        spa_pod_builder_pop(&builder, &choice);
      }
      int32_t data_types =
          (1 << SPA_DATA_MemFd) | (1 << SPA_DATA_MemPtr);
      if (!force_memfd && negotiated_has_modifier &&
          negotiated_modifier != livekit::kDrmFormatModInvalid &&
          blacklisted_modifiers.count(negotiated_modifier) == 0) {
        data_types |= (1 << SPA_DATA_DmaBuf);
      }
      spa_pod_builder_prop(&builder, SPA_PARAM_BUFFERS_dataType, 0);
      {
        struct spa_pod_frame dt_choice;
        spa_pod_builder_push_choice(&builder, &dt_choice, SPA_CHOICE_Flags, 0);
        spa_pod_builder_int(&builder, data_types);
        spa_pod_builder_pop(&builder, &dt_choice);
      }
      params[n_params++] = static_cast<const struct spa_pod*>(
          spa_pod_builder_pop(&builder, &obj));
    }

    // SPA_PARAM_Meta: VideoCrop
    {
      struct spa_pod_frame obj;
      spa_pod_builder_push_object(&builder, &obj, SPA_TYPE_OBJECT_ParamMeta,
                                  SPA_PARAM_Meta);
      spa_pod_builder_prop(&builder, SPA_PARAM_META_type, 0);
      spa_pod_builder_id(&builder, SPA_META_VideoCrop);
      spa_pod_builder_prop(&builder, SPA_PARAM_META_size, 0);
      spa_pod_builder_int(&builder,
                          static_cast<int32_t>(sizeof(struct spa_meta_region)));
      params[n_params++] = static_cast<const struct spa_pod*>(
          spa_pod_builder_pop(&builder, &obj));
    }

    // SPA_PARAM_Meta: Header
    {
      struct spa_pod_frame obj;
      spa_pod_builder_push_object(&builder, &obj, SPA_TYPE_OBJECT_ParamMeta,
                                  SPA_PARAM_Meta);
      spa_pod_builder_prop(&builder, SPA_PARAM_META_type, 0);
      spa_pod_builder_id(&builder, SPA_META_Header);
      spa_pod_builder_prop(&builder, SPA_PARAM_META_size, 0);
      spa_pod_builder_int(&builder,
                          static_cast<int32_t>(sizeof(struct spa_meta_header)));
      params[n_params++] = static_cast<const struct spa_pod*>(
          spa_pod_builder_pop(&builder, &obj));
    }

    api->pw_stream_update_params(stream, params, n_params);
  }

  void SwitchToMemFdFallbackLocked(const char* reason) {
    if (force_memfd) {
      return;
    }
    RTC_LOG(LS_WARNING)
        << "PipeWire DMA-BUF: falling back in-place to MemFd (" << reason
        << ")";
    force_memfd = true;
    UpdateFormatParamsLocked(SPA_VIDEO_FORMAT_UNKNOWN,
                             livekit::kDrmFormatModInvalid);
    if (!negotiated_has_modifier) {
      UpdateBufferAndMetaParamsLocked();
    }
  }

  void RequeueToken(const std::shared_ptr<BufferToken>& token) {
    if (!token) {
      return;
    }
    if (std::this_thread::get_id() ==
        pw_thread_id.load(std::memory_order_acquire)) {
      // Already on the PipeWire thread (Lock B is already held). Acquire only
      // Lock C.
      std::lock_guard<std::mutex> tok_lock(token->mutex);
      if (token->valid && token->buf && stream) {
        api->pw_stream_queue_buffer(stream, token->buf);
      }
      return;
    }

    // Off-thread release: strictly A -> B -> C.
    std::lock_guard<std::mutex> life_lock(lifecycle_mutex);
    if (!loop_running || !thread_loop || !stream) {
      return;
    }
    api->pw_thread_loop_lock(thread_loop);
    {
      std::lock_guard<std::mutex> tok_lock(token->mutex);
      if (token->valid && token->buf && stream) {
        api->pw_stream_queue_buffer(stream, token->buf);
      }
    }
    api->pw_thread_loop_unlock(thread_loop);
  }

  void OnVppModifierFailure(uint64_t failed_modifier) {
    if (std::this_thread::get_id() ==
        pw_thread_id.load(std::memory_order_acquire)) {
      HandleVppModifierFailureLocked(failed_modifier);
      return;
    }
    std::lock_guard<std::mutex> life_lock(lifecycle_mutex);
    if (!loop_running || !thread_loop || !stream) {
      return;
    }
    api->pw_thread_loop_lock(thread_loop);
    HandleVppModifierFailureLocked(failed_modifier);
    api->pw_thread_loop_unlock(thread_loop);
  }

  void HandleVppModifierFailureLocked(uint64_t failed_modifier) {
    if (!blacklisted_modifiers.insert(failed_modifier).second) {
      return;
    }
    char hex_buf[32];
    std::snprintf(hex_buf, sizeof(hex_buf), "0x%llx",
                  static_cast<unsigned long long>(failed_modifier));
    RTC_LOG(LS_WARNING)
        << "PipeWire DMA-BUF: VA-API rejected modifier " << hex_buf
        << "; renegotiating PipeWire params";
    if (!HasRemainingDmaBufModifiersLocked()) {
      SwitchToMemFdFallbackLocked("all DMA-BUF modifiers rejected by VA-API");
      return;
    }
    UpdateFormatParamsLocked(SPA_VIDEO_FORMAT_UNKNOWN,
                             livekit::kDrmFormatModInvalid);
  }

  void SetMaxFps(uint32_t fps) {
    const uint32_t clamped = std::max<uint32_t>(fps, 1u);
    std::lock_guard<std::mutex> life_lock(lifecycle_mutex);
    if (!loop_running || !thread_loop || !stream) {
      return;
    }
    api->pw_thread_loop_lock(thread_loop);
    if (max_fps != clamped) {
      max_fps = clamped;
      UpdateFormatParamsLocked(
          negotiated_has_modifier ? negotiated_spa_format
                                  : SPA_VIDEO_FORMAT_UNKNOWN,
          negotiated_has_modifier ? negotiated_modifier
                                  : livekit::kDrmFormatModInvalid);
    }
    api->pw_thread_loop_unlock(thread_loop);
  }

  void Stop() {
    if (stopped.exchange(true, std::memory_order_acq_rel)) {
      return;
    }
    // Step 1: Lock A only -> prevent any new off-thread requeues/updates from
    // entering Lock B. Any in-flight off-thread caller finishes B and releases
    // A before this lock returns.
    {
      std::lock_guard<std::mutex> life_lock(lifecycle_mutex);
      loop_running = false;
    }

    // Step 2: Lock B -> destroy stream (fires remove_buffer for all buffers,
    // invalidating all tokens under C).
    if (thread_loop) {
      api->pw_thread_loop_lock(thread_loop);
      if (stream) {
        api->pw_stream_disconnect(stream);
        api->pw_stream_destroy(stream);
        stream = nullptr;
      }
      if (core_listener_attached) {
        spa_hook_remove(&core_listener);
        core_listener_attached = false;
      }
      api->pw_thread_loop_unlock(thread_loop);

      // Step 3: Join PW thread and tear down core/context/loop.
      api->pw_thread_loop_stop(thread_loop);
      pw_thread_id.store(std::thread::id{}, std::memory_order_release);
    }
    if (core) {
      api->pw_core_disconnect(core);
      core = nullptr;
    }
    if (context) {
      api->pw_context_destroy(context);
      context = nullptr;
    }
    if (thread_loop) {
      api->pw_thread_loop_destroy(thread_loop);
      thread_loop = nullptr;
    }
  }

  void RecordPwThreadIfInside() {
    if (thread_loop && api->pw_thread_loop_in_thread(thread_loop)) {
      pw_thread_id.store(std::this_thread::get_id(), std::memory_order_release);
    }
  }

  // --- PipeWire stream callbacks (always invoked on the PW thread loop with
  // Lock B held, except OnRemoveBuffer which may also run on the caller thread
  // during pw_stream_destroy in Stop()) ---

  static void OnCoreError(void* userdata,
                          uint32_t id,
                          int seq,
                          int res,
                          const char* message) {
    auto* self = static_cast<Impl*>(userdata);
    self->RecordPwThreadIfInside();
    (void)seq;
    if (self->stopped.load(std::memory_order_acquire)) {
      return;
    }
    if (id == PW_ID_CORE || res == -EPIPE || res == -ECONNRESET) {
      self->NotifyEnded(true, message ? message : "PipeWire core error");
    }
  }

  static void OnStateChanged(void* userdata,
                             enum pw_stream_state old_state,
                             enum pw_stream_state state,
                             const char* error) {
    auto* self = static_cast<Impl*>(userdata);
    self->RecordPwThreadIfInside();
    (void)old_state;
    if (state == PW_STREAM_STATE_CONNECTING) {
      self->ever_connecting = true;
      return;
    }
    if (state == PW_STREAM_STATE_PAUSED ||
        state == PW_STREAM_STATE_STREAMING) {
      self->ever_connecting = true;
      self->ever_connected = true;
      return;
    }
    if (state == PW_STREAM_STATE_ERROR) {
      self->NotifyEnded(true, error ? error : "PipeWire stream error");
    } else if (state == PW_STREAM_STATE_UNCONNECTED &&
               !self->stopped.load(std::memory_order_acquire)) {
      if (self->ever_connected) {
        self->NotifyEnded(false, "");
      } else if (self->ever_connecting) {
        self->NotifyEnded(
            true, "PipeWire stream disconnected before reaching ready state");
      }
    }
  }

  static void OnParamChanged(void* userdata,
                             uint32_t id,
                             const struct spa_pod* param) {
    auto* self = static_cast<Impl*>(userdata);
    self->RecordPwThreadIfInside();
    if (!param || id != SPA_PARAM_Format) {
      return;
    }

    struct spa_video_info_raw info = {};
    if (spa_format_video_raw_parse(param, &info) < 0) {
      return;
    }

    const uint32_t drm_fourcc = SpaFormatToDrmFourcc(info.format);
    if (drm_fourcc == 0 || info.size.width == 0 || info.size.height == 0 ||
        info.size.width > kMaxNegotiatedDimension ||
        info.size.height > kMaxNegotiatedDimension) {
      return;
    }

    const struct spa_pod_prop* mod_prop =
        spa_pod_find_prop(param, nullptr, SPA_FORMAT_VIDEO_modifier);
    const bool has_modifier = (mod_prop != nullptr);
    // SPA_VIDEO_FLAG_MODIFIER_FIXATION_REQUIRED says the same, but PipeWire 0.3.48
    // does not have it; newer parsers set it from this property flag.
    const bool needs_fixation =
        has_modifier &&
        (mod_prop->flags & SPA_POD_PROP_FLAG_DONT_FIXATE) != 0;

    if (needs_fixation) {
      if (self->force_memfd) {
        self->UpdateFormatParamsLocked(SPA_VIDEO_FORMAT_UNKNOWN,
                                       livekit::kDrmFormatModInvalid);
        return;
      }
      std::vector<uint64_t> offered = ExtractModifiersFromProp(mod_prop);
      uint64_t chosen = livekit::kDrmFormatModInvalid;

      // Pick the first modifier from our probed preference list that is both
      // offered by the compositor and not blacklisted.
      for (const auto& entry : self->formats) {
        if (entry.drm_fourcc != drm_fourcc) {
          continue;
        }
        for (uint64_t mod : entry.modifiers) {
          if (self->blacklisted_modifiers.count(mod) != 0) {
            continue;
          }
          if (std::find(offered.begin(), offered.end(), mod) != offered.end()) {
            chosen = mod;
            break;
          }
        }
        break;
      }

#if defined(USE_VAAPI_VIDEO_CODEC)
      if (chosen == livekit::kDrmFormatModInvalid && !offered.empty()) {
        std::vector<uint64_t> candidates;
        for (uint64_t mod : offered) {
          if (mod != livekit::kDrmFormatModInvalid &&
              self->blacklisted_modifiers.count(mod) == 0) {
            candidates.push_back(mod);
          }
        }
        if (!candidates.empty()) {
          std::vector<uint64_t> verified =
              ProbeVaapiDmaBufModifiers(drm_fourcc, &candidates);
          if (!verified.empty()) {
            chosen = verified[0];
          }
        }
      }
#endif

      if (chosen == livekit::kDrmFormatModInvalid) {
        self->SwitchToMemFdFallbackLocked(
            "no mutually supported DMA-BUF modifier during fixation");
        return;
      }

      self->UpdateFormatParamsLocked(info.format, chosen);
      return;
    }

    const bool has_valid_modifier =
        !self->force_memfd && has_modifier &&
        info.modifier != livekit::kDrmFormatModInvalid;
    if (has_valid_modifier &&
        self->blacklisted_modifiers.count(info.modifier) != 0) {
      if (!self->HasRemainingDmaBufModifiersLocked()) {
        self->SwitchToMemFdFallbackLocked(
            "negotiated modifier already blacklisted");
      } else {
        self->UpdateFormatParamsLocked(SPA_VIDEO_FORMAT_UNKNOWN,
                                       livekit::kDrmFormatModInvalid);
      }
      return;
    }

    self->negotiated_spa_format = info.format;
    self->negotiated_drm_fourcc = drm_fourcc;
    self->negotiated_width = info.size.width;
    self->negotiated_height = info.size.height;
    self->negotiated_has_modifier = has_valid_modifier;
    self->negotiated_modifier =
        has_valid_modifier ? info.modifier : livekit::kDrmFormatModInvalid;

    self->UpdateBufferAndMetaParamsLocked();
  }

  static void OnAddBuffer(void* userdata, struct pw_buffer* buffer) {
    auto* self = static_cast<Impl*>(userdata);
    self->RecordPwThreadIfInside();
    auto token = std::make_shared<BufferToken>();
    token->buf = buffer;
    buffer->user_data = new std::shared_ptr<BufferToken>(std::move(token));
    self->active_buffer_count++;
  }

  static void OnRemoveBuffer(void* userdata, struct pw_buffer* buffer) {
    auto* self = static_cast<Impl*>(userdata);
    self->RecordPwThreadIfInside();
    if (auto* holder =
            static_cast<std::shared_ptr<BufferToken>*>(buffer->user_data)) {
      if (auto& token = *holder) {
        std::lock_guard<std::mutex> tok_lock(token->mutex);
        token->valid = false;
        token->buf = nullptr;
      }
      delete holder;
      buffer->user_data = nullptr;
    }
    if (self->active_buffer_count > 0) {
      self->active_buffer_count--;
    }
  }

  static void OnProcess(void* userdata) {
    auto* self = static_cast<Impl*>(userdata);
    self->RecordPwThreadIfInside();
    if (!self->stream) {
      return;
    }

    // Drain to the newest available buffer, immediately requeuing older ones.
    struct pw_buffer* latest = nullptr;
    while (struct pw_buffer* next =
               self->api->pw_stream_dequeue_buffer(self->stream)) {
      if (latest) {
        self->api->pw_stream_queue_buffer(self->stream, latest);
      }
      latest = next;
    }
    if (!latest) {
      return;
    }

    auto requeue_immediately = [&] {
      self->api->pw_stream_queue_buffer(self->stream, latest);
    };

    struct spa_buffer* spa_buf = latest->buffer;
    if (!spa_buf || spa_buf->n_datas == 0 ||
        self->negotiated_width < 2 || self->negotiated_height < 2 ||
        self->negotiated_drm_fourcc == 0) {
      requeue_immediately();
      return;
    }

    // Skip corrupted frames signaled by SPA_META_Header.
    if (const auto* header = static_cast<const struct spa_meta_header*>(
            spa_buffer_find_meta_data(spa_buf, SPA_META_Header,
                                      sizeof(struct spa_meta_header)))) {
      if ((header->flags & SPA_META_HEADER_FLAG_CORRUPTED) != 0) {
        requeue_immediately();
        return;
      }
    }

    // Resolve optional VideoCrop region clamped to the negotiated dimensions.
    int crop_x = 0;
    int crop_y = 0;
    int crop_w = static_cast<int>(self->negotiated_width);
    int crop_h = static_cast<int>(self->negotiated_height);
    if (const auto* crop = static_cast<const struct spa_meta_region*>(
            spa_buffer_find_meta_data(spa_buf, SPA_META_VideoCrop,
                                      sizeof(struct spa_meta_region)))) {
      if (spa_meta_region_is_valid(crop)) {
        const uint32_t rx =
            crop->region.position.x > 0
                ? static_cast<uint32_t>(crop->region.position.x)
                : 0u;
        const uint32_t ry =
            crop->region.position.y > 0
                ? static_cast<uint32_t>(crop->region.position.y)
                : 0u;
        if (rx < self->negotiated_width && ry < self->negotiated_height) {
          const uint32_t rw = std::min(crop->region.size.width,
                                       self->negotiated_width - rx);
          const uint32_t rh = std::min(crop->region.size.height,
                                       self->negotiated_height - ry);
          if (rw >= 2 && rh >= 2) {
            crop_x = static_cast<int>(rx);
            crop_y = static_cast<int>(ry);
            crop_w = static_cast<int>(rw);
            crop_h = static_cast<int>(rh);
          }
        }
      }
    }

    // Even dimensions and macroblock budget matching screen.rs::fit_share_size.
    crop_w &= ~1;
    crop_h &= ~1;
    if (crop_w < 2 || crop_h < 2) {
      requeue_immediately();
      return;
    }
    const auto [target_w, target_h] = FitShareSize(
        static_cast<uint32_t>(crop_w), static_cast<uint32_t>(crop_h),
        self->max_macroblocks);
    if (target_w < 2 || target_h < 2) {
      requeue_immediately();
      return;
    }

    const struct spa_data& d0 = spa_buf->datas[0];
    if (!d0.chunk || d0.chunk->size == 0 || d0.chunk->stride <= 0 ||
        (d0.chunk->flags & SPA_CHUNK_FLAG_CORRUPTED) != 0) {
      requeue_immediately();
      return;
    }

    if (d0.type == SPA_DATA_DmaBuf) {
      if (self->force_memfd || self->active_buffer_count < 3) {
        requeue_immediately();
        self->SwitchToMemFdFallbackLocked(
            self->active_buffer_count < 3
                ? "PipeWire allocated fewer than 3 DMA-BUF buffers"
                : "MemFd fallback active");
        return;
      }

      const uint64_t mod = self->negotiated_has_modifier
                               ? self->negotiated_modifier
                               : livekit::kDrmFormatModLinear;
      if (self->blacklisted_modifiers.count(mod) != 0) {
        requeue_immediately();
        if (!self->HasRemainingDmaBufModifiersLocked()) {
          self->SwitchToMemFdFallbackLocked("negotiated modifier blacklisted");
        } else {
          self->UpdateFormatParamsLocked(SPA_VIDEO_FORMAT_UNKNOWN,
                                         livekit::kDrmFormatModInvalid);
        }
        return;
      }

      if (spa_buf->n_datas == 0 ||
          spa_buf->n_datas > livekit::kLinuxDmaBufMaxPlanes) {
        requeue_immediately();
        return;
      }
      const uint32_t n_planes = spa_buf->n_datas;
      livekit::LinuxDmaBufPlaneSpec planes[livekit::kLinuxDmaBufMaxPlanes];
      for (uint32_t p = 0; p < n_planes; ++p) {
        const struct spa_data& dp = spa_buf->datas[p];
        if (dp.type != SPA_DATA_DmaBuf || dp.fd < 0 || !dp.chunk ||
            dp.chunk->stride <= 0) {
          requeue_immediately();
          return;
        }
        planes[p].fd = static_cast<int>(dp.fd);
        planes[p].offset = dp.chunk->offset;
        planes[p].stride = static_cast<uint32_t>(dp.chunk->stride);
        planes[p].size = dp.maxsize;
      }

      std::shared_ptr<BufferToken> token;
      if (auto* holder =
              static_cast<std::shared_ptr<BufferToken>*>(latest->user_data)) {
        token = *holder;
      }
      if (!token) {
        requeue_immediately();
        return;
      }

      std::weak_ptr<Impl> weak_self = self->shared_from_this();
      auto on_release = [weak_self, token]() {
        if (auto locked = weak_self.lock()) {
          locked->RequeueToken(token);
        }
      };
      auto on_vpp_failure = [weak_self](uint64_t failed_mod) {
        if (auto locked = weak_self.lock()) {
          locked->OnVppModifierFailure(failed_mod);
        }
      };

      auto frame_buf = livekit::LinuxDmaBufVideoFrameBuffer::Create(
          static_cast<int>(self->negotiated_width),
          static_cast<int>(self->negotiated_height), crop_x, crop_y, crop_w,
          crop_h, static_cast<int>(target_w), static_cast<int>(target_h),
          self->negotiated_drm_fourcc, mod, planes, n_planes,
          std::move(on_release), std::move(on_vpp_failure));
      if (!frame_buf) {
        requeue_immediately();
        return;
      }

      if (self->on_frame) {
        self->on_frame(std::move(frame_buf));
      }
      return;
    }

    // CPU fallback path: SPA_DATA_MemFd or SPA_DATA_MemPtr.
    const uint8_t* pixels = nullptr;
    void* temporary_map = nullptr;
    size_t temporary_map_len = 0;

    const uint64_t min_row_bytes =
        (static_cast<uint64_t>(crop_x) + static_cast<uint64_t>(crop_w)) * 4u;
    if (static_cast<uint64_t>(d0.chunk->stride) < min_row_bytes) {
      requeue_immediately();
      return;
    }

    if (d0.data != nullptr) {
      const uint32_t offset = d0.chunk->offset;
      const uint64_t needed =
          static_cast<uint64_t>(offset) +
          (static_cast<uint64_t>(crop_y) + static_cast<uint64_t>(crop_h) - 1u) *
              static_cast<uint64_t>(d0.chunk->stride) +
          (static_cast<uint64_t>(crop_x) + static_cast<uint64_t>(crop_w)) * 4u;
      if (needed <= d0.maxsize) {
        pixels = static_cast<const uint8_t*>(d0.data) + offset;
      }
    } else if (d0.type == SPA_DATA_MemFd && d0.fd >= 0 && d0.maxsize > 0) {
      const uint64_t map_len =
          static_cast<uint64_t>(d0.mapoffset) + static_cast<uint64_t>(d0.maxsize);
      const uint64_t needed =
          static_cast<uint64_t>(d0.mapoffset) +
          static_cast<uint64_t>(d0.chunk->offset) +
          (static_cast<uint64_t>(crop_y) + static_cast<uint64_t>(crop_h) - 1u) *
              static_cast<uint64_t>(d0.chunk->stride) +
          (static_cast<uint64_t>(crop_x) + static_cast<uint64_t>(crop_w)) * 4u;
      if (needed <= map_len &&
          map_len <= static_cast<uint64_t>(std::numeric_limits<size_t>::max())) {
        temporary_map = mmap(nullptr, static_cast<size_t>(map_len), PROT_READ,
                             MAP_SHARED, static_cast<int>(d0.fd), 0);
        if (temporary_map != MAP_FAILED) {
          temporary_map_len = static_cast<size_t>(map_len);
          pixels = static_cast<const uint8_t*>(temporary_map) + d0.mapoffset +
                   d0.chunk->offset;
        } else {
          temporary_map = nullptr;
        }
      }
    }

    webrtc::scoped_refptr<webrtc::I420Buffer> i420;
    if (pixels) {
      i420 = ConvertCpuFrameToI420(
          pixels, static_cast<uint32_t>(d0.chunk->stride),
          self->negotiated_drm_fourcc, crop_x, crop_y, crop_w, crop_h,
          static_cast<int>(target_w), static_cast<int>(target_h));
    }

    if (temporary_map) {
      munmap(temporary_map, temporary_map_len);
    }
    requeue_immediately();

    if (i420 && self->on_frame) {
      self->on_frame(std::move(i420));
    }
  }
};

bool IsPipeWireRuntimeAvailable() {
  return GetPipeWireApi() != nullptr;
}

std::unique_ptr<PipeWireDmaBufStream> PipeWireDmaBufStream::Start(
    int pw_fd,
    uint32_t node_id,
    uint32_t initial_fps,
    uint32_t max_macroblocks,
    std::vector<PipeWireFormatModifiers> formats,
    FrameCallback on_frame,
    EndedCallback on_ended) {
  if (pw_fd < 0) {
    return nullptr;
  }
  const PipeWireApi* api = GetPipeWireApi();
  if (!api) {
    close(pw_fd);
    return nullptr;
  }

  auto impl = std::make_shared<Impl>();
  impl->api = api;
  impl->max_fps = std::max<uint32_t>(initial_fps, 1u);
  impl->max_macroblocks = max_macroblocks;
  impl->formats = std::move(formats);
  impl->on_frame = std::move(on_frame);
  impl->on_ended = std::move(on_ended);

  impl->thread_loop = api->pw_thread_loop_new("pw-dmabuf-share", nullptr);
  if (!impl->thread_loop) {
    close(pw_fd);
    return nullptr;
  }
  impl->context =
      api->pw_context_new(api->pw_thread_loop_get_loop(impl->thread_loop),
                          nullptr, 0);
  if (!impl->context) {
    api->pw_thread_loop_destroy(impl->thread_loop);
    impl->thread_loop = nullptr;
    close(pw_fd);
    return nullptr;
  }

  // Per pipewire/core.h, pw_context_connect_fd closes pw_fd automatically on
  // both disconnect and error, so we must NOT close(pw_fd) on failure.
  impl->core = api->pw_context_connect_fd(impl->context, pw_fd, nullptr, 0);
  if (!impl->core) {
    api->pw_context_destroy(impl->context);
    impl->context = nullptr;
    api->pw_thread_loop_destroy(impl->thread_loop);
    impl->thread_loop = nullptr;
    return nullptr;
  }

  if (api->pw_thread_loop_start(impl->thread_loop) < 0) {
    api->pw_core_disconnect(impl->core);
    impl->core = nullptr;
    api->pw_context_destroy(impl->context);
    impl->context = nullptr;
    api->pw_thread_loop_destroy(impl->thread_loop);
    impl->thread_loop = nullptr;
    return nullptr;
  }

  {
    std::lock_guard<std::mutex> life_lock(impl->lifecycle_mutex);
    impl->loop_running = true;
  }

  static const struct pw_core_events kCoreEvents = {
      .version = PW_VERSION_CORE_EVENTS,
      .info = nullptr,
      .done = nullptr,
      .ping = nullptr,
      .error = &Impl::OnCoreError,
      .remove_id = nullptr,
      .bound_id = nullptr,
      .add_mem = nullptr,
      .remove_mem = nullptr,
  };

  static const struct pw_stream_events kStreamEvents = {
      .version = PW_VERSION_STREAM_EVENTS,
      .destroy = nullptr,
      .state_changed = &Impl::OnStateChanged,
      .control_info = nullptr,
      .io_changed = nullptr,
      .param_changed = &Impl::OnParamChanged,
      .add_buffer = &Impl::OnAddBuffer,
      .remove_buffer = &Impl::OnRemoveBuffer,
      .process = &Impl::OnProcess,
      .drained = nullptr,
      .command = nullptr,
      .trigger_done = nullptr,
  };

  api->pw_thread_loop_lock(impl->thread_loop);
  pw_core_add_listener(impl->core, &impl->core_listener, &kCoreEvents,
                       impl.get());
  impl->core_listener_attached = true;
  struct pw_properties* props = api->pw_properties_new(
      PW_KEY_MEDIA_TYPE, "Video", PW_KEY_MEDIA_CATEGORY, "Capture",
      PW_KEY_MEDIA_ROLE, "Screen", nullptr);
  impl->stream = api->pw_stream_new(impl->core, "rusty-teams-screen", props);
  if (!impl->stream) {
    api->pw_thread_loop_unlock(impl->thread_loop);
    impl->Stop();
    return nullptr;
  }

  api->pw_stream_add_listener(impl->stream, &impl->stream_listener,
                              &kStreamEvents, impl.get());

  std::vector<uint8_t> param_storage;
  std::vector<const struct spa_pod*> param_pods;
  impl->BuildEnumFormatParamsLocked(param_storage, param_pods,
                                    SPA_VIDEO_FORMAT_UNKNOWN,
                                    livekit::kDrmFormatModInvalid);

  // Omit PW_STREAM_FLAG_MAP_BUFFERS so PipeWire never attempts to mmap()
  // SPA_DATA_DmaBuf buffers; OnProcess maps SPA_DATA_MemFd explicitly.
  const int connect_res = api->pw_stream_connect(
      impl->stream, PW_DIRECTION_INPUT, node_id,
      static_cast<enum pw_stream_flags>(PW_STREAM_FLAG_AUTOCONNECT |
                                        PW_STREAM_FLAG_DONT_RECONNECT),
      param_pods.data(), static_cast<uint32_t>(param_pods.size()));
  api->pw_thread_loop_unlock(impl->thread_loop);

  if (connect_res < 0) {
    RTC_LOG(LS_ERROR) << "pw_stream_connect failed: " << connect_res;
    impl->Stop();
    return nullptr;
  }

  return std::unique_ptr<PipeWireDmaBufStream>(
      new PipeWireDmaBufStream(std::move(impl)));
}

PipeWireDmaBufStream::PipeWireDmaBufStream(std::shared_ptr<Impl> impl)
    : impl_(std::move(impl)) {}

PipeWireDmaBufStream::~PipeWireDmaBufStream() {
  Stop();
}

void PipeWireDmaBufStream::SetMaxFps(uint32_t fps) {
  if (impl_) {
    impl_->SetMaxFps(fps);
  }
}

void PipeWireDmaBufStream::Stop() {
  if (impl_) {
    impl_->Stop();
  }
}

}  // namespace livekit_ffi

#else  // !(defined(__linux__) && defined(USE_PIPEWIRE_DMABUF))

#if defined(__linux__)
#include <unistd.h>
#endif

namespace livekit_ffi {

struct PipeWireDmaBufStream::Impl {};

bool IsPipeWireRuntimeAvailable() {
  return false;
}

std::unique_ptr<PipeWireDmaBufStream> PipeWireDmaBufStream::Start(
    int pw_fd,
    uint32_t /*node_id*/,
    uint32_t /*initial_fps*/,
    uint32_t /*max_macroblocks*/,
    std::vector<PipeWireFormatModifiers> /*formats*/,
    FrameCallback /*on_frame*/,
    EndedCallback /*on_ended*/) {
#if defined(__linux__)
  if (pw_fd >= 0) {
    close(pw_fd);
  }
#else
  (void)pw_fd;
#endif
  return nullptr;
}

PipeWireDmaBufStream::PipeWireDmaBufStream(std::shared_ptr<Impl> impl)
    : impl_(std::move(impl)) {}

PipeWireDmaBufStream::~PipeWireDmaBufStream() = default;

void PipeWireDmaBufStream::SetMaxFps(uint32_t /*fps*/) {}

void PipeWireDmaBufStream::Stop() {}

}  // namespace livekit_ffi

#endif

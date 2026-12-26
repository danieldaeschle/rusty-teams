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
#include <memory>

#include "livekit/pipewire_dmabuf_stream.h"
#include "livekit/video_frame_buffer.h"
#include "rust/cxx.h"

namespace livekit_ffi {

struct LinuxDmaBufPlane;
struct FormatModifierSet;
struct VaapiEncoderNativeInfo;
struct LinuxDmaBufCallbacks;
struct PipeWireStreamCallbacks;

bool is_vaapi_dmabuf_encoder_active();
bool is_pipewire_runtime_available();
rust::Vec<uint64_t> probe_vaapi_dmabuf_modifiers(uint32_t drm_fourcc);
rust::Vec<uint64_t> filter_vaapi_dmabuf_modifiers(
    uint32_t drm_fourcc,
    rust::Slice<const uint64_t> candidates);

std::unique_ptr<VideoFrameBuffer> new_linux_dmabuf_buffer(
    int32_t source_width,
    int32_t source_height,
    int32_t crop_x,
    int32_t crop_y,
    int32_t crop_width,
    int32_t crop_height,
    int32_t target_width,
    int32_t target_height,
    uint32_t drm_fourcc,
    uint64_t drm_modifier,
    rust::Slice<const LinuxDmaBufPlane> planes,
    rust::Box<LinuxDmaBufCallbacks> callbacks);

std::unique_ptr<VideoFrameBuffer> crop_and_scale_video_frame_buffer(
    const VideoFrameBuffer& buffer,
    int32_t offset_x,
    int32_t offset_y,
    int32_t crop_width,
    int32_t crop_height,
    int32_t scaled_width,
    int32_t scaled_height);

std::unique_ptr<PipeWireDmaBufStream> new_pipewire_dmabuf_stream(
    int32_t pw_fd,
    uint32_t node_id,
    uint32_t initial_fps,
    uint32_t max_macroblocks,
    rust::Slice<const FormatModifierSet> formats,
    rust::Box<PipeWireStreamCallbacks> callbacks);

VaapiEncoderNativeInfo vaapi_h264_encoder_native_info_before_init();
int32_t vaapi_h264_encode_buffer_once(int32_t width,
                                      int32_t height,
                                      const VideoFrameBuffer& buffer);

}  // namespace livekit_ffi

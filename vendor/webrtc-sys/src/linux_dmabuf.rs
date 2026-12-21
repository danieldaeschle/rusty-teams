// Copyright 2025 LiveKit, Inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use cxx::UniquePtr;

use crate::impl_thread_safety;
use crate::video_frame_buffer::ffi::VideoFrameBuffer;

pub const DRM_FORMAT_XRGB8888: u32 = drm_fourcc(*b"XR24");
pub const DRM_FORMAT_ARGB8888: u32 = drm_fourcc(*b"AR24");
pub const DRM_FORMAT_XBGR8888: u32 = drm_fourcc(*b"XB24");
pub const DRM_FORMAT_ABGR8888: u32 = drm_fourcc(*b"AB24");
pub const DRM_FORMAT_NV12: u32 = drm_fourcc(*b"NV12");

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub const fn drm_fourcc(bytes: [u8; 4]) -> u32 {
    (bytes[0] as u32)
        | ((bytes[1] as u32) << 8)
        | ((bytes[2] as u32) << 16)
        | ((bytes[3] as u32) << 24)
}

pub struct LinuxDmaBufCallbacks {
    on_release: Option<Box<dyn FnOnce() + Send + 'static>>,
    on_vpp_failure: Option<Box<dyn FnMut(u64) + Send + 'static>>,
}

impl LinuxDmaBufCallbacks {
    pub fn empty() -> Self {
        Self {
            on_release: None,
            on_vpp_failure: None,
        }
    }

    pub fn new(
        on_release: Option<Box<dyn FnOnce() + Send + 'static>>,
        on_vpp_failure: Option<Box<dyn FnMut(u64) + Send + 'static>>,
    ) -> Self {
        Self {
            on_release,
            on_vpp_failure,
        }
    }

    fn invoke_release(&mut self) {
        if let Some(cb) = self.on_release.take() {
            cb();
        }
    }

    fn invoke_vpp_failure(&mut self, modifier: u64) {
        if let Some(cb) = self.on_vpp_failure.as_mut() {
            cb(modifier);
        }
    }
}

pub struct PipeWireStreamCallbacks {
    on_frame: Box<dyn FnMut(UniquePtr<VideoFrameBuffer>) + Send + 'static>,
    on_ended: Option<Box<dyn FnOnce(bool, String) + Send + 'static>>,
}

impl PipeWireStreamCallbacks {
    pub fn new(
        on_frame: impl FnMut(UniquePtr<VideoFrameBuffer>) + Send + 'static,
        on_ended: impl FnOnce(bool, String) + Send + 'static,
    ) -> Self {
        Self {
            on_frame: Box::new(on_frame),
            on_ended: Some(Box::new(on_ended)),
        }
    }

    fn invoke_frame(&mut self, buffer: UniquePtr<VideoFrameBuffer>) {
        (self.on_frame)(buffer);
    }

    fn invoke_ended(&mut self, had_error: bool, detail: &str) {
        if let Some(cb) = self.on_ended.take() {
            cb(had_error, detail.to_owned());
        }
    }
}

#[cxx::bridge(namespace = "livekit_ffi")]
pub mod ffi {
    #[derive(Debug, Clone, Copy)]
    pub struct LinuxDmaBufPlane {
        pub fd: i32,
        pub offset: u32,
        pub stride: u32,
        pub size: u32,
    }

    #[derive(Debug, Clone)]
    pub struct FormatModifierSet {
        pub drm_fourcc: u32,
        pub modifiers: Vec<u64>,
    }

    #[derive(Debug, Clone, Copy)]
    pub struct VaapiEncoderNativeInfo {
        pub available: bool,
        pub supports_native_handle: bool,
        pub prefers_native: bool,
    }

    extern "Rust" {
        type LinuxDmaBufCallbacks;
        fn invoke_release(self: &mut LinuxDmaBufCallbacks);
        fn invoke_vpp_failure(self: &mut LinuxDmaBufCallbacks, modifier: u64);

        type PipeWireStreamCallbacks;
        fn invoke_frame(self: &mut PipeWireStreamCallbacks, buffer: UniquePtr<VideoFrameBuffer>);
        fn invoke_ended(self: &mut PipeWireStreamCallbacks, had_error: bool, detail: &str);
    }

    unsafe extern "C++" {
        include!("livekit/video_frame_buffer.h");
        include!("livekit/linux_dmabuf.h");

        type VideoFrameBuffer = crate::video_frame_buffer::ffi::VideoFrameBuffer;
        type PipeWireDmaBufStream;

        fn is_vaapi_dmabuf_encoder_active() -> bool;
        fn is_pipewire_runtime_available() -> bool;
        fn probe_vaapi_dmabuf_modifiers(drm_fourcc: u32) -> Vec<u64>;
        fn filter_vaapi_dmabuf_modifiers(drm_fourcc: u32, candidates: &[u64]) -> Vec<u64>;

        fn new_linux_dmabuf_buffer(
            source_width: i32,
            source_height: i32,
            crop_x: i32,
            crop_y: i32,
            crop_width: i32,
            crop_height: i32,
            target_width: i32,
            target_height: i32,
            drm_fourcc: u32,
            drm_modifier: u64,
            planes: &[LinuxDmaBufPlane],
            callbacks: Box<LinuxDmaBufCallbacks>,
        ) -> UniquePtr<VideoFrameBuffer>;

        fn crop_and_scale_video_frame_buffer(
            buffer: &VideoFrameBuffer,
            offset_x: i32,
            offset_y: i32,
            crop_width: i32,
            crop_height: i32,
            scaled_width: i32,
            scaled_height: i32,
        ) -> UniquePtr<VideoFrameBuffer>;

        fn new_pipewire_dmabuf_stream(
            pw_fd: i32,
            node_id: u32,
            initial_fps: u32,
            max_macroblocks: u32,
            formats: &[FormatModifierSet],
            callbacks: Box<PipeWireStreamCallbacks>,
        ) -> UniquePtr<PipeWireDmaBufStream>;

        fn set_max_fps(self: Pin<&mut PipeWireDmaBufStream>, fps: u32);
        fn stop(self: Pin<&mut PipeWireDmaBufStream>);

        // Diagnostic/test helpers for verifying VAAPIH264EncoderWrapper
        // pre-init GetEncoderInfo and direct Encode() native-handle behavior.
        fn vaapi_h264_encoder_native_info_before_init() -> VaapiEncoderNativeInfo;
        fn vaapi_h264_encode_buffer_once(width: i32, height: i32, buffer: &VideoFrameBuffer)
            -> i32;
    }
}

impl_thread_safety!(ffi::PipeWireDmaBufStream, Send);

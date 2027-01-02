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
use ffi::CaptureResult;

use crate::{desktop_capturer::ffi::DesktopFrame, impl_thread_safety};

#[cxx::bridge(namespace = "livekit_ffi")]
pub mod ffi {
    #[derive(Clone)]
    struct Source {
        id: u64,
        title: String,
        display_id: i64,
    }

    #[derive(Debug, PartialEq)]
    enum SourceType {
        Screen,
        Window,
        Generic,
    }

    #[derive(Clone, Debug)]
    struct DesktopCapturerOptions {
        source_type: SourceType,
        include_cursor: bool,
        allow_sck_system_picker: bool,
        allow_wgc: bool,
    }

    enum CaptureResult {
        Success,
        ErrorTemporary,
        ErrorPermanent,
        StartFailed,
        StoppedByUser,
        SourceGone,
        Interrupted,
    }

    unsafe extern "C++" {
        include!("livekit/desktop_capturer.h");

        type DesktopCapturer;
        type DesktopFrame;

        fn new_desktop_capturer(options: DesktopCapturerOptions) -> UniquePtr<DesktopCapturer>;
        fn capture_frame(self: &DesktopCapturer);
        fn set_max_frame_rate(self: &DesktopCapturer, max_fps: u32);
        fn get_source_list(self: &DesktopCapturer) -> Vec<Source>;
        fn select_source(self: &DesktopCapturer, id: u64) -> bool;
        fn start(self: Pin<&mut DesktopCapturer>, callback: Box<DesktopCapturerCallbackWrapper>);
        fn has_delegated_picker(self: &DesktopCapturer) -> bool;
        fn observe_picker(
            self: Pin<&mut DesktopCapturer>,
            callback: Box<PortalPickerCallbackWrapper>,
        );
        fn ensure_picker_visible(self: Pin<&mut DesktopCapturer>);
        fn ensure_picker_hidden(self: Pin<&mut DesktopCapturer>);

        fn width(self: &DesktopFrame) -> i32;
        fn height(self: &DesktopFrame) -> i32;
        fn stride(self: &DesktopFrame) -> i32;
        fn left(self: &DesktopFrame) -> i32;
        fn top(self: &DesktopFrame) -> i32;
        fn data(self: &DesktopFrame) -> *const u8;
        fn changed(self: &DesktopFrame) -> bool;
    }

    extern "Rust" {
        type DesktopCapturerCallbackWrapper;

        fn on_capture_result(
            self: &mut DesktopCapturerCallbackWrapper,
            result: CaptureResult,
            frame: UniquePtr<DesktopFrame>,
        );

        type PortalPickerCallbackWrapper;

        fn on_selection(self: &mut PortalPickerCallbackWrapper);
        fn on_cancelled(self: &mut PortalPickerCallbackWrapper);
        fn on_error(self: &mut PortalPickerCallbackWrapper);
    }
}

impl_thread_safety!(ffi::DesktopCapturer, Send + Sync);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    Temporary,
    Permanent,
    StartFailed,
    StoppedByUser,
    SourceGone,
    Interrupted,
}

pub trait DesktopCapturerCallback: Send {
    fn on_capture_result(&mut self, result: Result<UniquePtr<DesktopFrame>, CaptureError>);
}

pub struct DesktopCapturerCallbackWrapper {
    callback: Box<dyn DesktopCapturerCallback>,
}

impl DesktopCapturerCallbackWrapper {
    pub fn new(callback: Box<dyn DesktopCapturerCallback>) -> Self {
        Self { callback }
    }

    fn on_capture_result(&mut self, result: CaptureResult, frame: UniquePtr<DesktopFrame>) {
        match result {
            CaptureResult::Success => self.callback.on_capture_result(Ok(frame)),
            CaptureResult::ErrorTemporary => {
                self.callback.on_capture_result(Err(CaptureError::Temporary))
            }
            CaptureResult::ErrorPermanent => {
                self.callback.on_capture_result(Err(CaptureError::Permanent))
            }
            CaptureResult::StartFailed => {
                self.callback.on_capture_result(Err(CaptureError::StartFailed))
            }
            CaptureResult::StoppedByUser => {
                self.callback.on_capture_result(Err(CaptureError::StoppedByUser))
            }
            CaptureResult::SourceGone => {
                self.callback.on_capture_result(Err(CaptureError::SourceGone))
            }
            CaptureResult::Interrupted => {
                self.callback.on_capture_result(Err(CaptureError::Interrupted))
            }
            _ => self.callback.on_capture_result(Err(CaptureError::Permanent)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerEvent {
    Selected,
    Cancelled,
    Failed,
}

pub struct PortalPickerCallbackWrapper {
    callback: Box<dyn FnMut(PickerEvent) + Send>,
}

impl PortalPickerCallbackWrapper {
    pub fn new(callback: Box<dyn FnMut(PickerEvent) + Send>) -> Self {
        Self { callback }
    }

    fn on_selection(&mut self) {
        (self.callback)(PickerEvent::Selected);
    }

    fn on_cancelled(&mut self) {
        (self.callback)(PickerEvent::Cancelled);
    }

    fn on_error(&mut self) {
        (self.callback)(PickerEvent::Failed);
    }
}

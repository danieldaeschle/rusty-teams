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

use crate::imp::desktop_capturer as imp_dc;

/// Starts one GLib main loop for the process, on the default context.
///
/// Wayland's screen-cast portal needs this loop before a capturer starts or shows its picker.
/// Dropping a capturer does not stop the loop.
pub fn ensure_shared_glib_loop() {
    imp_dc::ensure_shared_glib_loop();
}

/// Identity of the process-wide GLib loop. `0` when the loop is not built into this target.
pub fn shared_glib_loop_id() -> usize {
    imp_dc::shared_glib_loop_id()
}

/// Configuration options for creating a desktop capturer.
///
/// It contains a subset of libwebrtc's DesktopCaptureOptions.
///
/// By default, it captures the entire screen and does not include the cursor.
///
/// # Example
/// ```no_run
/// use libwebrtc::desktop_capturer::{DesktopCapturerOptions, DesktopCaptureSourceType};
///
/// let mut options = DesktopCapturerOptions::new(DesktopCaptureSourceType::Screen);
/// options.set_include_cursor(true);
/// ```
pub struct DesktopCapturerOptions {
    sys_handle: imp_dc::DesktopCapturerOptions,
}

/// Specifies the type of source that a desktop capturer should capture.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum DesktopCaptureSourceType {
    Screen,
    Window,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    Generic,
}

impl DesktopCapturerOptions {
    /// Creates a new `DesktopCapturerOptions` with default values.
    ///
    /// # Arguments
    ///
    /// * `source_type` - The type of source to capture (screen or window).
    ///
    /// # Defaults
    ///
    /// - Cursor is not included in captured frames (use [`set_include_cursor`](Self::set_include_cursor) to change)
    /// - On macOS, the ScreenCaptureKit system picker is enabled (use [`set_sck_system_picker`](Self::set_sck_system_picker) to change)
    pub fn new(source_type: DesktopCaptureSourceType) -> Self {
        let source_type = match source_type {
            DesktopCaptureSourceType::Screen => imp_dc::SourceType::Screen,
            DesktopCaptureSourceType::Window => imp_dc::SourceType::Window,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            DesktopCaptureSourceType::Generic => imp_dc::SourceType::Generic,
        };
        Self { sys_handle: imp_dc::DesktopCapturerOptions::new(source_type) }
    }

    /// Sets whether Windows Graphics Capture may be used, on by default. Without it Windows
    /// captures with desktop duplication or GDI. No effect on other systems.
    pub fn set_allow_wgc(&mut self, allow: bool) {
        self.sys_handle = self.sys_handle.with_wgc(allow);
    }

    /// Sets whether to include the cursor in captured frames.
    pub fn set_include_cursor(&mut self, include: bool) {
        self.sys_handle = self.sys_handle.with_cursor(include);
    }

    /// Sets whether to allow the ScreenCaptureKit system picker on macOS.
    ///
    /// This is enabled by default.
    ///
    /// When disabled, for capturing displays the client should get the source id
    /// via a different way as [`DesktopCapturer::get_source_list`] returns an empty vector.
    #[cfg(target_os = "macos")]
    pub fn set_sck_system_picker(&mut self, allow_sck_system_picker: bool) {
        self.sys_handle = self.sys_handle.with_sck_system_picker(allow_sck_system_picker);
    }
}

/// A desktop capturer for capturing screens or windows.
pub struct DesktopCapturer {
    handle: imp_dc::DesktopCapturer,
}

impl DesktopCapturer {
    /// Creates a new `DesktopCapturer` with the specified callback and options.
    ///
    /// # Arguments
    ///
    /// * `options` - Configuration options for the capturer
    ///
    /// # Returns
    ///
    /// Returns `Some(DesktopCapturer)` if the capturer was created successfully,
    /// or `None` if creation failed (e.g., due to platform limitations or permissions).
    pub fn new(options: DesktopCapturerOptions) -> Option<Self> {
        let desktop_capturer = imp_dc::DesktopCapturer::new(options.sys_handle);
        if desktop_capturer.is_none() {
            return None;
        }
        Some(Self { handle: desktop_capturer.unwrap() })
    }

    /// Starts capturing from the specified source.
    ///
    /// # Arguments
    ///
    /// * `source` - The capture source to use. It should be None when the capturer
    ///   is configured to use the system picker (on platforms that support it).
    /// * `callback` - A function that will be called for each captured frame. The callback
    ///   receives a [`CaptureResult`] indicating success or error, and a [`DesktopFrame`]
    ///   containing the captured image data.
    ///
    /// # Note
    ///
    /// After calling this method, you must call [`capture_frame`](Self::capture_frame)
    /// to actually capture frames. This method only initializes the capture session.
    pub fn start_capture<T>(&mut self, source: Option<CaptureSource>, mut callback: T)
    where
        T: FnMut(Result<DesktopFrame, CaptureError>) + Send + 'static,
    {
        if let Some(source) = source {
            self.handle.select_source(source.sys_handle.id());
        }
        let inner_callback = move |result: Result<imp_dc::DesktopFrame, imp_dc::CaptureError>| {
            callback(capture_result_from_sys(result));
        };
        self.handle.start(inner_callback);
    }

    /// Captures a single frame.
    ///
    /// You must call [`start_capture`](Self::start_capture) before calling this method.
    pub fn capture_frame(&mut self) {
        self.handle.capture_frame();
    }

    /// Sets the target maximum frame rate for the capturer (best effort).
    pub fn set_max_frame_rate(&mut self, max_fps: u32) {
        self.handle.set_max_frame_rate(max_fps);
    }

    /// Retrieves a list of available capture sources.
    ///
    /// Returns a list of screens or windows that can be captured, depending
    /// on whether the capturer was configured for window or screen capture.
    ///
    /// # Returns
    ///
    /// A vector of [`CaptureSource`] objects representing available capture sources.
    pub fn get_source_list(&self) -> Vec<CaptureSource> {
        let source_list = self.handle.get_source_list();
        source_list.into_iter().map(|source| CaptureSource { sys_handle: source }).collect()
    }

    /// Selects one source after a delegated picker has already chosen it.
    pub fn select_source(&self, id: u64) -> bool {
        self.handle.select_source(id)
    }

    /// Whether this capturer shows its own source picker (Wayland portal, macOS system picker).
    pub fn has_delegated_picker(&self) -> bool {
        self.handle.has_delegated_picker()
    }

    /// Receives selection, cancel, and failure from the delegated picker.
    ///
    /// Call this after [`start_capture`](Self::start_capture) and before [`ensure_picker_visible`](Self::ensure_picker_visible).
    pub fn watch_picker<T>(&mut self, mut callback: T)
    where
        T: FnMut(PortalPickerEvent) + Send + 'static,
    {
        self.handle.observe_picker(move |event| {
            callback(match event {
                imp_dc::PickerEvent::Selected => PortalPickerEvent::Selected,
                imp_dc::PickerEvent::Cancelled => PortalPickerEvent::Cancelled,
                imp_dc::PickerEvent::Failed => PortalPickerEvent::Failed,
            });
        });
    }

    /// Shows the delegated picker. No-op when [`has_delegated_picker`](Self::has_delegated_picker) is false.
    pub fn ensure_picker_visible(&mut self) {
        self.handle.ensure_picker_visible();
    }

    /// Hides the delegated picker. No-op when there is none.
    pub fn ensure_picker_hidden(&mut self) {
        self.handle.ensure_picker_hidden();
    }
}

pub struct DesktopFrame {
    sys_handle: imp_dc::DesktopFrame,
}

impl DesktopFrame {
    fn new(sys_handle: imp_dc::DesktopFrame) -> Self {
        Self { sys_handle }
    }

    pub fn width(&self) -> i32 {
        self.sys_handle.width() as i32
    }

    pub fn height(&self) -> i32 {
        self.sys_handle.height() as i32
    }

    pub fn stride(&self) -> u32 {
        self.sys_handle.stride() as u32
    }

    pub fn left(&self) -> i32 {
        self.sys_handle.left()
    }

    pub fn top(&self) -> i32 {
        self.sys_handle.top()
    }

    /// False when the picture is the same as in the frame before. Only the capturers of macOS
    /// report that reliably; elsewhere it is always true.
    pub fn changed(&self) -> bool {
        !cfg!(target_os = "macos") || self.sys_handle.changed()
    }

    pub fn data(&self) -> &[u8] {
        self.sys_handle.data()
    }
}

#[derive(Clone)]
pub struct CaptureSource {
    sys_handle: imp_dc::CaptureSource,
}

impl CaptureSource {
    pub fn id(&self) -> u64 {
        self.sys_handle.id()
    }
    pub fn title(&self) -> String {
        self.sys_handle.title()
    }
    pub fn display_id(&self) -> i64 {
        self.sys_handle.display_id()
    }
}

impl std::fmt::Display for CaptureSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureSource")
            .field("id", &self.id())
            .field("title", &self.title())
            .field("display_id", &self.display_id())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    Temporary,
    Permanent,
    /// The picker or capture stream failed to start.
    StartFailed,
    /// Sharing was stopped from the system UI, such as the macOS menu bar.
    StoppedByUser,
    /// The shared source is closed or gone (on macOS 15.2+ it may reopen).
    SourceGone,
    /// The OS stopped the capture stream for another reason.
    Interrupted,
}

/// Outcome of a desktop-owned source picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalPickerEvent {
    Selected,
    Cancelled,
    Failed,
}

fn capture_result_from_sys(
    result: Result<imp_dc::DesktopFrame, imp_dc::CaptureError>,
) -> Result<DesktopFrame, CaptureError> {
    match result {
        Ok(frame) => Ok(DesktopFrame::new(frame)),
        Err(error) => Err(match error {
            imp_dc::CaptureError::Temporary => CaptureError::Temporary,
            imp_dc::CaptureError::Permanent => CaptureError::Permanent,
            imp_dc::CaptureError::StartFailed => CaptureError::StartFailed,
            imp_dc::CaptureError::StoppedByUser => CaptureError::StoppedByUser,
            imp_dc::CaptureError::SourceGone => CaptureError::SourceGone,
            imp_dc::CaptureError::Interrupted => CaptureError::Interrupted,
        }),
    }
}

//! Recording a video clip and uploading it for a message, for work and personal accounts and the
//! demo.

use std::io::Write as _;
use std::path::PathBuf;

pub use app_call_model::clip_preview::ClipPreview;
use calling::clip_recording::ClipSource;
pub use calling::clip_recording::{ClipFile, ClipRecorder, LONGEST, RawClip};
use calling::content_camera::I420Buffer;
use calling::screen::{current_share_picker, list_share_sources};
use calling::{ContentCamera, ContentLook, DeviceChoice, SharePicker, camera_entries};
pub use calling::{ShareKind, ShareSource};
use gpui_kit::Context;
use teams_core::{ClipUpload, UploadedClip};
pub use tempfile::TempPath;
use tokio::sync::oneshot;

use crate::app_state::AppState;
use crate::remote_image::{RemoteImage, RemoteKind};
use crate::runtime;

impl AppState {
    pub fn can_record_clips(&self) -> bool {
        !self.mode.read_only
            && (self.mode.demo
                || self.engine.is_some() && self.allow_video_messages
                || self.personal_session.is_some())
    }

    /// The camera a clip starts with.
    pub fn clip_camera(&self) -> ShareSource {
        camera_source(self.call_camera.clone(), String::new())
    }

    /// `show` gets every picture, `ended` why the source stopped by itself.
    pub fn open_clip_recorder(
        &self,
        source: ShareSource,
        show: impl FnMut(I420Buffer) + Send + 'static,
        ended: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Result<ClipRecorder, String> {
        let source = match self.mode.demo {
            true => ClipSource::Pattern,
            false => ClipSource::Shown(source),
        };
        ClipRecorder::open(source, show, ended).map_err(|error| error.to_string())
    }

    /// The microphone of the calls. The demo leaves it alone.
    pub fn clip_microphone(&self) -> Option<DeviceChoice> {
        (!self.mode.demo).then(|| self.call_input.clone())
    }

    /// Answers with the chat the clip is for, a new 1:1 chat has another id then, and with what
    /// goes into its message box.
    pub fn upload_clip(
        &self,
        conversation_id: String,
        clip: ClipFile,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(String, RemoteImage), String>> {
        let (answer, answered) = oneshot::channel();
        let shape = (clip.width, clip.height, clip.length.as_secs_f32().round());
        let picture = move |clip: UploadedClip| {
            let (width, height, seconds) = shape;
            let picture = RemoteImage {
                kind: RemoteKind::Clip {
                    video: clip.url,
                    seconds: (seconds as u32).max(1),
                },
                url: clip.thumbnail_url,
                title: app_base::ui_locale::tr("composer.clip.name"),
                width,
                height,
            };
            (clip.conversation_id, picture)
        };
        let upload = ClipUpload {
            video: clip.bytes,
            thumbnail: clip.thumbnail.to_vec(),
            language: app_base::ui_locale::active_language().to_lowercase(),
        };
        if self.mode.demo {
            let (url, thumbnail_url) =
                crate::demo::recorded_clip_urls(chrono::Utc::now().timestamp_millis());
            let stored = kept_file(&upload.video, ".mp4")
                .and_then(|video| Ok((video, kept_file(&upload.thumbnail, ".jpg")?)));
            cx.spawn(async move |this, cx| {
                let stored = stored.map(|(video, still)| {
                    this.update(cx, |state, cx| {
                        state.directory.set_image(&url, &video);
                        state.directory.set_image(&thumbnail_url, &still);
                        state.changed(cx);
                    })
                    .ok();
                    picture(UploadedClip {
                        conversation_id,
                        url,
                        thumbnail_url,
                    })
                });
                let _ = answer.send(stored);
            })
            .detach();
        } else if let Some(engine) = self.engine.clone() {
            runtime::spawn(async move {
                let uploaded = engine.upload_clip(&conversation_id, &upload).await;
                let _ = answer.send(
                    uploaded
                        .map(picture)
                        .map_err(|error| crate::notice::short_error(&error)),
                );
            });
        } else if let Some(session) = self.personal_session.clone() {
            runtime::spawn(async move {
                let uploaded =
                    chatsvc::personal::upload_clip(&session, &conversation_id, &upload).await;
                let uploaded = uploaded
                    .map_err(|error| error.to_string())
                    .and_then(|clip| {
                        Ok(picture(UploadedClip {
                            conversation_id,
                            thumbnail_url: teams_core::video_thumbnail_url(&clip.url)
                                .ok_or("no clip address")?,
                            url: clip.url,
                        }))
                    });
                let _ = answer.send(uploaded);
            });
        } else {
            let _ = answer.send(Err(app_base::ui_locale::tr(
                "conversation.notice.not_connected",
            )));
        }
        answered
    }
}

fn camera_source(device: DeviceChoice, title: String) -> ShareSource {
    let content = ContentCamera {
        device,
        look: ContentLook::Video,
        quarter_turns: 0,
    };
    ShareSource::of_camera(content, title)
}

/// What a clip can show. Asks the system, so not for the UI thread. Where the system has a picker
/// of its own, that one lists the screens and windows.
pub fn clip_sources() -> Vec<ShareSource> {
    let cameras = camera_entries(&calling::camera::list_cameras());
    let cameras = cameras.iter().map(|entry| {
        let title = crate::call::device_name::device_name(entry);
        camera_source(entry.choice.clone(), title)
    });
    let shown = match current_share_picker() {
        SharePicker::List => list_share_sources(),
        SharePicker::Portal => [ShareKind::Screen, ShareKind::Window]
            .map(|kind| ShareSource {
                id: 0,
                kind,
                title: String::new(),
                camera: None,
            })
            .to_vec(),
    };
    cameras.chain(shown).collect()
}

/// The player only plays files. This one is gone with the returned path.
pub fn clip_on_disk(clip: &ClipFile) -> Result<TempPath, String> {
    temporary_file(&clip.bytes, ".mp4")
}

fn temporary_file(bytes: &[u8], extension: &str) -> Result<TempPath, String> {
    let write = || {
        let mut file = tempfile::Builder::new()
            .prefix("rusty-teams-clip-")
            .suffix(extension)
            .tempfile()?;
        file.write_all(bytes)?;
        Ok(file.into_temp_path())
    };
    write().map_err(|error: std::io::Error| error.to_string())
}

fn kept_file(bytes: &[u8], extension: &str) -> Result<PathBuf, String> {
    temporary_file(bytes, extension)?
        .keep()
        .map_err(|error| error.to_string())
}

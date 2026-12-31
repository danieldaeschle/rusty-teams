//! What the recorder of a video clip sees, live in its window.

use std::sync::Arc;
use std::time::Instant;

use calling::content_camera::I420Buffer;
use calling::video_frame::surface_from_i420;
use calling::{CallUpdate, VideoHub, VideoKey};
use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::pictures::CallPictures;

const MAX_WIDTH: u32 = 640;
const KEY: VideoKey = VideoKey::LocalCamera;

pub struct ClipPreview {
    hub: Arc<VideoHub>,
    pictures: CallPictures,
}

impl ClipPreview {
    /// The receiver answers for every new picture, see [`Self::take_frames`].
    pub fn new() -> (ClipPreview, UnboundedReceiver<CallUpdate>) {
        let (sender, receiver) = unbounded_channel();
        let preview = ClipPreview {
            hub: VideoHub::new(sender),
            pictures: CallPictures::default(),
        };
        (preview, receiver)
    }

    pub fn show(&self) -> impl FnMut(I420Buffer) + Send + 'static {
        let hub = Arc::downgrade(&self.hub);
        move |buffer| {
            if let Some(hub) = hub.upgrade()
                && let Some(surface) = surface_from_i420(buffer, MAX_WIDTH, false)
            {
                hub.publish_surface(KEY, surface);
            }
        }
    }

    pub fn take_frames(&mut self, cx: &mut App) {
        self.pictures.apply(&self.hub, cx);
    }

    pub fn image(&self) -> Option<Arc<RenderImage>> {
        self.pictures.live(&KEY, Instant::now())
    }

    pub fn clear(&mut self, cx: &mut App) {
        self.hub.forget(&KEY);
        self.pictures.clear(cx);
    }
}

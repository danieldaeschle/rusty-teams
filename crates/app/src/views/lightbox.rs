use gpui_kit::*;

use super::image_viewer::{ImageViewer, ImageViewerEvent};
use super::video_viewer::{VideoViewer, VideoViewerEvent};
use crate::app_state::AppState;
use crate::image_view_gallery::MediaViewerRequest;

#[derive(Clone)]
pub enum Lightbox {
    Image(Entity<ImageViewer>),
    Video(Entity<VideoViewer>),
}

impl Lightbox {
    pub fn open<T: 'static>(
        app: Entity<AppState>,
        request: MediaViewerRequest,
        under_traffic_lights: bool,
        window: &mut Window,
        cx: &mut Context<T>,
        on_close: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    ) -> Self {
        match request {
            MediaViewerRequest::Image(request) => {
                let viewer =
                    cx.new(|cx| ImageViewer::new(app, request, under_traffic_lights, window, cx));
                cx.subscribe_in(
                    &viewer,
                    window,
                    move |this, _, _: &ImageViewerEvent, window, cx| on_close(this, window, cx),
                )
                .detach();
                Lightbox::Image(viewer)
            }
            MediaViewerRequest::Video(request) => {
                let viewer =
                    cx.new(|cx| VideoViewer::new(app, request, under_traffic_lights, window, cx));
                cx.subscribe_in(
                    &viewer,
                    window,
                    move |this, _, _: &VideoViewerEvent, window, cx| on_close(this, window, cx),
                )
                .detach();
                Lightbox::Video(viewer)
            }
        }
    }

    pub fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self {
            Lightbox::Image(viewer) => viewer.read(cx).focus_handle(),
            Lightbox::Video(viewer) => viewer.read(cx).focus_handle(),
        }
    }

    pub fn is_video(&self) -> bool {
        matches!(self, Lightbox::Video(_))
    }

    pub fn disarm_fullscreen(&self, cx: &mut App) {
        match self {
            Lightbox::Image(viewer) => {
                viewer.update(cx, |viewer, _| viewer.disarm_fullscreen());
            }
            Lightbox::Video(viewer) => {
                viewer.update(cx, |viewer, _| viewer.disarm_fullscreen());
            }
        }
    }
}

impl IntoElement for Lightbox {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        match self {
            Lightbox::Image(viewer) => viewer.into_any_element(),
            Lightbox::Video(viewer) => viewer.into_any_element(),
        }
    }
}

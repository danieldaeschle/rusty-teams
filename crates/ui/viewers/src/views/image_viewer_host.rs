use gpui_kit::*;

use super::lightbox::Lightbox;
use crate::app_state::{AppEvent, AppState};

/// Shows the image and video viewers over a window that is not the main one: the call
/// window and a popped out chat. The main window keeps its own viewer in `AppShell`.
///
/// The parent must be `.relative()`, the viewer fills it.
pub struct ImageViewerHost {
    app: Entity<AppState>,
    lightbox: Option<Lightbox>,
    /// The window has a transparent title bar with the macOS traffic lights over its content.
    under_traffic_lights: bool,
    restore_focus: Option<FocusHandle>,
    focus_before: Option<FocusHandle>,
    _app_subscription: Subscription,
}

impl ImageViewerHost {
    pub fn new(
        app: Entity<AppState>,
        restore_focus: Option<FocusHandle>,
        under_traffic_lights: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app_subscription = cx.subscribe_in(&app, window, |this, _, event, window, cx| {
            if let AppEvent::MediaViewer {
                window: target,
                video,
            } = event
            {
                this.open(*target, *video, window, cx);
            }
        });
        ImageViewerHost {
            app,
            lightbox: None,
            under_traffic_lights,
            restore_focus,
            focus_before: None,
            _app_subscription: app_subscription,
        }
    }

    fn open(&mut self, target: WindowId, video: bool, window: &mut Window, cx: &mut Context<Self>) {
        let here = window.window_handle().window_id();
        if target != here {
            if video && self.lightbox.as_ref().is_some_and(Lightbox::is_video) {
                self.close(window, cx);
            }
            return;
        }
        let Some(request) = self
            .app
            .update(cx, |state, _| state.take_media_viewer_request(here))
        else {
            return;
        };
        // remember where focus was (composer, message list) before the viewer takes it,
        // when a viewer is open already the focus is on that one, so keep the old value
        if self.lightbox.is_none() {
            self.focus_before = window.focused(cx);
        }
        if let Some(previous) = &self.lightbox {
            previous.disarm_fullscreen(cx);
        }
        self.lightbox = Some(Lightbox::open(
            self.app.clone(),
            request,
            self.under_traffic_lights,
            window,
            cx,
            Self::close,
        ));
        cx.notify();
    }

    pub fn is_open(&self) -> bool {
        self.lightbox.is_some()
    }

    /// Takes an open viewer away, so what is under it shows.
    pub fn close_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lightbox.is_some() {
            self.close(window, cx);
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.lightbox = None;
        let before = self.focus_before.take();
        if let Some(focus) = before.as_ref().or(self.restore_focus.as_ref()) {
            window.focus(focus, cx);
        }
        cx.notify();
    }
}

impl Render for ImageViewerHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        match &self.lightbox {
            Some(lightbox) => lightbox.clone().into_any_element(),
            None => Empty.into_any_element(),
        }
    }
}

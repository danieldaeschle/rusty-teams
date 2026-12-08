use gpui_kit::*;

use super::image_viewer::{ImageViewer, ImageViewerEvent};
use crate::app_state::{AppEvent, AppState};

/// Shows the image viewer over a window that is not the main one: the call window and a
/// popped out chat. The main window keeps its own viewer in `AppShell`.
///
/// The parent must be `.relative()`, the viewer fills it.
pub struct ImageViewerHost {
    app: Entity<AppState>,
    viewer: Option<Entity<ImageViewer>>,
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
            if matches!(event, AppEvent::ImageViewer) {
                this.open(window, cx);
            }
        });
        ImageViewerHost {
            app,
            viewer: None,
            under_traffic_lights,
            restore_focus,
            focus_before: None,
            _app_subscription: app_subscription,
        }
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let here = window.window_handle().window_id();
        let Some(request) = self
            .app
            .update(cx, |state, _| state.take_image_viewer_request(here))
        else {
            return;
        };
        // remember where focus was (composer, message list) before the viewer takes it,
        // when a viewer is open already the focus is on that one, so keep the old value
        if self.viewer.is_none() {
            self.focus_before = window.focused(cx);
        }
        let app = self.app.clone();
        let under_traffic_lights = self.under_traffic_lights;
        let viewer = cx.new(|cx| ImageViewer::new(app, request, under_traffic_lights, window, cx));
        cx.subscribe_in(
            &viewer,
            window,
            |this, _, _: &ImageViewerEvent, window, cx| {
                this.viewer = None;
                let before = this.focus_before.take();
                if let Some(focus) = before.as_ref().or(this.restore_focus.as_ref()) {
                    window.focus(focus, cx);
                }
                cx.notify();
            },
        )
        .detach();
        self.viewer = Some(viewer);
        cx.notify();
    }
}

impl Render for ImageViewerHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        match &self.viewer {
            Some(viewer) => viewer.clone().into_any_element(),
            None => Empty.into_any_element(),
        }
    }
}

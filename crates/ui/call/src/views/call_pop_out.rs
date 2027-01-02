use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::call_stage::{StageMode, render_stage, share_stage_size_changed};
use super::shortcuts::{
    PanShareDown, PanShareLeft, PanShareRight, PanShareUp, ZoomShareIn, ZoomShareOut,
    ZoomShareReset,
};
use crate::app_state::AppState;
use crate::call::{PanStep, ZoomStep};
use crate::i18n::tr;
use crate::theme;
use crate::window_corners::WindowCorners as _;

pub fn pop_out_title() -> String {
    tr("calls.stage.shared_content")
}
pub const POP_OUT_SIZE: (f32, f32) = (960., 600.);
const KEY_CONTEXT: &str = "SharePopOut";

pub struct SharePopOutView {
    app: Entity<AppState>,
    focus: FocusHandle,
    pending_fit: Option<((f32, f32), Size<Pixels>)>,
    last_stage_size: Option<(f32, f32)>,
    last_maximized: Option<bool>,
    _app_subscription: Subscription,
    _media_subscription: Option<Subscription>,
}

impl SharePopOutView {
    pub fn new(
        app: Entity<AppState>,
        fit_limit: Option<(f32, f32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app_subscription = cx.observe(&app, |_, _, cx| cx.notify());
        let media_subscription = app
            .read(cx)
            .call_media
            .clone()
            .map(|media| cx.observe(&media, |_, _, cx| cx.notify()));
        let closing_app = app.clone();
        window.on_window_should_close(cx, move |_, cx| {
            closing_app.update(cx, |state, cx| state.return_stage_from_pop_out(cx));
            true
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // The button that resets the zoom goes when it is pressed, and the shortcuts need the view.
        cx.on_focus_lost(window, |this, window, cx| window.focus(&this.focus, cx))
            .detach();
        SharePopOutView {
            app,
            focus,
            pending_fit: fit_limit.map(|limit| (limit, window.viewport_size())),
            last_stage_size: None,
            last_maximized: None,
            _app_subscription: app_subscription,
            _media_subscription: media_subscription,
        }
    }
}

/// Runs `change` on the app state when action `A` fires.
fn app_listener<A: Action>(
    app: &Entity<AppState>,
    change: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let app = app.clone();
    move |_, _, cx| app.update(cx, |state, cx| change(state, cx))
}

fn zoom_listener<A: Action>(
    app: &Entity<AppState>,
    step: ZoomStep,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    app_listener(app, move |state, cx| state.zoom_share(step, cx))
}

fn pan_listener<A: Action>(
    app: &Entity<AppState>,
    step: PanStep,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    app_listener(app, move |state, cx| state.pan_share(step, cx))
}

/// The zoom and pan shortcuts for shared content.
pub fn on_share_view_keys<E: InteractiveElement>(element: E, app: &Entity<AppState>) -> E {
    element
        .on_action(zoom_listener::<ZoomShareIn>(app, ZoomStep::In))
        .on_action(zoom_listener::<ZoomShareOut>(app, ZoomStep::Out))
        .on_action(zoom_listener::<ZoomShareReset>(app, ZoomStep::Reset))
        .on_action(pan_listener::<PanShareUp>(app, PanStep::Up))
        .on_action(pan_listener::<PanShareDown>(app, PanStep::Down))
        .on_action(pan_listener::<PanShareLeft>(app, PanStep::Left))
        .on_action(pan_listener::<PanShareRight>(app, PanStep::Right))
}

impl Render for SharePopOutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stage_size = self
            .app
            .read(cx)
            .call
            .as_ref()
            .filter(|call| call.model.screen_sharer.is_some() && call.share_stage.popped)
            .map(|call| call.share_stage.size())
            .filter(|(width, height)| *width > 1. && *height > 1.);
        let maximized = window.is_maximized();
        let size_changed = share_stage_size_changed(self.last_stage_size, stage_size);
        let maximized_changed = self.last_maximized.is_none_or(|last| last != maximized);
        self.last_stage_size = stage_size;
        self.last_maximized = Some(maximized);
        if size_changed || maximized_changed {
            self.app.update(cx, |state, cx| state.fit_share_stage(cx));
        }
        let state = self.app.read(cx);
        if let Some((limit, original)) = self.pending_fit {
            if window.viewport_size() != original {
                self.pending_fit = None;
            } else if let Some(frame) = state.call.as_ref().and_then(|call| {
                call.pictures
                    .live(&calling::VideoKey::Screen, std::time::Instant::now())
            }) {
                self.pending_fit = None;
                let pixels = frame.size(0);
                let (w, h) = crate::call::contain_size(
                    limit,
                    (pixels.width.0 as f32, pixels.height.0 as f32),
                );
                window.resize(size(px(w), px(h)));
            }
        }
        let view = v_flex()
            .id("share-pop-out")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .bg(theme::background())
            .window_corners(window, cx);
        on_share_view_keys(view, &self.app).children(render_stage(
            &self.app,
            state,
            StageMode::PopOut,
            gpui_kit::component::window_corner_radii(window, cx),
        ))
    }
}

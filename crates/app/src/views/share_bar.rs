use crate::i18n::tr;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, tooltip::Tooltip};
use gpui_kit::*;
#[cfg(target_os = "linux")]
use std::{cell::Cell, rc::Rc};

use super::call_view::{camera_button, mute_button, round_control};
use crate::app_state::AppState;
use crate::call::CallWindows;
use crate::theme;
use crate::window_corners::WindowCorners as _;

const BUTTON_SIZE: f32 = 26.;
const BAR_RADIUS: f32 = 10.;
const HANDLE_RADIUS: f32 = 3.;
const STOP_HEIGHT: f32 = 26.;
#[cfg(target_os = "linux")]
const BAR_BORDER: i32 = 1;
#[cfg(target_os = "linux")]
const DRAG_STEP: std::time::Duration = std::time::Duration::from_millis(16);

pub struct ShareBarView {
    windows: Entity<CallWindows>,
    app: Entity<AppState>,
    #[cfg(target_os = "linux")]
    inset_measured: Rc<Cell<bool>>,
    _windows_subscription: Subscription,
    _app_subscription: Subscription,
}

impl ShareBarView {
    pub fn new(windows: Entity<CallWindows>, cx: &mut Context<Self>) -> Self {
        let app = windows.read(cx).app().clone();
        let windows_subscription = cx.observe(&windows, |_, _, cx| cx.notify());
        let app_subscription = cx.observe(&app, |_, _, cx| cx.notify());
        ShareBarView {
            windows,
            app,
            #[cfg(target_os = "linux")]
            inset_measured: Rc::default(),
            _windows_subscription: windows_subscription,
            _app_subscription: app_subscription,
        }
    }
}

fn stop_button(app: &Entity<AppState>) -> Stateful<Div> {
    let app = app.clone();
    h_flex()
        .id("share-bar-stop")
        .h(px(STOP_HEIGHT))
        .px(px(10.))
        .flex_none()
        .items_center()
        .rounded_full()
        .bg(theme::red())
        .text_color(theme::white())
        .text_size(px(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
        .child(tr("calls.chrome.stop_sharing"))
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.stop_call_share(cx)))
}

fn sound_button(app: &Entity<AppState>, sound: bool) -> Stateful<Div> {
    let app = app.clone();
    let (glyph, background, foreground) = if sound {
        (IconName::Volume2, theme::accent(), theme::on_accent())
    } else {
        (IconName::VolumeOff, theme::surface(), theme::text())
    };
    round_control("share-bar-sound", glyph, background, foreground)
        .size(px(BUTTON_SIZE))
        .tooltip(|window, cx| {
            Tooltip::new(tr("calls.chrome.include_computer_sound")).build(window, cx)
        })
        .on_click(move |_, _, cx| {
            app.update(cx, |state, cx| state.set_call_share_sound(!sound, cx))
        })
}

fn pin_button(windows: &Entity<CallWindows>, pinned: bool) -> Stateful<Div> {
    let windows = windows.clone();
    let (glyph, background, foreground) = if pinned {
        (IconName::PinOff, theme::accent(), theme::on_accent())
    } else {
        (IconName::Pin, theme::surface(), theme::text())
    };
    round_control("share-bar-pin", glyph, background, foreground)
        .size(px(BUTTON_SIZE))
        .tooltip(move |window, cx| {
            Tooltip::new(if pinned {
                tr("share_bar.unpin")
            } else {
                tr("share_bar.keep_visible")
            })
            .build(window, cx)
        })
        .on_click(move |_, _, cx| windows.update(cx, |windows, cx| windows.toggle_pin(cx)))
}

/// Where the window has a rounded client-side frame (Linux), the bar takes its corners: the
/// frame clips square, so other corners would poke out of it and fray the red outline.
fn bar_corners(window: &Window, cx: &App) -> Option<Corners<Pixels>> {
    let corners = gpui_kit::component::window_corner_radii(window, cx);
    (corners.top_left > px(0.) || corners.bottom_left > px(0.)).then_some(corners)
}

/// Flush against the top of the screen, as the bar opens: only the bottom is rounded.
fn bottom_corners(radius: f32) -> Corners<Pixels> {
    Corners {
        top_left: px(0.),
        top_right: px(0.),
        bottom_left: px(radius),
        bottom_right: px(radius),
    }
}

/// Drags the bar from its grip. On X11 the bar is an override-redirect popup that window
/// managers will not move, so the app follows the pointer itself until the button is up.
/// Elsewhere the grip is a caption the platform moves.
fn start_bar_drag(windows: &Entity<CallWindows>, window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "linux")]
    if let Some(drag) = crate::notify::platform::x11_pointer_drag(window) {
        let generation = windows.update(cx, |windows, cx| windows.begin_bar_drag(true, cx));
        let windows = windows.clone();
        cx.spawn(async move |cx| {
            loop {
                // The share or the bar may be gone mid-drag: stop moving a closed window.
                let current =
                    windows.read_with(cx, |windows, _| windows.bar_drag_current(generation));
                if !current || !drag.step() {
                    break;
                }
                cx.background_executor().timer(DRAG_STEP).await;
            }
            let _ = windows.update(cx, |windows, _| windows.end_bar_drag(generation));
        })
        .detach();
        return;
    }
    windows.update(cx, |windows, cx| {
        windows.begin_bar_drag(false, cx);
    });
    window.start_window_move();
}

/// On Linux GPUI draws a client frame around the bar's content and grows the window for it,
/// which would push the visible bar off centre. Once the content's place in the window is
/// known, the window moves back by that inset and the bar's position is taken from the
/// visible bar.
#[cfg(target_os = "linux")]
fn measure_inset(windows: Entity<CallWindows>, measured: Rc<Cell<bool>>) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            if measured.get() {
                return;
            }
            // The probe sits inside the bar's 1 px border; the bar itself starts there.
            let inset = (
                f32::from(bounds.origin.x).round() as i32 - BAR_BORDER,
                f32::from(bounds.origin.y).round() as i32 - BAR_BORDER,
            );
            // The first frames can come before GPUI knows it draws the frame: wait for it.
            if inset.0 <= 0 && inset.1 <= 0 {
                return;
            }
            measured.set(true);
            let scale = window.scale_factor();
            crate::notify::platform::x11_move_window_by(
                window,
                -(inset.0 as f32 * scale).round() as i32,
                -(inset.1 as f32 * scale).round() as i32,
            );
            cx.defer(move |cx| windows.update(cx, |windows, _| windows.set_bar_inset(inset)));
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

impl ShareBarView {
    #[cfg(target_os = "linux")]
    fn inset_probe(&self) -> Option<impl IntoElement> {
        Some(measure_inset(
            self.windows.clone(),
            self.inset_measured.clone(),
        ))
    }

    #[cfg(not(target_os = "linux"))]
    fn inset_probe(&self) -> Option<Div> {
        None
    }
}

impl Render for ShareBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let corners = bar_corners(window, cx);
        let windows = self.windows.read(cx);
        let wake = self.windows.clone();
        let wake_on_move = move |_: &MouseMoveEvent, _: &mut Window, cx: &mut App| {
            wake.update(cx, |windows, cx| windows.wake_bar(cx))
        };
        if windows.bar_collapsed() {
            return div()
                .id("share-bar-handle")
                .size_full()
                .on_mouse_move(wake_on_move)
                .child(
                    div()
                        .size_full()
                        .corners(corners.unwrap_or(bottom_corners(HANDLE_RADIUS)))
                        .bg(theme::red()),
                )
                .into_any_element();
        }
        let text = windows.share_text();
        let pinned = windows.pinned();
        let state = self.app.read(cx);
        let Some(call) = state.call.as_ref() else {
            return div().into_any_element();
        };
        h_flex()
            .id("share-bar")
            .size_full()
            .px(px(10.))
            .gap(px(6.))
            .items_center()
            .corners(corners.unwrap_or(bottom_corners(BAR_RADIUS)))
            .bg(theme::surface_raised())
            .border_1()
            .border_color(theme::red())
            .text_color(theme::text())
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .on_mouse_move(wake_on_move)
            .child(
                // The status dot and label are the grip: drag them to move the bar.
                h_flex()
                    .id("share-bar-drag")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap(px(6.))
                    .items_center()
                    .window_control_area(WindowControlArea::Drag)
                    .on_mouse_down(MouseButton::Left, {
                        let windows = self.windows.clone();
                        move |_, window, cx| start_bar_drag(&windows, window, cx)
                    })
                    .child(
                        div()
                            .size(px(8.))
                            .flex_none()
                            .rounded_full()
                            .bg(theme::red()),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(text)),
            )
            .child(mute_button(
                &self.app,
                &call.model,
                "share-bar-mute",
                BUTTON_SIZE,
            ))
            .child(camera_button(&self.app, &call.model).size(px(BUTTON_SIZE)))
            .child(sound_button(&self.app, state.call_share_sound))
            .child(stop_button(&self.app))
            .child(pin_button(&self.windows, pinned))
            .children(self.inset_probe())
            .into_any_element()
    }
}

pub struct ShareBorderView;

impl Render for ShareBorderView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(theme::red())
    }
}

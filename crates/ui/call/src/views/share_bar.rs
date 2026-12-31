use crate::i18n::tr;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::actions::ToggleCallMute;
use super::call_view::{camera_button, mute_button, pause_label, round_control};
use super::call_window::call_action;
use super::shortcuts::{GoToShareBar, HangUpCall, ToggleCallCamera, ToggleCallShare};
use crate::app_state::AppState;
use crate::call::CallWindows;
use crate::theme;
use crate::window_corners::WindowCorners as _;

const BUTTON_SIZE: f32 = 26.;
const BAR_RADIUS: f32 = 10.;
const HANDLE_RADIUS: f32 = 3.;
const STOP_HEIGHT: f32 = 26.;
const RING_WIDTH: f32 = 2.;

pub struct ShareBarView {
    windows: Entity<CallWindows>,
    app: Entity<AppState>,
    /// The first button: the keyboard goes there when the bar gets it.
    first: FocusHandle,
    _subscriptions: [Subscription; 3],
}

impl ShareBarView {
    pub fn new(windows: Entity<CallWindows>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app = windows.read(cx).app().clone();
        let subscriptions = [
            cx.observe_in(&windows, window, |this, _, window, cx| {
                this.sync_focus(window, cx);
                cx.notify();
            }),
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, Self::sync_focus),
        ];
        ShareBarView {
            windows,
            app,
            first: cx.focus_handle().tab_stop(true),
            _subscriptions: subscriptions,
        }
    }

    fn sync_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_window_active();
        self.windows.update(cx, |windows, cx| {
            if !active && windows.bar_focused() {
                window.blur(cx);
                windows.bar_left(cx);
            } else if active && windows.take_bar_focus() {
                window.focus(&self.first, cx);
            }
        });
    }
}

/// Reachable with Tab. The ring is a shadow, so it moves nothing.
fn reachable(button: Stateful<Div>, focused_bar: bool) -> Stateful<Div> {
    button.tab_index(0).when(focused_bar, |button| {
        button.focus(|style| {
            style.shadow(vec![BoxShadow {
                color: theme::text().into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(RING_WIDTH),
                inset: false,
            }])
        })
    })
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
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
        .button_named(tr("calls.chrome.stop_sharing"))
        .child(tr("calls.chrome.stop_sharing"))
        .on_press(move |_, _, cx| app.update(cx, |state, cx| state.stop_call_share(cx)))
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
        .icon_button_named(tr("calls.chrome.include_computer_sound"))
        .aria_toggled(Toggled::from(sound))
        .on_press(move |_, _, cx| {
            app.update(cx, |state, cx| state.set_call_share_sound(!sound, cx))
        })
}

fn pause_button(app: &Entity<AppState>, paused: bool) -> Stateful<Div> {
    let app = app.clone();
    let (glyph, background, foreground) = if paused {
        (IconName::Play, theme::accent(), theme::on_accent())
    } else {
        (IconName::Pause, theme::surface(), theme::text())
    };
    round_control("share-bar-pause", glyph, background, foreground)
        .size(px(BUTTON_SIZE))
        .icon_button_named(pause_label(paused))
        .on_press(move |_, _, cx| app.update(cx, |state, cx| state.pause_call_share(!paused, cx)))
}

fn pin_button(windows: &Entity<CallWindows>, pinned: bool) -> Stateful<Div> {
    let windows = windows.clone();
    let (glyph, background, foreground) = if pinned {
        (IconName::PinOff, theme::accent(), theme::on_accent())
    } else {
        (IconName::Pin, theme::surface(), theme::text())
    };
    let label = if pinned {
        tr("share_bar.unpin")
    } else {
        tr("share_bar.keep_visible")
    };
    round_control("share-bar-pin", glyph, background, foreground)
        .size(px(BUTTON_SIZE))
        .icon_button_named(label)
        .on_press(move |_, _, cx| windows.update(cx, |windows, cx| windows.toggle_pin(cx)))
}

/// Where the window has a rounded client-side frame (Linux), the bar takes its corners: the
/// frame clips square, so other corners would poke out of it and fray the red outline.
fn bar_corners(window: &Window, cx: &App) -> Option<Corners<Pixels>> {
    let corners = gpui_kit::component::window_corner_radii(window, cx);
    let rounded = [
        corners.top_left,
        corners.top_right,
        corners.bottom_left,
        corners.bottom_right,
    ]
    .iter()
    .any(|radius| *radius > px(0.));
    rounded.then_some(corners)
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

/// The dot and the share text. On Wayland they drag the bar: the compositor places the window
/// where it likes, and only it can move it. X11 window managers do not move the popup bar.
fn grip(text: SharedString, draggable: bool) -> Stateful<Div> {
    let grip = h_flex()
        .id("share-bar-grip")
        .text_reading(text.clone())
        .flex_1()
        .min_w_0()
        .h_full()
        .gap(px(6.))
        .items_center()
        .child(
            div()
                .size(px(8.))
                .flex_none()
                .rounded_full()
                .bg(theme::red()),
        )
        .child(div().flex_1().min_w_0().truncate().child(text));
    if !draggable {
        return grip;
    }
    grip.cursor_grab()
        .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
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
        let running = windows.share_text();
        let pinned = windows.pinned();
        let ring = windows.bar_focused();
        let leave = self.windows.clone();
        let state = self.app.read(cx);
        let Some(call) = state.call.as_ref() else {
            return div().into_any_element();
        };
        let paused = call.model.share_paused;
        let text = if paused {
            tr("calls.chrome.sharing_paused")
        } else {
            running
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
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .on_mouse_move(wake_on_move)
            .on_action(call_action::<ToggleCallMute>(
                &self.app,
                AppState::toggle_call_mute,
            ))
            .on_action(call_action::<ToggleCallCamera>(
                &self.app,
                AppState::toggle_call_camera,
            ))
            .on_action(call_action::<ToggleCallShare>(
                &self.app,
                AppState::toggle_call_share,
            ))
            .on_action(call_action::<HangUpCall>(&self.app, AppState::leave_call))
            .on_action(call_action::<GoToShareBar>(
                &self.app,
                AppState::go_to_share_bar,
            ))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    leave.update(cx, |windows, cx| windows.leave_bar(cx));
                }
            })
            .child(grip(text.into(), cx.compositor_name() == "Wayland"))
            .child(
                reachable(
                    mute_button(&self.app, &call.model, "share-bar-mute", BUTTON_SIZE),
                    ring,
                )
                .track_focus(&self.first),
            )
            .children(
                [
                    camera_button(&self.app, &call.model).size(px(BUTTON_SIZE)),
                    sound_button(&self.app, state.call_share_sound),
                    pause_button(&self.app, paused),
                    stop_button(&self.app),
                    pin_button(&self.windows, pinned),
                ]
                .map(|button| reachable(button, ring)),
            )
            .into_any_element()
    }
}

pub struct ShareBorderView;

impl Render for ShareBorderView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(theme::red())
    }
}

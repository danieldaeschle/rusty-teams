//! The volume row under the speakers in the call's audio menu: a speaker icon that mutes and a
//! slider, as in Teams. It changes only what this computer plays, not the system volume.

use std::time::Duration;

use app_ui_kit::spoken::announcement;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::SpeakerLevel;
use crate::i18n::tr;
use crate::theme;

pub const SPEAKER_VOLUME_TAG: &str = "call-speaker-volume";
pub const SPEAKER_PERCENT_TAG: &str = "call-speaker-percent";
const ICON_SIZE: f32 = 16.;
const ICON_GAP: f32 = 12.;
const THUMB_RADIUS: f32 = 8.;
const PERCENT_WIDTH: f32 = 44.;
const PERCENT_HEIGHT: f32 = 24.;
const PERCENT_RADIUS: f32 = 6.;
/// Below this the icon shows one wave, as in Teams.
const QUIET: u8 = 50;
/// How far Left and Right change the volume, in percent.
const KEY_STEP: f32 = 5.;
/// How long the percentage stays after a key.
const PERCENT_TIME: Duration = Duration::from_millis(1500);

pub struct SpeakerVolume {
    app: Entity<AppState>,
    slider: Entity<SliderState>,
    hovered: bool,
    dragging: bool,
    /// Runs while the percentage stays after a key.
    changed_by_key: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl SpeakerVolume {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let volume = f32::from(app.read(cx).call_speaker().volume);
        let slider = cx.new(|_| SliderState::new().max(100.).step(1.).default_value(volume));
        let subscriptions = vec![
            cx.observe_in(&app, window, |this, app, window, cx| {
                let volume = f32::from(app.read(cx).call_speaker().volume);
                if this.slider.read(cx).value().end() != volume {
                    this.slider
                        .update(cx, |slider, cx| slider.set_value(volume, window, cx));
                }
                cx.notify();
            }),
            cx.subscribe(&slider, |this, _, event: &SliderEvent, cx| {
                this.dragging = matches!(event, SliderEvent::Change(_));
                cx.notify();
                let SliderEvent::Change(value) = event else {
                    return;
                };
                let level = SpeakerLevel::at(value.end().round() as u8);
                this.app
                    .update(cx, |state, cx| state.set_call_speaker(level, cx));
            }),
        ];
        SpeakerVolume {
            app,
            slider,
            hovered: false,
            dragging: false,
            changed_by_key: None,
            _subscriptions: subscriptions,
        }
    }

    /// Left and Right in the menu, which keeps the keyboard.
    fn change_by_key(&mut self, direction: f32, cx: &mut Context<Self>) {
        self.slider.update(cx, |slider, cx| {
            slider.step_by(direction * KEY_STEP, cx);
        });
        self.changed_by_key = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PERCENT_TIME).await;
            this.update(cx, |this, cx| {
                this.changed_by_key = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }
}

impl Render for SpeakerVolume {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let level = self.app.read(cx).call_speaker();
        let glyph = match level {
            SpeakerLevel { muted: true, .. } => IconName::VolumeOff,
            SpeakerLevel { volume: 0, .. } => IconName::Volume,
            SpeakerLevel { volume, .. } if volume < QUIET => IconName::Volume1,
            _ => IconName::Volume2,
        };
        let hint = tr(if level.muted {
            "calls.chrome.unmute_speaker"
        } else {
            "calls.chrome.mute_speaker"
        });
        let by_key = self.changed_by_key.is_some();
        h_flex()
            .debug_selector(|| SPEAKER_VOLUME_TAG.into())
            .w_full()
            .items_center()
            .gap(px(ICON_GAP))
            .child(
                div()
                    .id("call-speaker-mute")
                    .flex_none()
                    .child(icon(glyph, ICON_SIZE, theme::text_muted()))
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx)),
            )
            .child(
                div()
                    .id("call-speaker-slider")
                    .relative()
                    .flex_1()
                    // Room for half the thumb at full volume.
                    .mr(px(THUMB_RADIUS))
                    .min_w_0()
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.hovered = *hovered;
                        cx.notify();
                    }))
                    // The focus stays in the menu, or it would close.
                    .capture_any_mouse_down(|_, window, _| window.prevent_default())
                    // A click on the slider is not a click on the row, which mutes.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Slider::new(&self.slider)
                            .tab_stop(false)
                            .accessibility_label(tr("calls.chrome.speaker")),
                    )
                    .when(self.hovered || self.dragging || by_key, |slider| {
                        slider.child(percent_bubble(level.volume))
                    })
                    .when(by_key, |slider| {
                        slider.child(announcement("call-speaker-said", percent(level.volume)))
                    }),
            )
    }
}

/// The volume above the thumb, as in Teams.
fn percent_bubble(volume: u8) -> impl IntoElement {
    h_flex()
        .debug_selector(|| SPEAKER_PERCENT_TAG.into())
        .absolute()
        .bottom_full()
        .left(relative(f32::from(volume) / 100.))
        .ml(px(-PERCENT_WIDTH / 2.))
        .w(px(PERCENT_WIDTH))
        .h(px(PERCENT_HEIGHT))
        .justify_center()
        .rounded(px(PERCENT_RADIUS))
        .bg(theme::border_strong())
        .text_size(theme::text_caption())
        .text_color(theme::text())
        .child(percent(volume))
}

fn percent(volume: u8) -> String {
    format!("{volume} %")
}

pub fn speaker_volume_item(app: &Entity<AppState>, volume: Entity<SpeakerVolume>) -> PopupMenuItem {
    let (shown, app) = (app.clone(), app.clone());
    let changed = volume.clone();
    PopupMenuItem::element(move |_, _| volume.clone())
        .on_side_keys(move |direction, _, cx| {
            changed.update(cx, |volume, cx| volume.change_by_key(direction, cx));
        })
        .aria_label(tr("calls.chrome.mute_speaker"))
        .toggled_when(move |cx| shown.read(cx).call_speaker().heard() == 0)
        .keep_open(true)
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.toggle_call_speaker(cx)))
}

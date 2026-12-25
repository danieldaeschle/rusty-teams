//! The volume row under the speakers in the call's audio menu: a speaker icon that mutes and a
//! slider, as in Teams. It changes only what this computer plays, not the system volume.

use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::SpeakerLevel;
use crate::i18n::tr;
use crate::theme;

pub const SPEAKER_VOLUME_TAG: &str = "call-speaker-volume";
const ICON_SIZE: f32 = 16.;
const ICON_GAP: f32 = 12.;
const PERCENT_WIDTH: f32 = 40.;

pub struct SpeakerVolume {
    app: Entity<AppState>,
    slider: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl SpeakerVolume {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let volume = f32::from(app.read(cx).call_speaker.volume);
        let slider = cx.new(|_| SliderState::new().max(100.).step(1.).default_value(volume));
        let subscriptions = vec![
            cx.observe_in(&app, window, |this, app, window, cx| {
                let volume = f32::from(app.read(cx).call_speaker.volume);
                if this.slider.read(cx).value().end() != volume {
                    this.slider
                        .update(cx, |slider, cx| slider.set_value(volume, window, cx));
                }
                cx.notify();
            }),
            cx.subscribe(&slider, |this, _, event: &SliderEvent, cx| {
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
            _subscriptions: subscriptions,
        }
    }
}

impl Render for SpeakerVolume {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let level = self.app.read(cx).call_speaker;
        let glyph = if level.heard() == 0 {
            IconName::VolumeOff
        } else {
            IconName::Volume2
        };
        h_flex()
            .debug_selector(|| SPEAKER_VOLUME_TAG.into())
            .w_full()
            .items_center()
            .gap(px(ICON_GAP))
            .child(icon(glyph, ICON_SIZE, theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // The focus stays in the menu, or it would close.
                    .capture_any_mouse_down(|_, window, _| window.prevent_default())
                    // A click on the slider is not a click on the row, which mutes.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Slider::new(&self.slider)),
            )
            .child(
                div()
                    .w(px(PERCENT_WIDTH))
                    .flex_none()
                    .text_align(TextAlign::Right)
                    .text_color(theme::text_muted())
                    .child(format!("{} %", level.heard())),
            )
    }
}

pub fn speaker_volume_item(app: &Entity<AppState>, volume: Entity<SpeakerVolume>) -> PopupMenuItem {
    let (shown, app) = (app.clone(), app.clone());
    PopupMenuItem::element(move |_, _| volume.clone())
        .aria_label(tr("calls.chrome.mute_speaker"))
        .toggled_when(move |cx| shown.read(cx).call_speaker.heard() == 0)
        .keep_open(true)
        .on_click(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.set_call_speaker(state.call_speaker.toggled(), cx)
            })
        })
}

//! The microphone level row under the microphones in the call's microphone
//! menu: a microphone icon and 17 pills that light with the own level, as in
//! the Teams desktop client. It shows the level only: not focusable, not
//! clickable.

use app_call_model::mic_meter::SEGMENTS;
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::PopupMenuItem;
use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::*;

use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

pub const MIC_LEVEL_TAG: &str = "call-mic-level";
const PILL_WIDTH: f32 = 6.;
const PILL_HEIGHT: f32 = 18.;
const PILL_RADIUS: f32 = 3.;
const PILL_GAP: f32 = 5.;
const ICON_SIZE: f32 = 16.;
const ICON_GAP: f32 = 12.;

/// Redraws when a segment lights or goes dark (the app's mic level signal)
/// and on app changes such as mute; not on every level tick.
pub struct MicLevelMeter {
    app: Entity<AppState>,
    _subscriptions: Vec<Subscription>,
}

impl MicLevelMeter {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let level = app.update(cx, |state, cx| state.call_mic_level_signal(cx));
        let subscriptions = vec![
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.observe(&level, |_, _, cx| cx.notify()),
        ];
        MicLevelMeter {
            app,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for MicLevelMeter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lit = self
            .app
            .read(cx)
            .call
            .as_ref()
            .map_or(0, |call| call.model.mic_level);
        level_row(lit, cx)
    }
}

fn level_row(lit: u8, cx: &App) -> impl IntoElement {
    let on = cx.theme().tokens.primary;
    let off = cx.theme().tokens.switch;
    h_flex()
        .debug_selector(|| MIC_LEVEL_TAG.into())
        .items_center()
        .gap(px(ICON_GAP))
        .child(icon(IconName::Mic, ICON_SIZE, theme::text_muted()))
        .child(
            h_flex()
                .items_center()
                .gap(px(PILL_GAP))
                .children((0..SEGMENTS).map(|index| {
                    div()
                        .flex_none()
                        .w(px(PILL_WIDTH))
                        .h(px(PILL_HEIGHT))
                        .rounded(px(PILL_RADIUS))
                        .bg(if index < lit { on } else { off })
                })),
        )
}

/// The menu row. Disabled, so arrow keys and Enter pass over it and a click
/// does nothing; its pills set their own colours, so the dimmed text colour
/// of a disabled row does not show. The row has no text, so it carries its
/// accessible name itself.
pub fn mic_level_item(meter: Entity<MicLevelMeter>) -> PopupMenuItem {
    PopupMenuItem::element(move |_, _| meter.clone())
        .aria_label(tr("calls.chrome.mic_level"))
        .disabled(true)
}

//! The colored lines above the stage of a call. Where the buttons don't fit beside the text, in a
//! small window, beside a wide chat or in another language, they go on in the next line.

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::SpokenControl as _;
use calling::MeetingRole;
use gpui_kit::component::button::Button;
use gpui_kit::component::h_flex;
use gpui_kit::*;

use super::call_health::dark_text;
use super::call_organizer::pill;
use super::call_record::open_captions_settings;
use super::confirm_meeting_action::{MeetingAction, confirm_meeting_action};
use super::rename_self::RENAME_LEARN_MORE;
use super::widgets::symbol;
use crate::app_state::AppState;
use crate::call::{CallModel, RenameNews};
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const SPEAKER_BANNER_TAG: &str = "call-speaker-banner";
pub const SPOTLIGHT_STARTED_TAG: &str = "call-spotlight-started";
pub const SPOTLIGHT_ENDED_TAG: &str = "call-spotlight-ended";
pub const ROLE_BANNER_TAG: &str = "call-role-banner";
const HEIGHT: f32 = 40.;
/// Only counts once the banner has several lines.
const PADDING_Y: f32 = 4.;
const LINE_GAP: f32 = 4.;
const BUTTON_GAP: f32 = 12.;

pub(super) fn call_banner(
    id: &'static str,
    background: impl Into<Hsla>,
    text: impl Into<Hsla>,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .min_h(px(HEIGHT))
        .flex_none()
        .flex_wrap()
        .px(px(20.))
        .py(px(PADDING_Y))
        .gap_x(px(BUTTON_GAP))
        .gap_y(px(LINE_GAP))
        .items_center()
        .justify_center()
        .bg(background.into())
        .text_color(text.into())
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
}

/// The sentence of a banner, on two lines at most so that the stage keeps its place.
pub(super) fn banner_text(text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    div()
        .id("text")
        .text_reading(text.clone())
        .min_w_0()
        .text_center()
        .line_clamp(2)
        .text_ellipsis()
        .child(text)
}

/// Buttons that go to the next line together.
pub(super) fn banner_buttons() -> Div {
    h_flex()
        .min_w_0()
        .flex_wrap()
        .gap_x(px(BUTTON_GAP))
        .gap_y(px(LINE_GAP))
        .items_center()
        .justify_center()
}

pub(super) fn close_button(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .rounded_full()
        .tab_stop_with_ring_inside()
        .button_named(tr("common.close"))
        .size(px(24.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|button| button.bg(dark_text().opacity(0.12)))
        .child(symbol("close", 16., dark_text()))
}

pub(super) fn meeting_end_banner(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let app = app.clone();
    model.end_alert.is_shown().then(|| {
        call_banner("call-end-banner", theme::amber(), dark_text())
            .child(banner_text(tr("calls.chrome.five_minutes_left")))
            .child(close_button("call-end-close").on_press(move |_, _, cx| {
                app.update(cx, |state, cx| state.close_meeting_end_alert(cx))
            }))
            .into_any_element()
    })
}

/// The recorder hears another language than the one it writes.
pub(super) fn language_banner(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let heard = model.heard_language.filter(|_| model.transcribing)?;
    let (_, name, _) = calling::SPOKEN_LANGUAGES
        .iter()
        .find(|(tag, ..)| *tag == heard)?;
    let (change, choose, close) = (app.clone(), app.clone(), app.clone());
    let text = format!(
        "{} - {}",
        tr("calls.record.language_may_be_wrong"),
        tr_with(
            "calls.record.change_language_for_all",
            &[("language", name)]
        )
    );
    Some(
        call_banner("call-language-banner", theme::amber(), dark_text())
            .child(banner_text(text))
            .child(
                banner_buttons()
                    .child(
                        pill(
                            "call-language-choose",
                            tr("calls.record.select_language"),
                            false,
                        )
                        .on_press(move |_, window, cx| open_captions_settings(&choose, window, cx)),
                    )
                    .child(
                        pill(
                            "call-language-change",
                            tr("calls.record.confirm_language"),
                            true,
                        )
                        .on_press(move |_, _, cx| {
                            change.update(cx, |state, cx| {
                                state.choose_call_caption_language(heard, cx)
                            })
                        }),
                    )
                    .child(
                        close_button("call-language-close").on_press(move |_, _, cx| {
                            close.update(cx, |state, cx| state.close_call_language_alert(cx))
                        }),
                    ),
            )
            .into_any_element(),
    )
}

/// The key mutes with the audio menu closed, so the call says why it is silent.
pub(super) fn speaker_banner(app: &Entity<AppState>, state: &AppState) -> Option<AnyElement> {
    let app = app.clone();
    state.call_speaker().muted.then(|| {
        call_banner(
            "call-speaker-banner",
            theme::surface_raised(),
            theme::text(),
        )
        .debug_selector(|| SPEAKER_BANNER_TAG.into())
        .child(banner_text(tr("calls.chrome.speakers_muted")))
        .child(
            Button::new("call-speaker-unmute")
                .label(tr("calls.chrome.unmute_speaker"))
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| state.toggle_call_speaker(cx))
                }),
        )
        .into_any_element()
    })
}

pub(super) fn spotlight_banner(model: &CallModel) -> Option<AnyElement> {
    model.spotlight_alert.shown().map(|started| {
        let (tag, text) = if started {
            (SPOTLIGHT_STARTED_TAG, "calls.chrome.spotlighted")
        } else {
            (SPOTLIGHT_ENDED_TAG, "calls.chrome.no_longer_spotlighted")
        };
        call_banner(
            "call-spotlight-banner",
            theme::surface_raised(),
            theme::text(),
        )
        .debug_selector(|| tag.into())
        .child(banner_text(tr(text)))
        .into_any_element()
    })
}

pub(super) fn green_room_banner(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    if !model.can_start_meeting() {
        return None;
    }
    let starting = model.green_room.is_starting();
    let app = app.clone();
    let start = pill("call-start-meeting", tr("calls.chrome.start_meeting"), true);
    // It stays while the server answers, so the keyboard does not lose its place.
    let start = if starting {
        start.opacity(0.5).on_press_nothing()
    } else {
        start.on_press(move |_, window, cx| {
            confirm_meeting_action(&app, MeetingAction::Start, window, cx);
        })
    };
    let text = if starting {
        "calls.chrome.starting_meeting"
    } else {
        "calls.chrome.green_room"
    };
    let banner = call_banner("call-green-room-banner", theme::amber(), dark_text())
        .child(banner_text(tr(text)).aria_live_polite())
        .child(banner_buttons().child(start));
    Some(banner.into_any_element())
}

pub(super) fn role_banner(model: &CallModel) -> Option<AnyElement> {
    let text = match model.role_alert.shown()? {
        MeetingRole::Organizer => "calls.notice.role_organizer",
        MeetingRole::Presenter => "calls.notice.role_presenter",
        MeetingRole::Attendee => "calls.notice.role_attendee",
    };
    let banner = call_banner(ROLE_BANNER_TAG, theme::surface_raised(), theme::text())
        .debug_selector(|| ROLE_BANNER_TAG.into())
        .child(banner_text(tr(text)));
    Some(banner.into_any_element())
}

pub(super) fn rename_banner(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let (title, note) = match model.rename_alert.shown()? {
        RenameNews::Allowed => (
            "calls.organizer.rename_allowed",
            "calls.organizer.rename_allowed_note",
        ),
        RenameNews::Used => (
            "calls.organizer.renamed_someone",
            "calls.organizer.renamed_someone_note",
        ),
    };
    let app = app.clone();
    let banner = call_banner("call-rename-banner", theme::amber(), dark_text())
        .child(banner_text(format!("{} - {}", tr(title), tr(note))))
        .child(
            banner_buttons()
                .child(
                    pill(
                        "call-rename-learn-more",
                        tr("calls.organizer.rename_learn_more"),
                        false,
                    )
                    .on_press(|_, _, cx| {
                        app_ui_kit::render::hooks::open_link(RENAME_LEARN_MORE, cx)
                    }),
                )
                .child(close_button("call-rename-close").on_press(move |_, _, cx| {
                    app.update(cx, |state, cx| state.close_call_rename_alert(cx))
                })),
        );
    Some(banner.into_any_element())
}

pub(super) fn lower_hand_banner(app: &Entity<AppState>, model: &CallModel) -> Option<AnyElement> {
    let app = app.clone();
    model.hand_alert.is_shown().then(|| {
        call_banner("call-hand-banner", theme::surface_raised(), theme::text())
            .child(banner_text(format!(
                "{} - {}",
                tr("calls.chrome.hand_goes_down"),
                tr("calls.chrome.you_spoke")
            )))
            .child(
                Button::new("call-keep-hand")
                    .label(tr("calls.chrome.keep_hand"))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.keep_call_hand_raised(cx))
                    }),
            )
            .into_any_element()
    })
}

use app_ui_kit::spoken::SpokenControl as _;
use chatsvc::busy_on_busy::BusyOnBusy;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::notifications::preview_button;
use crate::app_state::AppState;
use crate::call::{CaptionAttribution, SecondCall};
use crate::i18n::tr;
use crate::notify::NotificationCenter;
use crate::notify::sounds::{Ringtone, RingtoneCallType};
use crate::theme;
use crate::views::settings_rows::{
    Choice, Detail, caption, control_group, control_row, locked_toggle_row, note_row, select,
    text_button, toggle_row,
};

pub fn render(center: &Entity<NotificationCenter>, app: &Entity<AppState>, cx: &App) -> Div {
    let ringtones = center.read(cx).settings().sounds.ringtones;
    let rows = RingtoneCallType::ALL
        .into_iter()
        .filter(|call_type| {
            *call_type == RingtoneCallType::Regular || ringtones.get(*call_type) != Ringtone::Ring
        })
        .map(|call_type| ringtone_row(center, call_type, ringtones.get(call_type), cx));
    let state = app.read(cx);
    let show_captions = state.can_configure_caption_attribution();
    let attribution = state.caption_attribution;
    let read_only = state.mode.read_only;
    let connected = state.call_launcher.is_some() || state.mode.demo;
    v_flex()
        .w_full()
        .child(caption(tr("settings.caption.ringtones")))
        .children(rows)
        .when_some(second_call_row(app, cx), |column, row| {
            column
                .child(caption(tr("settings.caption.call_handling")))
                .child(row)
        })
        .when(show_captions, |column| {
            column
                .child(caption(tr("settings.caption.captions")))
                .child(caption_attribution_row(
                    app,
                    attribution,
                    read_only,
                    connected,
                ))
        })
}

fn second_call_row(app: &Entity<AppState>, cx: &App) -> Option<Stateful<Div>> {
    let state = app.read(cx);
    let SecondCall::Known { choice, saving } = state.second_call else {
        return None;
    };
    let choices = BusyOnBusy::ALL
        .into_iter()
        .map(|option| {
            let app = app.clone();
            Choice::new(second_call_label(option), option == choice, move |cx| {
                app.update(cx, |state, cx| state.set_second_call(option, cx))
            })
        })
        .collect();
    Some(control_row(
        tr("settings.calls.second_call"),
        "",
        select(
            "settings-second-call",
            second_call_label(choice),
            saving || state.mode.read_only,
            choices,
        ),
    ))
}

fn second_call_label(choice: BusyOnBusy) -> String {
    tr(match choice {
        BusyOnBusy::PlayBusySignal => "settings.calls.second_call_busy",
        BusyOnBusy::RingUser => "settings.calls.second_call_ring",
        BusyOnBusy::RedirectAsUnansweredCall => "settings.calls.second_call_redirect",
    })
}

fn caption_attribution_row(
    app: &Entity<AppState>,
    attribution: CaptionAttribution,
    read_only: bool,
    connected: bool,
) -> AnyElement {
    let title = tr("settings.calls.identify_me_in_captions");
    match attribution {
        CaptionAttribution::Known {
            identify_me,
            saving,
        } => {
            let detail = tr("settings.calls.identify_me_in_captions_detail");
            if saving || read_only {
                locked_toggle_row(
                    "settings-caption-attribution",
                    title,
                    detail,
                    theme::text_muted(),
                    identify_me,
                )
                .opacity(0.5)
                .into_any_element()
            } else {
                let app = app.clone();
                toggle_row(
                    "settings-caption-attribution",
                    title,
                    detail,
                    theme::text_muted(),
                    identify_me,
                )
                .on_press(move |_, _, cx| {
                    app.update(cx, |state, cx| {
                        state.set_caption_attribution(!identify_me, cx)
                    })
                })
                .into_any_element()
            }
        }
        CaptionAttribution::Loading => {
            note_row(title, tr("settings.calls.identify_me_loading")).into_any_element()
        }
        CaptionAttribution::Unknown if connected => {
            note_row(title, tr("settings.calls.identify_me_loading")).into_any_element()
        }
        CaptionAttribution::Unknown
        | CaptionAttribution::Unavailable
        | CaptionAttribution::LockedByPolicy => {
            let retry_app = app.clone();
            control_row(
                title,
                Detail::news(tr("settings.calls.identify_me_unavailable")),
                text_button("settings-caption-attribution-retry", tr("common.retry")).on_press(
                    move |_, _, cx| {
                        retry_app.update(cx, |state, cx| state.refresh_caption_attribution(cx))
                    },
                ),
            )
            .into_any_element()
        }
    }
}

fn ringtone_row(
    center: &Entity<NotificationCenter>,
    call_type: RingtoneCallType,
    current: Ringtone,
    cx: &App,
) -> Stateful<Div> {
    let (id, preview_id) = ringtone_ids(call_type);
    let choices = Ringtone::ALL
        .iter()
        .map(|ringtone| {
            let (center, ringtone) = (center.clone(), *ringtone);
            Choice::new(ringtone_label(ringtone), ringtone == current, move |cx| {
                center.update(cx, |center, cx| {
                    center.update_settings(cx, |settings| {
                        settings.sounds.ringtones.set(call_type, ringtone)
                    });
                    center.preview_sound(preview_id, ringtone.file_name(), cx);
                })
            })
        })
        .collect();
    control_row(
        call_type_label(call_type),
        "",
        control_group()
            .child(select(id, ringtone_label(current), false, choices))
            .child(preview_button(center, preview_id, current.file_name(), cx)),
    )
}

fn ringtone_ids(call_type: RingtoneCallType) -> (&'static str, &'static str) {
    match call_type {
        RingtoneCallType::Regular => ("ringtone-regular", "ringtone-regular-preview"),
        RingtoneCallType::CallGroup => ("ringtone-call-group", "ringtone-call-group-preview"),
        RingtoneCallType::CallQueue => ("ringtone-call-queue", "ringtone-call-queue-preview"),
        RingtoneCallType::Delegate => ("ringtone-delegate", "ringtone-delegate-preview"),
    }
}

fn ringtone_label(ringtone: Ringtone) -> String {
    match ringtone {
        Ringtone::Ring => tr("settings.sound_choice.default"),
        other => other.label().to_owned(),
    }
}

fn call_type_label(call_type: RingtoneCallType) -> String {
    tr(match call_type {
        RingtoneCallType::Regular => "settings.ringtone_type.regular",
        RingtoneCallType::CallGroup => "settings.ringtone_type.call_group",
        RingtoneCallType::CallQueue => "settings.ringtone_type.call_queue",
        RingtoneCallType::Delegate => "settings.ringtone_type.delegate",
    })
}

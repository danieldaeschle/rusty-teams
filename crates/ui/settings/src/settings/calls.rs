use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::call::CaptionAttribution;
use crate::i18n::tr;
use crate::notify::NotificationCenter;
use crate::notify::sounds::{Ringtone, RingtoneCallType};
use crate::theme;
use crate::views::settings_rows::{
    Choice, caption, control_group, control_row, locked_toggle_row, row, select, text_button,
    titled, toggle_row,
};

pub fn render(center: &Entity<NotificationCenter>, app: &Entity<AppState>, cx: &App) -> Div {
    let ringtones = center.read(cx).settings().sounds.ringtones;
    let rows = RingtoneCallType::ALL
        .into_iter()
        .filter(|call_type| {
            *call_type == RingtoneCallType::Regular || ringtones.get(*call_type) != Ringtone::Ring
        })
        .map(|call_type| ringtone_row(center, call_type, ringtones.get(call_type)));
    let state = app.read(cx);
    let show_captions = state.can_configure_caption_attribution();
    let attribution = state.caption_attribution;
    let read_only = state.mode.read_only;
    let connected = state.call_launcher.is_some() || state.mode.demo;
    v_flex()
        .w_full()
        .child(caption(tr("settings.caption.ringtones")))
        .children(rows)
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
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| {
                        state.set_caption_attribution(!identify_me, cx)
                    })
                })
                .into_any_element()
            }
        }
        CaptionAttribution::Loading => row()
            .child(titled(
                title,
                tr("settings.calls.identify_me_loading"),
                theme::text_muted(),
            ))
            .into_any_element(),
        CaptionAttribution::Unknown if connected => row()
            .child(titled(
                title,
                tr("settings.calls.identify_me_loading"),
                theme::text_muted(),
            ))
            .into_any_element(),
        CaptionAttribution::Unknown
        | CaptionAttribution::Unavailable
        | CaptionAttribution::LockedByPolicy => {
            let retry_app = app.clone();
            control_row(
                title,
                tr("settings.calls.identify_me_unavailable"),
                text_button("settings-caption-attribution-retry", tr("common.retry")).on_click(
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
) -> Div {
    let choices = Ringtone::ALL
        .iter()
        .map(|ringtone| {
            let (center, ringtone) = (center.clone(), *ringtone);
            Choice::new(ringtone_label(ringtone), ringtone == current, move |cx| {
                center.update(cx, |center, cx| {
                    center.update_settings(cx, |settings| {
                        settings.sounds.ringtones.set(call_type, ringtone)
                    });
                    center.preview_sound(ringtone.file_name(), cx);
                })
            })
        })
        .collect();
    let (id, preview_id) = ringtone_ids(call_type);
    let preview_center = center.clone();
    control_row(
        call_type_label(call_type),
        "",
        control_group()
            .child(select(id, ringtone_label(current), false, choices))
            .child(
                text_button(preview_id, tr("common.preview")).on_click(move |_, _, cx| {
                    preview_center.update(cx, |center, cx| {
                        center.preview_sound(current.file_name(), cx)
                    })
                }),
            ),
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

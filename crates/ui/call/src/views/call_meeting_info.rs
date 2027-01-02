use app_ui_kit::copied::CopyButton;
use app_ui_kit::key_stops::with_stops_in_view;
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_view::side_panel;
use super::scroll_edge::with_top_edge;
use crate::app_state::AppState;
use crate::call::meeting_info::format_meeting_id;
use crate::call::{ActiveCall, CallKind, MeetingInfo};
use crate::i18n::{tr, tr_with};
use crate::theme;

const COPY_JOIN_INFO: &str = "call-meeting-info-copy";
const MEETING_INFO_SCROLL_DIVIDER: &str = "shell/islands/main/call-meeting-info/divider";

pub fn meeting_info_panel(app: &Entity<AppState>, call: &ActiveCall) -> Option<AnyElement> {
    if !call.meeting_info_open || call.model.kind != CallKind::Meeting {
        return None;
    }
    let info = &call.meeting_info;
    let copy_text = info.copy_text();
    let copy = copy_text.map(|text| CopyButton::new(COPY_JOIN_INFO, text));
    let news = copy.as_ref().and_then(CopyButton::news);
    let copy_button = copy.map(|copy| {
        let copied = copy.is_copied();
        Button::new(COPY_JOIN_INFO)
            .primary()
            .accessibility_label(tr("calendar.view.copy_join_info"))
            .w_full()
            .icon(if copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .label(if copied {
                tr("calls.meeting_info.copied")
            } else {
                tr("calendar.view.copy_join_info")
            })
            .on_click(move |_, _, cx| {
                copy.copy(cx);
            })
    });

    let meeting_id = meeting_id_card(info);
    let dial_in = dial_in_card(info);
    let no_join_details = copy_button.is_none() && meeting_id.is_none() && dial_in.is_none();
    let schedule_line = format_schedule(info);
    let details = v_flex()
        .w_full()
        .min_w_0()
        .px(px(20.))
        .pt(px(8.))
        .pb(px(16.))
        .gap(px(14.))
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .gap(px(4.))
                .child(
                    read_heading("title", call.model.title.clone())
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_heading())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong()),
                )
                .children(schedule_line.map(|line| detail_line("time", line)))
                .children(info.organizer.as_ref().map(|organizer| {
                    let name = [("name", organizer.as_str())];
                    let line = tr_with("calls.meeting_info.organizer", &name);
                    detail_line("organizer", line)
                }))
                .children(
                    info.location
                        .as_ref()
                        .map(|location| detail_line("location", location.clone())),
                ),
        )
        .children(copy_button)
        .children(news)
        .children(meeting_id)
        .children(dial_in)
        .when(no_join_details, |column| {
            column.child(
                read_text("no-details", tr("calls.meeting_info.no_details"))
                    .min_w_0()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted()),
            )
        });

    let body = div()
        .id("call-meeting-info-body")
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .overflow_y_scrollbar()
        .track_scroll(&call.meeting_info_scroll)
        .child(with_stops_in_view(
            "call-meeting-info-stops",
            &call.meeting_info_scroll,
            details,
        ));

    let close_app = app.clone();
    Some(
        side_panel(
            "call-meeting-info-panel",
            tr("calls.meeting_info.title"),
            tr("calls.meeting_info.close"),
            move |cx| close_app.update(cx, |state, cx| state.toggle_call_meeting_info(cx)),
            with_top_edge(body, &call.meeting_info_scroll, MEETING_INFO_SCROLL_DIVIDER),
        )
        .debug_selector(|| "shell/islands/main/call-meeting-info".into())
        .into_any_element(),
    )
}

fn format_schedule(info: &MeetingInfo) -> Option<String> {
    let (start, end) = (info.start?, info.end?);
    if let Some(first_day) = info.all_day {
        let day = app_base::format::weekday_date_label(first_day);
        return Some(format!("{day} · {}", tr("calendar.peek.all_day")));
    }
    let local_start = start.with_timezone(&chrono::Local);
    let local_end = end.with_timezone(&chrono::Local);
    let day = app_base::format::weekday_date_label(local_start.date_naive());
    Some(format!(
        "{day} · {} - {}",
        app_base::format::clock_label(&local_start),
        app_base::format::clock_label(&local_end)
    ))
}

fn detail_line(id: &'static str, text: String) -> Stateful<Div> {
    read_text(id, text)
        .min_w_0()
        .truncate()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
}

fn section_card(title: String) -> Div {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .p(px(12.))
        .gap(px(10.))
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .child(
            read_heading(title.clone(), title)
                .min_w_0()
                .truncate()
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted()),
        )
}

fn copyable_field(
    id: &'static str,
    label: String,
    value: String,
    clipboard_value: String,
) -> Stateful<Div> {
    let copy = CopyButton::new(id, clipboard_value);
    let news = copy.news();
    let copy_label = joined([tr("common.copy"), label.clone()]);
    h_flex()
        .id(SharedString::from(format!("{id}-row")))
        .w_full()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .child(
            v_flex()
                .id("value")
                .text_reading(counted(&label, &value))
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(label),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_strong())
                        .child(value),
                ),
        )
        .child(
            Button::new(id)
                .ghost()
                .compact()
                .icon(if copy.is_copied() {
                    IconName::Check
                } else {
                    IconName::Copy
                })
                .accessibility_label(copy_label)
                .tooltip(tr("common.copy"))
                .on_click(move |_, _, cx| {
                    copy.copy(cx);
                }),
        )
        .children(news)
}

fn meeting_id_card(info: &MeetingInfo) -> Option<Div> {
    let code = info
        .meeting_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let formatted_code = format_meeting_id(code);
    let passcode = info
        .passcode
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    Some(
        section_card(tr("calls.meeting_info.join_by_id"))
            .child(copyable_field(
                "call-meeting-info-copy-id",
                tr("calls.join_dialog.meeting_id"),
                formatted_code.clone(),
                formatted_code,
            ))
            .children(passcode.map(|passcode| {
                copyable_field(
                    "call-meeting-info-copy-passcode",
                    tr("calls.join_dialog.passcode"),
                    passcode.to_owned(),
                    passcode.to_owned(),
                )
            })),
    )
}

fn dial_in_card(info: &MeetingInfo) -> Option<Div> {
    let dial_in = info.dial_in.as_ref()?;
    let toll = dial_in.toll_number.trim();
    let conference_id = dial_in.conference_id.trim();
    if toll.is_empty() || conference_id.is_empty() {
        return None;
    }
    let toll_free = dial_in
        .toll_free_number
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let dialin_url = dial_in
        .dialin_url
        .as_deref()
        .and_then(app_base::open_link::openable_url)
        .filter(|url| url.starts_with("https://"));
    let conference_display = format!("{conference_id}#");
    let toll_dial = format!("{toll},,{conference_id}#");
    Some(
        section_card(tr("calls.meeting_info.dial_in"))
            .child(copyable_field(
                "call-meeting-info-copy-toll",
                tr("calls.meeting_info.toll_number"),
                toll.to_owned(),
                toll_dial,
            ))
            .children(toll_free.map(|number| {
                let dial = format!("{number},,{conference_id}#");
                copyable_field(
                    "call-meeting-info-copy-toll-free",
                    tr("calls.meeting_info.toll_free_number"),
                    number.to_owned(),
                    dial,
                )
            }))
            .child(copyable_field(
                "call-meeting-info-copy-conference",
                tr("calls.meeting_info.conference_id"),
                conference_display.clone(),
                conference_display,
            ))
            .children(dialin_url.map(|url| {
                Button::new("call-meeting-info-local-numbers")
                    .ghost()
                    .compact()
                    .max_w_full()
                    .icon(IconName::ExternalLink)
                    .label(tr("calls.meeting_info.find_local_number"))
                    .on_click(move |_, _, cx| app_base::open_link::open_url(cx, &url))
            })),
    )
}

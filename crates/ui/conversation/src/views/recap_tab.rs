use std::rc::Rc;

use chatsvc::{
    Attendance, AttendanceRecord, AttendanceReport, Occurrence, RecordingDetails, TranscriptFormat,
    TranscriptTurn, days_until_expiry,
};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, Offset as _, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::shared_tab::{SharedRun, download_label, item_row};
use super::widgets::icon;
use crate::attendance_report::{meeting_offset, role_label};
use crate::channel_files::SharedItem;
use crate::downloads::DownloadState;
use crate::i18n::{tr, tr_with};
use crate::recap::{
    Load, RecordingAccess, attendance_failed, attendance_off, clock_label, empty_recap,
    expiry_is_urgent, expiry_label, highlight_segments, matching_turns, no_transcript,
    occurrence_label, shows_recording, span_label, time_label,
};
use crate::theme;

const SIDE_PADDING: f32 = 20.;
const SECTION_GAP: f32 = 24.;
const CARD_WIDTH: f32 = 360.;
const CARD_HEIGHT: f32 = 202.;
const CARD_RADIUS: f32 = 10.;
const PLAY_SIZE: f32 = 52.;
const PLAY_GLYPH: f32 = 24.;
const SEARCH_WIDTH: f32 = 260.;
const TIME_WIDTH: f32 = 48.;
const ATTENDANCE_COLUMN: f32 = 110.;
const NAME_COLUMN: f32 = 220.;

pub const RECAP_REGION: &str = "shell/islands/main/recap";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecapDownload {
    Recording,
    Transcript(TranscriptFormat),
    Attendance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecapCommand {
    Occurrence(usize),
    Play,
    CopyLink,
    Share,
    Download(RecapDownload),
    AskDelete,
    KeepForever,
    RequestAccess,
    Retry,
    PopOut,
}

pub type RecapRun = Rc<dyn Fn(RecapCommand, &mut Window, &mut App)>;

pub struct RecapView<'a> {
    pub occurrences: &'a [Occurrence],
    pub selected: usize,
    pub access: RecordingAccess,
    pub details: &'a Load<RecordingDetails>,
    pub transcript: &'a Load<Vec<TranscriptTurn>>,
    pub attendance: &'a Load<Attendance>,
    pub search: &'a Entity<InputState>,
    pub query: &'a str,
    pub can_delete: bool,
    pub in_own_window: bool,
    pub recording_state: Option<&'a DownloadState>,
    pub vtt_state: Option<&'a DownloadState>,
    pub docx_state: Option<&'a DownloadState>,
    pub attendance_state: Option<&'a DownloadState>,
    pub files: &'a [SharedItem],
    pub file_labels: Vec<Option<String>>,
    pub file_run: SharedRun,
    pub now: DateTime<Utc>,
}

pub const RECAP_POP_OUT_TAG: &str = "recap-pop-out";

fn section(title: String) -> Div {
    v_flex().w_full().flex_none().gap(px(10.)).child(
        div()
            .text_size(theme::text_label())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(title),
    )
}

fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(text.into())
}

fn action(
    id: &'static str,
    label: String,
    glyph: IconName,
    command: RecapCommand,
    run: &RecapRun,
) -> Button {
    let run = run.clone();
    Button::new(id)
        .ghost()
        .compact()
        .icon(glyph)
        .label(label)
        .on_click(move |_, window, cx| run(command, window, cx))
}

fn download_action(
    id: &'static str,
    label: String,
    download: RecapDownload,
    state: Option<&DownloadState>,
    run: &RecapRun,
) -> Button {
    let text = download_label(state)
        .map_or_else(|| label.clone(), |progress| format!("{label} - {progress}"));
    action(
        id,
        text,
        IconName::Download,
        RecapCommand::Download(download),
        run,
    )
}

fn pop_out_button(run: &RecapRun) -> Button {
    let run = run.clone();
    Button::new("recap-pop-out")
        .debug_selector(|| RECAP_POP_OUT_TAG.into())
        .ghost()
        .compact()
        .icon(IconName::ExternalLink)
        .tooltip(tr("calls.recap.new_window"))
        .accessibility_label(tr("calls.recap.new_window"))
        .on_click(move |_, window, cx| run(RecapCommand::PopOut, window, cx))
}

fn picker(view: &RecapView, offset: FixedOffset, today: NaiveDate, run: &RecapRun) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .gap(px(6.))
        .flex_wrap()
        .children(
            view.occurrences
                .iter()
                .enumerate()
                .map(|(index, occurrence)| {
                    let run = run.clone();
                    let active = index == view.selected;
                    div()
                        .id(ElementId::NamedInteger(
                            "recap-occurrence".into(),
                            index as u64,
                        ))
                        .px(px(12.))
                        .py(px(4.))
                        .rounded_full()
                        .cursor_pointer()
                        .text_size(theme::text_small())
                        .bg(if active {
                            theme::accent()
                        } else {
                            theme::surface_raised()
                        })
                        .text_color(if active {
                            theme::on_accent()
                        } else {
                            theme::text_soft()
                        })
                        .on_click(move |_, window, cx| {
                            run(RecapCommand::Occurrence(index), window, cx)
                        })
                        .child(occurrence_label(occurrence, today, offset))
                }),
        )
}

fn recording_card(details: &RecordingDetails) -> Div {
    let labels = h_flex()
        .absolute()
        .left(px(12.))
        .right(px(12.))
        .bottom(px(10.))
        .justify_between()
        .text_size(theme::text_small())
        .text_color(gpui_kit::white())
        .child(
            div().child(
                details
                    .duration_seconds
                    .map(clock_label)
                    .unwrap_or_default(),
            ),
        )
        .when(details.audio_only, |row| {
            row.child(div().child(tr("recap.audio_only")))
        });
    div()
        .relative()
        .w(px(CARD_WIDTH))
        .h(px(CARD_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(CARD_RADIUS))
        .bg(hsla(0., 0., 0.07, 1.))
        .child(
            div()
                .size(px(PLAY_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(gpui_kit::white().opacity(0.18))
                .child(icon(IconName::Play, PLAY_GLYPH, gpui_kit::white())),
        )
        .child(labels)
}

/// Instead of the recording and its transcript, for who may not open them.
fn missing_access(access: RecordingAccess, run: &RecapRun) -> Option<Div> {
    let body = match access {
        RecordingAccess::Open => return None,
        RecordingAccess::Requested => muted(tr("recap.access_requested")).into_any_element(),
        RecordingAccess::Missing => {
            let run = run.clone();
            v_flex()
                .items_start()
                .gap(px(10.))
                .child(muted(tr("recap.no_access")))
                .child(
                    Button::new("recap-request-access")
                        .label(tr("recap.request_access"))
                        .on_click(move |_, window, cx| {
                            run(RecapCommand::RequestAccess, window, cx)
                        }),
                )
                .into_any_element()
        }
    };
    Some(section(tr("recap.recording")).child(body))
}

fn recording_section(view: &RecapView, run: &RecapRun) -> Div {
    let body = match view.details {
        Load::Loading => muted(tr("recap.loading_recording")).into_any_element(),
        Load::Failed(reason) => failure(
            tr_with("recap.recording_unavailable", &[("reason", &reason)]),
            run,
        ),
        Load::Ready(details) => {
            let days = details
                .expires_at
                .map(|expires_at| days_until_expiry(expires_at, view.now));
            let expiry = days.map(|days| {
                div()
                    .text_size(theme::text_small())
                    .text_color(if expiry_is_urgent(days) {
                        theme::amber()
                    } else {
                        theme::text_muted()
                    })
                    .child(expiry_label(days))
            });
            let can_keep = view.can_delete && days.is_some() && details.expiry_url.is_some();
            h_flex()
                .gap(px(16.))
                .items_start()
                .child(recording_card(details))
                .child(
                    v_flex()
                        .gap(px(8.))
                        .items_start()
                        .children(expiry)
                        .when(can_keep, |column| {
                            column.child(action(
                                "recap-keep",
                                tr("recap.remove_expiration"),
                                IconName::Clock,
                                RecapCommand::KeepForever,
                                run,
                            ))
                        })
                        .child(action(
                            "recap-play",
                            tr("recap.play"),
                            IconName::Play,
                            RecapCommand::Play,
                            run,
                        ))
                        .child(share_action(run))
                        .child(download_action(
                            "recap-download",
                            tr("text_viewer.download"),
                            RecapDownload::Recording,
                            view.recording_state,
                            run,
                        ))
                        .when(view.can_delete, |column| {
                            column.child(
                                action(
                                    "recap-delete",
                                    tr("common.delete"),
                                    IconName::Trash,
                                    RecapCommand::AskDelete,
                                    run,
                                )
                                .danger(),
                            )
                        }),
                )
                .into_any_element()
        }
    };
    section(tr("recap.recording")).child(body)
}

fn share_action(run: &RecapRun) -> impl IntoElement + use<> {
    let run = run.clone();
    Button::new("recap-share")
        .ghost()
        .compact()
        .icon(IconName::Share2)
        .label(tr("image_menu.share"))
        .dropdown_menu(move |popup, _, _| {
            let item = |label: &str, command| {
                let run = run.clone();
                PopupMenuItem::new(tr(label))
                    .on_click(move |_, window, cx| run(command, window, cx))
            };
            popup
                .item(item("recap.copy_link", RecapCommand::CopyLink))
                .item(item("recap.share", RecapCommand::Share))
        })
}

fn failure(reason: String, run: &RecapRun) -> AnyElement {
    let run = run.clone();
    h_flex()
        .gap(px(8.))
        .items_center()
        .child(muted(reason))
        .child(
            Button::new("recap-retry")
                .ghost()
                .compact()
                .label(tr("common.retry"))
                .on_click(move |_, window, cx| run(RecapCommand::Retry, window, cx)),
        )
        .into_any_element()
}

fn highlighted(text: &str, query: &str) -> StyledText {
    let mut start = 0;
    let mut ranges = Vec::new();
    for (segment, hit) in highlight_segments(text, query) {
        let end = start + segment.len();
        if hit {
            ranges.push((
                start..end,
                HighlightStyle {
                    background_color: Some(theme::amber().opacity(0.35)),
                    ..HighlightStyle::default()
                },
            ));
        }
        start = end;
    }
    StyledText::new(text.to_owned()).with_highlights(ranges)
}

fn turn_row(turn: &TranscriptTurn, query: &str) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .gap(px(12.))
        .items_start()
        .text_size(theme::text_label())
        .child(
            div()
                .w(px(TIME_WIDTH))
                .flex_none()
                .text_size(theme::text_small())
                .text_color(theme::text_faint())
                .child(clock_label(turn.start_seconds as u64)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::text())
                        .child(highlighted(&turn.speaker, query)),
                )
                .child(
                    div()
                        .text_color(theme::text_soft())
                        .child(highlighted(&turn.text, query)),
                ),
        )
}

fn transcript_section(view: &RecapView, run: &RecapRun) -> Div {
    let downloads = h_flex()
        .gap(px(4.))
        .child(download_action(
            "recap-vtt",
            tr("recap.download_vtt"),
            RecapDownload::Transcript(TranscriptFormat::Vtt),
            view.vtt_state,
            run,
        ))
        .child(download_action(
            "recap-docx",
            tr("recap.download_docx"),
            RecapDownload::Transcript(TranscriptFormat::Docx),
            view.docx_state,
            run,
        ));
    let body = match view.transcript {
        Load::Loading => muted(tr("recap.loading_transcript")).into_any_element(),
        Load::Failed(reason) => failure(
            tr_with("recap.transcript_unavailable", &[("reason", &reason)]),
            run,
        ),
        Load::Ready(turns) if turns.is_empty() => muted(no_transcript()).into_any_element(),
        Load::Ready(turns) => {
            let matches = matching_turns(turns, view.query);
            let list = if matches.is_empty() {
                muted(tr("recap.no_lines")).into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .gap(px(10.))
                    .children(
                        matches
                            .into_iter()
                            .map(|index| turn_row(&turns[index], view.query)),
                    )
                    .into_any_element()
            };
            v_flex()
                .w_full()
                .gap(px(12.))
                .child(
                    h_flex()
                        .w(px(SEARCH_WIDTH))
                        .h(px(30.))
                        .px(px(8.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(8.))
                        .bg(theme::surface_raised())
                        .child(icon(IconName::Search, 14., theme::text_muted()))
                        .child(Input::new(view.search).appearance(false).bordered(false)),
                )
                .child(list)
                .into_any_element()
        }
    };
    section(tr("recap.transcript")).child(downloads).child(body)
}

fn attendance_cell(text: String, width: f32) -> Div {
    div().w(px(width)).min_w_0().truncate().child(text)
}

fn attendance_row(record: &AttendanceRecord, offset: FixedOffset) -> Div {
    let row = |name: Div, role: String, joined, left, seconds: u64| {
        h_flex()
            .w_full()
            .flex_none()
            .gap(px(12.))
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(name)
            .child(attendance_cell(role, ATTENDANCE_COLUMN))
            .child(attendance_cell(
                time_label(joined, offset),
                ATTENDANCE_COLUMN,
            ))
            .child(attendance_cell(time_label(left, offset), ATTENDANCE_COLUMN))
            .child(attendance_cell(span_label(seconds), ATTENDANCE_COLUMN))
    };
    let person = row(
        attendance_cell(record.name.clone(), NAME_COLUMN).text_color(theme::text()),
        role_label(&record.role),
        record.joined_at,
        record.left_at,
        record.duration_seconds,
    );
    let visits = (record.visits.len() > 1).then(|| {
        record.visits.iter().map(move |visit| {
            row(
                attendance_cell(String::new(), NAME_COLUMN),
                String::new(),
                visit.joined_at,
                visit.left_at,
                visit.duration_seconds,
            )
            .text_color(theme::text_faint())
        })
    });
    v_flex()
        .w_full()
        .flex_none()
        .gap(px(2.))
        .child(person)
        .children(visits.into_iter().flatten())
}

fn attendance_header() -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .gap(px(12.))
        .text_size(theme::text_caption())
        .text_color(theme::text_faint())
        .child(attendance_cell(tr("recap.name"), NAME_COLUMN))
        .children(
            [
                "recap.role",
                "recap.first_join",
                "recap.last_leave",
                "recap.duration",
            ]
            .map(|key| attendance_cell(tr(key), ATTENDANCE_COLUMN)),
        )
}

fn attendance_summary(report: &AttendanceReport) -> Div {
    let figure = |label: String, value: String| {
        v_flex()
            .flex_none()
            .child(
                div()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(value),
            )
            .child(muted(label))
    };
    h_flex()
        .w_full()
        .flex_wrap()
        .gap_x(px(32.))
        .gap_y(px(8.))
        .child(figure(
            tr("recap.participants"),
            report.people.len().to_string(),
        ))
        .child(figure(
            tr("recap.meeting_duration"),
            span_label(report.meeting_seconds()),
        ))
        .child(figure(
            tr("recap.average_attendance"),
            span_label(report.average_seconds()),
        ))
}

fn attendance_section(view: &RecapView, run: &RecapRun) -> Div {
    let body = match view.attendance {
        Load::Loading => muted(tr("recap.loading_attendance")).into_any_element(),
        Load::Failed(_) => muted(attendance_failed()).into_any_element(),
        Load::Ready(Attendance::TurnedOff) => muted(attendance_off()).into_any_element(),
        Load::Ready(Attendance::Report(report)) if report.people.is_empty() => {
            muted(tr("recap.no_attendees")).into_any_element()
        }
        Load::Ready(Attendance::Report(report)) => v_flex()
            .w_full()
            .items_start()
            .gap(px(12.))
            .child(download_action(
                "recap-attendance",
                tr("recap.download_attendance"),
                RecapDownload::Attendance,
                view.attendance_state,
                run,
            ))
            .child(attendance_summary(report))
            .child(
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(attendance_header())
                    .children(
                        report
                            .people
                            .iter()
                            .map(|person| attendance_row(person, meeting_offset(report))),
                    ),
            )
            .into_any_element(),
    };
    section(tr("recap.attendance")).child(body)
}

fn files_section(view: &RecapView) -> Option<Div> {
    (!view.files.is_empty()).then(|| {
        v_flex()
            .w_full()
            .flex_none()
            .gap(px(10.))
            .child(
                div()
                    .px(px(SIDE_PADDING))
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(tr("recap.files")),
            )
            .children(view.files.iter().enumerate().map(|(index, item)| {
                let label = view.file_labels.get(index).cloned().flatten();
                item_row(index, item, label, None, false, &view.file_run)
            }))
    })
}

pub fn render_recap(view: RecapView, run: &RecapRun) -> AnyElement {
    let now_local = Local::now();
    let (offset, today) = (now_local.offset().fix(), now_local.date_naive());
    let body = if view.occurrences.is_empty() && view.files.is_empty() {
        div()
            .w_full()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .child(empty_recap())
            .into_any_element()
    } else {
        v_flex()
            .id("recap-scroll")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .py(px(16.))
            .gap(px(SECTION_GAP))
            .when(!view.occurrences.is_empty(), |column| {
                column.child(
                    v_flex()
                        .w_full()
                        .flex_none()
                        .px(px(SIDE_PADDING))
                        .gap(px(SECTION_GAP))
                        .child(
                            h_flex()
                                .w_full()
                                .items_start()
                                .gap(px(6.))
                                .child(picker(&view, offset, today, run).flex_1().min_w_0())
                                .when(!view.in_own_window, |row| row.child(pop_out_button(run))),
                        )
                        .map(|column| match missing_access(view.access, run) {
                            Some(missing) => column.child(missing),
                            None => column
                                .when(shows_recording(view.details), |column| {
                                    column.child(recording_section(&view, run))
                                })
                                .child(transcript_section(&view, run)),
                        })
                        .child(attendance_section(&view, run)),
                )
            })
            .children(files_section(&view))
            .into_any_element()
    };
    v_flex()
        .size_full()
        .debug_selector(|| RECAP_REGION.into())
        .child(body)
        .into_any_element()
}

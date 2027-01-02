use std::rc::Rc;

use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_news, read_text};
use chatsvc::{
    Attendance, AttendanceRecord, AttendanceReport, AttendanceVisit, Occurrence, RecordingDetails,
    TranscriptFormat, TranscriptTurn, days_until_expiry,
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

use super::meeting_picker::MeetingStops;
use super::shared_tab::{RowKeys, SharedRun, download_label, item_row};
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

pub const RECAP_FILES_TAG: &str = "recap/files-cursor";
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
    pub meetings: &'a MeetingStops,
    pub scroll: &'a ScrollHandle,
    pub window: &'a Window,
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
    pub files: Option<RecapFiles>,
    pub now: DateTime<Utc>,
}

pub struct RecapFile {
    pub key: SharedString,
    /// Its place in the files and links of the chat.
    pub index: usize,
    pub item: SharedItem,
    pub download: Option<String>,
}

pub struct RecapFiles {
    pub files: Vec<RecapFile>,
    pub generation: u64,
    pub can_add_tab: bool,
    pub keys: RowKeys,
    pub run: SharedRun,
}

pub const RECAP_POP_OUT_TAG: &str = "recap-pop-out";

fn title(id: &'static str, title: String) -> Stateful<Div> {
    read_heading(id, title)
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
}

/// Its id keeps the same texts of two sections apart, as when both are loading.
fn section(id: &'static str, name: String) -> Stateful<Div> {
    v_flex()
        .id(id)
        .w_full()
        .flex_none()
        .gap(px(10.))
        .child(title("recap-title", name))
}

/// Takes what `read_text` or `read_news` made.
fn muted(text: Stateful<Div>) -> Stateful<Div> {
    text.text_size(theme::text_small())
        .text_color(theme::text_muted())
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

pub fn download_name(download: RecapDownload) -> String {
    tr(match download {
        RecapDownload::Recording => "text_viewer.download",
        RecapDownload::Transcript(TranscriptFormat::Vtt) => "recap.download_vtt",
        RecapDownload::Transcript(TranscriptFormat::Docx) => "recap.download_docx",
        RecapDownload::Attendance => "recap.download_attendance",
    })
}

fn download_action(
    id: &'static str,
    download: RecapDownload,
    state: Option<&DownloadState>,
    run: &RecapRun,
) -> Button {
    let label = download_name(download);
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

fn picker(
    view: &RecapView,
    offset: FixedOffset,
    today: NaiveDate,
    run: &RecapRun,
) -> Stateful<Div> {
    let names = view
        .occurrences
        .iter()
        .map(|occurrence| occurrence_label(occurrence, today, offset));
    view.meetings
        .render(names, view.selected, view.scroll, view.window, run)
}

fn recording_card(details: &RecordingDetails) -> Stateful<Div> {
    let length = details.duration_seconds.map(clock_label);
    let words = joined([
        length
            .as_ref()
            .map(|length| counted(&tr("recap.duration"), length))
            .unwrap_or_default(),
        match details.audio_only {
            true => tr("recap.audio_only"),
            false => String::new(),
        },
    ]);
    let labels = h_flex()
        .absolute()
        .left(px(12.))
        .right(px(12.))
        .bottom(px(10.))
        .justify_between()
        .text_size(theme::text_small())
        .text_color(gpui_kit::white())
        .child(div().child(length.unwrap_or_default()))
        .when(details.audio_only, |row| {
            row.child(div().child(tr("recap.audio_only")))
        });
    div()
        .id("recap-card")
        .when(!words.is_empty(), |card| card.text_reading(words))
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
fn missing_access(access: RecordingAccess, run: &RecapRun) -> Option<Stateful<Div>> {
    let body = match access {
        RecordingAccess::Open => return None,
        RecordingAccess::Requested => {
            muted(read_news("recap-access", tr("recap.access_requested"))).into_any_element()
        }
        RecordingAccess::Missing => {
            let run = run.clone();
            v_flex()
                .items_start()
                .gap(px(10.))
                .child(muted(read_news("recap-access", tr("recap.no_access"))))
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
    Some(section("recap-recording", tr("recap.recording")).child(body))
}

fn recording_section(view: &RecapView, run: &RecapRun) -> Stateful<Div> {
    let body = match view.details {
        Load::Loading => {
            muted(read_news("recap-loading", tr("recap.loading_recording"))).into_any_element()
        }
        Load::Failed(reason) => failure(
            tr_with("recap.recording_unavailable", &[("reason", &reason)]),
            run,
        ),
        Load::Ready(details) => {
            let days = details
                .expires_at
                .map(|expires_at| days_until_expiry(expires_at, view.now));
            let expiry = days.map(|days| {
                read_text("recap-expiry", expiry_label(days))
                    .text_size(theme::text_small())
                    .text_color(if expiry_is_urgent(days) {
                        theme::amber()
                    } else {
                        theme::text_muted()
                    })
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
    section("recap-recording", tr("recap.recording")).child(body)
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
        .child(muted(read_news("recap-problem", reason)))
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

/// A long meeting has thousands of lines, so their words are only put together for a screen reader.
fn turn_row(index: usize, turn: &TranscriptTurn, query: &str, is_read: bool) -> AnyElement {
    let time = clock_label(turn.start_seconds as u64);
    let words = is_read.then(|| joined([time.clone(), turn.speaker.clone(), turn.text.clone()]));
    let row = h_flex()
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
                .child(time),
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
        );
    match words {
        Some(words) => row
            .id(("recap-turn", index))
            .text_reading(words)
            .into_any_element(),
        None => row.into_any_element(),
    }
}

fn transcript_section(view: &RecapView, run: &RecapRun) -> Stateful<Div> {
    let downloads = h_flex()
        .gap(px(4.))
        .child(download_action(
            "recap-vtt",
            RecapDownload::Transcript(TranscriptFormat::Vtt),
            view.vtt_state,
            run,
        ))
        .child(download_action(
            "recap-docx",
            RecapDownload::Transcript(TranscriptFormat::Docx),
            view.docx_state,
            run,
        ));
    let body = match view.transcript {
        Load::Loading => {
            muted(read_text("recap-loading", tr("recap.loading_transcript"))).into_any_element()
        }
        Load::Failed(reason) => failure(
            tr_with("recap.transcript_unavailable", &[("reason", &reason)]),
            run,
        ),
        Load::Ready(turns) if turns.is_empty() => {
            muted(read_text("recap-empty", no_transcript())).into_any_element()
        }
        Load::Ready(turns) => {
            let matches = matching_turns(turns, view.query);
            let is_read = view.window.is_a11y_active();
            let list = if matches.is_empty() {
                muted(read_news("recap-no-lines", tr("recap.no_lines"))).into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .gap(px(10.))
                    .children(
                        matches
                            .into_iter()
                            .map(|index| turn_row(index, &turns[index], view.query, is_read)),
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
                        .child(
                            Input::new(view.search)
                                .aria_label(tr("conversation.recap.search_transcript"))
                                .appearance(false)
                                .bordered(false),
                        ),
                )
                .child(list)
                .into_any_element()
        }
    };
    section("recap-transcript", tr("recap.transcript"))
        .child(downloads)
        .child(body)
}

fn attendance_cell(text: String, width: f32) -> Div {
    div().w(px(width)).min_w_0().truncate().child(text)
}

fn time_words(name: &str, time: Option<DateTime<Utc>>, offset: FixedOffset) -> String {
    match time {
        Some(_) => counted(&tr(name), time_label(time, offset)),
        None => String::new(),
    }
}

/// The column titles are in the words of each row, so the row above them isn't read.
fn person_words(record: &AttendanceRecord, offset: FixedOffset) -> String {
    joined([
        record.name.clone(),
        role_label(&record.role),
        time_words("recap.first_join", record.joined_at, offset),
        time_words("recap.last_leave", record.left_at, offset),
        counted(&tr("recap.duration"), span_label(record.duration_seconds)),
    ])
}

fn visit_words(visit: &AttendanceVisit, offset: FixedOffset) -> String {
    joined([
        time_words("recap.report_join", visit.joined_at, offset),
        time_words("recap.report_leave", visit.left_at, offset),
        counted(&tr("recap.duration"), span_label(visit.duration_seconds)),
    ])
}

fn attendance_row(index: usize, record: &AttendanceRecord, offset: FixedOffset) -> Stateful<Div> {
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
    )
    .id("recap-person")
    .text_reading(person_words(record, offset));
    let visits = (record.visits.len() > 1).then(|| {
        record.visits.iter().enumerate().map(move |(at, visit)| {
            row(
                attendance_cell(String::new(), NAME_COLUMN),
                String::new(),
                visit.joined_at,
                visit.left_at,
                visit.duration_seconds,
            )
            .text_color(theme::text_faint())
            .id(("recap-visit", at))
            .text_reading(visit_words(visit, offset))
        })
    });
    v_flex()
        .id(("recap-attendee", index))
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
    let figure = |id: &'static str, label: String, value: String| {
        v_flex()
            .id(id)
            .text_reading(counted(&label, &value))
            .flex_none()
            .child(
                div()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(value),
            )
            .child(
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(label),
            )
    };
    h_flex()
        .w_full()
        .flex_wrap()
        .gap_x(px(32.))
        .gap_y(px(8.))
        .child(figure(
            "recap-participants",
            tr("recap.participants"),
            report.people.len().to_string(),
        ))
        .child(figure(
            "recap-meeting-duration",
            tr("recap.meeting_duration"),
            span_label(report.meeting_seconds()),
        ))
        .child(figure(
            "recap-average",
            tr("recap.average_attendance"),
            span_label(report.average_seconds()),
        ))
}

fn attendance_section(view: &RecapView, run: &RecapRun) -> Stateful<Div> {
    let body = match view.attendance {
        Load::Loading => {
            muted(read_text("recap-loading", tr("recap.loading_attendance"))).into_any_element()
        }
        Load::Failed(_) => {
            muted(read_news("recap-problem", attendance_failed())).into_any_element()
        }
        Load::Ready(Attendance::TurnedOff) => {
            muted(read_text("recap-empty", attendance_off())).into_any_element()
        }
        Load::Ready(Attendance::Report(report)) if report.people.is_empty() => {
            muted(read_text("recap-empty", tr("recap.no_attendees"))).into_any_element()
        }
        Load::Ready(Attendance::Report(report)) => v_flex()
            .w_full()
            .items_start()
            .gap(px(12.))
            .child(download_action(
                "recap-attendance",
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
                    .children(report.people.iter().enumerate().map(|(index, person)| {
                        attendance_row(index, person, meeting_offset(report))
                    })),
            )
            .into_any_element(),
    };
    section("recap-attendance", tr("recap.attendance")).child(body)
}

fn files_section(files: &RecapFiles) -> Div {
    let has_files = !files.files.is_empty();
    let rows = files.files.iter().map(|file| {
        files.keys.row(&file.key, |focus| {
            item_row(
                file.index,
                &file.item,
                file.download.clone(),
                files.generation,
                files.can_add_tab,
                focus,
                &files.run,
            )
        })
    });
    let list = v_flex().w_full().flex_none().gap(px(10.)).children(rows);
    v_flex()
        .w_full()
        .flex_none()
        .gap(px(10.))
        .when(has_files, |section| {
            section.child(title("recap-files", tr("recap.files")).px(px(SIDE_PADDING)))
        })
        .child(files.keys.hold(list, tr("recap.files"), has_files))
}

pub fn render_recap(view: RecapView, run: &RecapRun) -> AnyElement {
    let now_local = Local::now();
    let (offset, today) = (now_local.offset().fix(), now_local.date_naive());
    let body = if view.occurrences.is_empty() && view.files.is_none() {
        div()
            .w_full()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .child(read_text("recap-empty", empty_recap()))
            .into_any_element()
    } else {
        v_flex()
            .id("recap-scroll")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .track_scroll(view.scroll)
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
            .children(view.files.as_ref().map(files_section))
            .into_any_element()
    };
    v_flex()
        .size_full()
        .debug_selector(|| RECAP_REGION.into())
        .child(body)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use chatsvc::{Attendance, AttendanceReport, RecordingDetails, TranscriptTurn};
    use chrono::Utc;
    use gpui_kit::component::input::InputState;
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, ScrollHandle,
        Styled as _, TestAppContext, Window, div,
    };

    use super::{Load, MeetingStops, RecapRun, RecapView, RecordingAccess, render_recap};
    use crate::demo_recap;
    use crate::i18n::locale_test_lock;

    struct Page {
        details: Load<RecordingDetails>,
        transcript: Load<Vec<TranscriptTurn>>,
        attendance: Load<Attendance>,
        search: Entity<InputState>,
    }

    impl Render for Page {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let now = Utc::now();
            let run: RecapRun = Rc::new(|_, _, _| {});
            let occurrences = demo_recap::occurrences(demo_recap::DEMO_RECAP_CHAT, now);
            let mut meetings = MeetingStops::default();
            meetings.follow(occurrences.iter().map(|meeting| &*meeting.message_id), cx);
            let view = RecapView {
                occurrences: &occurrences,
                selected: 0,
                meetings: &meetings,
                scroll: &ScrollHandle::new(),
                window,
                access: RecordingAccess::Open,
                details: &self.details,
                transcript: &self.transcript,
                attendance: &self.attendance,
                search: &self.search,
                query: "",
                can_delete: true,
                in_own_window: false,
                recording_state: None,
                vtt_state: None,
                docx_state: None,
                attendance_state: None,
                files: None,
                now,
            };
            div().size_full().child(render_recap(view, &run))
        }
    }

    /// The texts that are read, in no order.
    fn read(window: &Window) -> Vec<String> {
        let tree = window.debug_a11y_tree_json().expect("a tree");
        let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
        let nodes = tree["nodes"].as_object().unwrap().values();
        nodes
            .filter_map(|node| node["aria"]["value"].as_str().map(str::to_owned))
            .collect()
    }

    /// Two texts with one id panic in a debug build, and only one of them is read in a release.
    #[gpui_kit::test]
    fn each_section_says_its_own_state(cx: &mut TestAppContext) {
        let _english = locale_test_lock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let now = Utc::now();
        let occurrence = &demo_recap::occurrences(demo_recap::DEMO_RECAP_CHAT, now)[0];
        let offline = || "offline".to_owned();
        let recordings = [
            (Load::Loading, "Loading recording .."),
            (Load::Failed(offline()), "Recording not available: offline"),
            (
                Load::Ready(demo_recap::details(occurrence, now)),
                "Duration: 15:20",
            ),
        ];
        let transcripts = [
            (Load::Loading, "Loading transcript .."),
            (Load::Failed(offline()), "Transcript not available: offline"),
            (Load::Ready(Vec::new()), "No transcript for this recording."),
            (
                Load::Ready(demo_recap::transcript()),
                "1:44, Priya Nair, I can review them before lunch.",
            ),
        ];
        let nobody = Attendance::Report(AttendanceReport {
            started_at: None,
            ended_at: None,
            people: Vec::new(),
        });
        let attendances = [
            (Load::Loading, "Loading attendance .."),
            (Load::Failed(offline()), "Attendance could not be loaded."),
            (
                Load::Ready(Attendance::TurnedOff),
                "Attendance reports are turned off for your organization.",
            ),
            (Load::Ready(nobody), "No attendees recorded."),
            (Load::Ready(demo_recap::attendance(now)), "Participants: 4"),
        ];
        let page = Rc::new(RefCell::new(None));
        let made = page.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let search = cx.new(|cx| InputState::new(window, cx));
            *made.borrow_mut() = Some(cx.entity());
            Page {
                details: Load::Loading,
                transcript: Load::Loading,
                attendance: Load::Loading,
                search,
            }
        });
        let page = page.take().expect("a page");
        cx.update(|window, _| window.activate_a11y_for_test());
        for (details, recording_words) in &recordings {
            for (transcript, transcript_words) in &transcripts {
                for (attendance, attendance_words) in &attendances {
                    page.update(cx, |page, cx| {
                        page.details = details.clone();
                        page.transcript = transcript.clone();
                        page.attendance = attendance.clone();
                        cx.notify();
                    });
                    let read = cx.update(|window, _| read(window));
                    for words in [recording_words, transcript_words, attendance_words] {
                        let times = read.iter().filter(|text| text == words).count();
                        assert_eq!(times, 1, "{words}: {read:?}");
                    }
                }
            }
        }
    }
}

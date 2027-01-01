use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;

use app_ui_kit::spoken::counted;
use chatsvc::{
    Attendance, AttendanceReport, Occurrence, Recap, RecordingDetails, TranscriptError,
    TranscriptFormat, TranscriptTurn, days_until_expiry,
};
use chrono::{DateTime, Local, Utc};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use super::ConversationView;
use super::header::drag_area;
use super::paging::MessageScroll;
use super::render_env::recap_share;
use crate::active_locale::localized_input;
use crate::app_state::{AppState, Selection, selection_title};
use crate::attendance_report::attendance_file;
use crate::channel_files::SharedContent;
use crate::demo_recap;
use crate::downloads::{self, DownloadState};
use crate::i18n::tr;
use crate::message_actions::SharedRecap;
use crate::notice::short_error;
use crate::recap::{Load, RecordingAccess, delete_question, occurrence_label, save_name};
use crate::rows::{MeetingInfo, MeetingSlot};
use crate::runtime;
use crate::theme;
use crate::views::call_notice::RecapShare;
use crate::views::channel_tabs::{ChannelPane, ChatExtraTabs, TITLE_TEXT_SIZE, render_chat_bar};
use crate::views::chat_pop_out;
use crate::views::meeting_picker::MeetingStops;
use crate::views::recap_tab::{
    RecapCommand, RecapDownload, RecapRun, RecapView, download_name, render_recap,
};
use crate::views::shared_tab::{SharedCommand, SharedRun, download_label};
use state::app_page::RecapLink;

const SEARCH_PLACEHOLDER: &str = "conversation.recap.search_transcript";
const RECORDING_EXTENSION: &str = "mp4";
const EXPIRY_OCCURRENCES: usize = 3;
const EXPIRY_CACHE_PREFIX: &str = "recording_expiry/";

pub(super) fn search_input(
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) -> Entity<InputState> {
    localized_input(|| tr(SEARCH_PLACEHOLDER), window, cx)
}

/// What a meeting chat's cached recording events looked like when its occurrences were listed
/// (see [`store::Store::recording_events`]).
type RecordingsKey = (u64, Option<DateTime<Utc>>, u64);

/// Meeting chats whose listing is kept; the one listed longest ago goes first.
const MAX_LISTED_CHATS: usize = 32;

/// Values kept per conversation id, at most [`MAX_LISTED_CHATS`]: storing one more drops the entry
/// stored longest ago.
struct Listed<V> {
    entries: std::collections::VecDeque<(String, V)>,
}

impl<V> Default for Listed<V> {
    fn default() -> Self {
        Listed {
            entries: std::collections::VecDeque::new(),
        }
    }
}

impl<V> Listed<V> {
    fn get(&self, conversation_id: &str) -> Option<&V> {
        self.entries
            .iter()
            .find(|(id, _)| id == conversation_id)
            .map(|(_, value)| value)
    }

    fn insert(&mut self, conversation_id: String, value: V) {
        self.entries.retain(|(id, _)| *id != conversation_id);
        if self.entries.len() >= MAX_LISTED_CHATS {
            self.entries.pop_front();
        }
        self.entries.push_back((conversation_id, value));
    }
}

pub(super) struct RecapState {
    listing: Load<Vec<Occurrence>>,
    /// The walk listing the occurrences; aborted when the view moves on.
    listing_task: Option<tokio::task::AbortHandle>,
    /// Occurrences listed this session per meeting chat, kept until a recording event arrives
    /// (the last [`MAX_LISTED_CHATS`] chats listed).
    listed: Listed<(RecordingsKey, Vec<Occurrence>)>,
    selected: usize,
    pub(super) details: Load<RecordingDetails>,
    transcript: Load<Vec<TranscriptTurn>>,
    attendance: Load<Attendance>,
    query: String,
    downloads: HashMap<RecapFileKey, DownloadState>,
    pub(super) access: RecordingAccess,
    pub(super) generation: u64,
    expiry_days: HashMap<String, i64>,
    /// The recap that a click in Activity asked for, until the occurrences are listed.
    asked: Option<RecapLink>,
    meetings: MeetingStops,
    scroll: ScrollHandle,
}

impl Default for RecapState {
    fn default() -> Self {
        RecapState {
            listing: Load::Loading,
            listing_task: None,
            listed: Listed::default(),
            selected: 0,
            details: Load::Loading,
            transcript: Load::Loading,
            attendance: Load::Loading,
            query: String::new(),
            downloads: HashMap::new(),
            access: RecordingAccess::default(),
            generation: 0,
            expiry_days: HashMap::new(),
            asked: None,
            meetings: MeetingStops::default(),
            scroll: ScrollHandle::new(),
        }
    }
}

/// The title of a recap in a window of its own.
const TITLE_HEIGHT: f32 = 48.;

/// What the window of a recap takes over from the chat it was opened in.
#[derive(Clone)]
pub(in crate::views) struct RecapStart {
    pub chat_id: String,
    occurrences: Vec<Occurrence>,
    selected: usize,
}

impl RecapStart {
    /// One window per meeting, also when it is one of a series.
    pub fn message_id(&self) -> &str {
        &self.occurrences[self.selected].message_id
    }
}

/// The recording that the link names, or else the newest one.
fn occurrence_of(occurrences: &[Occurrence], link: &RecapLink) -> usize {
    let recorded = |occurrence: &Occurrence| {
        let item = occurrence.file.as_ref().map(|file| file.item_id.as_str());
        item.is_some() && item == link.drive_item_id.as_deref()
    };
    occurrences.iter().position(recorded).unwrap_or(0)
}

enum SaveEvent {
    Progress(u8),
    Finished(Result<PathBuf, String>),
}

/// The id of the message alone isn't enough, another chat can have the same.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct MeetingKey {
    conversation_id: String,
    message_id: String,
}

type RecapFileKey = (MeetingKey, RecapDownload);

/// What the user asked to save. The file dialog can stay open while the tab moves on to another
/// meeting, so nothing is read from the tab after it.
struct RecapFile {
    key: RecapFileKey,
    occurrence: Occurrence,
    /// `None` when they were not loaded at the click.
    details: Option<RecordingDetails>,
    report: Option<AttendanceReport>,
}

impl RecapFile {
    fn name(&self) -> String {
        let named = |extension| save_name(&self.occurrence, extension);
        match self.key.1 {
            RecapDownload::Recording => named(RECORDING_EXTENSION),
            RecapDownload::Transcript(format) => named(format.query()),
            RecapDownload::Attendance => {
                format!("{} - {}", tr("recap.attendance_report"), named("csv"))
            }
        }
    }
}

impl ConversationView {
    fn is_meeting_chat(&self, cx: &App) -> bool {
        let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        else {
            return false;
        };
        self.app
            .read(cx)
            .sidebar
            .chats
            .iter()
            .any(|chat| &chat.id == chat_id && chat.kind.eq_ignore_ascii_case("meeting"))
    }

    fn occurrences(&self) -> &[Occurrence] {
        self.recap.listing.ready().map_or(&[], Vec::as_slice)
    }

    fn recap_start(&self) -> Option<RecapStart> {
        let start = RecapStart {
            chat_id: self.conversation_id()?,
            occurrences: self.occurrences().to_vec(),
            selected: self.recap.selected,
        };
        self.selected_occurrence().map(|_| start)
    }

    /// The meeting that the window was asked for again, whatever was picked in it since.
    pub(in crate::views) fn show_recap_of(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let mut occurrences = self.occurrences().iter();
        let index = occurrences.position(|occurrence| occurrence.message_id == message_id);
        if let Some(index) = index.filter(|index| *index != self.recap.selected) {
            self.select_occurrence(index, cx);
        }
    }

    pub(super) fn start_recap(&mut self, start: RecapStart, cx: &mut Context<Self>) {
        self.pane = ChannelPane::Recap;
        self.recap.listing = Load::Ready(start.occurrences);
        self.refresh_shared_items(cx);
        self.select_occurrence(start.selected, cx);
    }

    pub(super) fn render_recap_title(&self, cx: &App) -> Div {
        let title = self
            .current
            .as_ref()
            .map(|open| selection_title(&self.app.read(cx).sidebar, &open.selection));
        Self::title_strip(title.unwrap_or_default())
    }

    /// The title of a window without a chat header. On Linux it moves the window.
    pub(super) fn title_strip(title: String) -> Div {
        let title = div()
            .flex()
            .items_center()
            .size_full()
            .px(px(20.))
            .text_size(px(TITLE_TEXT_SIZE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(div().truncate().child(title));
        let title = match cfg!(target_os = "linux") {
            true => drag_area(title),
            false => title,
        };
        div().w_full().h(px(TITLE_HEIGHT)).flex_none().child(title)
    }

    fn shown_occurrence(&self) -> Option<&Occurrence> {
        self.occurrences().get(self.recap.selected)
    }

    pub(super) fn selected_occurrence(&self) -> Option<Occurrence> {
        self.shown_occurrence().cloned()
    }

    pub(super) fn shown_meeting(&self) -> Option<MeetingKey> {
        Some(MeetingKey {
            conversation_id: self.conversation_id()?,
            message_id: self.shown_occurrence()?.message_id.clone(),
        })
    }

    pub(super) fn shows_meeting(&self, meeting: &MeetingKey) -> bool {
        self.shown_meeting().as_ref() == Some(meeting)
    }

    pub(super) fn recap_active(&self) -> bool {
        self.pane == ChannelPane::Recap && !self.occurrences().is_empty()
    }

    pub(super) fn on_recap_search_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.recap.query = input.read(cx).value().to_string();
            cx.notify();
        }
    }

    /// Listing the occurrences walks the chat's message pages (up to 40 of 200), so it runs at
    /// most once per meeting chat and session until a recording event arrives, and stops when the
    /// view moves to another conversation.
    pub(super) fn reset_recap(&mut self, cx: &mut Context<Self>) {
        if self.recap_only {
            return;
        }
        if let Some(task) = self.recap.listing_task.take() {
            task.abort();
        }
        self.recap = RecapState {
            generation: self.recap.generation + 1,
            listed: std::mem::take(&mut self.recap.listed),
            // A download goes on while another chat is shown.
            downloads: std::mem::take(&mut self.recap.downloads),
            ..RecapState::default()
        };
        if !self.is_meeting_chat(cx) {
            return self.load_expiry_of_calls(cx);
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            let now = Utc::now();
            let occurrences = demo_recap::occurrences(&conversation_id, now);
            self.recap.expiry_days = occurrences
                .iter()
                .filter(|occurrence| !demo_recap::is_without_access(occurrence))
                .filter_map(|occurrence| {
                    let expires_at = demo_recap::details(occurrence, now).expires_at?;
                    Some((
                        occurrence.message_id.clone(),
                        days_until_expiry(expires_at, now),
                    ))
                })
                .collect();
            self.recap.listing = Load::Ready(occurrences);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        self.recap.expiry_days = expiry_days(&cached_expiry(state, &conversation_id), Utc::now());
        let recordings = state.store.recording_events(&conversation_id).ok();
        if let Some((_, occurrences)) = self
            .recap
            .listed
            .get(&conversation_id)
            .filter(|(listed_with, _)| recordings.as_ref() == Some(listed_with))
        {
            self.recap.listing = Load::Ready(occurrences.clone());
            if self.pane == ChannelPane::Recap {
                self.select_occurrence(0, cx);
            }
            return;
        }
        let generation = self.recap.generation;
        let walked_id = conversation_id.clone();
        let (receiver, task) = runtime::spawn_abortable(async move {
            Recap::new(engine.remote().session())
                .occurrences(&walked_id)
                .await
        });
        self.recap.listing_task = Some(task);
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(occurrences)) => Ok(occurrences),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                if generation != this.recap.generation {
                    return;
                }
                this.recap.listing_task = None;
                this.recap.listing = match outcome {
                    Ok(occurrences) => {
                        if let Some(recordings) = recordings {
                            this.recap
                                .listed
                                .insert(conversation_id, (recordings, occurrences.clone()));
                        }
                        this.load_expiry(&occurrences, cx);
                        Load::Ready(occurrences)
                    }
                    Err(reason) => Load::Failed(reason),
                };
                if this.pane == ChannelPane::Recap {
                    this.select_occurrence(0, cx);
                }
                this.show_asked_recap(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Outside a meeting chat there is no list of occurrences: the recordings of its calls are read
    /// from the cached messages.
    fn load_expiry_of_calls(&mut self, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let app = self.app.read(cx);
        let personal = app.mode.context == state::account_context::TeamsContext::Personal;
        if app.mode.demo || personal {
            return;
        }
        self.recap.expiry_days = expiry_days(&cached_expiry(app, &conversation_id), Utc::now());
        let store = app.store.clone();
        let generation = self.recap.generation;
        cx.spawn(async move |this, cx| {
            let occurrences: Vec<Occurrence> = cx
                .background_spawn(async move {
                    store
                        .saved_recordings(&conversation_id, None)
                        .unwrap_or_default()
                        .into_iter()
                        .take(EXPIRY_OCCURRENCES)
                        .map(occurrence_of_call)
                        .collect()
                })
                .await;
            this.update(cx, |this, cx| {
                if generation == this.recap.generation {
                    this.load_expiry(&occurrences, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The chat's recording lines and recap cards say when a recording expires; the value comes
    /// from the same SharePoint list item the Recap tab reads.
    fn load_expiry(&mut self, occurrences: &[Occurrence], cx: &mut Context<Self>) {
        let (Some(engine), Some(conversation_id)) =
            (self.app.read(cx).engine.clone(), self.conversation_id())
        else {
            return;
        };
        let newest: Vec<Occurrence> = occurrences
            .iter()
            .take(EXPIRY_OCCURRENCES)
            .cloned()
            .collect();
        if newest.is_empty() {
            return;
        }
        let receiver = runtime::spawn(async move {
            let recap = Recap::new(engine.remote().session());
            let mut found = Vec::new();
            for occurrence in newest {
                if let Ok(details) = recap.details(&occurrence).await {
                    found.push((occurrence.message_id, details.expires_at));
                }
            }
            found
        });
        cx.spawn(async move |this, cx| {
            let Ok(found) = receiver.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if this.conversation_id().as_deref() != Some(conversation_id.as_str()) {
                    return;
                }
                let state = this.app.read(cx);
                let mut cached = cached_expiry(state, &conversation_id);
                cached.extend(
                    found
                        .into_iter()
                        .filter_map(|(message_id, expires_at)| Some((message_id, expires_at?))),
                );
                if let Ok(json) = serde_json::to_string(&cached) {
                    let key = format!("{EXPIRY_CACHE_PREFIX}{conversation_id}");
                    state.store.set_meta(&key, &json).ok();
                }
                let expiry = expiry_days(&cached, Utc::now());
                if expiry != this.recap.expiry_days {
                    this.recap.expiry_days = expiry;
                    this.rebuild(false, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn meeting_info(&self, app: &AppState) -> MeetingInfo {
        let Some(current) = self.current.as_ref() else {
            return MeetingInfo::default();
        };
        let conversation_id = current.selection.conversation_id();
        MeetingInfo {
            title: Some(current.title.clone()),
            slots: app
                .calendar_events
                .iter()
                .filter(|event| event.thread_id.as_deref() == Some(conversation_id))
                .map(|event| MeetingSlot {
                    start: event.start,
                    end: event.end,
                })
                .collect(),
            expiry_days: self.recap.expiry_days.clone(),
        }
    }

    /// Teams opens a meeting chat recording in the Recap tab at its occurrence and plays any
    /// other recording (channel meetings) in the browser.
    pub(super) fn open_recording(
        &mut self,
        message_id: &str,
        url: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let occurrence = self
            .occurrences()
            .iter()
            .position(|occurrence| occurrence.message_id == message_id);
        match (occurrence, url) {
            (Some(index), _) if self.is_meeting_chat(cx) => {
                self.select_pane(ChannelPane::Recap, cx);
                if self.recap.selected != index {
                    self.select_occurrence(index, cx);
                }
            }
            (_, Some(url)) => app_base::open_link::open_url(cx, url),
            (_, None) => {}
        }
    }

    /// Teams opens the Recap tab for "Recap is ready", at the meeting that the entry is about.
    pub(super) fn open_recap_of(&mut self, link: RecapLink, cx: &mut Context<Self>) {
        self.recap.asked = Some(link);
        self.show_asked_recap(cx);
    }

    fn show_asked_recap(&mut self, cx: &mut Context<Self>) {
        if matches!(self.recap.listing, Load::Loading) {
            return;
        }
        let Some(link) = self.recap.asked.take() else {
            return;
        };
        let index = occurrence_of(self.occurrences(), &link);
        if self.occurrences().is_empty() {
            return;
        }
        self.select_pane(ChannelPane::Recap, cx);
        if self.recap.selected != index {
            self.select_occurrence(index, cx);
        }
    }

    pub(super) fn open_recap_pane(&mut self, cx: &mut Context<Self>) {
        self.recap.scroll.set_offset(Point::default());
        self.refresh_shared_items(cx);
        if self.recap.access != RecordingAccess::Open {
            self.select_occurrence(self.recap.selected, cx);
        } else if matches!(self.recap.details, Load::Loading) {
            self.select_occurrence(0, cx);
        }
    }

    fn select_occurrence(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(occurrence) = self.occurrences().get(index).cloned() else {
            return;
        };
        self.recap.selected = index;
        self.recap.details = Load::Loading;
        self.recap.transcript = Load::Loading;
        self.recap.attendance = Load::Loading;
        self.recap.access = RecordingAccess::Open;
        self.recap.generation += 1;
        let generation = self.recap.generation;
        cx.notify();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            let now = Utc::now();
            if demo_recap::is_without_access(&occurrence) {
                self.recap.access = RecordingAccess::Missing;
                self.recap.attendance = Load::Ready(demo_recap::attendance(now));
                return;
            }
            self.recap.details = Load::Ready(demo_recap::details(&occurrence, now));
            self.recap.transcript = Load::Ready(demo_recap::transcript());
            self.recap.attendance = Load::Ready(demo_recap::attendance(now));
            return;
        }
        let (Some(engine), Some(conversation_id)) = (engine, self.conversation_id()) else {
            return;
        };
        let attendance_engine = engine.clone();
        let held_at = occurrence.started_at;
        let loaded = runtime::spawn(async move {
            let recap = Recap::new(engine.remote().session());
            let details = match recap.details(&occurrence).await {
                Err(TranscriptError::AccessDenied) if occurrence.file.is_some() => {
                    let waits = recap.waits_for_access(&occurrence).await;
                    return Ok(Err(if waits {
                        RecordingAccess::Requested
                    } else {
                        RecordingAccess::Missing
                    }));
                }
                details => details?,
            };
            let transcript = recap.transcript(&details).await.ok();
            Ok::<_, TranscriptError>(Ok((details, transcript)))
        });
        let attendance = runtime::spawn(async move {
            Recap::new(attendance_engine.remote().session())
                .attendance(&conversation_id, held_at)
                .await
        });
        cx.spawn(async move |this, cx| {
            let loaded = match loaded.await {
                Ok(Ok(loaded)) => Ok(loaded),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                if generation != this.recap.generation {
                    return;
                }
                match loaded {
                    Ok(Err(access)) => this.recap.access = access,
                    Ok(Ok((details, transcript))) => {
                        this.recap.access = RecordingAccess::Open;
                        this.recap.details = Load::Ready(details);
                        this.recap.transcript = Load::Ready(transcript.unwrap_or_default());
                    }
                    Err(reason) => {
                        this.recap.details = Load::Failed(reason.clone());
                        this.recap.transcript = Load::Failed(reason);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let outcome = match attendance.await {
                Ok(Ok(attendance)) => Ok(attendance),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                if generation != this.recap.generation {
                    return;
                }
                this.recap.attendance = match outcome {
                    Ok(attendance) => Load::Ready(attendance),
                    Err(reason) => Load::Failed(reason),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn has_recap_tab(&self, cx: &App) -> bool {
        !self.occurrences().is_empty() && self.is_meeting_chat(cx)
    }

    pub(super) fn render_chat_tab_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.in_chat() {
            return None;
        }
        let extra = ChatExtraTabs {
            recap: self.has_recap_tab(cx),
            whiteboard: self.has_board_tab(cx),
            storyline: self.has_storyline_tab(cx),
        };
        let available = self.room_for_tabs(window, cx);
        Some(render_chat_bar(
            &self.channel_tabs,
            self.pane,
            extra,
            available,
            self.header_fit.record_tabs(),
            &self.tab_bar_actions(cx),
        ))
    }

    /// The keys that scroll the messages.
    pub(super) fn scroll_recap(
        &self,
        scroll: MessageScroll,
        overlap: Pixels,
        cx: &mut Context<Self>,
    ) {
        let page = &self.recap.scroll;
        let (shown, end) = (-page.offset().y, page.max_offset().y);
        let step = page.bounds().size.height - overlap;
        let to = match scroll {
            MessageScroll::PageUp => shown - step,
            MessageScroll::PageDown => shown + step,
            MessageScroll::Top => px(0.),
            MessageScroll::Bottom => end,
        };
        page.set_offset(point(px(0.), -to.min(end).max(px(0.))));
        cx.notify();
    }

    pub(super) fn shows_recap(&self) -> bool {
        self.recap_only || self.recap_active()
    }

    pub(super) fn render_recap(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let occurrences = self.recap.listing.ready().map_or(&[][..], Vec::as_slice);
        let ids = occurrences
            .iter()
            .map(|meeting| meeting.message_id.as_str());
        self.recap.meetings.follow(ids, cx);
        let view = cx.weak_entity();
        let run: RecapRun = Rc::new(move |command, window, cx| {
            view.update(cx, |this, cx| this.run_recap(command, window, cx))
                .ok();
        });
        let initial_items = self.initial_shared_items(cx);
        let initial_generation = self.initial_shared_generation();
        let file_indices: Rc<Vec<usize>> = Rc::new(
            initial_items
                .iter()
                .enumerate()
                .filter(|(_, item)| matches!(item.content, SharedContent::File(_)))
                .map(|(index, _)| index)
                .collect(),
        );
        let state = self.app.read(cx);
        let file_states = self.item_download_states(&state.downloads);
        let files = file_indices
            .iter()
            .map(|index| initial_items[*index].clone())
            .collect::<Vec<_>>();
        let file_labels = file_indices
            .iter()
            .map(|index| download_label(file_states.get(*index).and_then(Option::as_ref)))
            .collect();
        let file_run: SharedRun = {
            let view = cx.weak_entity();
            Rc::new(move |command, window, cx| {
                let command = match command {
                    SharedCommand::OpenItem(index) => {
                        let Some(&original) = file_indices.get(index) else {
                            return;
                        };
                        SharedCommand::RecapItem(
                            original,
                            initial_generation,
                            crate::views::shared_tab::MessageItemAction::Open,
                        )
                    }
                    SharedCommand::JumpToPost(index) => {
                        let Some(&original) = file_indices.get(index) else {
                            return;
                        };
                        SharedCommand::RecapItem(
                            original,
                            initial_generation,
                            crate::views::shared_tab::MessageItemAction::JumpToPost,
                        )
                    }
                    _ => return,
                };
                view.update(cx, |this, cx| this.run_shared(command, window, cx))
                    .ok();
            })
        };
        let can_delete = self.can_delete_recording(cx);
        render_recap(
            RecapView {
                occurrences: self.occurrences(),
                selected: self.recap.selected,
                meetings: &self.recap.meetings,
                scroll: &self.recap.scroll,
                window,
                access: self.recap.access,
                details: &self.recap.details,
                transcript: &self.recap.transcript,
                attendance: &self.recap.attendance,
                search: &self.recap_search,
                query: &self.recap.query,
                can_delete,
                in_own_window: self.recap_only,
                recording_state: self.download_state(RecapDownload::Recording),
                vtt_state: self.download_state(RecapDownload::Transcript(TranscriptFormat::Vtt)),
                docx_state: self.download_state(RecapDownload::Transcript(TranscriptFormat::Docx)),
                attendance_state: self.download_state(RecapDownload::Attendance),
                files: &files,
                file_labels,
                file_run,
                now: Utc::now(),
            },
            &run,
        )
    }

    fn recap_sharing(&self, cx: &App) -> Option<RecapShare> {
        let occurrence = self.selected_occurrence()?;
        let now = Local::now();
        let recap = SharedRecap {
            title: occurrence
                .recording_name
                .as_deref()
                .map(|name| name.trim_end_matches(".mp4").to_owned())
                .unwrap_or_else(|| tr("recap.recording")),
            date_line: occurrence_label(&occurrence, now.date_naive(), *now.offset()),
            can_grant: self.can_delete_recording(cx),
            url: occurrence.recording_url,
        };
        Some(recap_share(self.app.clone(), recap))
    }

    fn can_delete_recording(&self, cx: &App) -> bool {
        let my_user_id = self
            .app
            .read(cx)
            .directory
            .me
            .as_ref()
            .map(|me| me.user_id.as_str());
        match (self.selected_occurrence(), my_user_id) {
            (Some(occurrence), Some(my_user_id)) => {
                occurrence.organizer_id.as_deref() == Some(my_user_id)
            }
            _ => false,
        }
    }

    fn run_recap(&mut self, command: RecapCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            RecapCommand::Occurrence(index) => self.select_occurrence(index, cx),
            RecapCommand::PopOut => {
                if let Some(start) = self.recap_start() {
                    chat_pop_out::pop_out_recap(&self.app, start, cx);
                }
            }
            RecapCommand::Retry => {
                let downloads = &mut self.recap.downloads;
                downloads.retain(|_, state| !matches!(state, DownloadState::Failed(_)));
                self.select_occurrence(self.recap.selected, cx)
            }
            RecapCommand::Play => {
                if let Some(occurrence) = self.selected_occurrence() {
                    app_base::open_link::open_url(cx, &occurrence.recording_url);
                }
            }
            RecapCommand::CopyLink => {
                if let Some(share) = self.recap_sharing(cx) {
                    (share.copy_link)(cx)
                }
            }
            RecapCommand::Share => {
                if let Some(share) = self.recap_sharing(cx) {
                    (share.share)(cx)
                }
            }
            RecapCommand::Download(download) => self.pick_save_target(download, cx),
            RecapCommand::AskDelete => self.confirm_delete(window, cx),
            RecapCommand::KeepForever => self.remove_expiration(cx),
            RecapCommand::RequestAccess => self.open_access_request(window, cx),
        }
    }

    /// The page can show another meeting before the answer, so the question names it.
    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(occurrence), Some(asked), Some(details)) = (
            self.shown_occurrence(),
            self.shown_meeting(),
            self.recap.details.ready().cloned(),
        ) else {
            return;
        };
        let now = Local::now();
        let meeting = occurrence_label(occurrence, now.date_naive(), *now.offset());
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let (asked, details) = (asked.clone(), details.clone());
            let cancel = Button::new("recap-delete-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let delete = Button::new("recap-delete-confirm")
                .label(tr("common.delete"))
                .danger()
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.delete_recording(&asked, &details, cx))
                        .ok();
                    window.close_dialog(cx);
                });
            alert
                .title(delete_question())
                .description(meeting.clone())
                .footer(DialogFooter::new().child(cancel).child(delete))
                .on_ok(|_, _, _| false)
        });
    }

    fn delete_recording(
        &mut self,
        meeting: &MeetingKey,
        details: &RecordingDetails,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            self.finish_delete(meeting, Ok(()), cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        let (meeting, details) = (meeting.clone(), details.clone());
        let receiver = runtime::spawn(async move {
            Recap::new(engine.remote().session())
                .delete_recording(&details)
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| this.finish_delete(&meeting, outcome, cx))
                .ok();
        })
        .detach();
    }

    fn remove_expiration(&mut self, cx: &mut Context<Self>) {
        if let (Some(occurrence), Some(details)) = (
            self.selected_occurrence(),
            self.recap.details.ready().cloned(),
        ) {
            self.keep_recording(occurrence, Some(details), cx);
        }
    }

    /// "Remove expiration" on the recap card of a call, which has no Recap tab.
    pub(super) fn keep_call_recording(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let listed = self.occurrences().iter().cloned();
        let state = self.app.read(cx);
        let recordings = self
            .conversation_id()
            .and_then(|id| state.store.saved_recordings(&id, None).ok())
            .unwrap_or_default();
        let occurrence = listed
            .chain(recordings.into_iter().map(occurrence_of_call))
            .find(|occurrence| occurrence.message_id == message_id);
        if let Some(occurrence) = occurrence {
            self.keep_recording(occurrence, None, cx);
        }
    }

    fn keep_recording(
        &mut self,
        occurrence: Occurrence,
        details: Option<RecordingDetails>,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        if state.mode.demo {
            return self.finish_remove_expiration(&occurrence, Ok(()), cx);
        }
        let Some(engine) = state.engine.clone() else {
            return;
        };
        let asked = occurrence.clone();
        let receiver = runtime::spawn(async move {
            let recap = Recap::new(engine.remote().session());
            let details = match details {
                Some(details) => details,
                None => recap.details(&asked).await?,
            };
            recap.remove_expiration(&details).await
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                this.finish_remove_expiration(&occurrence, outcome, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_remove_expiration(
        &mut self,
        occurrence: &Occurrence,
        outcome: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if let Err(reason) = outcome {
            self.notice = Some(crate::i18n::tr_with(
                "conversation.notice.expiration_not_removed",
                &[("reason", &reason)],
            ));
            cx.notify();
            return;
        }
        if self.selected_occurrence().as_ref() == Some(occurrence)
            && let Load::Ready(details) = &mut self.recap.details
        {
            details.expires_at = None;
        }
        self.recap.expiry_days.remove(&occurrence.message_id);
        if let Some(conversation_id) = self.conversation_id() {
            let state = self.app.read(cx);
            let mut cached = cached_expiry(state, &conversation_id);
            cached.remove(&occurrence.message_id);
            if let Ok(json) = serde_json::to_string(&cached) {
                let key = format!("{EXPIRY_CACHE_PREFIX}{conversation_id}");
                state.store.set_meta(&key, &json).ok();
            }
        }
        self.rebuild(false, cx);
    }

    fn finish_delete(
        &mut self,
        meeting: &MeetingKey,
        outcome: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if let Err(reason) = outcome {
            self.notice = Some(crate::i18n::tr_with(
                "conversation.notice.recording_not_deleted",
                &[("reason", &reason)],
            ));
            cx.notify();
            return;
        }
        // Another chat can be open by now.
        if self.conversation_id().as_ref() != Some(&meeting.conversation_id) {
            return;
        }
        let Load::Ready(listed) = &mut self.recap.listing else {
            return;
        };
        let is_deleted = |other: &Occurrence| other.message_id == meeting.message_id;
        let Some(deleted) = listed.iter().position(is_deleted) else {
            return;
        };
        listed.remove(deleted);
        let empty = listed.is_empty();
        cx.notify();
        if empty {
            self.select_pane(ChannelPane::Posts, cx);
        } else if self.recap.selected == deleted {
            self.select_occurrence(0, cx);
        } else if self.recap.selected > deleted {
            self.recap.selected -= 1;
        }
    }

    fn download_state(&self, download: RecapDownload) -> Option<&DownloadState> {
        self.recap.downloads.get(&(self.shown_meeting()?, download))
    }

    fn recap_file(&self, download: RecapDownload) -> Option<RecapFile> {
        let report = match (download, self.recap.attendance.ready()) {
            (RecapDownload::Attendance, Some(Attendance::Report(report))) => Some(report.clone()),
            _ => None,
        };
        Some(RecapFile {
            key: (self.shown_meeting()?, download),
            occurrence: self.selected_occurrence()?,
            details: self.recap.details.ready().cloned(),
            report,
        })
    }

    fn pick_save_target(&mut self, download: RecapDownload, cx: &mut Context<Self>) {
        if matches!(
            self.download_state(download),
            Some(DownloadState::Saving(_))
        ) {
            return;
        }
        let Some(file) = self.recap_file(download) else {
            return;
        };
        let name = file.name();
        let receiver = cx.prompt_for_new_path(&downloads::downloads_directory(), Some(&name));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(target))) = receiver.await {
                this.update(cx, |this, cx| this.save_to(file, target, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn show_download(&mut self, key: RecapFileKey, state: DownloadState, cx: &mut Context<Self>) {
        self.recap.downloads.insert(key, state);
        cx.notify();
    }

    /// The button shows how it ended, and a screen reader says it while the meeting is shown.
    fn finish_download(
        &mut self,
        key: RecapFileKey,
        outcome: Result<PathBuf, String>,
        cx: &mut Context<Self>,
    ) {
        let state = finished_state(outcome);
        if self.shows_meeting(&key.0) {
            let result = download_label(Some(&state)).unwrap_or_default();
            self.say(counted(&download_name(key.1), result), cx);
        }
        self.show_download(key, state, cx);
    }

    fn save_to(&mut self, file: RecapFile, target: PathBuf, cx: &mut Context<Self>) {
        let key = file.key.clone();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if let Some(report) = &file.report {
            let outcome = write_attendance(&file.occurrence, report, target);
            return self.finish_download(key, outcome, cx);
        }
        if demo {
            let outcome = std::fs::write(&target, demo_recap::DEMO_FILE_BYTES)
                .map(|_| {
                    downloads::mark_download(&target, None);
                    target
                })
                .map_err(|error| short_error(&error));
            return self.finish_download(key, outcome, cx);
        }
        let Some(engine) = engine else {
            let reason = tr("conversation.notice.not_connected");
            return self.finish_download(key, Err(reason), cx);
        };
        self.show_download(key.clone(), DownloadState::Saving(0), cx);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<SaveEvent>();
        drop(runtime::spawn(async move {
            let outcome = save_download(&engine, file, target, &sender).await;
            let _ = sender.send(SaveEvent::Finished(outcome));
        }));
        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                let key = key.clone();
                let updated = this.update(cx, |this, cx| match event {
                    SaveEvent::Progress(percent) => {
                        this.show_download(key, DownloadState::Saving(percent), cx)
                    }
                    SaveEvent::Finished(outcome) => this.finish_download(key, outcome, cx),
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

fn write_attendance(
    occurrence: &Occurrence,
    report: &AttendanceReport,
    target: PathBuf,
) -> Result<PathBuf, String> {
    let title = save_name(occurrence, "csv");
    let title = title.trim_end_matches(".csv");
    std::fs::write(&target, attendance_file(title, report))
        .map(|()| {
            downloads::mark_download(&target, None);
            target
        })
        .map_err(|error| short_error(&error))
}

fn finished_state(outcome: Result<PathBuf, String>) -> DownloadState {
    match outcome {
        Ok(path) => DownloadState::Saved(path),
        Err(reason) => DownloadState::Failed(reason),
    }
}

async fn save_download(
    engine: &crate::backend::Engine,
    file: RecapFile,
    target: PathBuf,
    events: &tokio::sync::mpsc::UnboundedSender<SaveEvent>,
) -> Result<PathBuf, String> {
    let occurrence = file.occurrence;
    match file.key.1 {
        // Written from what the tab shows, without a request.
        RecapDownload::Attendance => {
            return Err(crate::i18n::tr("conversation.notice.not_connected"));
        }
        RecapDownload::Transcript(format) => {
            let recap = Recap::new(engine.remote().session());
            let details = match file.details {
                Some(details) => details,
                None => (recap.details(&occurrence).await).map_err(|error| short_error(&error))?,
            };
            let bytes = recap
                .transcript_file(&details, format)
                .await
                .map_err(|error| short_error(&error))?;
            std::fs::write(&target, bytes).map_err(|error| short_error(&error))?;
        }
        RecapDownload::Recording => {
            let mut saved = std::fs::File::create(&target).map_err(|error| short_error(&error))?;
            let progress = |percent| {
                let _ = events.send(SaveEvent::Progress(percent));
            };
            let result = engine
                .download_file(
                    &occurrence.recording_url,
                    |bytes: &[u8]| saved.write_all(bytes),
                    progress,
                )
                .await;
            if let Err(error) = result {
                drop(saved);
                let _ = std::fs::remove_file(&target);
                return Err(short_error(&error));
            }
        }
    }
    downloads::mark_download(&target, Some(&occurrence.recording_url));
    Ok(target)
}

/// Expiry from the last open, so the recording lines have their final text in the first frame.
fn cached_expiry(state: &AppState, conversation_id: &str) -> HashMap<String, DateTime<Utc>> {
    state
        .store
        .meta(&format!("{EXPIRY_CACHE_PREFIX}{conversation_id}"))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn occurrence_of_call(recording: store::SavedRecording) -> Occurrence {
    Occurrence {
        message_id: recording.message_id,
        started_at: Some(recording.created_at),
        recording_url: recording.url,
        recording_name: recording.name,
        duration_seconds: recording.duration_seconds,
        organizer_id: None,
        audio_only: false,
        file: None,
    }
}

fn expiry_days(
    expiry: &HashMap<String, DateTime<Utc>>,
    now: DateTime<Utc>,
) -> HashMap<String, i64> {
    expiry
        .iter()
        .map(|(message_id, expires_at)| (message_id.clone(), days_until_expiry(*expires_at, now)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Listed, MAX_LISTED_CHATS, occurrence_of};
    use chatsvc::{Occurrence, recap::RecordingFile};
    use state::app_page::RecapLink;

    #[test]
    fn a_recap_link_finds_its_recording_or_the_newest() {
        let recording = |item_id: Option<&str>| Occurrence {
            message_id: String::new(),
            started_at: None,
            recording_url: String::new(),
            recording_name: None,
            duration_seconds: None,
            organizer_id: None,
            audio_only: false,
            file: item_id.map(|item_id| RecordingFile {
                drive_id: "drive".into(),
                item_id: item_id.into(),
            }),
        };
        let occurrences = [recording(None), recording(Some("a")), recording(Some("b"))];
        let index = |drive_item_id: Option<&str>| {
            let link = RecapLink {
                chat_id: "chat".into(),
                drive_item_id: drive_item_id.map(str::to_owned),
            };
            occurrence_of(&occurrences, &link)
        };
        assert_eq!(index(Some("b")), 2);
        assert_eq!(index(Some("gone")), 0);
        assert_eq!(index(None), 0);
    }

    #[test]
    fn the_listing_cache_keeps_the_chats_listed_last() {
        let mut listed = Listed::default();
        for index in 0..=MAX_LISTED_CHATS {
            listed.insert(format!("chat-{index}"), index);
        }
        assert_eq!(listed.entries.len(), MAX_LISTED_CHATS);
        assert_eq!(listed.get("chat-0"), None);
        assert_eq!(listed.get("chat-1"), Some(&1));

        // Listing a chat again makes it the newest entry, so it outlives the ones listed before.
        listed.insert("chat-1".to_owned(), 100);
        listed.insert("another".to_owned(), 0);
        assert_eq!(listed.entries.len(), MAX_LISTED_CHATS);
        assert_eq!(listed.get("chat-1"), Some(&100));
        assert_eq!(listed.get("chat-2"), None);
    }
}

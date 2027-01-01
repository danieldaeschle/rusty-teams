use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chatsvc::{
    Attendee, Calendar, CalendarEvent, NewEvent, Repeat, ResponseType, ShowAs, Transcripts,
    apply_event_details, strip_html, truncate_preview,
};
use chrono::{DateTime, Utc};
use futures_util::{StreamExt as _, stream};
use mcp::{
    AbsenceInfo, ActivityInfo, AttendanceInfo, BusySlot, CalendarInfo, CallInfo, ConversationKind,
    CreatedMeeting, DirectoryPerson, DraftInfo, EncodedImage, FolderEdit, Invitation, ListChange,
    Meeting, MeetingAnswer, MeetingAttendee, MeetingDraft, MeetingEdit, MessageExtras,
    MessageTranslation, PersonAvailability, PersonDetails, PresenceInfo, ProposalMention,
    ReadReceiptInfo, ReceiptReaderInfo, ReviewedChange, SavedFile, SavedInfo, ScheduledInfo,
    SourceError, SourceFuture, TeamsSource, Transcript, TranscriptTurn,
};
use serde_json::Value;
use store::{MessageRecord, SavedRecording, Store};
use teams_core::{
    CallDirection, CallOutcome, CoreEvent, FolderChange, MentionInput, Translation,
    TranslationStatus, TranslationTrigger,
};

use super::image_scale::downscale;
use super::meeting_options;
use crate::activity::{Kind, server::feed_of};
use crate::backend::Engine;
use mcp::extras::{attached_files, image_kind, message_extras_with_names};
use state::call::schedule::options_target;
use state::draft_sync::{draft_text, text_draft};
use state::scheduled::{conversation_of, pending_drafts, thread_root_of};
use state::translation::TranslationState;

/// Meeting details asked for at the same time: a busy two months can hold hundreds.
const DETAIL_REQUESTS: usize = 6;
const IMAGE_WAIT: Duration = Duration::from_secs(10);
const GUEST_ORG_NO_CALENDAR: &str = "the calendar is not available while a guest org is open";

pub struct AppSource {
    store: Arc<Store>,
    engine: OnceLock<Arc<Engine>>,
    personal: Mutex<Option<session::Session>>,
    files_folder: OnceLock<PathBuf>,
}

fn activity_kind(kind: Kind) -> &'static str {
    match kind {
        Kind::Mention => "mention",
        Kind::Reply => "reply",
        Kind::Reaction => "reaction",
        Kind::MissedCall => "missed_call",
        Kind::Call => "call",
        Kind::Posted => "post",
        Kind::Team => "team",
        Kind::App => "app",
        Kind::Other => "other",
    }
}

impl AppSource {
    pub fn new(store: Arc<Store>) -> Self {
        AppSource {
            store,
            engine: OnceLock::new(),
            personal: Mutex::default(),
            files_folder: OnceLock::new(),
        }
    }

    /// `files_folder`: where `get_file` saves.
    pub fn set_engine(&self, engine: Arc<Engine>, files_folder: Option<PathBuf>) -> bool {
        if let Some(folder) = files_folder {
            let _ = self.files_folder.set(folder);
        }
        self.engine.set(engine).is_ok()
    }

    pub(super) fn set_personal_session(&self, session: Option<session::Session>) {
        *self.personal.lock().unwrap() = session;
    }

    fn engine(&self) -> Result<&Arc<Engine>, SourceError> {
        self.engine.get().ok_or(SourceError::NotConnected)
    }

    pub fn chats_changed_since(&self, since: DateTime<Utc>) -> HashSet<String> {
        let engine = self.engine.get();
        engine.map_or_else(HashSet::new, |engine| engine.chats_changed_since(since))
    }

    /// The Outlook calendar of the open org. A guest has no mailbox there, so a guest org has none.
    fn calendar_api(&self) -> Result<Calendar, SourceError> {
        let session = self.engine()?.remote().session();
        if session.tenant().is_some() {
            return Err(SourceError::Failed(GUEST_ORG_NO_CALENDAR.to_owned()));
        }
        Ok(Calendar::new(session))
    }

    async fn edit_meeting(&self, edit: &MeetingEdit) -> Result<(), SourceError> {
        let failed = |error: chatsvc::Error| SourceError::Failed(error.to_string());
        let calendar = self.calendar_api()?;
        let (graph_id, current) =
            (calendar.event_for_update(&edit.meeting.id, None).await).map_err(failed)?;
        let mut event = chatsvc::CalendarEvent::default();
        apply_event_details(&mut event, &current);
        let (original, edited) = edited_event(event, edit);
        let patch = chatsvc::event_update_body(&original, &edited, &current).ok_or_else(|| {
            SourceError::Failed(app_base::ui_locale::tr("calls.meeting.err_edit_outdated"))
        })?;
        (calendar.update_event(&graph_id, patch).await).map_err(failed)
    }

    async fn set_meeting_options(
        &self,
        meeting_id: &str,
        changes: &BTreeMap<String, String>,
    ) -> Result<(), SourceError> {
        let failed = |error: calling::Error| SourceError::Failed(error.to_string());
        let event = self.chosen_event(meeting_id).await?;
        let target = event.as_ref().and_then(options_target).ok_or_else(|| {
            SourceError::Failed(app_base::ui_locale::tr("calls.meeting.err_edit_outdated"))
        })?;
        let session = self.engine()?.remote().session();
        let before = calling::meeting_options::fetch(session, &target)
            .await
            .map_err(failed)?;
        let writes = before.changes(&meeting_options::edited(before.clone(), changes));
        calling::meeting_options::save(session, &target, &writes)
            .await
            .map(drop)
            .map_err(failed)
    }

    /// The event with this id, of yesterday or the next two months.
    async fn chosen_event(
        &self,
        event_id: &str,
    ) -> Result<Option<chatsvc::CalendarEvent>, SourceError> {
        let now = Utc::now();
        let (from, until) = (
            now - chrono::Duration::days(1),
            now + chrono::Duration::days(60),
        );
        let events = (self.calendar_api()?.calendar_view(from, until).await)
            .map_err(|error| SourceError::Failed(error.to_string()))?;
        Ok(events.into_iter().find(|event| event.object_id == event_id))
    }

    /// A picture of `message` as it was sent, fetched when it is not cached.
    async fn stored_picture(
        &self,
        message: &MessageRecord,
        image_id: &str,
    ) -> Result<(teams_core::ImageRef, Vec<u8>), SourceError> {
        let engine = self.engine()?;
        let image = teams_core::images(message)
            .into_iter()
            .find(|image| image.id == image_id)
            .ok_or_else(|| SourceError::Failed(format!("unknown image_id {image_id}")))?;
        let mut events = engine.subscribe();
        if engine.image(image.key()).is_none() {
            engine.fetch_image(&image).await.map_err(|error| {
                SourceError::Failed(format!("image could not be fetched: {error}"))
            })?;
        }
        let stored = match engine.image(image.key()) {
            Some(stored) => stored,
            None => {
                wait_for_image(&mut events, image.key()).await;
                if engine.image(image.key()).is_none() {
                    engine.fetch_image(&image).await.map_err(|error| {
                        SourceError::Failed(format!("image could not be fetched: {error}"))
                    })?;
                }
                engine.image(image.key()).ok_or_else(|| {
                    SourceError::Failed("the image is still loading, try again".to_owned())
                })?
            }
        };
        Ok((image, stored.bytes))
    }
}

impl TeamsSource for AppSource {
    fn store(&self) -> Result<Arc<Store>, SourceError> {
        Ok(self.store.clone())
    }

    fn me_id(&self) -> Option<String> {
        crate::data::me(&self.store).map(|person| person.user_id)
    }

    fn connected(&self) -> bool {
        // A personal account has a session of its own and no work connection.
        let personal = self.personal.lock().unwrap();
        self.engine().is_ok() || (personal.as_ref()).is_some_and(|session| !session.is_revoked())
    }

    fn person<'a>(&'a self, user_id: &'a str) -> SourceFuture<'a, PersonDetails> {
        Box::pin(async move {
            let profile = (self.engine()?.person_profile(user_id).await)
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(PersonDetails {
                email: profile.email,
                job_title: profile.job_title,
                department: profile.department,
                company: profile.company,
                office: profile.office_location,
                work_phones: profile.work_phones,
                mobile_phone: profile.mobile_phone,
                manager: profile.manager.and_then(|manager| manager.display_name),
                time_zone: profile.calendar.time_zone,
                status_message: profile.status_message,
                out_of_office: profile.out_of_office,
            })
        })
    }

    fn presences<'a>(&'a self, people: &'a [String]) -> SourceFuture<'a, Vec<PresenceInfo>> {
        Box::pin(async move {
            let personal = self.personal.lock().unwrap().clone();
            let found = if let Some(session) = personal {
                if session.is_revoked() {
                    return Err(SourceError::NotConnected);
                }
                let key = session.cache_key();
                let transport = chatsvc::personal::PersonalCookieTransport::new(&session);
                let result = chatsvc::personal::presences(&transport, people).await;
                let current = self.personal.lock().unwrap();
                if session.is_revoked()
                    || current.as_ref().map(session::Session::cache_key) != Some(key)
                {
                    return Err(SourceError::NotConnected);
                }
                result
            } else {
                chatsvc::PresenceLookup::new(self.engine()?.remote().session())
                    .presences(people)
                    .await
            }
            .map_err(|_| SourceError::Failed("Teams presence lookup failed".to_owned()))?;
            Ok(found
                .into_iter()
                .map(|person| PresenceInfo {
                    user_id: person.user_id,
                    availability: person.availability,
                    activity: person.activity,
                })
                .collect())
        })
    }

    fn message_extras(&self, message: &MessageRecord, my_user_id: Option<&str>) -> MessageExtras {
        message_extras_with_names(&self.store, message, my_user_id)
    }

    fn receipts_shown(&self) -> bool {
        (teams_core::stored_chat_settings(&self.store).settings()).read_receipts
    }

    fn refresh_receipts<'a>(&'a self, conversation_id: &'a str) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            let engine = self.engine()?;
            engine
                .refresh_receipts(conversation_id)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn read_receipt(&self, message: &MessageRecord) -> Option<ReadReceiptInfo> {
        let engine = self.engine().ok()?;
        match engine.receipt_state_for(message) {
            teams_core::ReceiptState::Sent => Some(ReadReceiptInfo::Sent),
            teams_core::ReceiptState::Read {
                readers,
                total_others,
            } => Some(ReadReceiptInfo::Read {
                readers: readers
                    .into_iter()
                    .map(|reader| ReceiptReaderInfo {
                        name: reader.name,
                        at: reader.at.to_rfc3339(),
                    })
                    .collect(),
                total_others,
            }),
            teams_core::ReceiptState::Unknown => None,
        }
    }

    fn image_dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        crate::inline_image::dimensions_of(bytes)
    }

    fn rendered_text(&self, markdown: &str) -> String {
        teams_core::Draft::from_markdown(markdown).text().to_owned()
    }

    fn plain_mention_spans(
        &self,
        markdown: &str,
        names: &[String],
        ignore_case: bool,
    ) -> Vec<Vec<std::ops::Range<usize>>> {
        let draft = teams_core::Draft::from_markdown(markdown);
        names
            .iter()
            .map(|name| teams_core::plain_mention_spans(&draft, name, ignore_case))
            .collect()
    }

    fn reaction_supported(&self, emoji: &str) -> bool {
        chatsvc::emotion_key(emoji).is_some()
    }

    fn image<'a>(
        &'a self,
        message: &'a MessageRecord,
        image_id: &'a str,
        max_edge: u32,
    ) -> SourceFuture<'a, EncodedImage> {
        Box::pin(async move {
            let (image, bytes) = self.stored_picture(message, image_id).await?;
            let kind = image.kind();
            let scaled = tokio::task::spawn_blocking(move || downscale(&bytes, max_edge))
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?
                .map_err(SourceError::Failed)?;
            Ok(EncodedImage {
                bytes: scaled.bytes,
                mime_type: scaled.mime_type.to_owned(),
                kind: image_kind(kind),
                alt: image.alt,
                width: scaled.width,
                height: scaled.height,
            })
        })
    }

    fn picture_file<'a>(
        &'a self,
        message: &'a MessageRecord,
        image_id: &'a str,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(async move {
            let folder = self
                .files_folder
                .get()
                .ok_or_else(|| SourceError::Failed("there is no folder for files".to_owned()))?
                .clone();
            let (picture, bytes) = self.stored_picture(message, image_id).await?;
            let name = message.message_id.clone();
            tokio::task::spawn_blocking(move || {
                super::files::save_picture(&folder, &name, &picture.url, &bytes)
            })
            .await
            .map_err(|error| SourceError::Failed(error.to_string()))?
        })
    }

    fn file<'a>(
        &'a self,
        message: &'a MessageRecord,
        file_id: &'a str,
        max_edge: u32,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(async move {
            let engine = self.engine()?;
            let folder = self
                .files_folder
                .get()
                .ok_or_else(|| SourceError::Failed("there is no folder for files".to_owned()))?;
            let (_, card) = attached_files(message)
                .into_iter()
                .find(|(id, _)| id.as_deref() == Some(file_id))
                .ok_or_else(|| SourceError::Failed(format!("unknown file_id {file_id}")))?;
            super::files::download(engine, &card, folder, max_edge).await
        })
    }

    fn refresh_recent(&self, conversation_ids: Vec<String>) -> SourceFuture<'_, ()> {
        Box::pin(async move {
            // A personal account has no engine.
            let personal = self.personal.lock().unwrap().clone();
            if let Some(session) = personal {
                if session.is_revoked() {
                    return Err(SourceError::NotConnected);
                }
                let mut loaded = true;
                for id in &conversation_ids {
                    loaded &=
                        state::outbox::refresh_personal_conversation(&session, &self.store, id)
                            .await;
                }
                return if loaded {
                    Ok(())
                } else {
                    Err(SourceError::Failed(
                        "the messages were not loaded".to_owned(),
                    ))
                };
            }
            let engine = self.engine()?;
            let mut result = Ok(());
            for conversation_id in conversation_ids {
                match engine.fetch_newer(&conversation_id).await {
                    // Teams creates a new chat with its first message.
                    Err(error) if !error.is_missing_thread() => {
                        result = Err(SourceError::Failed(error.to_string()));
                    }
                    // The app can have closed before it loaded a channel's older posts.
                    Ok(_) => {
                        let _ = engine.fill_channel(&conversation_id).await;
                    }
                    Err(_) => {}
                }
            }
            result
        })
    }

    fn load_older(&self, conversation_id: String) -> SourceFuture<'_, ()> {
        Box::pin(async move {
            // A personal account has no engine.
            let personal = self.personal.lock().unwrap().clone();
            if let Some(session) = personal {
                let store = self.store.clone();
                return state::personal_sync::load_older_personal(session, store, conversation_id)
                    .await
                    .map(drop)
                    .map_err(|error| SourceError::Failed(error.to_string()));
            }
            match self.engine()?.load_older(&conversation_id).await {
                // Teams creates a new chat with its first message.
                Err(error) if !error.is_missing_thread() => {
                    Err(SourceError::Failed(error.to_string()))
                }
                _ => Ok(()),
            }
        })
    }

    fn calendar(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        include_details: bool,
    ) -> SourceFuture<'_, Vec<Meeting>> {
        if include_details {
            return self.calendar_page(start, end, 0..usize::MAX);
        }
        Box::pin(async move {
            let events = (self.calendar_api()?.calendar_view(start, end).await)
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(events
                .into_iter()
                .filter(|event| !event.cancelled)
                .map(|event| meeting_from_event(event, false))
                .collect())
        })
    }

    fn calendar_page(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        detailed: Range<usize>,
    ) -> SourceFuture<'_, Vec<Meeting>> {
        Box::pin(async move {
            let calendar = self.calendar_api()?;
            let mut events = calendar
                .calendar_view(start, end)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            let count = events.len();
            let shown = &mut events[detailed.start.min(count)..detailed.end.min(count)];
            // Cancelled events also get details: a list payload can omit the iCal UID that
            // a sync needs to match the deletion.
            let ids: Vec<(String, Option<String>)> = shown
                .iter()
                .map(|event| (event.object_id.clone(), event.ical_uid.clone()))
                .collect();
            let details: Vec<Option<Value>> = stream::iter(ids)
                .map(|(id, ical_uid)| {
                    let calendar = &calendar;
                    async move { calendar.event_details(&id, ical_uid.as_deref()).await.ok() }
                })
                .buffered(DETAIL_REQUESTS)
                .collect()
                .await;
            for (event, details) in shown.iter_mut().zip(&details) {
                if let Some(details) = details {
                    apply_event_details(event, details);
                }
            }
            let agendas: HashMap<String, Value> = stream::iter(masters_with_agenda(shown))
                .map(|master| async {
                    let details = calendar.event_details(&master, None).await.ok()?;
                    Some((master, agenda_only(&details)))
                })
                .buffered(DETAIL_REQUESTS)
                .filter_map(|agenda| async { agenda })
                .collect()
                .await;
            for event in shown.iter_mut().filter(|event| event.body_html.is_none()) {
                if let Some(agenda) = event
                    .series_master_id
                    .as_ref()
                    .and_then(|master| agendas.get(master))
                {
                    apply_event_details(event, agenda);
                }
            }
            Ok(events
                .into_iter()
                .map(|event| meeting_from_event(event, true))
                .collect())
        })
    }

    fn gifs(&self, query: String) -> SourceFuture<'_, Vec<store::GifRecord>> {
        Box::pin(async move {
            let language = app_base::ui_locale::active_language();
            let found = self.engine()?.search_gifs(&query, &language).await;
            let found = found.map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(found
                .into_iter()
                .map(|gif| store::GifRecord {
                    url: gif.url,
                    title: gif.title,
                    width: gif.width,
                    height: gif.height,
                })
                .collect())
        })
    }

    fn availability(
        &self,
        emails: Vec<String>,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> SourceFuture<'_, Vec<PersonAvailability>> {
        Box::pin(async move {
            let schedules = self
                .calendar_api()?
                .schedules(&emails, start, end)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(schedules
                .into_iter()
                .map(|schedule| PersonAvailability {
                    email: schedule.email,
                    busy: schedule
                        .busy
                        .into_iter()
                        .map(|slot| BusySlot {
                            start: slot.start,
                            end: slot.end,
                            status: slot.status,
                        })
                        .collect(),
                    error: schedule.error,
                })
                .collect())
        })
    }

    fn create_meeting(&self, draft: MeetingDraft) -> SourceFuture<'_, CreatedMeeting> {
        Box::pin(async move {
            let calendar = self.calendar_api()?;
            let engine = self.engine()?;
            let mut names = Vec::with_capacity(draft.attendees.len());
            for address in &draft.attendees {
                let users = engine.search_people(address).await.unwrap_or_default();
                names.push(users.into_iter().find_map(|user| user.display_name));
            }
            let created = calendar
                .create_event(&new_event(draft, names))
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(CreatedMeeting {
                join_url: created.join_url,
            })
        })
    }

    fn person_by_email<'a>(&'a self, email: &'a str) -> SourceFuture<'a, Option<DirectoryPerson>> {
        Box::pin(async move {
            let engine = self.engine()?;
            let users = engine
                .search_people(email)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(users
                .into_iter()
                .find(|user| {
                    !user.id.is_empty()
                        && teams_core::native::user_has_address(
                            user.mail.as_deref(),
                            user.user_principal_name.as_deref(),
                            email,
                        )
                })
                .map(|user| DirectoryPerson {
                    name: user.display_name.unwrap_or_else(|| email.to_owned()),
                    user_id: user.id,
                }))
        })
    }

    fn transcript<'a>(&'a self, meeting_chat_id: &'a str) -> SourceFuture<'a, Transcript> {
        Box::pin(async move {
            let engine = self.engine()?;
            let transcript = Transcripts::new(engine.remote().session())
                .for_meeting_chat(meeting_chat_id)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(meeting_transcript(transcript))
        })
    }

    fn recording_transcript<'a>(
        &'a self,
        meeting_chat_id: &'a str,
        recording: SavedRecording,
    ) -> SourceFuture<'a, Transcript> {
        Box::pin(async move {
            let engine = self.engine()?;
            let transcript = Transcripts::new(engine.remote().session())
                .for_chat_recording(meeting_chat_id, &recording.message_id)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(meeting_transcript(transcript))
        })
    }

    fn saved_messages(&self) -> SourceFuture<'_, Vec<SavedInfo>> {
        Box::pin(async move {
            let saved = self
                .engine()?
                .list_saved()
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok(saved
                .into_iter()
                .map(|entry| SavedInfo {
                    conversation_id: entry.conversation_id,
                    message_id: entry.message_id,
                    root_id: entry.root_id,
                    sender: entry.author_name,
                    sender_id: entry.author_id,
                    preview: entry.preview,
                    saved_at: entry.saved_at,
                })
                .collect())
        })
    }

    fn scheduled_messages(&self) -> SourceFuture<'_, Vec<ScheduledInfo>> {
        Box::pin(async move {
            let drafts = self
                .engine()?
                .draft_list()
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            // Teams still lists a message for a moment after it went out.
            Ok(pending_drafts(drafts.scheduled, Utc::now())
                .into_iter()
                .map(|draft| ScheduledInfo {
                    conversation_id: conversation_of(&draft.inner_thread_id).to_owned(),
                    thread_root_id: thread_root_of(&draft.inner_thread_id).map(str::to_owned),
                    text: teams_core::scheduled_draft_record(&draft)
                        .map(|record| teams_core::readable_text(&record))
                        .unwrap_or_default(),
                    send_at: draft.send_at,
                    delivery_state: draft.delivery_state,
                    id: draft.id,
                })
                .collect())
        })
    }

    fn pinned_messages<'a>(&'a self, conversation_id: &'a str) -> SourceFuture<'a, Vec<String>> {
        Box::pin(async move {
            let engine = self.engine()?;
            let ids: Vec<String> = engine
                .pinbar(conversation_id)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?
                .messages
                .into_iter()
                .map(|pin| pin.message_id)
                .collect();
            for id in &ids {
                // A pinned message that Teams no longer gives out must not hide the others.
                engine
                    .load_missing_messages(conversation_id, std::slice::from_ref(id))
                    .await
                    .ok();
            }
            Ok(ids)
        })
    }

    fn set_post_followed<'a>(
        &'a self,
        channel_id: &'a str,
        post_id: &'a str,
        followed: bool,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            self.engine()?
                .set_post_followed(channel_id, post_id, followed)
                .await
                .map(drop)
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn set_saved<'a>(
        &'a self,
        conversation_id: &'a str,
        message_id: &'a str,
        root_id: Option<&'a str>,
        saved: bool,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            self.engine()?
                .set_saved(conversation_id, message_id, root_id, saved)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn translate_message<'a>(
        &'a self,
        conversation_id: &'a str,
        message_id: &'a str,
        language: Option<&'a str>,
    ) -> SourceFuture<'a, MessageTranslation> {
        Box::pin(async move {
            let failed = |error: String| SourceError::Failed(error);
            let engine = self.engine()?;
            let mut settings = TranslationState::default();
            settings.load(&self.store);
            let target = match language {
                Some(asked) => settings.target_for(asked).ok_or_else(|| {
                    SourceError::Argument(format!("Teams does not translate into {asked}"))
                })?,
                None => settings.target(),
            };
            let ids = [message_id.to_owned()];
            let found = engine
                .translate_messages(
                    conversation_id,
                    &ids,
                    &target,
                    &TranslationTrigger::OnDemand,
                )
                .await
                .map_err(|error| failed(error.to_string()))?
                .into_iter()
                .find(|translation| translation.message_id == message_id);
            translation_of(found, target)
        })
    }

    fn recording_file(&self, recording: SavedRecording) -> SourceFuture<'_, SavedFile> {
        Box::pin(async move {
            let engine = self.engine()?;
            let folder = self
                .files_folder
                .get()
                .ok_or_else(|| SourceError::Failed("there is no folder for files".to_owned()))?;
            super::files::download_recording(engine, &recording, folder).await
        })
    }

    fn message_link<'a>(
        &'a self,
        conversation_id: &'a str,
        message_id: &'a str,
    ) -> SourceFuture<'a, String> {
        Box::pin(async move {
            self.engine()?
                .message_link(conversation_id, message_id)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn edit_folders(&self, edit: FolderEdit) -> SourceFuture<'_, ()> {
        Box::pin(async move {
            let change = match edit {
                FolderEdit::Create { title } => FolderChange::Create {
                    name: title,
                    emoji: None,
                },
                FolderEdit::Rename { folder_id, title } => FolderChange::Rename {
                    folder_id,
                    name: Some(title),
                    emoji: None,
                },
                FolderEdit::Delete { folder_id } => FolderChange::Delete { folder_id },
            };
            self.engine()?
                .change_folders(change)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn activity(&self) -> Result<Vec<ActivityInfo>, SourceError> {
        let Some(snapshot) = teams_core::stored_activity_feed(&self.store) else {
            return Ok(Vec::new());
        };
        let feed = feed_of(&snapshot, 0);
        let mut entries: Vec<ActivityInfo> = feed
            .entries()
            .iter()
            .map(|entry| {
                let sender = entry.latest_actor();
                ActivityInfo {
                    id: entry.id.clone(),
                    kind: activity_kind(entry.kind),
                    conversation_id: entry.conversation_id.clone(),
                    message_id: entry.source_message_id().to_owned(),
                    sender: sender
                        .filter(|sender| !sender.is_unresolved())
                        .map(|sender| sender.name.clone()),
                    sender_id: sender.and_then(|sender| sender.user_id.clone()),
                    preview: entry.preview.clone(),
                    emojis: entry.glyphs.clone(),
                    count: entry.count,
                    time: entry.updated_at,
                    read: entry.read,
                }
            })
            .collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
        Ok(entries)
    }

    fn mark_activity_read<'a>(&'a self, id: &'a str) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            self.engine()?
                .mark_activity_read(id)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn mark_unread_from<'a>(
        &'a self,
        conversation_id: &'a str,
        time: DateTime<Utc>,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            self.engine()?
                .mark_unread_from(conversation_id, time)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn attendance<'a>(
        &'a self,
        meeting_chat_id: &'a str,
    ) -> SourceFuture<'a, Option<Vec<AttendanceInfo>>> {
        Box::pin(async move {
            let engine = self.engine()?;
            let report = chatsvc::Recap::new(engine.remote().session())
                .attendance(meeting_chat_id, None)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            let chatsvc::Attendance::Report(chatsvc::AttendanceReport { people, .. }) = report
            else {
                return Ok(None);
            };
            Ok(Some(
                people
                    .into_iter()
                    .map(|person| AttendanceInfo {
                        name: person.name,
                        joined_at: person.joined_at,
                        left_at: person.left_at,
                        duration_seconds: person.duration_seconds,
                    })
                    .collect(),
            ))
        })
    }

    fn call_log(&self) -> SourceFuture<'_, Vec<CallInfo>> {
        Box::pin(async move {
            let entries = (self.engine()?.list_call_logs().await)
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            let mut calls: Vec<CallInfo> = entries
                .into_iter()
                .map(|entry| CallInfo {
                    id: entry.call_id,
                    started_at: entry.started_at,
                    duration_seconds: entry.duration_seconds,
                    incoming: entry.direction == CallDirection::Incoming,
                    outcome: match entry.outcome {
                        CallOutcome::Accepted => "accepted",
                        CallOutcome::Missed => "missed",
                        CallOutcome::Declined => "declined",
                    },
                    meeting: entry.is_meeting,
                    person_id: entry.peer_id,
                    person: entry.peer_name,
                    conversation_id: entry.thread_id,
                })
                .collect();
            calls.sort_by_key(|call| std::cmp::Reverse(call.started_at));
            Ok(calls)
        })
    }

    fn set_categories<'a>(
        &'a self,
        meeting_id: &'a str,
        names: Vec<String>,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            let change = chatsvc::EventChange::Categories(names);
            (self.calendar_api()?)
                .change_event(meeting_id, None, &change)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn calendars(&self) -> Result<Vec<CalendarInfo>, SourceError> {
        let calendars = store::load_calendar_accounts(&self.store).outlook_calendars;
        Ok((calendars.into_iter())
            .map(|calendar| CalendarInfo {
                kind: match (calendar.group, calendar.shared) {
                    (true, _) => "group",
                    (false, true) => "shared",
                    (false, false) => "mailbox",
                },
                id: calendar.id,
                title: calendar.name,
                shown: calendar.selected,
            })
            .collect())
    }

    fn other_calendar<'a>(
        &'a self,
        calendar_id: &'a str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> SourceFuture<'a, Vec<Meeting>> {
        Box::pin(async move {
            let accounts = store::load_calendar_accounts(&self.store);
            let known = (accounts.outlook_calendars.into_iter())
                .find(|calendar| calendar.id == calendar_id)
                .ok_or_else(|| SourceError::Failed("the calendar is gone".to_owned()))?;
            let calendar = chatsvc::OtherCalendar {
                id: known.id,
                name: known.name,
                group: known.group,
                owned: !known.shared,
            };
            let events = (self.calendar_api()?)
                .other_calendar_view(&calendar, start, end)
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            Ok((events.into_iter())
                .filter(|event| !event.cancelled)
                .map(|event| meeting_from_event(event, false))
                .collect())
        })
    }

    fn meeting<'a>(&'a self, meeting_id: &'a str) -> SourceFuture<'a, Option<Meeting>> {
        Box::pin(async move {
            let Some(mut event) = self.chosen_event(meeting_id).await? else {
                return Ok(None);
            };
            let details = self
                .calendar_api()?
                .event_details(&event.object_id, event.ical_uid.as_deref())
                .await
                .map_err(|error| SourceError::Failed(error.to_string()))?;
            apply_event_details(&mut event, &details);
            let options = match options_target(&event) {
                Some(target) => {
                    let session = self.engine()?.remote().session();
                    match calling::meeting_options::fetch(session, &target).await {
                        Ok(options) => meeting_options::named(&options),
                        Err(error) => {
                            log::warn!("meeting options not read: {error}");
                            BTreeMap::new()
                        }
                    }
                }
                None => BTreeMap::new(),
            };
            Ok(Some(Meeting {
                options,
                ..meeting_from_event(event, true)
            }))
        })
    }

    fn invitation<'a>(&'a self, meeting_id: &'a str) -> SourceFuture<'a, Option<Invitation>> {
        Box::pin(async move {
            let event = self.chosen_event(meeting_id).await?;
            Ok(event.map(|event| Invitation {
                own: event.response == ResponseType::Organizer,
                meeting: event.is_meeting(),
                online: event.online,
                cancelled: event.cancelled,
                title: event.subject,
                start: event.start,
                end: event.end,
                all_day: event.all_day,
            }))
        })
    }

    fn absence(&self) -> SourceFuture<'_, AbsenceInfo> {
        Box::pin(async move {
            let failed = |error: String| SourceError::Failed(error);
            let mailbox = (self.engine()?.remote().mailbox_settings().await)
                .map_err(|error| failed(error.to_string()))?;
            let replies = (mailbox.automatic_replies.as_ref())
                .ok_or_else(|| failed("Outlook did not send the automatic replies".to_owned()))?;
            let zone = (mailbox.working_hours.as_ref()).and_then(|it| it.time_zone.as_deref());
            let settings = state::out_of_office::from_mailbox(replies, zone, Utc::now());
            let windowed =
                settings.scheduled && !settings.start_unresolved && !settings.end_unresolved;
            Ok(AbsenceInfo {
                enabled: settings.enabled,
                reply: settings.internal_message,
                external_reply: settings
                    .send_outside_org
                    .then_some(settings.external_message),
                since: windowed.then_some(settings.start),
                until: windowed.then_some(settings.end),
            })
        })
    }

    fn change_chat<'a>(
        &'a self,
        conversation_id: &'a str,
        change: ReviewedChange,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            let engine = self.engine()?;
            match change {
                ReviewedChange::Rename(title) => engine.rename_chat(conversation_id, &title).await,
                ReviewedChange::AddPeople(people) => {
                    let people: Vec<store::MemberRecord> = (people.into_iter())
                        .map(|person| store::MemberRecord {
                            user_id: Some(person.user_id),
                            display_name: person.name,
                        })
                        .collect();
                    let share = chatsvc::HistoryShare::None;
                    engine
                        .add_chat_members(conversation_id, &people, share)
                        .await
                }
                ReviewedChange::RemovePeople(people) => {
                    for person in people {
                        engine
                            .remove_chat_member(conversation_id, &person.user_id)
                            .await
                            .map_err(|error| {
                                SourceError::Failed(format!("{}: {error}", person.name))
                            })?;
                    }
                    Ok(())
                }
                ReviewedChange::Leave => engine.leave_chat(conversation_id).await,
                ReviewedChange::ClearHistory => engine.remove_chat_history(conversation_id).await,
                ReviewedChange::PinMessage {
                    message_id,
                    pinned: true,
                    ..
                } => engine.pin_message(conversation_id, &message_id).await,
                ReviewedChange::PinMessage { message_id, .. } => {
                    unpin(engine.as_ref(), conversation_id, &message_id).await
                }
                ReviewedChange::RestoreMessage {
                    conversation_id,
                    message_id,
                    ..
                } => {
                    engine
                        .undo_soft_delete_message(&conversation_id, &message_id)
                        .await
                }
                ReviewedChange::DeleteRecording {
                    conversation_id,
                    message_id,
                    url,
                    ..
                } => {
                    let recording = (self.store)
                        .saved_recording(&conversation_id, &message_id)
                        .map_err(|error| SourceError::Failed(error.to_string()))?
                        .filter(|recording| recording.url == url)
                        .ok_or_else(recording_gone)?;
                    let recap = chatsvc::Recap::new(engine.remote().session());
                    let deleted = async {
                        let file = recap.details(&occurrence_of(recording)).await?;
                        recap.delete_recording(&file).await
                    };
                    return deleted.await.map_err(|error| match error {
                        chatsvc::TranscriptError::NoRecording => recording_gone(),
                        error => SourceError::Failed(error.to_string()),
                    });
                }
                ReviewedChange::NewChat { people, title } => {
                    let ids: Vec<String> =
                        (people.into_iter()).map(|person| person.user_id).collect();
                    match ids.as_slice() {
                        [one] => engine.create_one_on_one(one).await,
                        ids => engine.create_group(ids, title.as_deref()).await,
                    }
                    .map(drop)
                }
                ReviewedChange::Respond(response) => {
                    let reply = match response.answer {
                        MeetingAnswer::Yes => chatsvc::Reply::Accept,
                        MeetingAnswer::No => chatsvc::Reply::Decline,
                        MeetingAnswer::Maybe => chatsvc::Reply::Tentative,
                    };
                    return self
                        .calendar_api()?
                        .respond(&response.meeting_id, None, reply, true, &response.comment)
                        .await
                        .map_err(|error| SourceError::Failed(error.to_string()));
                }
                ReviewedChange::DeleteMeeting { meeting, .. } => {
                    return self
                        .calendar_api()?
                        .delete_event(&meeting.id, None)
                        .await
                        .map_err(|error| SourceError::Failed(error.to_string()));
                }
                ReviewedChange::AddFiles {
                    channel_id, files, ..
                } => add_files(engine.as_ref(), &channel_id, files).await,
                ReviewedChange::EditMeeting(edit) => return self.edit_meeting(&edit).await,
                ReviewedChange::SetMeetingOptions { meeting, options } => {
                    return self.set_meeting_options(&meeting.id, &options).await;
                }
                ReviewedChange::ForwardMeeting(forward) => {
                    let people = (forward.to.iter()).map(|address| chatsvc::Attendee {
                        name: address.clone(),
                        address: address.clone(),
                    });
                    let people: Vec<_> = people.collect();
                    return self
                        .calendar_api()?
                        .forward(&forward.meeting.id, None, &people, &forward.comment)
                        .await
                        .map_err(|error| SourceError::Failed(error.to_string()));
                }
                ReviewedChange::Call { .. }
                | ReviewedChange::CallShare { .. }
                | ReviewedChange::CallParticipants { .. }
                | ReviewedChange::CallTransfer { .. }
                | ReviewedChange::CallSet { .. }
                | ReviewedChange::CallReact { .. }
                | ReviewedChange::SetStatus(_)
                | ReviewedChange::ResetStatus
                | ReviewedChange::SetAbsence(_)
                | ReviewedChange::ClearAbsence => {
                    return Err(SourceError::Unsupported("changing the status of a chat"));
                }
            }
            .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn draft(&self, conversation_id: &str) -> Result<Option<DraftInfo>, SourceError> {
        let failed = |error: store::Error| SourceError::Failed(error.to_string());
        let Some(record) = self.store.draft(conversation_id).map_err(failed)? else {
            return Ok(None);
        };
        // One this version cannot read may hold anything.
        let (text, has_more) =
            draft_text(&record).unwrap_or_else(|| (record.preview.clone(), true));
        Ok(Some(DraftInfo {
            text,
            updated_at: record.updated_at,
            has_more,
        }))
    }

    fn replace_draft(
        &self,
        conversation_id: &str,
        text: Option<(&str, &[ProposalMention])>,
    ) -> Result<(), SourceError> {
        let failed = |error: store::Error| SourceError::Failed(error.to_string());
        let record = text
            .map(|(markdown, mentions)| {
                let mentions = (mentions.iter())
                    .map(|mention| MentionInput::user(&mention.user_id, &mention.name))
                    .collect();
                text_draft(conversation_id, markdown, mentions)
                    .ok_or_else(|| SourceError::Failed("the draft cannot be stored".to_owned()))
            })
            .transpose()?;
        let current = self.store.draft(conversation_id).map_err(failed)?;
        let expected = current.as_ref().map(|current| current.payload.as_str());
        let replaced = (self.store)
            .replace_draft(conversation_id, expected, record.as_ref())
            .map_err(failed)?;
        if !replaced {
            return Err(SourceError::Failed(
                "the draft just changed in the app".to_owned(),
            ));
        }
        Ok(())
    }

    fn change_list<'a>(
        &'a self,
        conversation_id: &'a str,
        kind: ConversationKind,
        change: ListChange,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            let engine = self.engine()?;
            let channel = kind == ConversationKind::Channel;
            match change {
                ListChange::Muted(muted) => engine.set_chat_muted(conversation_id, muted).await,
                ListChange::Hidden(hidden) if channel => {
                    engine.set_channel_shown(conversation_id, !hidden).await
                }
                ListChange::Read(true) => engine.mark_read(conversation_id).await,
                ListChange::Read(false) => engine.mark_unread(conversation_id).await,
                ListChange::Hidden(true) => engine.hide_chat(conversation_id).await,
                ListChange::Hidden(false) => engine.unhide_chat(conversation_id).await,
                ListChange::Folder(Some(folder)) => {
                    engine.move_to_folder(conversation_id, &folder, None).await
                }
                ListChange::Folder(None) => {
                    let current = crate::data::folders(&self.store)
                        .into_iter()
                        .find(|folder| {
                            folder.kind == crate::data::FolderKind::UserCreated
                                && folder
                                    .conversation_ids
                                    .iter()
                                    .any(|id| id == conversation_id)
                        });
                    match current {
                        Some(folder) => {
                            engine.remove_from_folder(conversation_id, &folder.id).await
                        }
                        None => return Ok(()),
                    }
                }
                ListChange::Pinned(pinned) if channel => {
                    engine.set_channel_pinned(conversation_id, pinned).await
                }
                ListChange::Pinned(pinned) => {
                    let favorites = crate::data::folders(&self.store)
                        .into_iter()
                        .find(|folder| {
                            folder.kind == crate::data::FolderKind::Favorites
                                && folder.id != crate::data::FAVORITES_PLACEHOLDER_ID
                        })
                        .ok_or_else(|| {
                            SourceError::Failed("the chat list is still loading".to_owned())
                        })?;
                    let inside = favorites
                        .conversation_ids
                        .iter()
                        .any(|id| id == conversation_id);
                    if inside == pinned {
                        return Ok(());
                    }
                    if pinned {
                        engine
                            .move_to_folder(conversation_id, &favorites.id, None)
                            .await
                    } else {
                        engine
                            .remove_from_folder(conversation_id, &favorites.id)
                            .await
                    }
                }
            }
            .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }
}

fn meeting_transcript(transcript: chatsvc::MeetingTranscript) -> Transcript {
    Transcript {
        recording_url: Some(transcript.recording_url),
        recording_name: transcript.recording_name,
        created_at: transcript.created_at,
        turns: transcript_turns(transcript.turns),
    }
}

fn transcript_turns(turns: Vec<chatsvc::TranscriptTurn>) -> Vec<TranscriptTurn> {
    turns
        .into_iter()
        .map(|turn| TranscriptTurn {
            speaker: turn.speaker,
            start_seconds: turn.start_seconds,
            end_seconds: turn.end_seconds,
            text: turn.text,
        })
        .collect()
}

async fn wait_for_image(events: &mut tokio::sync::broadcast::Receiver<CoreEvent>, key: &str) {
    let _ = tokio::time::timeout(IMAGE_WAIT, async {
        loop {
            match events.recv().await {
                Ok(CoreEvent::ImagesChanged { keys }) if keys.iter().any(|known| known == key) => {
                    return;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                _ => {}
            }
        }
    })
    .await;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mcp::TeamsSource;
    use store::Store;

    use super::{
        AppSource, CalendarEvent, Translation, TranslationStatus, apply_event_details,
        meeting_from_event, new_event, translation_of,
    };

    #[test]
    fn only_a_finished_translation_or_nothing_to_translate_is_an_answer() {
        let answer = |status, html: Option<&str>| {
            let found = Translation {
                message_id: "1".to_owned(),
                version: None,
                status,
                content_html: html.map(str::to_owned),
                subject: None,
                title: None,
            };
            translation_of(Some(found), "fr".to_owned()).map(|found| found.html)
        };
        let done = answer(TranslationStatus::Done, Some("<p>oui</p>"));
        assert_eq!(done.unwrap().as_deref(), Some("<p>oui</p>"));
        assert_eq!(answer(TranslationStatus::NotNeeded, None).unwrap(), None);
        assert!(answer(TranslationStatus::Done, None).is_err());
        assert!(answer(TranslationStatus::Failed, None).is_err());
        assert!(translation_of(None, "fr".to_owned()).is_err());
    }

    #[test]
    fn a_changed_meeting_writes_only_what_changes_and_keeps_its_people() {
        let current = serde_json::json!({
            "subject": "Review",
            "body": {"contentType": "html", "content": "<p>Agenda</p>"},
            "location": {"displayName": "Room 2"},
            "attendees": [{"type": "optional", "emailAddress": {"name": "Bo", "address": "bo@example.com"}}],
        });
        let mut event = CalendarEvent::default();
        apply_event_details(&mut event, &current);
        let start = chrono::DateTime::from_timestamp(1_790_000_000, 0).unwrap();
        let unchanged = mcp::MeetingEdit {
            meeting: mcp::ChosenMeeting {
                id: "e1".into(),
                title: "Review".into(),
                start,
            },
            title: None,
            time: None,
            invite: Vec::new(),
            location: None,
            description: None,
        };
        let patch = |edit: &mcp::MeetingEdit| {
            let (original, edited) = super::edited_event(event.clone(), edit);
            chatsvc::event_update_body(&original, &edited, &current).unwrap()
        };
        assert_eq!(patch(&unchanged), serde_json::json!({}));
        let end = start + chrono::Duration::minutes(30);
        let written = patch(&mcp::MeetingEdit {
            title: Some("Plan".into()),
            time: Some((start, end)),
            invite: vec!["cy@example.com".into()],
            ..unchanged.clone()
        });
        assert_eq!(written["subject"], "Plan");
        assert!(written.get("start").is_none(), "the start stays: {written}");
        assert!(written.get("end").is_some());
        assert_eq!(written["attendees"][0]["type"], "optional");
        let added = &written["attendees"][1]["emailAddress"]["address"];
        assert_eq!(added, "cy@example.com");
        let cleared = patch(&mcp::MeetingEdit {
            location: Some(String::new()),
            ..unchanged
        });
        assert_eq!(cleared["location"]["displayName"], "");
        assert!(cleared.get("subject").is_none());
    }

    #[test]
    fn an_occurrence_takes_only_the_agenda_of_its_series() {
        let mut occurrence = CalendarEvent {
            series_master_id: Some("master".to_owned()),
            cancelled: true,
            ..CalendarEvent::default()
        };
        let with_agenda = CalendarEvent {
            body_html: Some("<p>Own</p>".to_owned()),
            ..occurrence.clone()
        };
        let masters = super::masters_with_agenda(&[occurrence.clone(), with_agenda.clone()]);
        assert_eq!(masters.len(), 1);
        assert!(super::masters_with_agenda(&[with_agenda]).is_empty());
        let master = serde_json::json!({
            "body": {"contentType": "html", "content": "<p>Agenda</p>"},
            "isCancelled": false,
            "location": {"displayName": "Other room"},
        });
        apply_event_details(&mut occurrence, &super::agenda_only(&master));
        assert_eq!(occurrence.body_html.as_deref(), Some("<p>Agenda</p>"));
        assert!(occurrence.cancelled && occurrence.location.is_none());
    }

    #[test]
    fn invitees_carry_their_name_or_fall_back_to_the_address() {
        let now = chrono::Utc::now();
        let draft = mcp::MeetingDraft {
            subject: "Sync".to_owned(),
            start: now,
            end: now,
            attendees: vec!["anna@example.com".to_owned(), "ext@example.org".to_owned()],
            description: String::new(),
        };
        let event = new_event(draft, vec![Some("Anna Berg".to_owned()), None]);
        let names: Vec<_> = event
            .attendees
            .iter()
            .map(|attendee| attendee.name.as_str())
            .collect();
        assert_eq!(names, ["Anna Berg", "ext@example.org"]);
    }

    fn source() -> AppSource {
        AppSource::new(Arc::new(Store::open_in_memory().unwrap()))
    }

    #[test]
    fn a_personal_account_uses_its_own_session_without_a_work_engine() {
        let source = source();
        let engine = crate::app_state::test_engine(source.store.clone());
        let session = engine.remote().session().clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let lookup = || runtime.block_on(source.presences(&["user-ada".to_owned()]));
        assert!(!source.connected());
        source.set_personal_session(Some(session.clone()));
        assert!(source.connected());
        // The test transport has no browser tab, so the lookup reaches the transport and fails.
        assert!(matches!(lookup(), Err(mcp::SourceError::Failed(_))));
        let refresh = || runtime.block_on(source.refresh_recent(vec!["19:chat".to_owned()]));
        assert!(matches!(refresh(), Err(mcp::SourceError::Failed(_))));
        session.revoke();
        assert!(!source.connected());
        assert!(matches!(lookup(), Err(mcp::SourceError::NotConnected)));
        assert!(matches!(refresh(), Err(mcp::SourceError::NotConnected)));
        source.set_personal_session(None);
        assert!(matches!(lookup(), Err(mcp::SourceError::NotConnected)));
    }

    fn spans(markdown: &str, name: &str, ignore_case: bool) -> usize {
        source()
            .plain_mention_spans(markdown, &[name.to_owned()], ignore_case)
            .remove(0)
            .len()
    }

    #[test]
    fn mention_spans_follow_the_real_plain_text_rule() {
        assert_eq!(spans("**hi @Ada** and `@Bo`", "Ada", false), 1);
        assert_eq!(spans("**hi @Ada** and `@Bo`", "Bo", false), 0);
        assert_eq!(spans("@Ada hi", "Ada", false), 1);
        assert_eq!(spans("@ada hi", "Ada", true), 1);
        assert_eq!(spans("@ada hi", "Ada", false), 0);
        assert_eq!(spans("[x](https://e.com/@Ada) ops@Ada", "Ada", false), 0);
        let both = source().plain_mention_spans(
            "@Ada and @Bo",
            &["Ada".to_owned(), "Bo".to_owned()],
            false,
        );
        assert_eq!(both, [vec![0..4], vec![9..12]]);
    }

    #[test]
    fn meeting_details_keep_the_whole_description_and_series_master() {
        let mut event = chatsvc::CalendarEvent {
            object_id: "event-1".into(),
            subject: "Standup".into(),
            body_html: Some(format!("<p>{}</p>", "agenda ".repeat(50))),
            body_preview: Some("short preview".into()),
            ical_uid: Some("uid-1".into()),
            is_series_master: true,
            cancelled: true,
            ..chatsvc::CalendarEvent::default()
        };
        event.attendees.push(chatsvc::EventAttendee {
            name: "Ada".into(),
            address: Some("ada@example.com".into()),
            response: chatsvc::ResponseType::Accepted,
            required: true,
        });
        let detailed = meeting_from_event(event.clone(), true);
        let description = detailed.description.expect("description");
        assert!(description.starts_with("agenda agenda"));
        assert!(description.chars().count() > 200);
        assert_eq!(detailed.id.as_deref(), Some("event-1"));
        assert_eq!(detailed.ical_uid.as_deref(), Some("uid-1"));
        assert_eq!(detailed.is_series_master, Some(true));
        assert_eq!(detailed.cancelled, Some(true));
        assert_eq!(detailed.attendees.len(), 1);
        assert_eq!(detailed.attendees[0].response, "accepted");
        let bare = meeting_from_event(event, false);
        assert_eq!(bare.description, None);
        assert_eq!(bare.id, None);
        assert_eq!(bare.is_series_master, None);
        assert_eq!(bare.cancelled, None);
        assert!(bare.attendees.is_empty());
    }

    #[test]
    fn the_other_trait_methods_do_real_work() {
        let source = source();
        assert_eq!(source.rendered_text("**bold** @Ada"), "bold @Ada");
        assert!(source.reaction_supported("\u{1F44D}"));
        assert!(!source.reaction_supported("not an emoji"));
        let mut png = Vec::new();
        image::RgbaImage::new(3, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert_eq!(source.image_dimensions(&png), Some((3, 2)));
        assert_eq!(source.image_dimensions(b"nope"), None);
    }
}

/// The series whose agenda is missing on an occurrence, as Outlook often sends those empty.
fn masters_with_agenda(events: &[CalendarEvent]) -> HashSet<String> {
    events
        .iter()
        .filter(|event| event.body_html.is_none())
        .filter_map(|event| event.series_master_id.clone())
        .collect()
}

/// Only the agenda of the series: its time, answers and cancellation are not the occurrence's.
fn agenda_only(details: &Value) -> Value {
    ["body", "bodyContent", "bodyContentType", "bodyPreview"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), details.get(key)?.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn meeting_from_event(event: CalendarEvent, include_details: bool) -> Meeting {
    let description = if include_details {
        event
            .body_html
            .as_deref()
            .map(strip_html)
            .filter(|text| !text.is_empty())
            .map(|text| truncate_preview(&text))
            .or_else(|| event.body_preview.clone())
    } else {
        None
    };
    let attendees = if include_details {
        event
            .attendees
            .iter()
            .map(|attendee| MeetingAttendee {
                name: attendee.name.clone(),
                address: attendee.address.clone(),
                response: attendee_response(attendee.response).to_owned(),
                required: attendee.required,
            })
            .collect()
    } else {
        Vec::new()
    };
    Meeting {
        title: event.subject,
        start: event.start,
        end: event.end,
        all_day: event.all_day,
        organizer: event.organizer_name,
        join_url: event.join_url,
        meeting_chat_id: event.thread_id,
        has_transcript: None,
        recording_id: None,
        id: include_details.then_some(event.object_id),
        ical_uid: include_details.then_some(event.ical_uid).flatten(),
        event_type: include_details.then_some(event.event_type).flatten(),
        series: include_details.then_some(event.series),
        series_master_id: include_details.then_some(event.series_master_id).flatten(),
        is_series_master: include_details.then_some(event.is_series_master),
        cancelled: include_details.then_some(event.cancelled),
        last_modified: include_details.then_some(event.last_modified).flatten(),
        time_zone: include_details.then_some(event.time_zone).flatten(),
        show_as: include_details.then(|| event.show_as.graph_value().to_owned()),
        sensitivity: include_details.then_some(event.sensitivity).flatten(),
        location: include_details.then_some(event.location).flatten(),
        description,
        attendees,
        options: BTreeMap::new(),
    }
}

fn attendee_response(response: ResponseType) -> &'static str {
    match response {
        ResponseType::Organizer => "organizer",
        ResponseType::Accepted => "accepted",
        ResponseType::Tentative => "tentative",
        ResponseType::Declined => "declined",
        ResponseType::NotResponded => "none",
    }
}

async fn add_files(
    engine: &Engine,
    channel_id: &str,
    files: Vec<mcp::ProposalFile>,
) -> teams_core::Result<()> {
    let folder = engine.channel_library_root(channel_id).await?.folder();
    for file in files {
        engine
            .upload_to_library(&folder, &file.name, &file.bytes, true, |_| {})
            .await?;
    }
    Ok(())
}

fn recording_gone() -> SourceError {
    SourceError::Failed("the recording is not there any more".to_owned())
}

fn occurrence_of(recording: SavedRecording) -> chatsvc::Occurrence {
    chatsvc::Occurrence {
        message_id: recording.message_id,
        started_at: recording.began_at,
        recording_url: recording.url,
        recording_name: recording.name,
        duration_seconds: recording.duration_seconds,
        organizer_id: recording.organizer_id,
        audio_only: false,
        file: None,
    }
}

fn translation_of(
    found: Option<Translation>,
    language: String,
) -> Result<MessageTranslation, SourceError> {
    match found {
        Some(found) if found.status == TranslationStatus::NotNeeded => Ok(MessageTranslation {
            language,
            html: None,
            subject: None,
        }),
        Some(Translation {
            status: TranslationStatus::Done,
            content_html: Some(html),
            subject,
            ..
        }) => Ok(MessageTranslation {
            language,
            html: Some(html),
            subject,
        }),
        _ => Err(SourceError::Failed(
            "Teams did not translate this message".to_owned(),
        )),
    }
}

/// The pin itself has to be named too, and only Teams knows it.
async fn unpin(engine: &Engine, chat_id: &str, message_id: &str) -> teams_core::Result<()> {
    let pins = engine.pinbar(chat_id).await?.messages;
    match pins.into_iter().find(|pin| pin.message_id == message_id) {
        Some(pin) => (engine.unpin_message(chat_id, message_id, pin.parent_id.as_deref())).await,
        None => Ok(()),
    }
}

/// The meeting as it is and as it should be. Only what differs is written, so the people who are
/// already invited, the reminder and the rest of `event` need not be in either.
fn edited_event(event: chatsvc::CalendarEvent, edit: &MeetingEdit) -> (NewEvent, NewEvent) {
    let details = (event.body_html.as_deref())
        .map(|html| chatsvc::split_event_body(html).0)
        .unwrap_or_default();
    let original = NewEvent {
        location: event.location,
        ..new_event(
            MeetingDraft {
                subject: event.subject,
                start: edit.meeting.start,
                end: edit.meeting.start,
                attendees: Vec::new(),
                description: details,
            },
            Vec::new(),
        )
    };
    let mut edited = original.clone();
    if let Some(title) = &edit.title {
        edited.subject = title.clone();
    }
    if let Some((start, end)) = edit.time {
        (edited.start, edited.end) = (start, end);
        (edited.local_start, edited.local_end) = (start.naive_utc(), end.naive_utc());
    }
    if let Some(location) = &edit.location {
        edited.location = Some(location.clone()).filter(|place| !place.is_empty());
    }
    if let Some(description) = &edit.description {
        edited.details = description.clone();
    }
    let guest = |address: &String| Attendee {
        name: address.clone(),
        address: address.clone(),
    };
    edited.attendees = edit.invite.iter().map(guest).collect();
    (original, edited)
}

fn new_event(draft: MeetingDraft, names: Vec<Option<String>>) -> NewEvent {
    NewEvent {
        subject: draft.subject,
        start: draft.start,
        end: draft.end,
        local_start: draft.start.naive_utc(),
        local_end: draft.end.naive_utc(),
        time_zone_name: None,
        day_shift: 0,
        attendees: draft
            .attendees
            .into_iter()
            .zip(names.into_iter().chain(std::iter::repeat(None)))
            .map(|(address, name)| Attendee {
                name: name.unwrap_or_else(|| address.clone()),
                address,
            })
            .collect(),
        optional_attendees: Vec::new(),
        repeat: Repeat::Never,
        details: draft.description,
        show_as: ShowAs::Busy,
        rooms: Vec::new(),
        location: None,
        options: Default::default(),
    }
}

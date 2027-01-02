use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use chatsvc::CalendarEvent;
use graph::AutomaticRepliesSetting;
use mcp::{AbsenceInfo, ActivityInfo, SavedFile, SourceError, SourceFuture};
use session::Session;
use store::{DraftRecord, FolderRecord, SavedRecording, Store};
use teams_core::{FileCard, MentionInput};

use crate::source::Engine;

/// What [`crate::AppSource`] asks of the app, because that code also serves the window: texts in
/// the language of the app, the models of its views, personal accounts and the call engine.
pub trait AppParts: Send + Sync {
    /// The language the app is shown in.
    fn language(&self) -> String;

    /// The error for a meeting that is no longer as it was when the change was asked for.
    fn outdated_meeting(&self) -> String;

    fn image_dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)>;

    /// The section of the user's own that has this conversation.
    fn user_folder_of(&self, store: &Store, conversation_id: &str) -> Option<FolderRecord>;

    /// `None` until the chat list was loaded.
    fn favorites(&self, store: &Store) -> Option<FolderRecord>;

    /// The activity feed, newest first.
    fn activity(&self, store: &Store) -> Vec<ActivityInfo>;

    /// The language to translate into: the one asked for, or the one of the settings. `None` when
    /// Teams does not offer it.
    fn translation_target(&self, store: &Store, asked: Option<&str>) -> Option<String>;

    /// The text of a draft, and whether it has more than text. `None` when it cannot be read.
    fn draft_text(&self, record: &DraftRecord) -> Option<(String, bool)>;

    fn text_draft(
        &self,
        conversation_id: &str,
        markdown: &str,
        mentions: Vec<MentionInput>,
    ) -> Option<DraftRecord>;

    fn absence(&self, replies: &AutomaticRepliesSetting, time_zone: Option<&str>) -> AbsenceInfo;

    /// Loads the newest messages of a chat of a personal account.
    fn refresh_personal<'a>(
        &'a self,
        session: &'a Session,
        store: &'a Store,
        conversation_id: &'a str,
    ) -> SourceFuture<'a, ()>;

    fn load_older_personal(
        &self,
        session: Session,
        store: Arc<Store>,
        conversation_id: String,
    ) -> SourceFuture<'_, ()>;

    /// Empty when the user cannot change them or they cannot be read.
    fn meeting_options<'a>(
        &'a self,
        session: &'a Session,
        event: &'a CalendarEvent,
    ) -> SourceFuture<'a, BTreeMap<String, String>>;

    fn set_meeting_options<'a>(
        &'a self,
        session: &'a Session,
        event: &'a CalendarEvent,
        changes: &'a BTreeMap<String, String>,
    ) -> SourceFuture<'a, ()>;

    fn download_file<'a>(
        &'a self,
        engine: &'a Engine,
        card: &'a FileCard,
        folder: &'a Path,
        max_edge: u32,
    ) -> SourceFuture<'a, SavedFile>;

    fn download_recording<'a>(
        &'a self,
        engine: &'a Engine,
        recording: &'a SavedRecording,
        folder: &'a Path,
    ) -> SourceFuture<'a, SavedFile>;

    /// Blocks on the disk.
    fn save_picture(
        &self,
        folder: &Path,
        stem: &str,
        source_url: &str,
        bytes: &[u8],
    ) -> Result<SavedFile, SourceError>;
}

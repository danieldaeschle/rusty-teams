//! What the app gives to [`agent_source::AppSource`], which knows nothing of the window.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use agent_source::AppParts;
use app_base::ui_locale::{active_language, tr};
use chatsvc::CalendarEvent;
use chrono::Utc;
use graph::AutomaticRepliesSetting;
use mcp::{AbsenceInfo, ActivityInfo, SavedFile, SourceError, SourceFuture};
use session::Session;
use store::{DraftRecord, FolderRecord, SavedRecording, Store};
use teams_core::{FileCard, MentionInput};

use super::{files, meeting_options};
use crate::activity::{Kind, server::feed_of};
use crate::backend::Engine;
use crate::data::{FAVORITES_PLACEHOLDER_ID, FolderKind, folder_kind};
use state::call::schedule::options_target;
use state::translation::TranslationState;

pub struct WindowParts;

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

fn folder(
    store: &Store,
    kind: FolderKind,
    matches: impl Fn(&FolderRecord) -> bool,
) -> Option<FolderRecord> {
    (store.folders().unwrap_or_default().into_iter())
        .find(|folder| folder_kind(&folder.kind) == kind && matches(folder))
}

impl AppParts for WindowParts {
    fn language(&self) -> String {
        active_language()
    }

    fn outdated_meeting(&self) -> String {
        tr("calls.meeting.err_edit_outdated")
    }

    fn image_dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        crate::inline_image::dimensions_of(bytes)
    }

    fn user_folder_of(&self, store: &Store, conversation_id: &str) -> Option<FolderRecord> {
        folder(store, FolderKind::UserCreated, |folder| {
            (folder.conversation_ids.iter()).any(|id| id == conversation_id)
        })
    }

    fn favorites(&self, store: &Store) -> Option<FolderRecord> {
        folder(store, FolderKind::Favorites, |folder| {
            folder.id != FAVORITES_PLACEHOLDER_ID
        })
    }

    fn activity(&self, store: &Store) -> Vec<ActivityInfo> {
        let Some(snapshot) = teams_core::stored_activity_feed(store) else {
            return Vec::new();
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
        entries
    }

    fn translation_target(&self, store: &Store, asked: Option<&str>) -> Option<String> {
        let mut settings = TranslationState::default();
        settings.load(store);
        match asked {
            Some(asked) => settings.target_for(asked),
            None => Some(settings.target()),
        }
    }

    fn draft_text(&self, record: &DraftRecord) -> Option<(String, bool)> {
        state::draft_sync::draft_text(record)
    }

    fn text_draft(
        &self,
        conversation_id: &str,
        markdown: &str,
        mentions: Vec<MentionInput>,
    ) -> Option<DraftRecord> {
        state::draft_sync::text_draft(conversation_id, markdown, mentions)
    }

    fn absence(&self, replies: &AutomaticRepliesSetting, time_zone: Option<&str>) -> AbsenceInfo {
        let settings = state::out_of_office::from_mailbox(replies, time_zone, Utc::now());
        let windowed = settings.scheduled && !settings.start_unresolved && !settings.end_unresolved;
        AbsenceInfo {
            enabled: settings.enabled,
            reply: settings.internal_message,
            external_reply: settings
                .send_outside_org
                .then_some(settings.external_message),
            since: windowed.then_some(settings.start),
            until: windowed.then_some(settings.end),
        }
    }

    fn refresh_personal<'a>(
        &'a self,
        session: &'a Session,
        store: &'a Store,
        conversation_id: &'a str,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            state::outbox::refresh_personal_conversation(session, store, conversation_id)
                .await
                .then_some(())
                .ok_or_else(|| SourceError::Failed("the messages were not loaded".to_owned()))
        })
    }

    fn load_older_personal(
        &self,
        session: Session,
        store: Arc<Store>,
        conversation_id: String,
    ) -> SourceFuture<'_, ()> {
        Box::pin(async move {
            state::personal_sync::load_older_personal(session, store, conversation_id)
                .await
                .map(drop)
                .map_err(|error| SourceError::Failed(error.to_string()))
        })
    }

    fn meeting_options<'a>(
        &'a self,
        session: &'a Session,
        event: &'a CalendarEvent,
    ) -> SourceFuture<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            let Some(target) = options_target(event) else {
                return Ok(BTreeMap::new());
            };
            Ok(
                match calling::meeting_options::fetch(session, &target).await {
                    Ok(options) => meeting_options::named(&options),
                    Err(error) => {
                        log::warn!("meeting options not read: {error}");
                        BTreeMap::new()
                    }
                },
            )
        })
    }

    fn set_meeting_options<'a>(
        &'a self,
        session: &'a Session,
        event: &'a CalendarEvent,
        changes: &'a BTreeMap<String, String>,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async move {
            let failed = |error: calling::Error| SourceError::Failed(error.to_string());
            let target = options_target(event)
                .ok_or_else(|| SourceError::Failed(self.outdated_meeting()))?;
            let before = calling::meeting_options::fetch(session, &target)
                .await
                .map_err(failed)?;
            let writes = before.changes(&meeting_options::edited(before.clone(), changes));
            calling::meeting_options::save(session, &target, &writes)
                .await
                .map(drop)
                .map_err(failed)
        })
    }

    fn download_file<'a>(
        &'a self,
        engine: &'a Engine,
        card: &'a FileCard,
        folder: &'a Path,
        max_edge: u32,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(files::download(engine, card, folder, max_edge))
    }

    fn download_recording<'a>(
        &'a self,
        engine: &'a Engine,
        recording: &'a SavedRecording,
        folder: &'a Path,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(files::download_recording(engine, recording, folder))
    }

    fn save_picture(
        &self,
        folder: &Path,
        stem: &str,
        source_url: &str,
        bytes: &[u8],
    ) -> Result<SavedFile, SourceError> {
        files::save_picture(folder, stem, source_url, bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agent_source::AppSource;
    use mcp::TeamsSource;
    use store::Store;

    use super::WindowParts;

    fn source() -> AppSource {
        AppSource::new(
            Arc::new(Store::open_in_memory().unwrap()),
            Arc::new(WindowParts),
        )
    }

    #[test]
    fn a_personal_account_uses_its_own_session_without_a_work_engine() {
        let source = source();
        let engine = crate::app_state::test_engine(source.store().unwrap());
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

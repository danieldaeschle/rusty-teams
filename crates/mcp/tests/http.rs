use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeZone, Utc};
use mcp::{
    Access, AgentHub, AgentPolicy, AppSession, BusySlot, ConversationKind, CreatedMeeting,
    DirectoryPerson, EncodedImage, FileInfo, FilePicture, ForwardedInfo, ImageInfo, ImageKind,
    LinkInfo, Meeting, MeetingAttendee, MeetingDraft, MeetingOutcome, MentionInfo, MessageAction,
    MessageExtras, Outcome, PersonAvailability, PresenceInfo, ProposalMention, QuoteInfo,
    ReactionInfo, ReadReceiptInfo, ReceiptReaderInfo, SavedFile, ServerHandle, SourceError,
    SourceFuture, TeamsSource, Transcript, TranscriptTurn, UiEvent,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientConfig, ClientRequest, CustomRequest, ErrorCode,
    GetSkillRequestParams, ProtocolVersion, ReadResourceRequestParams, ResultType, SkillResources,
};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt, ServiceExt};
use serde_json::{Value, json};
use store::{
    ChannelReadState, ChannelRecord, ChatRecord, MemberRecord, MessageRecord, SavedRecording,
    Store, SyncState, TeamRecord,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "test-token";
const ALLOWED_CHAT: &str = "19:alpha@thread.v2";
const HIDDEN_CHAT: &str = "19:beta@thread.v2";
const CHANNEL: &str = "19:channel@thread.tacv2";
const MEETING_CHAT: &str = "19:meeting_abc@thread.v2";
const LIVE_MEETING_CHAT: &str = "19:meeting_live@thread.v2";
const HIDDEN_MEETING_CHAT: &str = "19:meeting_hidden@thread.v2";
/// Allowed in Settings > MCP and CLI but not cached yet.
const NEW_MEETING_CHAT: &str = "19:meeting_new@thread.v2";
const RICH_MESSAGE: &str = "m5";
const RICH_IMAGE: &str = "0-1a2b3c4d";
const RICH_FILE: &str = "F1";
/// The text of the rich message once its sender took everything out of it.
const WITHDRAWN: &str = "withdrawn";
const RICH_PICTURE_FILE: &str = "F2";
const PIXEL_PNG: [u8; 67] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

/// A chat whose messages can't be fetched.
const UNREACHABLE_CHAT: &str = "19:user_offline@unq.gbl.spaces";

/// The older pages Teams still has: the time each one reaches back to, and its messages.
type OlderPages = Arc<Mutex<VecDeque<(DateTime<Utc>, Vec<MessageRecord>)>>>;

#[derive(Default)]
struct FakeReceipts {
    by_message: HashMap<String, ReadReceiptInfo>,
    refreshes: Vec<String>,
    fail_refresh: bool,
    hidden: bool,
    /// The user turns the setting off while a refresh runs.
    hide_during_refresh: bool,
}

struct FakeSource {
    store: Arc<Store>,
    older_pages: OlderPages,
    /// The longest calendar interval the fake serves; longer reads fail.
    calendar_limit: Option<chrono::Duration>,
    files: tempfile::TempDir,
    /// Runs once during a file download or presence lookup.
    during_request: DuringRequest,
    receipts: Arc<Mutex<FakeReceipts>>,
    list_changes: ListChanges,
    team_changes: TeamChanges,
    saved_changes: SavedChanges,
    detailed: Detailed,
}

/// The positions of the meetings that were last asked for with details.
type Detailed = Arc<Mutex<Option<std::ops::Range<usize>>>>;

/// Message, first message of its thread, saved or not.
type SavedChanges = Arc<Mutex<Vec<(String, Option<String>, bool)>>>;

fn folder(id: &str, kind: &str, ids: &[&str]) -> store::FolderRecord {
    store::FolderRecord {
        id: id.to_owned(),
        name: id.to_owned(),
        kind: kind.to_owned(),
        expanded: true,
        sort_type: None,
        unread_only: false,
        conversation_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        emoji: None,
    }
}

fn typed(payload: &str, mentions: usize) -> store::DraftRecord {
    store::DraftRecord {
        conversation_id: ALLOWED_CHAT.to_owned(),
        payload: payload.to_owned(),
        preview: mentions.to_string(),
        images: Vec::new(),
        updated_at: Utc::now(),
    }
}

type ListChanges = Arc<Mutex<Vec<(String, mcp::ListChange)>>>;
type TeamChanges = Arc<Mutex<Vec<(String, bool)>>>;
type DuringRequest = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

impl TeamsSource for FakeSource {
    fn store(&self) -> Result<Arc<Store>, SourceError> {
        Ok(self.store.clone())
    }

    fn me_id(&self) -> Option<String> {
        Some("user-me".to_owned())
    }

    fn person<'a>(&'a self, user_id: &'a str) -> SourceFuture<'a, mcp::PersonDetails> {
        let details = mcp::PersonDetails {
            email: Some(format!("{user_id}@example.com")),
            ..Default::default()
        };
        Box::pin(async { Ok(details) })
    }

    fn presences<'a>(&'a self, people: &'a [String]) -> SourceFuture<'a, Vec<PresenceInfo>> {
        assert!(
            people.iter().all(|id| id.starts_with("user-")),
            "{people:?}"
        );
        Box::pin(async {
            if let Some(change) = self.during_request.lock().unwrap().take() {
                change();
            }
            Ok(["user-ada", "unrequested"]
                .map(|id| PresenceInfo {
                    user_id: id.to_owned(),
                    availability: "Busy".to_owned(),
                    activity: Some("InACall".to_owned()),
                })
                .to_vec())
        })
    }

    fn saved_messages(&self) -> SourceFuture<'_, Vec<mcp::SavedInfo>> {
        let saved = |conversation: &str, message: &str| mcp::SavedInfo {
            conversation_id: conversation.to_owned(),
            message_id: message.to_owned(),
            root_id: message.to_owned(),
            sender: Some("Ada".to_owned()),
            sender_id: Some("user-ada".to_owned()),
            preview: "keep this".to_owned(),
            saved_at: Utc::now(),
        };
        let list = vec![
            saved(ALLOWED_CHAT, "1700000000000"),
            saved(HIDDEN_CHAT, "1700000000001"),
            saved("19:gone@thread.v2", "1700000000002"),
        ];
        Box::pin(async { Ok(list) })
    }

    fn scheduled_messages(&self) -> SourceFuture<'_, Vec<mcp::ScheduledInfo>> {
        let scheduled = |id: &str, conversation: &str, hours: i64| mcp::ScheduledInfo {
            id: id.to_owned(),
            conversation_id: conversation.to_owned(),
            thread_root_id: None,
            text: "good morning".to_owned(),
            send_at: Utc::now() + chrono::Duration::hours(hours),
            delivery_state: None,
        };
        let list = vec![
            scheduled("later", ALLOWED_CHAT, 48),
            scheduled("next", ALLOWED_CHAT, 1),
            scheduled("hidden", HIDDEN_CHAT, 1),
        ];
        Box::pin(async { Ok(list) })
    }

    fn pinned_messages<'a>(&'a self, conversation_id: &'a str) -> SourceFuture<'a, Vec<String>> {
        assert_eq!(conversation_id, ALLOWED_CHAT);
        let ids = self.store.messages(conversation_id, None, 1).unwrap();
        let mut ids: Vec<String> = ids.into_iter().map(|message| message.message_id).collect();
        ids.push("not-stored".to_owned());
        Box::pin(async { Ok(ids) })
    }

    fn set_post_followed<'a>(
        &'a self,
        _channel_id: &'a str,
        post_id: &'a str,
        followed: bool,
    ) -> SourceFuture<'a, ()> {
        let change = (post_id.to_owned(), Some("followed".to_owned()), followed);
        self.saved_changes.lock().unwrap().push(change);
        Box::pin(async { Ok(()) })
    }

    fn set_saved<'a>(
        &'a self,
        _conversation_id: &'a str,
        message_id: &'a str,
        root_id: Option<&'a str>,
        saved: bool,
    ) -> SourceFuture<'a, ()> {
        let change = (message_id.to_owned(), root_id.map(str::to_owned), saved);
        self.saved_changes.lock().unwrap().push(change);
        Box::pin(async { Ok(()) })
    }

    fn translate_message<'a>(
        &'a self,
        _conversation_id: &'a str,
        _message_id: &'a str,
        language: Option<&'a str>,
    ) -> SourceFuture<'a, mcp::MessageTranslation> {
        Box::pin(async move {
            if let Some(change) = self.during_request.lock().unwrap().take() {
                change();
            }
            if language == Some("xx") {
                return Err(SourceError::Argument("unknown language".to_owned()));
            }
            Ok(mcp::MessageTranslation {
                language: language.unwrap_or("en").to_owned(),
                html: language.map(|_| "<p>le <b>build</b> est rouge</p>".to_owned()),
                subject: None,
            })
        })
    }

    fn message_link<'a>(
        &'a self,
        _conversation_id: &'a str,
        message_id: &'a str,
    ) -> SourceFuture<'a, String> {
        Box::pin(async move { Ok(format!("https://teams.example/{message_id}")) })
    }

    fn call_log(&self) -> SourceFuture<'_, Vec<mcp::CallInfo>> {
        let call = |id: &str, incoming: bool, outcome: &'static str| mcp::CallInfo {
            id: id.to_owned(),
            started_at: Utc.with_ymd_and_hms(2026, 10, 7, 9, 0, 0).unwrap(),
            duration_seconds: None,
            incoming,
            outcome,
            meeting: false,
            person_id: None,
            person: Some("Ada Example".to_owned()),
            conversation_id: None,
        };
        let calls = vec![
            call("c1", true, "missed"),
            call("c2", false, "missed"),
            call("c3", true, "accepted"),
        ];
        Box::pin(async { Ok(calls) })
    }

    fn set_categories<'a>(
        &'a self,
        _meeting_id: &'a str,
        _names: Vec<String>,
    ) -> SourceFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn calendars(&self) -> Result<Vec<mcp::CalendarInfo>, SourceError> {
        Ok(vec![mcp::CalendarInfo {
            id: "team".to_owned(),
            title: "Team".to_owned(),
            kind: "group",
            shown: true,
        }])
    }

    fn other_calendar<'a>(
        &'a self,
        calendar_id: &'a str,
        _start: chrono::DateTime<Utc>,
        _end: chrono::DateTime<Utc>,
    ) -> SourceFuture<'a, Vec<mcp::Meeting>> {
        assert_eq!(calendar_id, "team");
        Box::pin(async { Ok(Vec::new()) })
    }

    fn invitation<'a>(&'a self, meeting_id: &'a str) -> SourceFuture<'a, Option<mcp::Invitation>> {
        let found = ["invited", "own", "cancelled"].contains(&meeting_id);
        let invitation = found.then(|| mcp::Invitation {
            title: "Sprint review".to_owned(),
            start: Utc.with_ymd_and_hms(2026, 10, 7, 9, 0, 0).unwrap(),
            own: meeting_id == "own",
            end: Utc.with_ymd_and_hms(2026, 10, 7, 10, 0, 0).unwrap(),
            all_day: false,
            meeting: true,
            online: true,
            cancelled: meeting_id == "cancelled",
        });
        Box::pin(async { Ok(invitation) })
    }

    fn attendance<'a>(
        &'a self,
        meeting_chat_id: &'a str,
    ) -> SourceFuture<'a, Option<Vec<mcp::AttendanceInfo>>> {
        let ada = mcp::AttendanceInfo {
            name: "Ada Example".to_owned(),
            joined_at: None,
            left_at: None,
            duration_seconds: 1800,
        };
        let report = (meeting_chat_id == MEETING_CHAT).then(|| vec![ada]);
        Box::pin(async { Ok(report) })
    }

    fn activity(&self) -> Result<Vec<mcp::ActivityInfo>, SourceError> {
        let entry = |id: &str, conversation: &str, read: bool| mcp::ActivityInfo {
            id: id.to_owned(),
            kind: "mention",
            conversation_id: conversation.to_owned(),
            message_id: "1".to_owned(),
            sender: Some("Ada Example".to_owned()),
            sender_id: Some("user-ada".to_owned()),
            preview: format!("about {conversation}"),
            emojis: Vec::new(),
            count: 1,
            time: Utc.with_ymd_and_hms(2026, 10, 6, 9, 0, 0).unwrap(),
            read,
        };
        Ok(vec![
            entry("a1", ALLOWED_CHAT, false),
            entry("a2", HIDDEN_CHAT, false),
            entry("a3", ALLOWED_CHAT, true),
            entry("a4", "", false),
        ])
    }

    fn mark_activity_read<'a>(&'a self, id: &'a str) -> SourceFuture<'a, ()> {
        assert_eq!(id, "a1");
        Box::pin(async { Ok(()) })
    }

    fn mark_unread_from<'a>(
        &'a self,
        conversation_id: &'a str,
        time: DateTime<Utc>,
    ) -> SourceFuture<'a, ()> {
        self.store.mark_chat_unread(conversation_id, time).unwrap();
        Box::pin(async { Ok(()) })
    }

    fn draft(&self, conversation_id: &str) -> Result<Option<mcp::DraftInfo>, SourceError> {
        let draft = self.store.draft(conversation_id).unwrap();
        Ok(draft.map(|draft| mcp::DraftInfo {
            has_more: draft.payload == "picture",
            text: draft.payload,
            updated_at: draft.updated_at,
        }))
    }

    fn replace_draft(
        &self,
        conversation_id: &str,
        text: Option<(&str, &[ProposalMention])>,
    ) -> Result<(), SourceError> {
        let Some((text, mentions)) = text else {
            self.store.delete_draft(conversation_id).unwrap();
            return Ok(());
        };
        self.store.save_draft(&typed(text, mentions.len())).unwrap();
        Ok(())
    }

    fn edit_folders(&self, edit: mcp::FolderEdit) -> SourceFuture<'_, ()> {
        let mut folders = self.store.folders().unwrap();
        match edit {
            mcp::FolderEdit::Create { title } => folders.push(store::FolderRecord {
                name: title,
                ..folder("new", "UserCreated", &[])
            }),
            mcp::FolderEdit::Rename { folder_id, title } => {
                let found = folders.iter_mut().find(|folder| folder.id == folder_id);
                found.unwrap().name = title;
            }
            mcp::FolderEdit::Move {
                folder_id,
                target_folder_id,
            } => {
                let source = folders.iter().position(|it| it.id == folder_id).unwrap();
                let target = folders
                    .iter()
                    .position(|it| it.id == target_folder_id)
                    .unwrap();
                let moved = folders.remove(source);
                folders.insert(target, moved);
            }
            mcp::FolderEdit::Delete { folder_id } => folders.retain(|it| it.id != folder_id),
        }
        self.store.replace_folders(&folders, &[]).unwrap();
        Box::pin(async { Ok(()) })
    }

    fn change_list<'a>(
        &'a self,
        conversation_id: &'a str,
        _kind: ConversationKind,
        change: mcp::ListChange,
    ) -> SourceFuture<'a, ()> {
        let changed = (conversation_id.to_owned(), change);
        self.list_changes.lock().unwrap().push(changed);
        Box::pin(async { Ok(()) })
    }

    fn set_team_shown<'a>(&'a self, team_id: &'a str, shown: bool) -> SourceFuture<'a, ()> {
        self.team_changes
            .lock()
            .unwrap()
            .push((team_id.to_owned(), shown));
        Box::pin(async { Ok(()) })
    }

    fn receipts_shown(&self) -> bool {
        !self.receipts.lock().unwrap().hidden
    }

    fn refresh_receipts<'a>(&'a self, conversation_id: &'a str) -> SourceFuture<'a, ()> {
        let receipts = self.receipts.clone();
        let conversation_id = conversation_id.to_owned();
        Box::pin(async move {
            let mut state = receipts.lock().unwrap();
            state.refreshes.push(conversation_id);
            state.hidden |= state.hide_during_refresh;
            if state.fail_refresh {
                return Err(SourceError::Failed("receipt refresh failed".to_owned()));
            }
            Ok(())
        })
    }

    fn read_receipt(&self, message: &MessageRecord) -> Option<ReadReceiptInfo> {
        self.receipts
            .lock()
            .unwrap()
            .by_message
            .get(&message.message_id)
            .cloned()
    }

    fn message_extras(&self, message: &MessageRecord, _my_user_id: Option<&str>) -> MessageExtras {
        let text = store::plain_text(&message.body_html);
        if message.message_id != RICH_MESSAGE || text == WITHDRAWN {
            return MessageExtras {
                text,
                ..MessageExtras::default()
            };
        }
        MessageExtras {
            text,
            images: vec![ImageInfo {
                image_id: RICH_IMAGE.to_owned(),
                kind: ImageKind::Gif,
                alt: Some("dancing cat".to_owned()),
            }],
            reactions: vec![ReactionInfo {
                emoji: "\u{1F44D}".to_owned(),
                count: 2,
                mine: true,
            }],
            mentions: vec![MentionInfo {
                name: "Bob Sample".to_owned(),
                user_id: Some("user-bob".to_owned()),
            }],
            files: vec![
                FileInfo {
                    file_id: Some(RICH_FILE.to_owned()),
                    name: "Plan.docx".to_owned(),
                    size: None,
                    file_type: Some("word".to_owned()),
                    link: "https://example.sharepoint.com/Plan.docx".to_owned(),
                },
                FileInfo {
                    file_id: Some(RICH_PICTURE_FILE.to_owned()),
                    name: "cat.png".to_owned(),
                    size: None,
                    file_type: Some("image".to_owned()),
                    link: "https://example.sharepoint.com/cat.png".to_owned(),
                },
            ],
            quote: Some(QuoteInfo {
                message_id: "m1".to_owned(),
                sender: Some("Ada Example".to_owned()),
                text: "budget plan".to_owned(),
            }),
            forwarded: vec![ForwardedInfo {
                message_id: "m0".to_owned(),
                conversation_id: Some("19:origin@thread.v2".to_owned()),
                sender: Some("Cleo Example".to_owned()),
                sender_id: Some("user-cleo".to_owned()),
                time: Some("2026-10-06T08:00:00+00:00".to_owned()),
                text: "original words".to_owned(),
            }],
            cards: vec!["Build passed".to_owned()],
            links: vec![LinkInfo {
                url: "https://news.example.com/story".to_owned(),
                title: Some("A story".to_owned()),
            }],
        }
    }

    fn image<'a>(
        &'a self,
        _message: &'a MessageRecord,
        _image_id: &'a str,
        _max_edge: u32,
    ) -> SourceFuture<'a, EncodedImage> {
        Box::pin(async {
            Ok(EncodedImage {
                bytes: PIXEL_PNG.to_vec(),
                mime_type: "image/png".to_owned(),
                kind: ImageKind::Gif,
                alt: Some("dancing cat".to_owned()),
                width: 1,
                height: 1,
            })
        })
    }

    fn file<'a>(
        &'a self,
        _message: &'a MessageRecord,
        file_id: &'a str,
        _max_edge: u32,
    ) -> SourceFuture<'a, SavedFile> {
        Box::pin(async move {
            if let Some(change) = self.during_request.lock().unwrap().take() {
                change();
            }
            let picture = file_id == RICH_PICTURE_FILE;
            let path = self
                .files
                .path()
                .join(if picture { "cat.png" } else { "Plan.docx" });
            std::fs::write(&path, b"budget").unwrap();
            Ok(SavedFile {
                path,
                size: 6,
                text: (!picture).then(|| "budget".to_owned()),
                picture: picture.then(|| FilePicture {
                    bytes: PIXEL_PNG.to_vec(),
                    mime_type: "image/png".to_owned(),
                    width: 1,
                    height: 1,
                }),
            })
        })
    }

    fn recording_file(&self, recording: SavedRecording) -> SourceFuture<'_, SavedFile> {
        Box::pin(async move {
            if let Some(change) = self.during_request.lock().unwrap().take() {
                change();
            }
            let path = self.files.path().join(recording.name.unwrap());
            std::fs::write(&path, b"video").unwrap();
            Ok(SavedFile {
                path,
                size: 5,
                text: None,
                picture: None,
            })
        })
    }

    fn plain_mention_spans(
        &self,
        markdown: &str,
        names: &[String],
        ignore_case: bool,
    ) -> Vec<Vec<std::ops::Range<usize>>> {
        let boundary = |character: Option<char>| character.is_some_and(char::is_alphanumeric);
        names
            .iter()
            .map(|name| {
                markdown
                    .match_indices('@')
                    .filter_map(|(start, _)| {
                        let end = start + 1 + name.len();
                        let candidate = markdown.get(start + 1..end)?;
                        let same = if ignore_case {
                            candidate.eq_ignore_ascii_case(name)
                        } else {
                            candidate == name
                        };
                        let in_code = markdown[..start].matches('`').count() % 2 == 1;
                        let in_url = markdown[..start].ends_with('/');
                        (same
                            && !in_code
                            && !in_url
                            && !markdown[..start].chars().next_back().is_some_and(|before| {
                                !before.is_whitespace() && !"([{\"'<,:;".contains(before)
                            })
                            && !boundary(markdown[end..].chars().next()))
                        .then_some(start..end)
                    })
                    .collect()
            })
            .collect()
    }

    fn image_dimensions(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        let word = |start: usize| {
            Some(u32::from_be_bytes(
                bytes.get(start..start + 4)?.try_into().ok()?,
            ))
        };
        Some((word(16)?, word(20)?))
    }

    fn rendered_text(&self, markdown: &str) -> String {
        markdown.to_owned()
    }

    fn refresh_recent(&self, conversation_ids: Vec<String>) -> SourceFuture<'_, ()> {
        let store = self.store.clone();
        Box::pin(async move {
            for id in conversation_ids {
                if id == UNREACHABLE_CHAT {
                    return Err(SourceError::Failed("no network".to_owned()));
                }
                if id == "19:user_other@unq.gbl.spaces"
                    || id == "19:selected_uncached@unq.gbl.spaces"
                    || id.starts_with("19:many_")
                {
                    let chat = ChatRecord {
                        id: id.clone(),
                        title: "Refreshed DM".to_owned(),
                        kind: "oneOnOne".to_owned(),
                        ..ChatRecord::default()
                    };
                    let msg = MessageRecord {
                        conversation_id: id,
                        message_id: "m-refreshed".to_owned(),
                        sender_id: Some("user-other".to_owned()),
                        sender_name: Some("Other".to_owned()),
                        body_html: "older dm message".to_owned(),
                        created_at: Utc::now(),
                        ..MessageRecord::default()
                    };
                    store.upsert_chats(&[chat]).unwrap();
                    store.upsert_messages(&[msg]).unwrap();
                }
            }
            Ok(())
        })
    }

    fn load_older(&self, conversation_id: String) -> SourceFuture<'_, ()> {
        Box::pin(async move {
            if conversation_id == SILENT_CHAT {
                return Ok(());
            }
            let mut pages = self.older_pages.lock().unwrap();
            let (oldest, messages) = pages.pop_front().ok_or(SourceError::NotConnected)?;
            self.store.upsert_messages(&messages).unwrap();
            let state = SyncState {
                oldest_loaded: Some(oldest),
                has_more: !pages.is_empty(),
                ..SyncState::default()
            };
            self.store.set_sync_state(&conversation_id, &state).unwrap();
            Ok(())
        })
    }

    fn reaction_supported(&self, emoji: &str) -> bool {
        matches!(emoji, "\u{1F44D}" | "\u{2764}")
    }

    fn gifs(&self, query: String) -> SourceFuture<'_, Vec<store::GifRecord>> {
        Box::pin(async move {
            Ok(vec![store::GifRecord {
                url: format!("https://media.giphy.com/{query}.gif"),
                title: query,
                width: 200,
                height: 100,
            }])
        })
    }

    fn calendar_page(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        detailed: std::ops::Range<usize>,
    ) -> SourceFuture<'_, Vec<Meeting>> {
        *self.detailed.lock().unwrap() = Some(detailed);
        self.calendar(start, end, true)
    }

    fn calendar(
        &self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        include_details: bool,
    ) -> SourceFuture<'_, Vec<Meeting>> {
        let meeting_on = |day: u32, title: &str, hour: u32, chat_id: &str| Meeting {
            title: title.to_owned(),
            start: Utc.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, day, hour + 1, 0, 0).unwrap(),
            all_day: false,
            organizer: Some("Ada Example".to_owned()),
            join_url: Some("https://teams.example/join".to_owned()),
            meeting_chat_id: Some(chat_id.to_owned()),
            has_transcript: None,
            recording_id: None,
            id: None,
            ical_uid: None,
            event_type: None,
            series: None,
            series_master_id: None,
            is_series_master: None,
            cancelled: None,
            last_modified: None,
            time_zone: None,
            show_as: None,
            sensitivity: None,
            location: None,
            description: None,
            attendees: Vec::new(),
            options: Default::default(),
        };
        let meeting = |title: &str, hour: u32, chat_id: &str| meeting_on(7, title, hour, chat_id);
        let meeting_between = |day: u32, title: &str, from: (u32, u32), to: (u32, u32)| Meeting {
            start: Utc
                .with_ymd_and_hms(2026, 10, day, from.0, from.1, 0)
                .unwrap(),
            end: Utc.with_ymd_and_hms(2026, 10, day, to.0, to.1, 0).unwrap(),
            ..meeting_on(day, title, 9, MEETING_CHAT)
        };
        let meetings = vec![
            meeting("Sprint review", 9, MEETING_CHAT),
            meeting("Live sync", 11, LIVE_MEETING_CHAT),
            meeting("Board meeting", 13, HIDDEN_MEETING_CHAT),
            // Two occurrences of one recurring meeting on the same day share its chat.
            meeting_on(8, "Sprint review", 9, MEETING_CHAT),
            meeting_on(8, "Sprint review", 14, MEETING_CHAT),
            // Back to back: the first one's recording becomes ready during the second.
            meeting_on(12, "Sprint review", 9, MEETING_CHAT),
            meeting_on(12, "Sprint review", 10, MEETING_CHAT),
            meeting_on(12, "Kickoff", 13, NEW_MEETING_CHAT),
            // A short occurrence, then a long one that starts five minutes after it ends.
            meeting_between(14, "Sprint review", (9, 30), (10, 25)),
            meeting_between(14, "Sprint review workshop", (10, 30), (18, 0)),
            // A long occurrence that began more than the reach before the next one.
            meeting_between(15, "Sprint review marathon", (0, 0), (9, 25)),
            meeting_between(15, "Sprint review", (9, 30), (10, 30)),
            // The next occurrence starts exactly the reach (6 h 30) after this one ends.
            meeting_on(16, "Sprint review", 9, MEETING_CHAT),
            meeting_between(16, "Sprint review late", (16, 30), (17, 30)),
        ];
        let too_wide = self.calendar_limit.is_some_and(|limit| end - start > limit);
        Box::pin(async move {
            if too_wide {
                return Err(SourceError::Failed("calendar interval too long".to_owned()));
            }
            Ok(meetings
                .into_iter()
                // Like the Teams calendar view: every meeting that overlaps the interval.
                .filter(|meeting| meeting.start < end && meeting.end > start)
                .map(|meeting| match include_details {
                    true => with_details(meeting),
                    false => meeting,
                })
                .collect())
        })
    }

    fn availability(
        &self,
        emails: Vec<String>,
        start: DateTime<Utc>,
        _end: DateTime<Utc>,
    ) -> SourceFuture<'_, Vec<PersonAvailability>> {
        Box::pin(async move {
            Ok(emails
                .into_iter()
                .map(|email| PersonAvailability {
                    email,
                    busy: vec![BusySlot {
                        start,
                        end: start + chrono::Duration::hours(1),
                        status: "busy".to_owned(),
                    }],
                    error: None,
                })
                .collect())
        })
    }

    fn create_meeting(&self, _draft: MeetingDraft) -> SourceFuture<'_, CreatedMeeting> {
        Box::pin(async {
            Ok(CreatedMeeting {
                join_url: Some("https://teams.example/new".to_owned()),
            })
        })
    }

    fn person_by_email<'a>(&'a self, email: &'a str) -> SourceFuture<'a, Option<DirectoryPerson>> {
        Box::pin(async move {
            Ok(match email {
                "ann@contoso.com" => Some(DirectoryPerson {
                    user_id: "user-ann".to_owned(),
                    name: "Ann Example".to_owned(),
                }),
                "bo@fabrikam.com" => Some(DirectoryPerson {
                    user_id: "user-bo".to_owned(),
                    name: "Bo External".to_owned(),
                }),
                _ => None,
            })
        })
    }

    fn transcript<'a>(&'a self, meeting_chat_id: &'a str) -> SourceFuture<'a, Transcript> {
        Box::pin(async move {
            if meeting_chat_id != MEETING_CHAT {
                return Err(SourceError::Failed(
                    "no finished recording in this meeting chat".to_owned(),
                ));
            }
            Ok(Transcript {
                recording_url: Some(recording_url("r1")),
                recording_name: Some("Sprint review".to_owned()),
                created_at: None,
                turns: vec![TranscriptTurn {
                    speaker: "Ada Example".to_owned(),
                    start_seconds: 1.0,
                    end_seconds: 4.5,
                    text: "Welcome everyone".to_owned(),
                }],
            })
        })
    }

    fn recording_transcript<'a>(
        &'a self,
        _meeting_chat_id: &'a str,
        recording: SavedRecording,
    ) -> SourceFuture<'a, Transcript> {
        Box::pin(async move {
            if recording.message_id.starts_with("gone") {
                return Err(SourceError::Failed(
                    "no access to the recording or its transcript".to_owned(),
                ));
            }
            Ok(Transcript {
                recording_url: Some(recording.url),
                recording_name: recording.name,
                // Transcripts are often created a day after the recording.
                created_at: Some("2026-10-01T09:00:00Z".to_owned()),
                turns: vec![TranscriptTurn {
                    speaker: "Ada Example".to_owned(),
                    start_seconds: 0.0,
                    end_seconds: 1.0,
                    text: format!("Recording {}", recording.message_id),
                }],
            })
        })
    }
}

fn with_details(meeting: Meeting) -> Meeting {
    Meeting {
        id: Some("evt-sprint".to_owned()),
        ical_uid: Some("uid-sprint".to_owned()),
        event_type: Some("occurrence".to_owned()),
        series: Some(true),
        series_master_id: Some("evt-sprint-master".to_owned()),
        is_series_master: Some(false),
        cancelled: Some(false),
        last_modified: Some(Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0).unwrap()),
        time_zone: Some("Europe/Zurich".to_owned()),
        show_as: Some("busy".to_owned()),
        sensitivity: Some("private".to_owned()),
        location: Some("Room A".to_owned()),
        description: Some("Sprint agenda".to_owned()),
        attendees: vec![MeetingAttendee {
            name: "Ada Example".to_owned(),
            address: Some("ada@example.com".to_owned()),
            response: "accepted".to_owned(),
            required: true,
        }],
        ..meeting
    }
}

struct Harness {
    store: Arc<Store>,
    older_pages: OlderPages,
    hub: Arc<AgentHub>,
    server: ServerHandle,
    during_request: DuringRequest,
    receipts: Arc<Mutex<FakeReceipts>>,
    ui: std::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<UiEvent>>,
    list_changes: ListChanges,
    team_changes: TeamChanges,
    saved_changes: SavedChanges,
    detailed: Detailed,
}

impl Harness {
    async fn start(write: bool) -> Harness {
        Harness::start_with(write, false, false).await
    }

    async fn start_with(write: bool, calendar: bool, transcripts: bool) -> Harness {
        Harness::start_limited(write, calendar, false, transcripts, None).await
    }

    async fn start_with_details(
        write: bool,
        calendar: bool,
        calendar_details: bool,
        transcripts: bool,
    ) -> Harness {
        Harness::start_limited(write, calendar, calendar_details, transcripts, None).await
    }

    async fn start_limited(
        write: bool,
        calendar: bool,
        calendar_details: bool,
        transcripts: bool,
        calendar_limit: Option<chrono::Duration>,
    ) -> Harness {
        let harness = Harness::start_before_the_first_sync(
            write,
            calendar,
            calendar_details,
            transcripts,
            calendar_limit,
        );
        let harness = harness.await;
        harness.hub.set_chat_list_read(true);
        harness
    }

    async fn start_before_the_first_sync(
        write: bool,
        calendar: bool,
        calendar_details: bool,
        transcripts: bool,
        calendar_limit: Option<chrono::Duration>,
    ) -> Harness {
        let store = Arc::new(Store::open_in_memory().unwrap());
        seed(&store);
        let policy = AgentPolicy {
            enabled: true,
            chats: Access::Selected(BTreeSet::from([
                ALLOWED_CHAT.to_owned(),
                MEETING_CHAT.to_owned(),
                LIVE_MEETING_CHAT.to_owned(),
                NEW_MEETING_CHAT.to_owned(),
            ])),
            channels: Access::Selected(BTreeSet::from([CHANNEL.to_owned()])),
            write,
            calendar,
            calendar_details,
            transcripts,
            ..AgentPolicy::default()
        };
        let (ui, receiver) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), policy, ui);
        let older_pages = OlderPages::default();
        let during_request = DuringRequest::default();
        let receipts = Arc::new(Mutex::new(FakeReceipts::default()));
        let list_changes = ListChanges::default();
        let team_changes = TeamChanges::default();
        let saved_changes = SavedChanges::default();
        let detailed = Detailed::default();
        let server = mcp::start(
            hub.clone(),
            Arc::new(FakeSource {
                store: store.clone(),
                older_pages: older_pages.clone(),
                calendar_limit,
                files: tempfile::tempdir().unwrap(),
                during_request: during_request.clone(),
                receipts: receipts.clone(),
                list_changes: list_changes.clone(),
                team_changes: team_changes.clone(),
                saved_changes: saved_changes.clone(),
                detailed: detailed.clone(),
            }),
            0,
            TOKEN.to_owned(),
        )
        .await
        .unwrap();
        Harness {
            store,
            older_pages,
            hub,
            server,
            during_request,
            receipts,
            ui: std::sync::Mutex::new(receiver),
            saved_changes,
            list_changes,
            team_changes,
            detailed,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/mcp", self.server.addr)
    }

    async fn client(&self) -> RunningService<rmcp::RoleClient, ClientConfig> {
        let transport = self.transport();
        ClientConfig::default().serve(transport).await.unwrap()
    }

    async fn discovery_client(&self) -> RunningService<rmcp::RoleClient, ClientConfig> {
        let transport = self.transport();
        ClientConfig::default()
            .serve_with_lifecycle(
                transport,
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .unwrap()
    }

    fn transport(&self) -> StreamableHttpClientTransport<reqwest::Client> {
        self.transport_with_token(TOKEN)
    }

    fn transport_with_token(&self, token: &str) -> StreamableHttpClientTransport<reqwest::Client> {
        StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(self.url()).auth_header(token),
        )
    }

    async fn client_with_token(
        &self,
        token: &str,
    ) -> RunningService<rmcp::RoleClient, ClientConfig> {
        ClientConfig::default()
            .serve(self.transport_with_token(token))
            .await
            .unwrap()
    }
}

fn seed(store: &Store) {
    let time = |minute: u32| Utc.with_ymd_and_hms(2026, 10, 6, 9, minute, 0).unwrap();
    let chat_of_kind = |id: &str, kind: &str, title: &str| ChatRecord {
        id: id.to_owned(),
        kind: kind.to_owned(),
        title: title.to_owned(),
        last_message_at: Some(time(5)),
        ..ChatRecord::default()
    };
    let chat = |id: &str, title: &str| chat_of_kind(id, "group", title);
    store
        .upsert_chats(&[
            ChatRecord {
                members: [
                    ("user-me", "Me"),
                    ("user-ada", "Ada Example"),
                    ("user-bob", "Bob Sample"),
                ]
                .into_iter()
                .map(|(user_id, display_name)| MemberRecord {
                    user_id: Some(user_id.to_owned()),
                    display_name: display_name.to_owned(),
                })
                .collect(),
                ..chat(ALLOWED_CHAT, "Planning")
            },
            chat(HIDDEN_CHAT, "Secrets"),
            chat_of_kind(MEETING_CHAT, "meeting", "Sprint review"),
            chat_of_kind(LIVE_MEETING_CHAT, "meeting", "Live sync"),
            chat_of_kind(HIDDEN_MEETING_CHAT, "meeting", "Board meeting"),
        ])
        .unwrap();
    store
        .upsert_teams(&[TeamRecord {
            id: "team-1".to_owned(),
            name: "Platform".to_owned(),
        }])
        .unwrap();
    store
        .upsert_channels(&[ChannelRecord {
            id: CHANNEL.to_owned(),
            team_id: "team-1".to_owned(),
            name: "General".to_owned(),
            membership_type: None,
            last_message_at: Some(time(6)),
            unread: false,
        }])
        .unwrap();
    let message =
        |conversation_id: &str, message_id: &str, minute: u32, html: &str| MessageRecord {
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            sender_id: Some("user-ada".to_owned()),
            sender_name: Some("Ada Example".to_owned()),
            created_at: time(minute),
            body_html: html.to_owned(),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            links_json: "[]".to_owned(),
            ..MessageRecord::default()
        };
    store
        .upsert_messages(&[
            message(ALLOWED_CHAT, "m1", 1, "<p>budget <b>plan</b></p>"),
            message(ALLOWED_CHAT, "m2", 2, "<p>lunch at noon</p>"),
            message(HIDDEN_CHAT, "m3", 3, "<p>budget secrets</p>"),
            message(CHANNEL, "m4", 4, "<p>budget channel post</p>"),
            message(ALLOWED_CHAT, RICH_MESSAGE, 7, "<p>see the cat</p>"),
            message(CHANNEL, "t1", 8, "<p>thread root</p>"),
            MessageRecord {
                reply_to_id: Some("t1".to_owned()),
                ..message(CHANNEL, "t2", 9, "<p>thread reply</p>")
            },
        ])
        .unwrap();
}

/// The finished recordings the transcript tests read. Kept out of `seed` so the other tests
/// see only chat messages.
fn store_recordings(store: &Store, recordings: &[MessageRecord]) {
    store.upsert_messages(recordings).unwrap();
}

fn seed_recordings(store: &Store) {
    store
        .upsert_messages(&[
            recording_event(
                MEETING_CHAT,
                "r1",
                Utc.with_ymd_and_hms(2026, 10, 7, 10, 20, 0).unwrap(),
            ),
            recording_event(
                MEETING_CHAT,
                "r0",
                Utc.with_ymd_and_hms(2026, 9, 30, 10, 20, 0).unwrap(),
            ),
            // Began at 8:35, before the scheduled start.
            recording_event_lasting(
                MEETING_CHAT,
                "a0",
                Utc.with_ymd_and_hms(2026, 10, 8, 8, 50, 0).unwrap(),
                900,
            ),
            // Began at 9:10 in the first back-to-back occurrence, ready during the second.
            recording_event_lasting(
                MEETING_CHAT,
                "b0",
                Utc.with_ymd_and_hms(2026, 10, 12, 10, 5, 0).unwrap(),
                3300,
            ),
            // Began at 9:45, still in the first one, close to the second one's start.
            recording_event_lasting(
                MEETING_CHAT,
                "b1",
                Utc.with_ymd_and_hms(2026, 10, 12, 10, 50, 0).unwrap(),
                3900,
            ),
            recording_event(
                MEETING_CHAT,
                "a2",
                Utc.with_ymd_and_hms(2026, 10, 8, 14, 40, 0).unwrap(),
            ),
            recording_event(
                LIVE_MEETING_CHAT,
                "gone1",
                Utc.with_ymd_and_hms(2026, 9, 23, 11, 50, 0).unwrap(),
            ),
            recording_event(
                LIVE_MEETING_CHAT,
                "r2",
                Utc.with_ymd_and_hms(2026, 9, 30, 11, 50, 0).unwrap(),
            ),
            recording_event(
                HIDDEN_MEETING_CHAT,
                "r3",
                Utc.with_ymd_and_hms(2026, 10, 7, 13, 50, 0).unwrap(),
            ),
        ])
        .unwrap();
}

fn recording_url(message_id: &str) -> String {
    format!("https://contoso.sharepoint.com/{message_id}.mp4")
}

/// A stored "Recording is ready" event, as the engine saves it.
fn recording_event(conversation_id: &str, message_id: &str, at: DateTime<Utc>) -> MessageRecord {
    recording_event_lasting(conversation_id, message_id, at, 3600)
}

/// A recording that became ready at `at`, after `seconds` of recording.
fn recording_event_lasting(
    conversation_id: &str,
    message_id: &str,
    at: DateTime<Utc>,
    seconds: u64,
) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        created_at: at,
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        links_json: "[]".to_owned(),
        call_event_json: Some(
            json!({
                "phase": "RecordingSaved",
                "call_type": "Meeting",
                "call_id": "call-1",
                "duration_seconds": seconds,
                "initiator_id": null,
                "initiator_name": null,
                "participant_ids": [],
                "recording": {
                    "name": "Sprint review-20261007_102000-Meeting Recording.mp4",
                    "url": recording_url(message_id),
                    "organizer_id": null
                }
            })
            .to_string(),
        ),
        ..MessageRecord::default()
    }
}

async fn call(
    client: &RunningService<rmcp::RoleClient, ClientConfig>,
    tool: &'static str,
    arguments: Value,
) -> (bool, String) {
    let params = CallToolRequestParams::new(tool)
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    let result = client.call_tool(params).await.unwrap();
    let text = result
        .content
        .first()
        .and_then(|content| content.as_text())
        .map(|text| text.text.clone())
        .unwrap_or_default();
    (result.is_error == Some(true), text)
}

async fn call_raw(
    client: &RunningService<rmcp::RoleClient, ClientConfig>,
    tool: &'static str,
    arguments: Value,
) -> CallToolResult {
    let params = CallToolRequestParams::new(tool)
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    client.call_tool(params).await.unwrap()
}

fn json_of(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn message_ids(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["message_id"].as_str().unwrap())
        .collect()
}

async fn raw_status(addr: std::net::SocketAddr, host: &str, authorization: Option<&str>) -> u16 {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let authorization = authorization
        .map(|value| format!("Authorization: {value}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\n{authorization}Content-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn lists_all_tools_and_marks_reads_read_only() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let tools = client.list_all_tools().await.unwrap();
    let mut names: Vec<String> = tools.iter().map(|tool| tool.name.to_string()).collect();
    names.sort();
    for tool in &tools {
        let read_only = tool
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.read_only_hint);
        let writes = [
            "write_message",
            "add_reaction",
            "edit_message",
            "delete_message",
            "remove_reaction",
            "create_meeting",
            "draft_new_chat",
            "schedule_wakeup",
            "follow_up",
        ]
        .contains(&tool.name.as_ref());
        assert_eq!(read_only == Some(true), !writes, "{}", tool.name);
        if writes {
            let annotations = tool.annotations.as_ref().unwrap();
            assert_eq!(annotations.read_only_hint, Some(false), "{}", tool.name);
            assert_eq!(
                annotations.destructive_hint,
                Some(tool.name == "delete_message"),
                "{}",
                tool.name
            );
        }
    }
    assert_eq!(
        names,
        [
            "add_reaction",
            "create_meeting",
            "delete_message",
            "draft_new_chat",
            "edit_message",
            "find_availability",
            "follow_up",
            "get_file",
            "get_image",
            "get_presence",
            "get_transcript",
            "list_channels",
            "list_chats",
            "list_meetings",
            "read_messages",
            "recent_messages",
            "remove_reaction",
            "schedule_wakeup",
            "search_messages",
            "wait_for_event",
            "write_message"
        ]
    );
    let info = client.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "rusty-teams");
}

#[tokio::test]
async fn serves_skills_over_the_skills_extension_and_resources() {
    let harness = Harness::start(false).await;
    let client = harness.client().await;

    let info = client.peer_info().unwrap();
    assert!(info.capabilities.tools.is_some());
    assert!(info.capabilities.resources.is_some());
    let extensions = info.capabilities.extensions.as_ref().unwrap();
    assert_eq!(
        extensions.get("io.modelcontextprotocol/skills"),
        Some(&serde_json::Map::new())
    );

    let listed = client.list_skills(None).await.unwrap();
    assert_eq!(listed.result_type, None);
    assert_eq!(listed.ttl_ms, None);
    assert_eq!(listed.cache_scope, None);
    let names: Vec<&str> = listed.skills.iter().map(|skill| skill.name()).collect();
    assert_eq!(names, ["teams-catch-up", "teams-writing-with-review"]);
    let first = &listed.skills[0];
    let uri = first.uri.as_str();
    assert_eq!(uri, "skill://teams-catch-up/SKILL.md");
    let SkillResources::Files(files) = &first.resources else {
        panic!("expected the skill's files");
    };
    assert_eq!(files[0].uri, uri);
    let digest = files[0].digest.as_str();
    let size = files[0].size;

    let got = client
        .get_skill(GetSkillRequestParams::new(uri))
        .await
        .unwrap();
    assert_eq!(got.result_type, None);
    assert_eq!(got.ttl_ms, None);
    assert_eq!(got.cache_scope, None);
    assert_eq!(got.skill.uri, uri);

    let unknown = client
        .get_skill(GetSkillRequestParams::new("skill://missing/SKILL.md"))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = unknown else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);

    let listed_resources = client.list_resources(None).await.unwrap();
    assert_eq!(listed_resources.ttl_ms, None);
    assert_eq!(listed_resources.cache_scope, None);
    assert_eq!(listed_resources.resources[0].name, "teams-catch-up");
    let resources = client.list_all_resources().await.unwrap();
    let uris: Vec<&str> = resources
        .iter()
        .map(|resource| resource.uri.as_str())
        .collect();
    assert_eq!(
        uris,
        [
            "skill://teams-catch-up/SKILL.md",
            "skill://teams-writing-with-review/SKILL.md"
        ]
    );
    assert_eq!(resources[0].mime_type.as_deref(), Some("text/markdown"));

    let read = client
        .read_resource(ReadResourceRequestParams::new(uri))
        .await
        .unwrap();
    assert_eq!(read.ttl_ms, None);
    assert_eq!(read.cache_scope, None);
    assert_eq!(read.contents.len(), 1);
    let rmcp::model::ResourceContents::TextResourceContents {
        uri: got_uri,
        mime_type,
        text,
        ..
    } = &read.contents[0]
    else {
        panic!("expected text resource");
    };
    assert_eq!(got_uri, uri);
    assert_eq!(mime_type.as_deref(), Some("text/markdown"));
    assert!(text.starts_with("---\nname: teams-catch-up\n"));
    assert_eq!(text.len() as u64, size);
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(text.as_bytes());
    assert_eq!(digest, format!("sha256:{:x}", hasher.finalize()));

    for params in [None, Some(json!({})), Some(json!({"uri": ""}))] {
        let error = client
            .send_request(ClientRequest::CustomRequest(CustomRequest::new(
                "skills/get",
                params,
            )))
            .await
            .unwrap_err();
        let rmcp::ServiceError::McpError(error) = error else {
            panic!("expected MCP error");
        };
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    }
    let unknown_method = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "skills/unknown",
            None,
        )))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = unknown_method else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);

    let missing = client
        .read_resource(ReadResourceRequestParams::new("skill://missing/SKILL.md"))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = missing else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
}

#[tokio::test]
async fn skills_extension_is_declared_in_discover_with_cacheable_results() {
    let harness = Harness::start(false).await;
    let client = harness.discovery_client().await;

    let info = client.peer_info().unwrap();
    assert_eq!(info.protocol_version, ProtocolVersion::V_2026_07_28);
    assert!(info.capabilities.resources.is_some());
    assert_eq!(
        info.capabilities
            .extensions
            .as_ref()
            .unwrap()
            .get("io.modelcontextprotocol/skills"),
        Some(&serde_json::Map::new())
    );

    let listed = client.list_skills(None).await.unwrap();
    assert_eq!(listed.result_type, Some(ResultType::COMPLETE));
    assert_eq!(listed.ttl_ms, Some(300_000));
    assert_eq!(listed.cache_scope, Some(rmcp::model::CacheScope::Public));

    let got = client
        .get_skill(GetSkillRequestParams::new(
            "skill://teams-catch-up/SKILL.md",
        ))
        .await
        .unwrap();
    assert_eq!(got.result_type, Some(ResultType::COMPLETE));
    assert_eq!(got.ttl_ms, Some(300_000));
    assert_eq!(got.cache_scope, Some(rmcp::model::CacheScope::Public));

    let resources = client.list_resources(None).await.unwrap();
    assert_eq!(resources.ttl_ms, Some(300_000));
    assert_eq!(resources.cache_scope, Some(rmcp::model::CacheScope::Public));
    assert_eq!(resources.resources[0].name, "teams-catch-up");

    let read = client
        .read_resource(ReadResourceRequestParams::new(
            "skill://teams-catch-up/SKILL.md",
        ))
        .await
        .unwrap();
    assert_eq!(read.ttl_ms, Some(300_000));
    assert_eq!(read.cache_scope, Some(rmcp::model::CacheScope::Public));
    assert_eq!(read.contents.len(), 1);
}

#[tokio::test]
async fn serves_mcp_events_poll_subscriptions() {
    let harness = Harness::start(false).await;
    let client = harness.discovery_client().await;

    let info = client.peer_info().unwrap();
    assert_eq!(
        info.capabilities
            .extensions
            .as_ref()
            .unwrap()
            .get("io.modelcontextprotocol/events"),
        Some(&serde_json::Map::new())
    );

    let listed = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/list",
            Some(json!({})),
        )))
        .await
        .unwrap();
    let rmcp::model::ServerResult::CustomResult(listed) = listed else {
        panic!("expected custom result");
    };
    assert_eq!(listed.0["resultType"], "complete");
    let types = listed.0["events"].as_array().unwrap();
    let received = types
        .iter()
        .find(|event| event["name"] == "teams.message_received")
        .expect("message event type");
    assert_eq!(received["delivery"], json!(["poll"]));
    assert_eq!(received["inputSchema"]["type"], "object");
    assert_eq!(received["payloadSchema"]["type"], "object");

    let start = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/poll",
            Some(json!({"name": "teams.message_received", "cursor": null})),
        )))
        .await
        .unwrap();
    let rmcp::model::ServerResult::CustomResult(start) = start else {
        panic!("expected custom result");
    };
    assert_eq!(start.0["resultType"], "complete");
    assert!(start.0["events"].as_array().unwrap().is_empty());
    let cursor = start.0["cursor"].as_str().unwrap().to_owned();

    harness.hub.message_arrived(
        ALLOWED_CHAT,
        "m-event",
        false,
        Utc::now(),
        Some("Ada Example".to_owned()),
        "hello event",
    );
    harness.hub.message_arrived(
        HIDDEN_CHAT,
        "m-hidden",
        false,
        Utc::now(),
        Some("Bob Sample".to_owned()),
        "secret event",
    );
    let polled = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/poll",
            Some(json!({"name": "teams.message_received", "cursor": cursor})),
        )))
        .await
        .unwrap();
    let rmcp::model::ServerResult::CustomResult(polled) = polled else {
        panic!("expected custom result");
    };
    let events = polled.0["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["name"], "teams.message_received");
    assert_eq!(events[0]["data"]["conversation_id"], ALLOWED_CHAT);
    assert_eq!(events[0]["data"]["message_id"], "m-event");
    assert_eq!(events[0]["data"]["preview"], "hello event");
    assert_eq!(polled.0["hasMore"], false);
    assert!(events[0].get("cursor").is_none());

    let forbidden = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/poll",
            Some(json!({
                "name": "teams.message_received",
                "arguments": {"conversation_id": HIDDEN_CHAT},
                "cursor": polled.0["cursor"]
            })),
        )))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = forbidden else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode(-32024));

    let missing = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/poll",
            Some(json!({"name": "teams.missing", "cursor": polled.0["cursor"]})),
        )))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = missing else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode(-32023));

    let unknown = client
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/unknown",
            None,
        )))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = unknown else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);

    let legacy = harness.client().await;
    assert!(legacy.peer_info().unwrap().protocol_version < ProtocolVersion::V_2026_07_28);
    let legacy_list = legacy
        .send_request(ClientRequest::CustomRequest(CustomRequest::new(
            "events/list",
            Some(json!({})),
        )))
        .await
        .unwrap_err();
    let rmcp::ServiceError::McpError(error) = legacy_list else {
        panic!("expected MCP error");
    };
    assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND);
}

#[tokio::test]
async fn rejects_missing_token_bad_host_and_serves_healthz() {
    let harness = Harness::start(true).await;
    let addr = harness.server.addr;
    let own_host = addr.to_string();
    assert_eq!(raw_status(addr, &own_host, None).await, 401);
    assert_eq!(raw_status(addr, &own_host, Some("Bearer wrong")).await, 401);
    assert_eq!(
        raw_status(addr, "evil.example", Some("Bearer test-token")).await,
        403
    );
    let authorized = raw_status(addr, &own_host, Some("Bearer test-token")).await;
    assert!(authorized != 401 && authorized != 403, "{authorized}");

    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET /healthz HTTP/1.1\r\nHost: {own_host}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(response.ends_with("ok"), "{response}");
}

#[tokio::test]
async fn get_presence_only_returns_requested_members_of_an_allowed_chat() {
    let harness = Harness::start(false).await;
    let client = harness.client().await;
    let (error, body) = call(
        &client,
        "get_presence",
        json!({
            "conversation_id": ALLOWED_CHAT, "people": ["user-ada", "user-bob"]
        }),
    )
    .await;
    assert!(!error, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({
            "people": [{"user_id":"user-ada", "availability":"Busy", "activity":"InACall"}]
        })
    );
    for (chat, people, reason) in [
        (HIDDEN_CHAT, vec!["user-ada"], "not allowed"),
        (CHANNEL, vec!["user-ada"], "not allowed"),
        (ALLOWED_CHAT, vec!["user-ada", "outsider"], "members"),
        (ALLOWED_CHAT, vec![], "1 to 20"),
        (ALLOWED_CHAT, vec!["user-ada"; 21], "1 to 20"),
    ] {
        let (error, body) = call(
            &client,
            "get_presence",
            json!({
                "conversation_id": chat, "people": people
            }),
        )
        .await;
        assert!(error && body.contains(reason), "{body}");
    }
}

#[tokio::test]
async fn get_presence_rechecks_access_and_membership_after_lookup() {
    let harness = Harness::start(false).await;
    let client = harness.client().await;
    let params = json!({"conversation_id": ALLOWED_CHAT, "people": ["user-ada", "user-bob"]});

    let hub = harness.hub.clone();
    let policy = hub.saved_policy();
    *harness.during_request.lock().unwrap() = Some(Box::new(move || {
        hub.set_policy(AgentPolicy {
            chats: Access::Selected(BTreeSet::new()),
            ..hub.saved_policy()
        });
    }));
    let (error, body) = call(&client, "get_presence", params.clone()).await;
    assert!(error && body.contains("not allowed"), "{body}");
    assert!(!body.contains("InACall"));

    harness.hub.set_policy(policy);
    let store = harness.store.clone();
    *harness.during_request.lock().unwrap() = Some(Box::new(move || {
        let mut chat = store.chat(ALLOWED_CHAT).unwrap().unwrap();
        chat.members
            .retain(|member| member.user_id.as_deref() != Some("user-bob"));
        store.upsert_chats(&[chat]).unwrap();
    }));
    let (error, body) = call(&client, "get_presence", params).await;
    assert!(error && body.contains("members"), "{body}");
    assert!(!body.contains("InACall"));
}

#[tokio::test]
async fn lists_only_allowed_conversations() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, chats) = call(&client, "list_chats", json!({})).await;
    let chats: Value = serde_json::from_str(&chats).unwrap();
    let mut ids: Vec<&str> = chats["chats"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chat| chat["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    let mut expected = vec![ALLOWED_CHAT, MEETING_CHAT, LIVE_MEETING_CHAT];
    expected.sort_unstable();
    assert_eq!(ids, expected);
    let (_, channels) = call(&client, "list_channels", json!({})).await;
    let channels: Value = serde_json::from_str(&channels).unwrap();
    assert_eq!(channels["channels"][0]["team"], "Platform");
    assert_eq!(channels["channels"][0]["channel"], "General");
}

#[tokio::test]
async fn read_messages_loads_a_known_chat_without_messages() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let chat = |id: &str| ChatRecord {
        id: id.to_owned(),
        kind: "oneOnOne".to_owned(),
        ..ChatRecord::default()
    };
    let loaded = "19:user_other@unq.gbl.spaces";
    let chats = [chat(loaded), chat(UNREACHABLE_CHAT)];
    harness.store.upsert_chats(&chats).unwrap();
    let read =
        async |id: &str| call(&client, "read_messages", json!({"conversation_id": id})).await;

    let (is_error, text) = read(loaded).await;
    assert!(is_error && text.contains("not allowed"), "{text}");
    assert!(harness.store.messages(loaded, None, 1).unwrap().is_empty());
    harness.hub.set_policy(AgentPolicy {
        enabled: true,
        chats: Access::All,
        ..AgentPolicy::default()
    });
    let (is_error, text) = read(loaded).await;
    assert!(!is_error && text.contains("older dm message"), "{text}");

    // Also the second time, an empty list would look like a chat without messages.
    for _ in 0..2 {
        let (is_error, text) = read(UNREACHABLE_CHAT).await;
        assert!(is_error && text.contains("no network"), "{text}");
    }
}

const LONG_CHAT: &str = "19:long@thread.v2";
/// A chat for which Teams returns nothing older, without saying that it is complete.
const SILENT_CHAT: &str = "19:user_silent@unq.gbl.spaces";

fn minute(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 1, 9, minute, 0).unwrap()
}

fn long_chat_message(at: u32) -> MessageRecord {
    MessageRecord {
        conversation_id: LONG_CHAT.to_owned(),
        message_id: format!("m{at}"),
        created_at: minute(at),
        body_html: format!("message {at}"),
        ..MessageRecord::default()
    }
}

/// Messages 10 to 12 are cached, and 1 from before the gap. Teams has the pages of 2 to 9.
async fn harness_with_a_long_chat(allowed: Access) -> Harness {
    let harness = Harness::start(true).await;
    let chat = ChatRecord {
        id: LONG_CHAT.to_owned(),
        kind: "group".to_owned(),
        ..ChatRecord::default()
    };
    harness.store.upsert_chats(&[chat]).unwrap();
    let cached = [1, 10, 11, 12].map(long_chat_message);
    harness.store.upsert_messages(&cached).unwrap();
    let state = SyncState {
        oldest_loaded: Some(minute(10)),
        has_more: true,
        ..SyncState::default()
    };
    harness.store.set_sync_state(LONG_CHAT, &state).unwrap();
    let mut only_deleted = [6, 5].map(long_chat_message);
    for message in &mut only_deleted {
        message.deleted = true;
    }
    *harness.older_pages.lock().unwrap() = VecDeque::from([
        (minute(7), [9, 8, 7].map(long_chat_message).into()),
        (minute(5), only_deleted.into()),
        // Nothing to show on this page, only events.
        (minute(4), Vec::new()),
        (minute(0), [3, 2].map(long_chat_message).into()),
    ]);
    harness.hub.set_policy(AgentPolicy {
        enabled: true,
        chats: allowed,
        ..AgentPolicy::default()
    });
    harness
}

async fn read_long_chat(harness: &Harness, limit: usize, before: &Value) -> (bool, String) {
    let client = harness.client().await;
    let arguments = json!({
        "conversation_id": LONG_CHAT,
        "limit": limit,
        "before_message_id": before,
    });
    call(&client, "read_messages", arguments).await
}

#[tokio::test]
async fn read_messages_goes_back_to_the_first_message_without_a_gap() {
    for limit in [1, 2, 3, 5, 200] {
        let harness = harness_with_a_long_chat(Access::All).await;
        let mut read = Vec::new();
        let mut before = Value::Null;
        for _ in 0..20 {
            let (is_error, page) = read_long_chat(&harness, limit, &before).await;
            assert!(!is_error, "{page}");
            let page: Value = serde_json::from_str(&page).unwrap();
            let messages = page["messages"].as_array().unwrap();
            let ids = messages.iter().rev().map(|message| &message["message_id"]);
            read.extend(ids.map(|id| id.as_str().unwrap().to_owned()));
            before = page["next_before_message_id"].clone();
            if before.is_null() {
                break;
            }
        }
        let expected = [12, 11, 10, 9, 8, 7, 3, 2, 1].map(|at| format!("m{at}"));
        assert_eq!(read, expected, "limit {limit}");
        assert!(before.is_null(), "limit {limit}");
    }
}

#[tokio::test]
async fn read_messages_keeps_the_cached_part_when_teams_is_out_of_reach() {
    let harness = harness_with_a_long_chat(Access::All).await;
    harness.older_pages.lock().unwrap().clear();
    let (is_error, page) = read_long_chat(&harness, 30, &Value::Null).await;
    assert!(!is_error, "{page}");
    let page: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["messages"].as_array().unwrap().len(), 3);
    assert_eq!(page["next_before_message_id"], "m10");

    let (is_error, text) = read_long_chat(&harness, 30, &json!("m10")).await;
    assert!(is_error && text.contains("not connected"), "{text}");
}

#[tokio::test]
async fn read_messages_says_when_an_old_message_is_before_a_gap() {
    let harness = harness_with_a_long_chat(Access::All).await;
    let more = [2, 3].map(long_chat_message);
    harness.store.upsert_messages(&more).unwrap();
    let (is_error, page) = read_long_chat(&harness, 30, &json!("m3")).await;
    assert!(!is_error, "{page}");
    let page: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["messages"].as_array().unwrap().len(), 2);
    assert_eq!(page["may_have_gaps"], true);
    assert_eq!(harness.older_pages.lock().unwrap().len(), 4, "no load");

    // With nothing cached there, the gap is filled first.
    let (is_error, page) = read_long_chat(&harness, 30, &json!("m1")).await;
    assert!(!is_error, "{page}");
    let page: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["next_before_message_id"], Value::Null);
    assert!(harness.older_pages.lock().unwrap().is_empty());
}

#[tokio::test]
async fn read_messages_never_sends_an_agent_in_circles() {
    let harness = harness_with_a_long_chat(Access::All).await;
    let client = harness.client().await;
    let chat = ChatRecord {
        id: SILENT_CHAT.to_owned(),
        kind: "oneOnOne".to_owned(),
        ..ChatRecord::default()
    };
    harness.store.upsert_chats(&[chat]).unwrap();
    let new_chat = json!({"conversation_id": SILENT_CHAT});
    let (is_error, page) = call(&client, "read_messages", new_chat).await;
    assert!(!is_error, "{page}");
    let page: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["messages"], json!([]));
    assert_eq!(page["next_before_message_id"], Value::Null);

    let only = MessageRecord {
        conversation_id: SILENT_CHAT.to_owned(),
        ..long_chat_message(1)
    };
    harness.store.upsert_messages(&[only]).unwrap();
    let older = json!({"conversation_id": SILENT_CHAT, "before_message_id": "m1"});
    let (is_error, text) = call(&client, "read_messages", older).await;
    assert!(is_error && text.contains("no older messages"), "{text}");
}

#[tokio::test]
async fn read_messages_does_not_call_many_pages_of_events_the_end() {
    let harness = harness_with_a_long_chat(Access::All).await;
    let quiet = "19:quiet@thread.v2";
    let chat = ChatRecord {
        id: quiet.to_owned(),
        kind: "group".to_owned(),
        ..ChatRecord::default()
    };
    harness.store.upsert_chats(&[chat]).unwrap();
    let message = MessageRecord {
        conversation_id: quiet.to_owned(),
        ..long_chat_message(1)
    };
    let events = (2..12).rev().map(|at| (minute(at), Vec::new()));
    *harness.older_pages.lock().unwrap() = events.chain([(minute(0), vec![message])]).collect();
    let client = harness.client().await;
    let newest = json!({"conversation_id": quiet});
    let (is_error, text) = call(&client, "read_messages", newest.clone()).await;
    assert!(is_error && text.contains("try again"), "{text}");
    let (is_error, page) = call(&client, "read_messages", newest).await;
    assert!(!is_error, "{page}");
    let page: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page["messages"][0]["message_id"], "m1");
    assert_eq!(page["next_before_message_id"], Value::Null);
}

#[tokio::test]
async fn read_messages_loads_nothing_for_a_chat_that_is_not_allowed() {
    let harness = harness_with_a_long_chat(Access::Selected(BTreeSet::new())).await;
    let (is_error, text) = read_long_chat(&harness, 30, &Value::Null).await;
    assert!(is_error && text.contains("not allowed"), "{text}");
    assert_eq!(harness.older_pages.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn read_messages_respects_scope_and_paging() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "read_messages",
        json!({"conversation_id": HIDDEN_CHAT}),
    )
    .await;
    assert!(is_error);
    assert!(
        text.contains("conversation not found or not allowed"),
        "{text}"
    );
    let (is_error, unknown) = call(
        &client,
        "read_messages",
        json!({"conversation_id": "19:nope@thread.v2"}),
    )
    .await;
    assert!(is_error);
    assert_eq!(unknown, text);

    let (is_error, selected_dm) = call(
        &client,
        "read_messages",
        json!({"conversation_id": "19:user_other@unq.gbl.spaces"}),
    )
    .await;
    assert!(is_error);
    assert_eq!(selected_dm, text);

    harness.hub.set_policy(AgentPolicy {
        enabled: true,
        chats: Access::Selected(BTreeSet::from([
            "19:selected_uncached@unq.gbl.spaces".to_owned()
        ])),
        ..AgentPolicy::default()
    });
    let (is_error, selected_uncached) = call(
        &client,
        "read_messages",
        json!({"conversation_id": "19:selected_uncached@unq.gbl.spaces"}),
    )
    .await;
    assert!(!is_error, "{selected_uncached}");
    let selected_uncached: Value = serde_json::from_str(&selected_uncached).unwrap();
    assert_eq!(selected_uncached["messages"][0]["text"], "older dm message");

    harness.hub.set_policy(AgentPolicy {
        enabled: true,
        chats: Access::All,
        ..AgentPolicy::default()
    });
    let (is_error, uncached_dm) = call(
        &client,
        "read_messages",
        json!({"conversation_id": "19:user_other@unq.gbl.spaces"}),
    )
    .await;
    assert!(!is_error, "{uncached_dm}");
    let uncached_dm: Value = serde_json::from_str(&uncached_dm).unwrap();
    assert_eq!(uncached_dm["messages"][0]["text"], "older dm message");

    let (is_error, not_loaded) = call(
        &client,
        "read_messages",
        json!({"conversation_id": "19:user_gone@unq.gbl.spaces"}),
    )
    .await;
    assert!(is_error);
    assert!(not_loaded.contains("could not be loaded"), "{not_loaded}");

    let (is_error, uncached_group) = call(
        &client,
        "read_messages",
        json!({"conversation_id": "19:nope@thread.v2"}),
    )
    .await;
    assert!(is_error);
    assert_eq!(uncached_group, text);

    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["messages"][0]["text"], "budget plan");
    assert_eq!(body["messages"][1]["message_id"], "m2");

    let (_, older) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT, "before_message_id": "m2"}),
    )
    .await;
    let older: Value = serde_json::from_str(&older).unwrap();
    assert_eq!(older["messages"].as_array().unwrap().len(), 1);
    assert_eq!(older["messages"][0]["message_id"], "m1");
}

#[tokio::test]
async fn search_stays_inside_the_allowed_scope() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(&client, "search_messages", json!({"query": "budget"})).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let mut message_ids: Vec<&str> = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["message_id"].as_str().unwrap())
        .collect();
    message_ids.sort();
    assert_eq!(message_ids, ["m1", "m4"]);
    assert!(!body.to_string().contains('\u{1}'));
}

#[tokio::test]
async fn proposal_resolution_reaches_wait_for_event() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, start) = call(
        &client,
        "wait_for_event",
        json!({"types": ["proposal_resolved"], "timeout_seconds": 1}),
    )
    .await;
    let start: Value = serde_json::from_str(&start).unwrap();
    let cursor = start["next"].as_u64().unwrap();

    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Sounds good"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "pending");
    let proposal_id = body["proposal_id"].as_str().unwrap();
    assert!(harness.hub.resolve(proposal_id, Outcome::Sent));

    let (_, events) = call(
        &client,
        "wait_for_event",
        json!({"types": ["proposal_resolved"], "timeout_seconds": 5, "since": cursor}),
    )
    .await;
    let events: Value = serde_json::from_str(&events).unwrap();
    assert_eq!(events["events"][0]["type"], "proposal_resolved");
    assert_eq!(events["events"][0]["outcome"], "sent");
    assert_eq!(events["events"][0]["proposal_id"], proposal_id);
}

#[tokio::test]
async fn an_agent_that_stopped_waiting_hears_the_requested_change_once() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Sounds good"}),
    )
    .await;
    let body = json_of(&body);
    assert!(body["next"].as_str().unwrap().contains("wait_for_event"));
    let proposal_id = body["proposal_id"].as_str().unwrap().to_owned();
    harness
        .hub
        .request_revision(&proposal_id, "shorter")
        .unwrap();

    let result = call_raw(&client, "list_chats", json!({})).await;
    let outcomes = result
        .content
        .get(1)
        .and_then(|content| content.as_text())
        .map(|text| json_of(&text.text))
        .unwrap();
    let outcome = &outcomes["your_outcomes"][0];
    assert_eq!(outcome["type"], "proposal_resolved");
    assert_eq!(outcome["proposal_id"], proposal_id.as_str());
    assert_eq!(outcome["outcome"], "revision_requested");
    assert_eq!(outcome["feedback"], "shorter");

    assert_eq!(
        call_raw(&client, "list_chats", json!({}))
            .await
            .content
            .len(),
        1
    );
    let (_, events) = call(
        &client,
        "wait_for_event",
        json!({"types": ["proposal_resolved"], "timeout_seconds": 1}),
    )
    .await;
    assert_eq!(json_of(&events)["events"], json!([]));
}

#[tokio::test]
async fn wait_for_event_without_since_still_brings_an_unseen_result() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Sounds good"}),
    )
    .await;
    let proposal_id = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    assert!(harness.hub.resolve(&proposal_id, Outcome::Discarded));

    let (_, events) = call(
        &client,
        "wait_for_event",
        json!({"types": ["proposal_resolved"], "timeout_seconds": 5}),
    )
    .await;
    let events = json_of(&events);
    assert_eq!(events["events"].as_array().unwrap().len(), 1);
    assert_eq!(events["events"][0]["proposal_id"], proposal_id.as_str());
    assert_eq!(events["events"][0]["outcome"], "discarded");
}

#[tokio::test]
async fn without_review_messages_and_reactions_go_out_directly() {
    let harness = Harness::start(true).await;
    let mut policy = harness.hub.policy();
    policy.review = false;
    harness.hub.set_policy(policy);
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "On it"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "sending");
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().direct);
}

#[tokio::test]
async fn write_message_send_at_waits_for_review_and_keeps_the_time() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let send_at = chrono::Utc::now() + chrono::Duration::days(1);
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Tomorrow then", "send_at": send_at.to_rfc3339()}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "pending");
    assert_eq!(
        body["send_at"]
            .as_str()
            .unwrap()
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap(),
        send_at
    );
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.send_at, Some(send_at));
    assert!(!pending.direct);

    for bad in [
        json!({"conversation_id": ALLOWED_CHAT, "text": "Too late", "send_at": (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339()}),
        json!({"conversation_id": ALLOWED_CHAT, "text": "Too far", "send_at": (chrono::Utc::now() + chrono::Duration::days(8)).to_rfc3339()}),
        json!({"conversation_id": ALLOWED_CHAT, "text": "With a file", "send_at": send_at.to_rfc3339(), "files": [{"name": "a.txt", "data_base64": "aGk="}]}),
    ] {
        let (is_error, body) = call(&client, "write_message", bad).await;
        assert!(is_error, "{body}");
        assert!(body.contains("send_at"), "{body}");
    }
    // The refused writes did not replace the scheduled draft.
    assert_eq!(
        harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().id,
        pending.id
    );
}

#[tokio::test]
async fn an_agent_asks_for_a_window_and_writes_freely_once_it_is_granted() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let ask = json!({"conversation_id": ALLOWED_CHAT, "text": "First answer", "ask_free_writing": {"minutes": 2000, "reason": "Following the release thread"}});
    let (is_error, body) = call(&client, "write_message", ask).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "pending");
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.free_writing_ask.as_ref().unwrap().minutes, 480);

    harness.hub.grant_free_writing(
        ALLOWED_CHAT,
        chrono::Utc::now() + chrono::Duration::minutes(30),
        pending.writer.clone(),
        None,
        false,
    );
    let (_, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Second"}),
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "sending");
    assert!(body["free_until"].is_string());

    let other = harness.client().await;
    let (_, body) = call(
        &other,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Me too", "session_id": "made-up"}),
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "pending");
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "app-run".to_owned(),
            AppSession::default(),
        )]));
    harness.hub.grant_free_writing(
        ALLOWED_CHAT,
        chrono::Utc::now() + chrono::Duration::minutes(30),
        Some("session:app-run".to_owned()),
        None,
        false,
    );
    let reconnected = harness
        .client_with_token(&harness.hub.session_token("app-run"))
        .await;
    let free_until = |body: String| {
        let body: Value = serde_json::from_str(&body).unwrap();
        body["chats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|chat| chat["id"] == ALLOWED_CHAT)
            .unwrap()["free_until"]
            .clone()
    };
    let (_, body) = call(&other, "list_chats", json!({"session_id": "app-run"})).await;
    assert!(free_until(body).is_null());
    let (_, body) = call(&reconnected, "list_chats", json!({})).await;
    assert!(free_until(body).is_string());
}

#[tokio::test]
async fn wakeups_require_the_callers_own_session_and_a_short_prompt() {
    let harness = Harness::start(true).await;
    let wakeable = AppSession {
        can_be_woken: true,
        ..AppSession::default()
    };
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([
            ("first".to_owned(), wakeable.clone()),
            ("second".to_owned(), wakeable),
            ("no-resume".to_owned(), AppSession::default()),
        ]));
    let first = harness
        .client_with_token(&harness.hub.session_token("first"))
        .await;
    let global = harness.client().await;
    let args = |session: &str, prompt: &str| {
        json!({
            "session_id": session, "delay_seconds": 60, "reason": "CI", "prompt": prompt,
        })
    };
    let (error, body) = call(&first, "schedule_wakeup", args("first", "check CI")).await;
    assert!(!error, "{body}");
    for session in ["second", "first"] {
        let (error, body) = call(&global, "schedule_wakeup", args(session, "check")).await;
        assert!(error, "{body}");
    }
    let no_resume = harness
        .client_with_token(&harness.hub.session_token("no-resume"))
        .await;
    for session in ["no-resume", "first"] {
        let (error, body) = call(&no_resume, "schedule_wakeup", args(session, "check")).await;
        assert!(error, "{body}");
        assert!(body.contains("can't be woken"), "{body}");
    }
    let (error, body) = call(&first, "schedule_wakeup", args("first", &"x".repeat(2001))).await;
    assert!(error, "{body}");
    assert!(body.contains("prompt"), "{body}");
}

#[tokio::test]
async fn follow_ups_require_the_callers_own_session_and_a_readable_chat() {
    let harness = Harness::start(true).await;
    let wakeable = AppSession {
        can_be_woken: true,
        ..AppSession::default()
    };
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "first".to_owned(),
            wakeable,
        )]));
    let first = harness
        .client_with_token(&harness.hub.session_token("first"))
        .await;
    let global = harness.client().await;
    let args = |conversation: &str| {
        json!({
            "session_id": "first", "conversation_id": conversation,
            "after_seconds": 3600, "prompt": "nudge them",
        })
    };
    let (error, body) = call(&first, "follow_up", args(ALLOWED_CHAT)).await;
    assert!(!error, "{body}");
    assert!(body.contains("due_at"), "{body}");
    let (error, body) = call(&global, "follow_up", args(ALLOWED_CHAT)).await;
    assert!(error, "{body}");
    let (error, body) = call(&first, "follow_up", args("19:unknown@thread.v2")).await;
    assert!(error, "{body}");
}

#[tokio::test]
async fn a_claimed_session_id_never_borrows_another_runs_window() {
    let harness = Harness::start(true).await;
    let claude = AppSession {
        agent: Some("claude".to_owned()),
        ..AppSession::default()
    };
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([
            ("first".to_owned(), claude.clone()),
            ("second".to_owned(), claude),
        ]));
    let first = harness
        .client_with_token(&harness.hub.session_token("first"))
        .await;
    let second = harness
        .client_with_token(&harness.hub.session_token("second"))
        .await;
    let global = harness.client().await;
    let args = json!({
        "conversation_id": ALLOWED_CHAT, "text": "answer", "session_id": "first",
    });
    let (error, body) = call(&first, "write_message", args.clone()).await;
    assert!(!error, "{body}");
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.writer.as_deref(), Some("session:first"));
    harness.hub.grant_free_writing(
        ALLOWED_CHAT,
        Utc::now() + chrono::Duration::minutes(5),
        pending.writer.clone(),
        None,
        false,
    );
    let (_, body) = call(&first, "write_message", args.clone()).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["state"],
        "sending"
    );
    for client in [&second, &global] {
        let (error, body) = call(client, "write_message", args.clone()).await;
        assert!(!error, "{body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["state"],
            "pending"
        );
    }
    harness.hub.revoke_session_token("first");
    let refused = first
        .call_tool(CallToolRequestParams::new("list_chats"))
        .await;
    assert!(refused.is_err());
}

#[tokio::test]
async fn write_is_refused_when_turned_off_or_out_of_scope() {
    let harness = Harness::start(false).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "hi"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("turned off"), "{text}");

    let (is_error, text) = call(
        &client,
        "write_message",
        json!({"conversation_id": HIDDEN_CHAT, "text": "hi"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("not found or not allowed"), "{text}");
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());
}

#[tokio::test]
async fn a_second_server_on_the_same_port_reports_it_clearly() {
    let harness = Harness::start(true).await;
    let store = Arc::new(Store::open_in_memory().unwrap());
    let (ui, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let hub = AgentHub::new(store.clone(), AgentPolicy::default(), ui);
    let result = mcp::start(
        hub,
        Arc::new(FakeSource {
            store,
            older_pages: OlderPages::default(),
            calendar_limit: None,
            files: tempfile::tempdir().unwrap(),
            during_request: DuringRequest::default(),
            receipts: Arc::new(Mutex::new(FakeReceipts::default())),
            list_changes: ListChanges::default(),
            team_changes: TeamChanges::default(),
            saved_changes: SavedChanges::default(),
            detailed: Detailed::default(),
        }),
        harness.server.addr.port(),
        TOKEN.to_owned(),
    )
    .await;
    let error = result.err().expect("port is taken");
    assert!(error.to_string().contains("already in use"), "{error}");
}

#[tokio::test]
async fn meetings_and_transcripts_need_their_switches() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(&client, "list_meetings", json!({})).await;
    assert!(is_error);
    assert!(text.contains("calendar access is turned off"), "{text}");
    let (is_error, text) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": MEETING_CHAT}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("transcripts are turned off"), "{text}");
}

#[tokio::test]
async fn list_meetings_returns_the_window() {
    let harness = Harness::start_with(true, true, false).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-07T00:00:00Z", "end": "2026-10-08T00:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"][0]["title"], "Sprint review");
    assert_eq!(body["meetings"][0]["meeting_chat_id"], MEETING_CHAT);

    let (_, empty) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-09T00:00:00Z", "end": "2026-10-10T00:00:00Z"}),
    )
    .await;
    let empty: Value = serde_json::from_str(&empty).unwrap();
    assert!(empty["meetings"].as_array().unwrap().is_empty());

    let (is_error, text) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-09T00:00:00Z", "end": "2026-10-08T00:00:00Z"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("end must be after start"), "{text}");
}

#[tokio::test]
async fn list_meetings_flags_meetings_with_a_finished_recording() {
    let window = json!({"start": "2026-10-07T00:00:00Z", "end": "2026-10-08T00:00:00Z"});
    let harness = Harness::start_with(true, true, true).await;
    seed_recordings(&harness.store);
    let client = harness.client().await;
    let (is_error, body) = call(&client, "list_meetings", window.clone()).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"][0]["has_transcript"], true);
    assert_eq!(body["meetings"][0]["recording_id"], "r1");
    // Only an older occurrence of the live sync was recorded.
    assert_eq!(body["meetings"][1]["has_transcript"], false);
    assert_eq!(body["meetings"][1]["recording_id"], Value::Null);
    // A recorded meeting whose chat the user did not allow tells nothing.
    assert_eq!(body["meetings"][2]["has_transcript"], Value::Null);
    assert_eq!(body["meetings"][2]["recording_id"], Value::Null);

    // Each occurrence of the recurring meeting keeps its own recording, including the one
    // that finished before the scheduled start.
    let (_, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-08T00:00:00Z", "end": "2026-10-09T00:00:00Z"}),
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"][0]["recording_id"], "a0");
    assert_eq!(body["meetings"][1]["recording_id"], "a2");

    // The afternoon occurrence still owns its recording when the window stops before it.
    let (_, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-08T00:00:00Z", "end": "2026-10-08T12:00:00Z"}),
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"].as_array().unwrap().len(), 1);
    assert_eq!(body["meetings"][0]["recording_id"], "a0");

    // A recording belongs to the occurrence it began in, not the one it became ready in.
    // An allowed meeting chat that is not cached yet has no transcript, not "not checked".
    let (_, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-12T00:00:00Z", "end": "2026-10-13T00:00:00Z"}),
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"][0]["recording_id"], "b1");
    assert_eq!(body["meetings"][1]["has_transcript"], false);
    assert_eq!(body["meetings"][1]["recording_id"], Value::Null);
    assert_eq!(body["meetings"][2]["has_transcript"], false);

    // Listed alone, the second occurrence still leaves the first one's recording alone.
    let (_, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-12T10:00:00Z", "end": "2026-10-12T11:00:00Z"}),
    )
    .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"].as_array().unwrap().len(), 1);
    assert_eq!(body["meetings"][0]["has_transcript"], false);

    // has_transcript false for an allowed chat that is not cached yet: get_transcript can try.
    let (is_error, body) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": NEW_MEETING_CHAT}),
    )
    .await;
    assert!(is_error);
    assert!(body.contains("no finished recording"), "{body}");

    let harness = Harness::start_with(true, true, false).await;
    let client = harness.client().await;
    let (_, body) = call(&client, "list_meetings", window).await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"][0]["has_transcript"], Value::Null);
}

#[tokio::test]
async fn a_recording_announced_late_stays_with_the_meeting_it_began_in() {
    // Began at 9:59 in the first of two back-to-back occurrences, half an hour long, but ready
    // only at 10:32: ready time minus length is 10:02, in the second one.
    let ready = recording_event_lasting(
        MEETING_CHAT,
        "late",
        Utc.with_ymd_and_hms(2026, 10, 12, 10, 32, 0).unwrap(),
        1800,
    );
    let mut began = ready.clone();
    began.message_id = "late-start".to_owned();
    began.created_at = Utc.with_ymd_and_hms(2026, 10, 12, 9, 59, 0).unwrap();
    began.call_event_json = began
        .call_event_json
        .map(|event| event.replace("RecordingSaved", "RecordingStarted"));
    for (recordings, first) in [
        (vec![began, ready.clone()], json!("late")),
        // Without the start event it cannot be told which one it belongs to.
        (vec![ready], Value::Null),
    ] {
        let harness = Harness::start_with(true, true, true).await;
        store_recordings(&harness.store, &recordings);
        let client = harness.client().await;
        let (is_error, body) = call(
            &client,
            "list_meetings",
            json!({"start": "2026-10-12T00:00:00Z", "end": "2026-10-13T00:00:00Z"}),
        )
        .await;
        assert!(!is_error, "{body}");
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["meetings"][0]["recording_id"], first);
        assert_eq!(body["meetings"][1]["recording_id"], Value::Null);
    }
}

#[tokio::test]
async fn list_meetings_reads_neighbours_from_the_start_of_a_meeting_that_began_earlier() {
    let harness = Harness::start_with(true, true, true).await;
    store_recordings(
        &harness.store,
        // Began at 10:10 in the short occurrence, twenty minutes before the long one.
        &[recording_event_lasting(
            MEETING_CHAT,
            "e0",
            Utc.with_ymd_and_hms(2026, 10, 14, 10, 20, 0).unwrap(),
            600,
        )],
    );
    let client = harness.client().await;
    // The window starts more than the reach after the short occurrence: it is read anyway,
    // from the long meeting's own start, and keeps its recording.
    let (is_error, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-14T17:00:00Z", "end": "2026-10-14T18:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"].as_array().unwrap().len(), 1);
    assert_eq!(body["meetings"][0]["title"], "Sprint review workshop");
    assert_eq!(body["meetings"][0]["has_transcript"], false);
    assert_eq!(body["meetings"][0]["recording_id"], Value::Null);
}

#[tokio::test]
async fn list_meetings_sees_a_neighbour_that_began_before_the_read() {
    let harness = Harness::start_with(true, true, true).await;
    store_recordings(
        &harness.store,
        // Began at 9:20, in the long occurrence, ten minutes before the next one.
        &[recording_event_lasting(
            MEETING_CHAT,
            "m0",
            Utc.with_ymd_and_hms(2026, 10, 15, 9, 30, 0).unwrap(),
            600,
        )],
    );
    let client = harness.client().await;
    // The read starts at 3:00, after the long occurrence began: the calendar still returns it
    // because it overlaps, so the recording stays with it.
    let (is_error, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-15T09:30:00Z", "end": "2026-10-15T10:30:00Z"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["meetings"].as_array().unwrap().len(), 1);
    assert_eq!(body["meetings"][0]["title"], "Sprint review");
    assert_eq!(body["meetings"][0]["has_transcript"], false);
}

#[tokio::test]
async fn list_meetings_sees_a_neighbour_that_starts_exactly_at_the_reach() {
    let harness = Harness::start_with(true, true, true).await;
    let ready = recording_event_lasting(
        MEETING_CHAT,
        "b0",
        Utc.with_ymd_and_hms(2026, 10, 16, 16, 10, 0).unwrap(),
        600,
    );
    // Without its start event a recording this close to two meetings has no sure owner.
    let mut began = ready.clone();
    began.message_id = "b0-start".to_owned();
    began.created_at = Utc.with_ymd_and_hms(2026, 10, 16, 16, 0, 0).unwrap();
    began.call_event_json = began
        .call_event_json
        .map(|event| event.replace("RecordingSaved", "RecordingStarted"));
    store_recordings(
        &harness.store,
        // Began at 16:00: six hours after the first occurrence ended, thirty minutes before the
        // next one starts. Both bounds count, and the occurrence about to start wins.
        &[began, ready],
    );
    let client = harness.client().await;
    let owner = |body: &str| {
        let body: Value = serde_json::from_str(body).unwrap();
        body["meetings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|meeting| meeting["recording_id"] == "b0")
            .map(|meeting| meeting["title"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    // The window ends with the first occurrence: the next one starts right after the reach.
    let (is_error, narrow) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-16T09:00:00Z", "end": "2026-10-16T10:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{narrow}");
    assert!(owner(&narrow).is_empty(), "{narrow}");
    // A window with both gives the recording to the same occurrence.
    let (is_error, wide) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-16T00:00:00Z", "end": "2026-10-17T00:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{wide}");
    assert_eq!(owner(&wide), ["Sprint review late"], "{wide}");
}

#[tokio::test]
async fn list_meetings_still_lists_the_window_when_the_wider_read_fails() {
    let harness =
        Harness::start_limited(true, true, false, true, Some(chrono::Duration::days(1))).await;
    seed_recordings(&harness.store);
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "list_meetings",
        json!({"start": "2026-10-07T00:00:00Z", "end": "2026-10-08T00:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let meetings = body["meetings"].as_array().unwrap();
    assert_eq!(meetings.len(), 3);
    // Listed, but not checked: the recordings could not be attributed.
    for meeting in meetings {
        assert_eq!(meeting["has_transcript"], Value::Null);
        assert_eq!(meeting["recording_id"], Value::Null);
    }
}

#[tokio::test]
async fn get_transcript_reads_the_recording_of_one_occurrence() {
    let harness = Harness::start_with(true, true, true).await;
    seed_recordings(&harness.store);
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": MEETING_CHAT, "recording_id": "r0"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["turns"][0]["text"], "Recording r0");
    assert_eq!(body["recording_id"], "r0");
    assert_eq!(body["created_at"], "2026-09-30T10:20:00+00:00");

    // A recording of another meeting chat, or a message that is no recording, is refused.
    for recording_id in ["r2", "m1"] {
        let (is_error, text) = call(
            &client,
            "get_transcript",
            json!({"meeting_chat_id": MEETING_CHAT, "recording_id": recording_id}),
        )
        .await;
        assert!(is_error);
        assert!(text.contains("not a finished recording"), "{text}");
    }
}

#[tokio::test]
async fn a_page_of_meetings_asks_for_the_details_of_that_page() {
    let harness = Harness::start_with_details(true, true, true, false).await;
    let window = json!({"since": "2026-10-07T00:00:00Z", "until": "2026-10-20T00:00:00Z"});
    for (limit, cursor, expected) in [(2, None, 0..2), (3, Some("2"), 2..5)] {
        let mut asked = window.clone();
        asked["limit"] = json!(limit);
        asked["cursor"] = json!(cursor);
        let (status, page) = command(&harness, "meeting/list", asked).await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["items"].as_array().unwrap().len(), limit);
        assert_eq!(*harness.detailed.lock().unwrap(), Some(expected));
    }
    let asked = json!({"start": "2026-10-07T00:00:00Z", "end": "2026-10-20T00:00:00Z"});
    call(&harness.client().await, "list_meetings", asked).await;
    assert_eq!(*harness.detailed.lock().unwrap(), Some(0..usize::MAX));
}

#[tokio::test]
async fn list_meetings_shows_details_only_with_the_calendar_details_permission() {
    let window = json!({"start": "2026-10-07T00:00:00Z", "end": "2026-10-08T00:00:00Z"});
    let basic = Harness::start_with_details(true, true, false, false).await;
    let (is_error, body) = call(&basic.client().await, "list_meetings", window.clone()).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let meeting = &body["meetings"][0];
    assert_eq!(meeting["title"], "Sprint review");
    assert!(meeting.get("ical_uid").is_none());
    assert!(meeting.get("attendees").is_none());
    assert!(meeting.get("description").is_none());

    let detailed = Harness::start_with_details(true, true, true, false).await;
    let (is_error, body) = call(&detailed.client().await, "list_meetings", window).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let meeting = &body["meetings"][0];
    assert_eq!(meeting["id"], "evt-sprint");
    assert_eq!(meeting["ical_uid"], "uid-sprint");
    assert_eq!(meeting["event_type"], "occurrence");
    assert_eq!(meeting["series"], true);
    assert_eq!(meeting["series_master_id"], "evt-sprint-master");
    assert_eq!(meeting["is_series_master"], false);
    assert_eq!(meeting["cancelled"], false);
    assert_eq!(meeting["last_modified"], "2026-10-01T12:00:00Z");
    assert_eq!(meeting["time_zone"], "Europe/Zurich");
    assert_eq!(meeting["show_as"], "busy");
    assert_eq!(meeting["sensitivity"], "private");
    assert_eq!(meeting["location"], "Room A");
    assert_eq!(meeting["description"], "Sprint agenda");
    assert_eq!(meeting["attendees"][0]["name"], "Ada Example");
    assert_eq!(meeting["attendees"][0]["address"], "ada@example.com");
    assert_eq!(meeting["attendees"][0]["response"], "accepted");
    assert_eq!(meeting["attendees"][0]["required"], true);
}

#[tokio::test]
async fn get_transcript_returns_turns_and_live_captions() {
    let harness = Harness::start_with(true, false, true).await;
    seed_recordings(&harness.store);
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": MEETING_CHAT}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["turns"][0]["text"], "Welcome everyone");
    assert!(body["live_captions"].as_array().unwrap().is_empty());
    // The recording the source read, found by its link, dates the transcript.
    assert_eq!(body["recording_id"], "r1");
    assert_eq!(body["created_at"], "2026-10-07T10:20:00+00:00");

    let (is_error, text) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": HIDDEN_MEETING_CHAT}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("not found or not allowed"), "{text}");

    let live_chat = LIVE_MEETING_CHAT;
    let (is_error, text) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": live_chat}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("no finished recording"), "{text}");

    harness.hub.push_caption(live_chat, "1", "Bo", "Hi all");
    let (is_error, body) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": live_chat}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert!(body["turns"].as_array().unwrap().is_empty());
    assert_eq!(body["live_captions"][0]["speaker"], "Bo");
    assert_eq!(body["live_captions"][0]["text"], "Hi all");

    // A chosen older recording comes without the captions of the meeting running now.
    let (is_error, body) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": live_chat, "recording_id": "r2"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["recording_id"], "r2");
    assert!(body["live_captions"].as_array().unwrap().is_empty());

    // A chosen recording that cannot be read is an error, even while captions run.
    let (is_error, text) = call(
        &client,
        "get_transcript",
        json!({"meeting_chat_id": live_chat, "recording_id": "gone1"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("no access"), "{text}");
}

#[tokio::test]
async fn write_rejects_a_reply_target_from_another_conversation() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "ok", "reply_to_message_id": "m3"}),
    )
    .await;
    assert!(is_error);
    assert!(
        text.contains("is not a message of this conversation"),
        "{text}"
    );
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "ok", "reply_to_message_id": "m1"}),
    )
    .await;
    assert!(!is_error, "{body}");
}

#[tokio::test]
async fn read_messages_adds_rich_fields_only_where_present() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT}),
    )
    .await;
    let body = json_of(&body);
    let messages = body["messages"].as_array().unwrap();
    let plain = &messages[0];
    for field in [
        "images",
        "reactions",
        "mentions",
        "files",
        "quote",
        "forwarded",
        "cards",
        "links",
        "thread_root_id",
    ] {
        assert!(plain.get(field).is_none(), "{field}");
    }
    let rich = messages
        .iter()
        .find(|message| message["message_id"] == RICH_MESSAGE)
        .unwrap();
    assert_eq!(rich["text"], "see the cat");
    assert_eq!(
        rich["images"],
        json!([{"image_id": RICH_IMAGE, "kind": "gif", "alt": "dancing cat"}])
    );
    assert_eq!(
        rich["reactions"],
        json!([{"emoji": "\u{1F44D}", "count": 2, "mine": true}])
    );
    assert_eq!(
        rich["mentions"],
        json!([{"name": "Bob Sample", "user_id": "user-bob"}])
    );
    assert_eq!(rich["files"][0]["name"], "Plan.docx");
    assert_eq!(rich["files"][0]["type"], "word");
    assert_eq!(rich["files"][0]["file_id"], RICH_FILE);
    assert_eq!(rich["quote"]["message_id"], "m1");
    assert_eq!(rich["forwarded"][0]["sender"], "Cleo Example");
    assert_eq!(rich["forwarded"][0]["text"], "original words");
    assert_eq!(rich["cards"], json!(["Build passed"]));
    assert_eq!(rich["links"][0]["title"], "A story");
}

#[tokio::test]
async fn read_messages_filters_one_channel_thread() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": CHANNEL, "thread_root_id": "t1"}),
    )
    .await;
    let body = json_of(&body);
    assert_eq!(message_ids(&body), ["t1", "t2"]);
    assert_eq!(body["messages"][1]["thread_root_id"], "t1");
    assert_eq!(body["messages"][0]["thread_root_id"], "t1");

    let (_, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": CHANNEL, "thread_root_id": "t1", "limit": 1}),
    )
    .await;
    assert_eq!(message_ids(&json_of(&body)), ["t2"]);

    let (is_error, text) = call(
        &client,
        "read_messages",
        json!({"conversation_id": CHANNEL, "thread_root_id": "t2"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("is a reply"), "{text}");

    let (is_error, text) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT, "thread_root_id": "m1"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("only works in channels"), "{text}");

    let (is_error, text) = call(
        &client,
        "read_messages",
        json!({"conversation_id": CHANNEL, "thread_root_id": "nope"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("unknown thread_root_id"), "{text}");
}

#[tokio::test]
async fn get_image_returns_an_image_block_and_a_description() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let result = call_raw(
        &client,
        "get_image",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "image_id": RICH_IMAGE}),
    )
    .await;
    assert_ne!(result.is_error, Some(true));
    let image = result.content[0].as_image().unwrap();
    assert_eq!(image.mime_type, "image/png");
    assert_eq!(STANDARD.decode(&image.data).unwrap(), PIXEL_PNG);
    let description = json_of(&result.content[1].as_text().unwrap().text);
    assert_eq!(description["kind"], "gif");
    assert_eq!(description["alt"], "dancing cat");
    assert_eq!(description["width"], 1);
}

#[tokio::test]
async fn get_image_refuses_foreign_hidden_and_unknown_targets() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let refused = |conversation_id: &str, message_id: &str, image_id: &str| json!({"conversation_id": conversation_id, "message_id": message_id, "image_id": image_id});
    let (is_error, text) = call(&client, "get_image", refused(HIDDEN_CHAT, "m3", RICH_IMAGE)).await;
    assert!(is_error);
    assert!(text.contains("not allowed"), "{text}");

    let (is_error, text) = call(
        &client,
        "get_image",
        refused(ALLOWED_CHAT, "m3", RICH_IMAGE),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("unknown message_id"), "{text}");

    let (is_error, text) = call(
        &client,
        "get_image",
        refused(ALLOWED_CHAT, RICH_MESSAGE, "9-deadbeef"),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("unknown image_id"), "{text}");

    let (is_error, text) = call(
        &client,
        "get_image",
        refused(ALLOWED_CHAT, "m1", RICH_IMAGE),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("unknown image_id"), "{text}");
}

async fn command(harness: &Harness, path: &str, asked: Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!(
            "http://{}{}/{path}",
            harness.server.addr,
            mcp::COMMAND_ROUTE
        ))
        .bearer_auth(TOKEN)
        .body(asked.to_string())
        .send()
        .await
        .unwrap();
    (
        response.status().as_u16(),
        response.json().await.unwrap_or_default(),
    )
}

#[tokio::test]
async fn the_command_needs_the_token() {
    let harness = Harness::start(false).await;
    let response = reqwest::Client::new()
        .post(format!(
            "http://{}{}/app/status",
            harness.server.addr,
            mcp::COMMAND_ROUTE
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    let (status, answer) = command(&harness, "app/status", json!({})).await;
    assert_eq!((status, &answer["connected"]), (200, &json!(true)));
}

#[tokio::test]
async fn the_command_changes_the_chat_list_only_with_its_own_right() {
    use mcp::ListChange::{Hidden, Muted, Pinned};
    let harness = Harness::start(true).await;
    let mute = json!({"conversation": ALLOWED_CHAT, "muted": true});
    let (status, answer) = command(&harness, "conversation/set", mute.clone()).await;
    assert_eq!(status, 403, "writing does not cover it: {answer}");
    assert_eq!(answer["error"]["code"], "access_off");

    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        organize: true,
        ..policy
    });
    for (asked, expected) in [
        (json!({"conversation": HIDDEN_CHAT, "muted": true}), 404),
        (json!({"conversation": HIDDEN_CHAT, "hidden": false}), 404),
        (json!({"conversation": ALLOWED_CHAT}), 400),
        (json!({"conversation": CHANNEL, "muted": true}), 400),
        (
            json!({"conversation": ALLOWED_CHAT, "pinned": true, "hidden": true}),
            400,
        ),
    ] {
        let (status, answer) = command(&harness, "conversation/set", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
    assert!(harness.list_changes.lock().unwrap().is_empty());

    let (status, answer) = command(&harness, "conversation/set", mute).await;
    assert_eq!((status, &answer["muted"]), (200, &json!(true)));
    let hide = json!({"conversation": ALLOWED_CHAT, "hidden": true, "pinned": false});
    let (status, _) = command(&harness, "conversation/set", hide).await;
    assert_eq!(status, 200);
    let changes: Vec<_> = std::mem::take(&mut *harness.list_changes.lock().unwrap());
    let expected = [Muted(true), Pinned(false), Hidden(true)];
    assert_eq!(
        changes,
        expected.map(|change| (ALLOWED_CHAT.to_owned(), change))
    );
}

#[tokio::test]
async fn the_command_forwards_into_the_chat_that_reviews_it() {
    let harness = Harness::start(true).await;
    let message = {
        let mut found = harness.store.messages(ALLOWED_CHAT, None, 1).unwrap();
        found.pop().unwrap().message_id
    };
    let forward = |from: &str, message: &str, to: &str| json!({"conversation": from, "message": message, "to": to, "comment": "FYI"});
    for asked in [
        forward(HIDDEN_CHAT, "1", ALLOWED_CHAT),
        forward(ALLOWED_CHAT, &message, HIDDEN_CHAT),
        forward(ALLOWED_CHAT, "unknown", ALLOWED_CHAT),
        forward(ALLOWED_CHAT, &message, CHANNEL),
    ] {
        let (status, answer) = command(&harness, "message/forward", asked.clone()).await;
        assert!(status >= 400, "{asked}: {answer}");
    }
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());

    let asked = forward(ALLOWED_CHAT, &message, ALLOWED_CHAT);
    let (status, answer) = command(&harness, "message/forward", asked).await;
    assert_eq!(status, 200, "{answer}");
    let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!((draft.text.as_str(), draft.direct), ("FYI", false));
    let from = draft.forward.unwrap();
    assert_eq!(
        (from.conversation_id.as_str(), from.message_id),
        (ALLOWED_CHAT, message)
    );
}

#[tokio::test]
async fn the_command_lists_scheduled_messages_of_allowed_conversations() {
    let harness = Harness::start(false).await;
    let ids = |list: &Value| -> Vec<String> {
        let items = list["items"].as_array().unwrap();
        items
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (status, list) = command(&harness, "message/list", json!({"scheduled": true})).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(ids(&list), ["next", "later"]);
    assert_eq!(list["items"][0]["text"], "good morning");

    let tomorrow = Utc::now() + chrono::Duration::hours(24);
    let asked = json!({"conversation": ALLOWED_CHAT, "scheduled": true, "until": tomorrow});
    let (_, list) = command(&harness, "message/list", asked).await;
    assert_eq!(ids(&list), ["next"]);

    for (asked, expected) in [
        (json!({"conversation": HIDDEN_CHAT, "scheduled": true}), 404),
        (json!({"scheduled": true, "saved": true}), 400),
    ] {
        let (status, answer) = command(&harness, "message/list", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
}

#[tokio::test]
async fn the_command_shows_activity_of_allowed_chats_and_never_sends_a_receipt() {
    let harness = Harness::start(true).await;
    let ids = |list: &Value| -> Vec<String> {
        let items = list["items"].as_array().unwrap().iter();
        items
            .map(|it| it["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (status, list) = command(&harness, "activity/list", json!({})).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(ids(&list), ["a1", "a3"]);
    let (_, list) = command(&harness, "activity/list", json!({"unread": true})).await;
    assert_eq!(ids(&list), ["a1"]);
    let (status, _) = command(&harness, "activity/set", json!({"activity": "a1"})).await;
    assert_eq!(status, 403);

    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        organize: true,
        ..policy
    });
    let message = {
        let mut found = harness.store.messages(ALLOWED_CHAT, None, 1).unwrap();
        found.pop().unwrap().message_id
    };
    let unread = |conversation: &str, message: &str, read: bool| json!({"conversation": conversation, "message": message, "read": read});
    for (path, asked, expected) in [
        ("activity/set", json!({"activity": "a1"}), 200),
        ("activity/set", json!({"activity": "a2"}), 404),
        ("message/set", unread(ALLOWED_CHAT, &message, false), 200),
        ("message/set", unread(ALLOWED_CHAT, &message, true), 400),
        ("message/set", unread(ALLOWED_CHAT, "unknown", false), 404),
        ("message/set", unread(HIDDEN_CHAT, "1", false), 404),
        (
            "conversation/set",
            json!({"conversation": ALLOWED_CHAT, "read": true}),
            400,
        ),
        (
            "conversation/set",
            json!({"conversation": ALLOWED_CHAT, "read": false}),
            200,
        ),
        (
            "conversation/set",
            json!({"conversation": CHANNEL, "read": false}),
            400,
        ),
        (
            "conversation/set",
            json!({"conversation": CHANNEL, "read": true}),
            200,
        ),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    let changes = harness.list_changes.lock().unwrap();
    let kinds: Vec<_> = changes.iter().map(|(_, change)| change.clone()).collect();
    assert_eq!(
        kinds,
        [mcp::ListChange::Read(false), mcp::ListChange::Read(true)]
    );
}

#[tokio::test]
async fn a_change_of_a_group_chat_always_waits_for_the_user() {
    let harness = Harness::start(true).await;
    let person = |user_id: &str, name: &str| MemberRecord {
        user_id: Some(user_id.to_owned()),
        display_name: name.to_owned(),
    };
    let mut group = harness.store.chat(ALLOWED_CHAT).unwrap().unwrap();
    group
        .members
        .retain(|it| it.user_id.as_deref() != Some("user-bob"));
    let mut hidden = harness.store.chat(HIDDEN_CHAT).unwrap().unwrap();
    hidden.members = vec![person("user-eve", "Eve Example")];
    harness.store.upsert_chats(&[group, hidden]).unwrap();

    let here = json!({"conversation": ALLOWED_CHAT});
    let title = |title: &str| json!({"conversation": ALLOWED_CHAT, "title": title});
    let people = |ids: &[&str]| json!({"conversation": ALLOWED_CHAT, "people": ids});
    let (status, _) = command(&harness, "conversation/leave", here.clone()).await;
    assert_eq!(status, 403);
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        manage: true,
        review: false,
        ..policy
    });
    for (path, asked, expected) in [
        ("conversation/rename", title(" "), 400),
        ("conversation/rename", title("a: b"), 400),
        (
            "conversation/leave",
            json!({"conversation": HIDDEN_CHAT}),
            404,
        ),
        ("conversation/leave", json!({"conversation": CHANNEL}), 400),
        ("member/add", people(&["user-ada"]), 400),
        ("member/add", people(&["user-eve"]), 404),
        ("member/remove", people(&["user-me"]), 400),
        ("member/remove", people(&["user-eve"]), 404),
        ("member/remove", people(&[]), 400),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    let create = |ids: &[&str], title: Option<&str>| json!({"people": ids, "title": title});
    let pin = |conversation: &str, message: &str| json!({"conversation": conversation, "message": message, "pinned": true});
    for (path, asked, expected) in [
        ("conversation/create", create(&[], None), 400),
        ("conversation/create", create(&["user-eve"], None), 404),
        ("conversation/create", create(&["user-me"], None), 400),
        (
            "conversation/create",
            create(&["user-ada"], Some("Plan")),
            400,
        ),
        ("message/set", pin(ALLOWED_CHAT, "unknown"), 404),
        ("message/set", pin(HIDDEN_CHAT, "1"), 404),
        ("message/set", pin(CHANNEL, "1"), 400),
        ("conversation/clear", json!({"conversation": CHANNEL}), 400),
        (
            "conversation/clear",
            json!({"conversation": HIDDEN_CHAT}),
            404,
        ),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    assert!(harness.hub.pending_changes().is_empty());

    let newest = harness.store.messages(ALLOWED_CHAT, None, 1).unwrap();
    let asked = pin(ALLOWED_CHAT, &newest[0].message_id);
    let (status, answer) = command(&harness, "message/set", asked).await;
    assert_eq!(status, 200, "{answer}");
    let asked = create(&["user-ada"], None);
    let (status, answer) = command(&harness, "conversation/create", asked).await;
    assert_eq!(status, 200, "{answer}");
    let (status, _) = command(&harness, "conversation/clear", here.clone()).await;
    assert_eq!(status, 200);
    for waiting in harness.hub.pending_changes() {
        let policy = harness.hub.policy();
        assert!(policy.can_change(&waiting.change, &waiting.conversation_id));
        match &waiting.change {
            mcp::ReviewedChange::PinMessage { pinned, .. } => {
                assert!(*pinned && !waiting.change.is_personal());
            }
            mcp::ReviewedChange::ClearHistory => assert!(!waiting.change.is_personal()),
            mcp::ReviewedChange::NewChat { people, title } => {
                assert_eq!((people.len(), title.as_deref()), (1, None));
                assert!(waiting.change.is_personal());
            }
            other => panic!("{other:?}"),
        }
        assert!(harness.hub.take_change(&waiting.id).is_some());
    }

    let (status, started) = command(&harness, "member/remove", people(&["user-ada"])).await;
    assert_eq!(
        (status, &started["state"]),
        (200, &json!("pending")),
        "{started}"
    );
    let pending = harness.hub.pending_changes();
    let expected = mcp::ReviewedChange::RemovePeople(vec![ProposalMention {
        user_id: "user-ada".to_owned(),
        name: "Ada Example".to_owned(),
    }]);
    assert_eq!(pending[0].change, expected);
    assert!(harness.hub.take_change(&pending[0].id).is_some());
    assert!(
        harness.hub.take_change(&pending[0].id).is_none(),
        "ran twice"
    );
    // Teams takes a left chat out of the list, and the answer must still arrive.
    harness
        .store
        .remove_chats(&[ALLOWED_CHAT.to_owned()])
        .unwrap();
    let outcome = mcp::ChangeOutcome::Failed;
    harness
        .hub
        .resolve_change(&pending[0].id, outcome, Some("no right".to_owned()));
    let wait = json!({"proposal": started["proposal_id"], "since": started["since"], "timeout_seconds": 1});
    let (_, decided) = command(&harness, "proposal/wait", wait).await;
    assert_eq!(
        (&decided["state"], &decided["feedback"]),
        (&json!("failed"), &json!("no right"))
    );
}

#[tokio::test]
async fn the_own_status_waits_for_the_user_and_needs_its_own_right() {
    let harness = Harness::start(true).await;
    let busy = json!({"status": "busy", "message": " Focus ", "for_seconds": 3600});
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        manage: true,
        ..policy.clone()
    });
    let (status, _) = command(&harness, "presence/set", busy.clone()).await;
    assert_eq!(status, 403);
    harness.hub.set_policy(AgentPolicy {
        status: true,
        review: false,
        ..policy
    });
    for asked in [
        json!({}),
        json!({"message": " "}),
        json!({"message": "x".repeat(281)}),
        json!({"location": "office", "for_seconds": 60}),
        json!({"status": "asleep"}),
    ] {
        let (status, answer) = command(&harness, "presence/set", asked.clone()).await;
        assert_eq!(status, 400, "{asked}: {answer}");
    }
    assert!(harness.hub.pending_changes().is_empty());
    let (status, started) = command(&harness, "presence/set", busy).await;
    assert_eq!((status, &started["state"]), (200, &json!("pending")));
    let (_, _) = command(&harness, "presence/clear", json!({})).await;
    let pending = harness.hub.pending_changes();
    let expected = mcp::ReviewedChange::SetStatus(mcp::StatusChange {
        availability: Some(mcp::StatusChoice::Busy),
        message: Some("Focus".to_owned()),
        at_office: None,
        for_seconds: Some(3600),
    });
    assert_eq!(pending[0].change, expected);
    assert_eq!(pending[1].change, mcp::ReviewedChange::ResetStatus);
    assert!(
        pending
            .iter()
            .all(|proposal| proposal.conversation_id.is_empty())
    );
    for asked in [
        json!({"reply": " "}),
        json!({"reply": "Away", "since": "2027-01-01T00:00:00Z"}),
        json!({"reply": "Away", "until": "2020-01-01T00:00:00Z"}),
    ] {
        let (status, answer) = command(&harness, "absence/set", asked.clone()).await;
        assert_eq!(status, 400, "{asked}: {answer}");
    }
    let away = json!({"reply": "Away"});
    let (status, _) = command(&harness, "absence/set", away).await;
    assert_eq!(status, 200);
    let absence = harness.hub.pending_changes().pop().unwrap().change;
    let away = mcp::AbsenceChange {
        reply: "Away".to_owned(),
        external_reply: None,
        window: None,
    };
    assert_eq!(absence, mcp::ReviewedChange::SetAbsence(away));
    assert!(absence.is_personal());
    let policy = harness.hub.policy();
    assert!(policy.can_change(&expected, ""));
    assert!(!policy.can_change(&mcp::ReviewedChange::Leave, ALLOWED_CHAT));
}

#[tokio::test]
async fn the_command_lists_recordings_and_who_was_there() {
    let harness = Harness::start_with(true, false, false).await;
    seed_recordings(&harness.store);
    let here = json!({"conversation": MEETING_CHAT});
    let (status, list) = command(&harness, "recording/list", here.clone()).await;
    assert_eq!(status, 200, "{list}");
    let items = list["items"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().map(|it| it["id"].as_str().unwrap()).collect();
    assert_eq!(
        (ids.first(), ids.last()),
        (Some(&"b1"), Some(&"r0")),
        "newest first"
    );
    assert_eq!(items[ids.len() - 1]["start"], "2026-09-30T09:20:00+00:00");
    let hidden = json!({"conversation": HIDDEN_CHAT});
    let (status, _) = command(&harness, "recording/list", hidden.clone()).await;
    assert_eq!(status, 404);
    let (status, _) = command(&harness, "attendance/get", here.clone()).await;
    assert_eq!(status, 403);

    let harness = Harness::start_with(true, false, true).await;
    let (status, report) = command(&harness, "attendance/get", here).await;
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["items"][0]["name"], "Ada Example");
    let (status, _) = command(&harness, "attendance/get", hidden).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn an_answer_to_an_invitation_waits_for_the_user() {
    let harness = Harness::start(true).await;
    let answer = |meeting: &str, answer: &str| json!({"meeting": meeting, "answer": answer, "comment": " Later "});
    let (status, _) = command(&harness, "meeting/respond", answer("invited", "no")).await;
    assert_eq!(status, 403);
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        meetings: true,
        ..policy
    });
    for (asked, expected) in [
        (answer("invited", "perhaps"), 400),
        (answer("own", "yes"), 400),
        (answer("unknown", "yes"), 404),
        (answer("cancelled", "yes"), 400),
        (answer("invited", "no"), 200),
    ] {
        let (status, body) = command(&harness, "meeting/respond", asked.clone()).await;
        assert_eq!(status, expected, "{asked}: {body}");
    }
    let pending = harness.hub.pending_changes();
    assert_eq!(pending.len(), 1);
    let mcp::ReviewedChange::Respond(response) = &pending[0].change else {
        panic!("{pending:?}");
    };
    assert_eq!(response.answer, mcp::MeetingAnswer::No);
    assert_eq!(
        (response.title.as_str(), response.comment.as_str()),
        ("Sprint review", "Later")
    );
    assert!(harness.hub.policy().can_change(&pending[0].change, ""));
}

#[tokio::test]
async fn other_calendars_need_the_calendar_and_must_be_known() {
    let harness = Harness::start(true).await;
    let since = "2026-10-05T00:00:00Z";
    let of = |calendar: &str| json!({"since": since, "calendar": calendar});
    let policy = harness.hub.saved_policy();
    for (calendar, path, asked, expected) in [
        (false, "calendar/list", json!({}), 403),
        (false, "meeting/list", of("team"), 403),
        (true, "calendar/list", json!({}), 200),
        (true, "meeting/list", of("team"), 200),
        (true, "meeting/list", of("other"), 404),
        (
            true,
            "calendar/set",
            json!({"calendar": "team", "shown": false}),
            403,
        ),
    ] {
        harness.hub.set_policy(AgentPolicy {
            calendar,
            ..policy.clone()
        });
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
}

#[tokio::test]
async fn deleting_and_forwarding_a_meeting_waits_for_the_user() {
    let harness = Harness::start(true).await;
    let forward = |meeting: &str, to: &[&str]| json!({"meeting": meeting, "to": to, "comment": ""});
    for (path, asked) in [
        ("meeting/get", json!({"meeting": "own"})),
        ("meeting/delete", json!({"meeting": "own"})),
        ("meeting/forward", forward("invited", &["ada@example.com"])),
    ] {
        let (status, _) = command(&harness, path, asked).await;
        assert_eq!(status, 403, "{path}");
    }
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        meetings: true,
        ..policy
    });
    for (path, asked, expected) in [
        ("meeting/get", json!({"meeting": "own"}), 403),
        ("meeting/delete", json!({"meeting": "unknown"}), 404),
        ("meeting/forward", forward("invited", &[]), 400),
        ("meeting/forward", forward("invited", &["ada"]), 400),
        ("meeting/forward", forward("own", &["ada@example.com"]), 400),
        ("meeting/delete", json!({"meeting": "own"}), 200),
        ("meeting/delete", json!({"meeting": "cancelled"}), 200),
        (
            "meeting/forward",
            forward("invited", &["ada@example.com"]),
            200,
        ),
    ] {
        let (status, body) = command(&harness, path, asked.clone()).await;
        assert_eq!(status, expected, "{path} {asked}: {body}");
    }
    let changes: Vec<_> = (harness.hub.pending_changes().into_iter())
        .map(|pending| pending.change)
        .collect();
    let cancels: Vec<bool> = changes
        .iter()
        .filter_map(|change| match change {
            mcp::ReviewedChange::DeleteMeeting { cancels, .. } => Some(*cancels),
            _ => None,
        })
        .collect();
    assert_eq!(cancels, [true, false]);
    let mcp::ReviewedChange::ForwardMeeting(forward) = &changes[2] else {
        panic!("{changes:?}");
    };
    assert_eq!(forward.to, ["ada@example.com"]);
    assert!((changes.iter()).all(|change| harness.hub.policy().can_change(change, "")));
}

#[tokio::test]
async fn changing_a_meeting_waits_for_the_user_and_keeps_its_length() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        meetings: true,
        ..policy
    });
    let start = Utc::now() + chrono::Duration::days(2);
    for (asked, expected) in [
        (json!({"meeting": "own"}), 400),
        (json!({"meeting": "own", "title": " "}), 400),
        (
            json!({"meeting": "own", "title": "Plan", "categories": ["Blue"]}),
            400,
        ),
        (json!({"meeting": "unknown", "categories": ["Blue"]}), 404),
        (json!({"meeting": "invited", "categories": ["Blue"]}), 200),
        (json!({"meeting": "invited", "title": "Plan"}), 400),
        (json!({"meeting": "cancelled", "title": "Plan"}), 400),
        (
            json!({"meeting": "own", "start": "2020-01-01T09:00:00Z"}),
            400,
        ),
        (
            json!({"meeting": "own", "title": " Plan ", "start": start, "location": ""}),
            200,
        ),
    ] {
        let (status, body) = command(&harness, "meeting/set", asked.clone()).await;
        assert_eq!(status, expected, "{asked}: {body}");
    }
    let pending = harness.hub.pending_changes();
    assert_eq!(pending.len(), 1, "categories need no answer: {pending:?}");
    let change = pending[0].change.clone();
    assert!(harness.hub.policy().can_change(&change, ""));
    let mcp::ReviewedChange::EditMeeting(edit) = change else {
        panic!("{change:?}");
    };
    assert_eq!(edit.title.as_deref(), Some("Plan"));
    assert_eq!(edit.time, Some((start, start + chrono::Duration::hours(1))));
    assert_eq!(
        (edit.location.as_deref(), edit.description),
        (Some(""), None)
    );
}

#[tokio::test]
async fn meeting_options_are_checked_and_wait_for_the_user() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        meetings: true,
        ..policy
    });
    for (asked, expected) in [
        (json!({"meeting": "own", "options": {"door": "on"}}), 400),
        (json!({"meeting": "own", "options": {"lobby": "on"}}), 400),
        (
            json!({"meeting": "own", "title": "Plan", "options": {"mic": "off"}}),
            400,
        ),
        (
            json!({"meeting": "own", "categories": ["Blue"], "options": {"mic": "off"}}),
            400,
        ),
        (
            json!({"meeting": "invited", "options": {"mic": "off"}}),
            400,
        ),
        (
            json!({"meeting": "unknown", "options": {"mic": "off"}}),
            404,
        ),
        (
            json!({"meeting": "own", "options": {"lobby": "me", "mic": "off"}}),
            200,
        ),
    ] {
        let (status, body) = command(&harness, "meeting/set", asked.clone()).await;
        assert_eq!(status, expected, "{asked}: {body}");
    }
    let pending = harness.hub.pending_changes();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert!(harness.hub.policy().can_change(&pending[0].change, ""));
    let mcp::ReviewedChange::SetMeetingOptions { options, .. } = &pending[0].change else {
        panic!("{pending:?}");
    };
    assert_eq!(options["lobby"], "me");
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        meetings: false,
        ..policy
    });
    assert!(!harness.hub.policy().can_change(&pending[0].change, ""));
}

#[tokio::test]
async fn a_message_can_be_important_and_urgent_only_in_a_chat() {
    let harness = Harness::start(true).await;
    let send = |importance: &str| json!({"conversation": ALLOWED_CHAT, "text": "hi", "importance": importance});
    let (status, body) = command(&harness, "message/send", send("urgent")).await;
    assert_eq!(status, 200, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(proposal.importance, store::MessageImportance::Urgent);
    let revision = (harness.hub)
        .request_revision(&proposal.id, "shorter")
        .unwrap();
    assert_eq!(revision.importance.as_deref(), Some("urgent"));

    let mut later = send("important");
    later["at"] = json!(chrono::Utc::now() + chrono::Duration::hours(1));
    for asked in [send("high"), later] {
        let (status, body) = command(&harness, "message/send", asked).await;
        assert_eq!(status, 400, "{body}");
    }
}

#[tokio::test]
async fn a_message_can_carry_a_gif_that_was_searched_before() {
    let harness = Harness::start(true).await;
    let url = "https://media.giphy.com/party.gif";
    let send = json!({"conversation": ALLOWED_CHAT, "gif": url});
    let (status, body) = command(&harness, "message/send", send.clone()).await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = command(&harness, "gif/search", json!({"query": "party"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["items"][0]["url"], url);
    let (status, body) = command(&harness, "message/send", send).await;
    assert_eq!(status, 200, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(proposal.gif.unwrap().title, "party");
}

#[tokio::test]
async fn the_app_settings_need_their_own_right() {
    let harness = Harness::start(true).await;
    for path in [
        "setting/list",
        "setting/get",
        "setting/set",
        "app/quit",
        "app/update",
    ] {
        let asked = json!({"key": "all_off", "value": "on"});
        let (status, _) = command(&harness, path, asked).await;
        assert_eq!(status, 403, "{path}");
    }
}

#[tokio::test]
async fn agent_runs_need_their_own_right() {
    let harness = Harness::start(true).await;
    let paths = ["agent/list", "run/list", "run/get", "run/stop", "run/start"];
    let start = |chat: &str| json!({"run": "7", "action": "answer", "conversation": chat, "message": "none"});
    for path in paths {
        let (status, _) = command(&harness, path, start(ALLOWED_CHAT)).await;
        assert_eq!(status, 403, "{path}");
    }
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        runs: true,
        ..policy
    });
    for chat in [HIDDEN_CHAT, ALLOWED_CHAT] {
        let (status, body) = command(&harness, "run/start", start(chat)).await;
        assert_eq!(
            status, 404,
            "a hidden chat, then a message that is not there: {body}"
        );
    }
}

#[tokio::test]
async fn calls_need_their_own_right() {
    let harness = Harness::start(true).await;
    for path in ["call/list", "call/get", "call/leave"] {
        let (status, _) = command(&harness, path, json!({})).await;
        assert_eq!(status, 403, "{path}");
    }
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        ..policy
    });
    let (_, list) = command(&harness, "call/list", json!({"missed": true})).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!((items.len(), &items[0]["id"]), (1, &json!("c1")), "{list}");
    for (path, asked, expected) in [
        ("call/start", json!({"conversation": HIDDEN_CHAT}), 404),
        ("call/start", json!({"conversation": CHANNEL}), 400),
        ("call/join", json!({"target": HIDDEN_CHAT}), 404),
        ("call/start", json!({"conversation": ALLOWED_CHAT}), 200),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    let pending = harness.hub.pending_changes();
    let call = mcp::ReviewedChange::Call { video: false };
    assert_eq!(pending[0].change, call);
    assert!(harness.hub.policy().can_change(&call, ALLOWED_CHAT));
    assert!(!harness.hub.policy().can_change(&call, HIDDEN_CHAT));
    for asked in [
        json!({}),
        json!({"hold": true, "mic": false}),
        json!({"mic": "on"}),
    ] {
        let (status, _) = command(&harness, "call/set", asked.clone()).await;
        assert_eq!(status, 400, "{asked}");
    }
    for asked in [
        json!({"people": ["8:orgid:a"], "muted": false}),
        json!({"people": ["8:orgid:a"], "hand": true}),
        json!({"people": ["8:orgid:a"]}),
        json!({"everyone": false}),
    ] {
        let (status, _) = command(&harness, "participant/set", asked.clone()).await;
        assert_eq!(status, 400, "{asked}");
    }
}

/// Plays the app in a call: answers with `switches` and keeps what it was asked to do at once.
fn in_a_call(harness: &Harness, switches: Value) -> Arc<std::sync::Mutex<Vec<mcp::AppRequest>>> {
    let done = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (hub, asked) = (harness.hub.clone(), done.clone());
    let mut ui = std::mem::replace(
        &mut *harness.ui.lock().unwrap(),
        tokio::sync::mpsc::unbounded_channel().1,
    );
    tokio::spawn(async move {
        while let Some(event) = ui.recv().await {
            let UiEvent::AppAsked { id, request } = event else {
                continue;
            };
            let answer = match request {
                mcp::AppRequest::CallSwitches => switches.clone(),
                request => {
                    asked.lock().unwrap().push(request);
                    json!({"title": "Standup"})
                }
            };
            hub.app_answered(id, Ok(answer));
        }
    });
    done
}

#[tokio::test]
async fn a_card_asks_for_what_others_notice_in_a_call() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        review: false,
        ..policy.clone()
    });
    let switch = |on: bool, can_turn_on: bool| json!({"on": on, "can_turn_on": can_turn_on});
    let done = in_a_call(
        &harness,
        json!({
            "call_id": 7,
            "title": "Standup",
            "mic": switch(false, true),
            "camera": switch(true, true),
            "hand": switch(false, false),
            "captions": switch(false, true),
            "hold": switch(true, false),
        }),
    );

    // The hand cannot go up here, so the camera stays as it is too.
    let asked = json!({"hand": true, "camera": false});
    let (status, answer) = command(&harness, "call/set", asked).await;
    assert_eq!(status, 400, "{answer}");
    assert!(done.lock().unwrap().is_empty());

    // Only the user sees captions, and the camera is on already.
    let asked = json!({"captions": true, "camera": true});
    let (status, answer) = command(&harness, "call/set", asked).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["title"], json!("Standup"));
    assert!(harness.hub.pending_changes().is_empty());
    let quiet = |camera_off, captions| mcp::AppRequest::QuietCall {
        mute: false,
        camera_off,
        lower_hand: false,
        captions,
        background: None,
    };
    assert_eq!(*done.lock().unwrap(), [quiet(false, Some(true))]);

    // The camera goes off at once, the microphone waits, also when the review is off.
    let asked = json!({"mic": true, "camera": false});
    let (status, answer) = command(&harness, "call/set", asked).await;
    assert_eq!((status, &answer["state"]), (200, &json!("pending")));
    assert_eq!(done.lock().unwrap()[1], quiet(true, None));
    let set = |mic, hold| mcp::ReviewedChange::CallSet {
        call_id: 7,
        call_title: "Standup".to_owned(),
        mic,
        camera: false,
        hand: false,
        hold,
        record: None,
        locked: None,
        background: None,
    };
    let (status, _) = command(&harness, "call/set", json!({"hold": false})).await;
    assert_eq!(status, 200);
    let pending = harness.hub.pending_changes();
    let changes: Vec<_> = pending.iter().map(|waiting| &waiting.change).collect();
    assert_eq!(changes, [&set(true, None), &set(false, Some(false))]);
    assert!(pending[0].change.is_personal());

    assert!(harness.hub.policy().can_change(&pending[0].change, ""));
    harness.hub.set_policy(AgentPolicy {
        calls: false,
        ..policy
    });
    assert!(!harness.hub.policy().can_change(&pending[0].change, ""));
    harness.hub.expire_stale_call_changes(Some(8), None);
    assert!(harness.hub.pending_changes().is_empty());
}

#[tokio::test]
async fn call_set_handles_record_locked_and_background() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        review: false,
        ..policy
    });
    let switch = |on: bool, can_turn_on: bool| json!({"on": on, "can_turn_on": can_turn_on});
    let done = in_a_call(
        &harness,
        json!({
            "call_id": 7,
            "title": "Standup",
            "mic": switch(false, true),
            "camera": switch(false, true),
            "hand": switch(false, true),
            "captions": switch(false, true),
            "hold": switch(false, false),
            "record": {
                "recording": false,
                "audio_only": false,
                "transcribing": false,
                "can_start_video": true,
                "can_start_audio": false,
                "can_start_transcript": true,
                "can_stop": false,
                "can_stop_transcription": false,
            },
            "locked": {
                "on": false,
                "can_change": true,
            },
        }),
    );

    // hold cannot be combined with record/locked/background.
    for asked in [
        json!({"hold": true, "record": "video"}),
        json!({"hold": true, "locked": true}),
        json!({"hold": true, "background": "blur"}),
        json!({"background": "/nonexistent/bg-file-12345.png"}),
        json!({"background": concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")}),
        json!({"record": "audio"}),
    ] {
        let (status, _) = command(&harness, "call/set", asked.clone()).await;
        assert_eq!(status, 400, "{asked}");
    }

    // Background with camera off runs at once via QuietCall.
    let (status, answer) = command(&harness, "call/set", json!({"background": "blur"})).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["title"], json!("Standup"));
    assert!(harness.hub.pending_changes().is_empty());
    assert_eq!(
        *done.lock().unwrap(),
        [mcp::AppRequest::QuietCall {
            mute: false,
            camera_off: false,
            lower_hand: false,
            captions: None,
            background: Some(mcp::BackgroundTarget::Blur),
        }]
    );

    // Record, lock, and background (while turning camera on) wait on a card.
    let (status, answer) = command(
        &harness,
        "call/set",
        json!({"record": "video", "locked": true, "camera": true, "background": "none"}),
    )
    .await;
    assert_eq!((status, &answer["state"]), (200, &json!("pending")));
    let pending = harness.hub.pending_changes();
    assert_eq!(
        pending[0].change,
        mcp::ReviewedChange::CallSet {
            call_id: 7,
            call_title: "Standup".to_owned(),
            mic: false,
            camera: true,
            hand: false,
            hold: None,
            record: Some(mcp::RecordMode::Video),
            locked: Some(true),
            background: Some(mcp::BackgroundTarget::None),
        }
    );

    harness.hub.expire_stale_call_changes(None, None);
    assert!(harness.hub.pending_changes().is_empty());
}

#[tokio::test]
async fn call_set_guards_starting_camera_pending_record_and_mode_switch() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        review: false,
        ..policy
    });
    let switch = |on: bool, can_turn_on: bool| json!({"on": on, "can_turn_on": can_turn_on});
    let _done = in_a_call(
        &harness,
        json!({
            "call_id": 7,
            "title": "Standup",
            "mic": switch(false, true),
            "camera": switch(false, true),
            "camera_starting": true,
            "hand": switch(false, true),
            "captions": switch(false, true),
            "hold": switch(false, false),
            "record": {
                "recording": true,
                "audio_only": true,
                "transcribing": true,
                "pending": true,
                "can_start_video": true,
                "can_start_audio": true,
                "can_start_transcript": true,
                "can_stop": true,
                "can_stop_transcription": false,
            },
            "locked": {
                "on": false,
                "can_change": true,
            },
        }),
    );

    // Pending recording start blocks --record off, and an active audio recording the other modes.
    for mode in ["off", "video", "transcript"] {
        let asked = json!({"record": mode});
        let (status, _) = command(&harness, "call/set", asked.clone()).await;
        assert_eq!(status, 400, "{asked}");
    }

    // Removing background while camera is starting waits on a review card.
    let (status, answer) = command(&harness, "call/set", json!({"background": "none"})).await;
    assert_eq!((status, &answer["state"]), (200, &json!("pending")));
}

#[tokio::test]
async fn call_leave_for_everyone_waits_on_card_and_expires_when_stale() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        review: false,
        ..policy.clone()
    });
    let switch = |on: bool, can_turn_on: bool| json!({"on": on, "can_turn_on": can_turn_on});
    let done = in_a_call(
        &harness,
        json!({
            "call_id": 7,
            "title": "Standup",
            "mic": switch(false, true),
            "camera": switch(false, true),
            "hand": switch(false, true),
            "captions": switch(false, true),
            "hold": switch(false, false),
            "can_end_meeting": true,
        }),
    );

    // Normal leave runs at once.
    let (status, _) = command(&harness, "call/leave", json!({})).await;
    assert_eq!(status, 200);
    assert!(harness.hub.pending_changes().is_empty());
    assert_eq!(*done.lock().unwrap(), [mcp::AppRequest::Leave]);

    // Leave for everyone waits on a review card via call/end.
    let (status, answer) = command(&harness, "call/end", json!({})).await;
    assert_eq!((status, &answer["state"]), (200, &json!("pending")));
    let pending = harness.hub.pending_changes();
    assert_eq!(
        pending[0].change,
        mcp::ReviewedChange::CallEnd {
            call_id: 7,
            call_title: "Standup".to_owned(),
        }
    );
    assert!(harness.hub.policy().can_change(&pending[0].change, ""));
    harness.hub.set_policy(AgentPolicy {
        calls: false,
        ..policy
    });
    assert!(!harness.hub.policy().can_change(&pending[0].change, ""));

    harness.hub.expire_stale_call_changes(Some(8), None);
    assert!(harness.hub.pending_changes().is_empty());
}

#[tokio::test]
async fn accepting_a_ringing_call_waits_on_a_card() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        review: false,
        ..policy.clone()
    });
    // The app plays a ringing call, then none.
    let ringing = Arc::new(std::sync::Mutex::new(Some(json!({
        "ring_id": 5,
        "title": "Ada Example",
    }))));
    let (hub, now) = (harness.hub.clone(), ringing.clone());
    let mut ui = std::mem::replace(
        &mut *harness.ui.lock().unwrap(),
        tokio::sync::mpsc::unbounded_channel().1,
    );
    tokio::spawn(async move {
        while let Some(event) = ui.recv().await {
            let UiEvent::AppAsked { id, request } = event else {
                continue;
            };
            let answer = match request {
                mcp::AppRequest::RingingCall => now.lock().unwrap().clone().unwrap_or(Value::Null),
                _ => json!({}),
            };
            hub.app_answered(id, Ok(answer));
        }
    });

    // Also with the review off: the caller notices the answer.
    let (status, answer) = command(&harness, "call/accept", json!({"video": true})).await;
    assert_eq!((status, &answer["state"]), (200, &json!("pending")));
    let pending = harness.hub.pending_changes();
    let accept = mcp::ReviewedChange::CallAccept {
        ring_id: 5,
        call_title: "Ada Example".to_owned(),
        video: true,
    };
    assert_eq!(pending[0].change, accept);
    assert!(pending[0].change.is_personal());
    assert!(harness.hub.policy().can_change(&accept, ""));
    harness.hub.set_policy(AgentPolicy {
        calls: false,
        ..policy.clone()
    });
    assert!(!harness.hub.policy().can_change(&accept, ""));
    harness.hub.set_policy(AgentPolicy {
        calls: true,
        ..policy
    });

    // A newer ring's card survives this card's recheck against its own snapshot.
    let newer = harness
        .hub
        .propose_change(
            String::new(),
            mcp::ReviewedChange::CallAccept {
                ring_id: 6,
                call_title: "Ben Example".to_owned(),
                video: false,
            },
            None,
        )
        .unwrap();
    // An older snapshot (ring 5 still ringing) must not expire the newer
    // ring's card: ring-wide expiry would remove it, this card's does not.
    harness.hub.expire_ring_change(&pending[0].id, Some(5));
    let left = harness.hub.pending_changes();
    assert_eq!(left.len(), 2);
    assert!(left.iter().any(|change| change.id == newer.id));
    // Once ring 5 stops, only its own card goes.
    harness.hub.expire_ring_change(&pending[0].id, Some(6));
    let left = harness.hub.pending_changes();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, newer.id);

    // The ring is gone: the card is stale and a new accept finds nothing.
    harness.hub.expire_stale_call_changes(None, None);
    assert!(harness.hub.pending_changes().is_empty());
    *ringing.lock().unwrap() = None;
    let (status, _) = command(&harness, "call/accept", json!({})).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn outdated_call_participant_card_resolves_as_stale() {
    let harness = Harness::start(true).await;
    let proposal = harness
        .hub
        .propose_change(
            String::new(),
            mcp::ReviewedChange::CallParticipants {
                call_id: 41,
                call_title: "Standup".to_owned(),
                action: mcp::CallParticipantAction::Set {
                    people: vec![mcp::ProposalMention {
                        user_id: "8:orgid:ada".to_owned(),
                        name: "Ada".to_owned(),
                    }],
                    everyone: false,
                    muted: Some(true),
                    hand: None,
                    spotlight: None,
                    role: None,
                },
            },
            None,
        )
        .unwrap();
    // Another call is active (42 != 41): card must become stale without acting.
    harness.hub.expire_stale_call_changes(Some(42), None);
    assert!(harness.hub.pending_changes().is_empty());
    let (_, waited) = command(
        &harness,
        "proposal/wait",
        json!({"proposal": proposal.id, "since": 0}),
    )
    .await;
    assert_eq!(waited["state"], "stale", "{waited}");
}

#[tokio::test]
async fn outdated_share_card_resolves_as_stale() {
    let harness = Harness::start(true).await;
    let proposal = harness
        .hub
        .propose_change(
            String::new(),
            mcp::ReviewedChange::CallShare {
                call_id: 10,
                call_title: "Standup".to_owned(),
                source_id: "window:77".to_owned(),
                source_title: "Editor".to_owned(),
                screen: false,
                sound: false,
            },
            None,
        )
        .unwrap();
    harness.hub.expire_stale_call_changes(Some(11), None);
    assert!(harness.hub.pending_changes().is_empty());
    let (_, waited) = command(
        &harness,
        "proposal/wait",
        json!({"proposal": proposal.id, "since": 0}),
    )
    .await;
    assert_eq!(waited["state"], "stale", "{waited}");
}

#[tokio::test]
async fn outdated_transfer_and_react_cards_resolve_as_stale() {
    let harness = Harness::start(true).await;
    let transfer = harness
        .hub
        .propose_change(
            String::new(),
            mcp::ReviewedChange::CallTransfer {
                call_id: 21,
                call_title: "Standup".to_owned(),
                target: mcp::ProposalMention {
                    user_id: "8:orgid:ada".to_owned(),
                    name: "Ada".to_owned(),
                },
            },
            None,
        )
        .unwrap();
    let react = harness
        .hub
        .propose_change(
            String::new(),
            mcp::ReviewedChange::CallReact {
                call_id: 21,
                call_title: "Standup".to_owned(),
                reaction: "like".to_owned(),
            },
            None,
        )
        .unwrap();
    harness.hub.expire_stale_call_changes(Some(22), None);
    assert!(harness.hub.pending_changes().is_empty());
    for proposal in [transfer, react] {
        let (_, waited) = command(
            &harness,
            "proposal/wait",
            json!({"proposal": proposal.id, "since": 0}),
        )
        .await;
        assert_eq!(waited["state"], "stale", "{waited}");
    }
}

#[tokio::test]
async fn the_command_finds_only_people_of_allowed_chats() {
    let harness = Harness::start(false).await;
    let person = |user_id: &str, name: &str| MemberRecord {
        user_id: Some(user_id.to_owned()),
        display_name: name.to_owned(),
    };
    let mut hidden = harness.store.chat(HIDDEN_CHAT).unwrap().unwrap();
    hidden.members = vec![person("user-eve", "Eve Example")];
    harness.store.upsert_chats(&[hidden]).unwrap();

    let (status, list) = command(&harness, "person/search", json!({"query": "EXAM ada"})).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(
        list["items"],
        json!([{"id": "user-ada", "name": "Ada Example", "me": false, "chat_id": null}])
    );
    let (_, list) = command(&harness, "person/search", json!({"query": "eve"})).await;
    assert_eq!(list["items"], json!([]));

    let asked = json!({"people": ["user-ada", "user-bob", "user-ada"]});
    let (status, list) = command(&harness, "presence/get", asked).await;
    assert_eq!(status, 200, "{list}");
    let states: Vec<&Value> = (list["items"].as_array().unwrap().iter())
        .map(|item| &item["availability"])
        .collect();
    assert_eq!(states, [&json!("Busy"), &Value::Null]);
    let (_, own) = command(&harness, "presence/get", json!({})).await;
    assert_eq!(own["items"][0]["me"], true);

    for (path, asked, expected) in [
        ("person/search", json!({"query": " "}), 400),
        ("presence/get", json!({"people": ["user-eve"]}), 404),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
}

#[tokio::test]
async fn files_for_a_channel_wait_for_the_user() {
    let harness = Harness::start(true).await;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("notes.md");
    std::fs::write(&path, "# Notes").unwrap();
    for (conversation, files, expected) in [
        (HIDDEN_CHAT, json!([path]), 404),
        (ALLOWED_CHAT, json!([path]), 400),
        (CHANNEL, json!([]), 400),
        (CHANNEL, json!([folder.path().join("missing")]), 400),
        (CHANNEL, json!([path]), 200),
    ] {
        let asked = json!({"conversation": conversation, "files": files});
        let (status, answer) = command(&harness, "file/add", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
    let change = harness.hub.pending_changes().pop().unwrap().change;
    assert!(change.is_personal() && harness.hub.policy().can_change(&change, ""));
    let mcp::ReviewedChange::AddFiles { files, .. } = &change else {
        panic!("{change:?}");
    };
    assert_eq!(files[0].name, "notes.md");
    harness.hub.set_policy(AgentPolicy {
        write: false,
        ..harness.hub.saved_policy()
    });
    assert!(!harness.hub.policy().can_change(&change, ""));
    let asked = json!({"conversation": CHANNEL, "files": [path]});
    let (status, _) = command(&harness, "file/add", asked).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn the_command_opens_only_what_it_may_read() {
    let harness = Harness::start(true).await;
    let newest = harness.store.messages(ALLOWED_CHAT, None, 1).unwrap();
    let message = newest[0].message_id.as_str();
    for (conversation, message, expected) in [
        // No app runs behind this server, so nobody answers what passed the checks.
        (ALLOWED_CHAT, Some(message), 502),
        (ALLOWED_CHAT, Some("unknown"), 404),
        (HIDDEN_CHAT, None, 404),
    ] {
        let asked = json!({"conversation": conversation, "message": message});
        let (status, answer) = command(&harness, "app/open", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
}

#[tokio::test]
async fn the_command_shows_a_known_person_and_the_tabs_of_a_channel() {
    let harness = Harness::start(true).await;
    let asked = json!({"person": "user-ada"});
    let (status, person) = command(&harness, "person/get", asked).await;
    assert_eq!(status, 200, "{person}");
    assert_eq!(
        [&person["name"], &person["email"], &person["me"]],
        [
            &json!("Ada Example"),
            &json!("user-ada@example.com"),
            &json!(false)
        ]
    );
    let (status, own) = command(&harness, "person/get", json!({"person": "me"})).await;
    assert_eq!((status, &own["me"]), (200, &json!(true)), "{own}");
    let (status, _) = command(&harness, "person/get", json!({"person": "user-eve"})).await;
    assert_eq!(status, 404);

    for (person, change, expected) in [
        ("user-ada", json!({"followed": true}), 403),
        ("user-ada", json!({}), 400),
        ("user-eve", json!({"followed": true}), 404),
        ("user-me", json!({"speed_dial": true}), 400),
        // No app runs behind this server, so nobody answers what passed the checks.
        ("user-ada", json!({"speed_dial": true}), 502),
    ] {
        if expected != 403 {
            let policy = harness.hub.saved_policy();
            harness.hub.set_policy(AgentPolicy {
                organize: true,
                ..policy
            });
        }
        let mut asked = change;
        asked["person"] = json!(person);
        let (status, answer) = command(&harness, "person/set", asked).await;
        assert_eq!(status, expected, "{answer}");
    }

    let tab = store::ChannelTabRecord {
        tab_id: "t1".into(),
        name: "Plan".into(),
        definition_id: "web".into(),
        open_url: Some("https://plan.example".into()),
    };
    let team = &harness.store.sidebar().unwrap().teams[0];
    let layout = store::TeamLayoutRecord {
        copy_blocked: false,
        rights: Default::default(),
        team_id: team.team.id.clone(),
        hidden: false,
        channels: vec![store::ChannelLayoutRecord {
            substrate_group_id: None,
            threaded: false,
            external_members: false,
            access: Default::default(),
            channel_id: CHANNEL.into(),
            general: false,
            hidden: false,
            tabs: vec![tab],
            notifications: Default::default(),
        }],
    };
    harness.store.replace_team_layout(&[layout]).unwrap();
    let asked = json!({"conversation": CHANNEL});
    let (status, tabs) = command(&harness, "tab/list", asked).await;
    assert_eq!(status, 200, "{tabs}");
    let expected = json!([{"id": "t1", "title": "Plan", "url": "https://plan.example"}]);
    assert_eq!(tabs["items"], expected);
    for (conversation, expected) in [(ALLOWED_CHAT, 400), (HIDDEN_CHAT, 404)] {
        let asked = json!({"conversation": conversation});
        let (status, answer) = command(&harness, "tab/list", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
}

#[tokio::test]
async fn the_command_shows_who_is_available_in_a_chat() {
    let harness = Harness::start(false).await;
    let asked = json!({"conversation": ALLOWED_CHAT, "presence": true});
    let (status, list) = command(&harness, "member/list", asked).await;
    assert_eq!(status, 200, "{list}");
    let person = |id: &str| {
        let people = list["items"].as_array().unwrap();
        people.iter().find(|person| person["id"] == id).unwrap()
    };
    assert_eq!(person("user-ada")["availability"], "Busy");
    assert_eq!(person("user-ada")["activity"], "InACall");
    assert_eq!(person("user-bob")["availability"], Value::Null);

    let plain = json!({"conversation": ALLOWED_CHAT});
    let (_, list) = command(&harness, "member/list", plain).await;
    assert!(list["items"][0].get("availability").is_none(), "{list}");
    let hidden = json!({"conversation": HIDDEN_CHAT, "presence": true});
    let (status, _) = command(&harness, "member/list", hidden).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn the_command_saves_messages_it_may_read() {
    let harness = Harness::start(true).await;
    let newest = |conversation: &str| {
        let mut found = harness.store.messages(conversation, None, 1).unwrap();
        found.pop().unwrap().message_id
    };
    let message = newest(ALLOWED_CHAT);
    let save = json!({"conversation": ALLOWED_CHAT, "message": message, "saved": true});
    let (status, _) = command(&harness, "message/set", save.clone()).await;
    assert_eq!(status, 403);
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        organize: true,
        ..policy
    });
    let (status, answer) = command(&harness, "message/set", save).await;
    assert_eq!((status, &answer["saved"]), (200, &json!(true)), "{answer}");

    // Saved long ago and not stored here: the list of saved messages knows it.
    let old = json!({"conversation": ALLOWED_CHAT, "message": "1700000000000", "saved": false});
    let (status, answer) = command(&harness, "message/set", old).await;
    assert_eq!(status, 200, "{answer}");
    let changes: Vec<_> = std::mem::take(&mut *harness.saved_changes.lock().unwrap());
    assert_eq!(
        changes,
        [
            (message.clone(), None, true),
            ("1700000000000".to_owned(), None, false)
        ]
    );

    for (conversation, message) in [(ALLOWED_CHAT, "5"), (HIDDEN_CHAT, "1700000000001")] {
        let asked = json!({"conversation": conversation, "message": message, "saved": false});
        let (status, answer) = command(&harness, "message/set", asked).await;
        assert_eq!(status, 404, "{answer}");
    }
    assert!(harness.saved_changes.lock().unwrap().is_empty());

    let posts = harness.store.messages(CHANNEL, None, 50).unwrap();
    let post = posts
        .iter()
        .find(|post| post.reply_to_id.is_none())
        .unwrap();
    for (conversation, message, expected) in [
        (CHANNEL, post.message_id.as_str(), 200),
        (CHANNEL, "unknown", 404),
        (ALLOWED_CHAT, message.as_str(), 400),
    ] {
        let asked = json!({"conversation": conversation, "message": message, "followed": true});
        let (status, answer) = command(&harness, "message/set", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
    let changes: Vec<_> = std::mem::take(&mut *harness.saved_changes.lock().unwrap());
    assert_eq!(
        changes,
        [(post.message_id.clone(), Some("followed".to_owned()), true)]
    );

    let asked = json!({"conversation": ALLOWED_CHAT, "message": message});
    let (_, item) = command(&harness, "message/get", asked).await;
    assert_eq!(item["link"], format!("https://teams.example/{message}"));
}

#[tokio::test]
async fn the_command_keeps_drafts_and_never_replaces_one_with_a_picture() {
    let harness = Harness::start(true).await;
    let here = json!({"conversation": ALLOWED_CHAT});
    let set = |conversation: &str, text: &str| json!({"conversation": conversation, "text": text});
    let (status, _) = command(&harness, "draft/get", here.clone()).await;
    assert_eq!(status, 403);
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        organize: true,
        ..policy
    });
    for (path, asked, expected) in [
        ("draft/get", here.clone(), 404),
        ("draft/delete", here.clone(), 404),
        ("draft/set", set(ALLOWED_CHAT, " "), 400),
        ("draft/set", set(HIDDEN_CHAT, "x"), 404),
        ("draft/get", json!({"conversation": HIDDEN_CHAT}), 404),
        ("draft/set", set(ALLOWED_CHAT, " later "), 200),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    let (_, draft) = command(&harness, "draft/get", here.clone()).await;
    assert_eq!(
        (&draft["text"], &draft["has_more"]),
        (&json!("later"), &json!(false))
    );

    harness.store.save_draft(&typed("picture", 0)).unwrap();
    let (status, _) = command(&harness, "draft/set", set(ALLOWED_CHAT, "x")).await;
    assert_eq!(status, 400);
    let (status, _) = command(&harness, "draft/delete", here).await;
    assert_eq!(status, 200);
    assert!(harness.store.draft(ALLOWED_CHAT).unwrap().is_none());
}

#[tokio::test]
async fn the_command_changes_only_the_sections_the_user_made() {
    let harness = Harness::start(true).await;
    let create = json!({"title": " Release "});
    let (status, _) = command(&harness, "folder/create", create.clone()).await;
    assert_eq!(status, 403);
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        organize: true,
        ..policy
    });
    let pinned = folder("pinned", "Favorites", &[]);
    harness.store.replace_folders(&[pinned], &[]).unwrap();

    let (status, made) = command(&harness, "folder/create", create).await;
    assert_eq!(status, 200, "{made}");
    assert_eq!(made, json!({"id": "new", "title": "Release"}));
    let rename = json!({"folder": "new", "title": "Done"});
    let (_, renamed) = command(&harness, "folder/set", rename).await;
    assert_eq!(renamed["title"], "Done");

    // To the front, in the order `folder list` shows, counting from 1.
    let move_to_front = json!({"folder": "new", "position": 1});
    let (status, moved) = command(&harness, "folder/set", move_to_front).await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved, json!({"id": "new", "title": "Done", "position": 1}));
    let (_, listed) = command(&harness, "folder/list", json!({})).await;
    let ids: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["new", "pinned"]);

    // Down again, with a rename in the same command.
    let down = json!({"folder": "new", "title": "Later", "position": 2});
    let (status, moved) = command(&harness, "folder/set", down).await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved, json!({"id": "new", "title": "Later", "position": 2}));
    let (_, listed) = command(&harness, "folder/list", json!({})).await;
    let ids: Vec<&str> = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["pinned", "new"]);

    for (path, asked, expected) in [
        ("folder/create", json!({"title": " "}), 400),
        ("folder/set", json!({"folder": "pinned", "title": "x"}), 400),
        (
            "folder/set",
            json!({"folder": "pinned", "position": 1}),
            400,
        ),
        ("folder/set", json!({"folder": "new", "position": 3}), 400),
        ("folder/set", json!({"folder": "new"}), 400),
        ("folder/delete", json!({"folder": "pinned"}), 400),
        ("folder/delete", json!({"folder": "unknown"}), 404),
        (
            "conversation/set",
            json!({"conversation": ALLOWED_CHAT, "folder": "pinned"}),
            400,
        ),
        (
            "conversation/set",
            json!({"conversation": ALLOWED_CHAT, "folder": "new", "pinned": true}),
            400,
        ),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, expected, "{path}: {answer}");
    }
    assert!(harness.list_changes.lock().unwrap().is_empty());

    for (asked, expected) in [("new", Some("new".to_owned())), ("none", None)] {
        let asked = json!({"conversation": ALLOWED_CHAT, "folder": asked});
        let (status, answer) = command(&harness, "conversation/set", asked).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer["folder"], json!(expected));
        let change = harness.list_changes.lock().unwrap().pop().unwrap().1;
        assert_eq!(change, mcp::ListChange::Folder(expected));
    }
    let (status, _) = command(&harness, "folder/delete", json!({"folder": "new"})).await;
    assert_eq!(status, 200);
    assert_eq!(harness.store.folders().unwrap().len(), 1);
}

#[tokio::test]
async fn the_command_lists_the_sections_of_the_chat_list() {
    let harness = Harness::start(false).await;
    let sections = [
        folder("pinned", "Favorites", &[ALLOWED_CHAT, HIDDEN_CHAT]),
        folder("work", "UserCreated", &[]),
    ];
    harness.store.replace_folders(&sections, &[]).unwrap();
    let (_, list) = command(&harness, "folder/list", json!({})).await;
    assert_eq!(
        list["items"][0],
        json!({"id": "pinned", "title": "pinned", "conversation_count": 1, "own": false})
    );
    let asked = json!({"conversation": ALLOWED_CHAT});
    let (_, chat) = command(&harness, "conversation/get", asked).await;
    assert_eq!(chat["pinned"], json!(true));
}

#[tokio::test]
async fn the_command_lists_saved_and_pinned_messages_of_allowed_conversations() {
    let harness = Harness::start(false).await;
    let (status, saved) = command(&harness, "message/list", json!({"saved": true})).await;
    assert_eq!(status, 200, "{saved}");
    let items = saved["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{saved}");
    assert_eq!(items[0]["conversation_id"], ALLOWED_CHAT);
    assert_eq!(items[0]["snippet"], "keep this");
    let asked = json!({"saved": true, "since": "2024-01-01T00:00:00Z"});
    let (_, none) = command(&harness, "message/list", asked).await;
    assert_eq!(none["items"], json!([]));

    let asked = json!({"conversation": ALLOWED_CHAT, "pinned": true});
    let (status, pinned) = command(&harness, "message/list", asked).await;
    assert_eq!(status, 200, "{pinned}");
    assert_eq!(pinned["items"].as_array().unwrap().len(), 1, "{pinned}");
    assert!(pinned["items"][0]["id"].is_string());

    for (asked, expected) in [
        (json!({"pinned": true}), 400),
        (json!({"conversation": HIDDEN_CHAT, "pinned": true}), 404),
        (json!({"conversation": HIDDEN_CHAT, "saved": true}), 404),
        (
            json!({"conversation": ALLOWED_CHAT, "pinned": true, "saved": true}),
            400,
        ),
    ] {
        let (status, answer) = command(&harness, "message/list", asked).await;
        assert_eq!(status, expected, "{answer}");
    }
}

#[tokio::test]
async fn a_shared_channel_is_listed_for_each_of_its_teams() {
    let harness = Harness::start(false).await;
    harness
        .store
        .upsert_teams(&[TeamRecord {
            id: "team-2".to_owned(),
            name: "Operations".to_owned(),
        }])
        .unwrap();
    harness
        .store
        .set_channel_shares("team-2", &[CHANNEL.to_owned()])
        .unwrap();
    harness.hub.set_policy(AgentPolicy {
        enabled: true,
        channels: Access::All,
        ..AgentPolicy::default()
    });
    for (asked, expected) in [
        (json!({"team": "team-1"}), 1),
        (json!({"team": "team-2"}), 1),
        (json!({"team": "team-3"}), 0),
        (json!({}), 1),
    ] {
        let (_, list) = command(&harness, "conversation/list", asked.clone()).await;
        let items = list["items"].as_array().unwrap();
        assert_eq!(items.len(), expected, "{asked}: {list}");
        assert!(items.iter().all(|item| item["id"] == CHANNEL), "{list}");
    }
}

#[tokio::test]
async fn the_command_sees_only_allowed_conversations() {
    let harness = Harness::start(false).await;
    let (_, list) = command(&harness, "conversation/list", json!({})).await;
    let ids: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&ALLOWED_CHAT), "{ids:?}");
    assert!(!ids.contains(&HIDDEN_CHAT), "{ids:?}");
    for (path, asked) in [
        ("conversation/get", json!({"conversation": HIDDEN_CHAT})),
        ("member/list", json!({"conversation": HIDDEN_CHAT})),
        ("message/list", json!({"conversation": HIDDEN_CHAT})),
        (
            "message/get",
            json!({"conversation": HIDDEN_CHAT, "message": "1"}),
        ),
        ("message/search", json!({"query": "a", "in": HIDDEN_CHAT})),
        ("file/list", json!({"conversation": HIDDEN_CHAT})),
        (
            "file/get",
            json!({"conversation": HIDDEN_CHAT, "file": "1/2"}),
        ),
    ] {
        let (status, answer) = command(&harness, path, asked).await;
        assert_eq!(status, 404, "{path}: {answer}");
        assert_eq!(answer["error"]["code"], "not_found", "{path}");
    }
}

fn chat_with_news(id: &str) -> ChatRecord {
    ChatRecord {
        id: id.to_owned(),
        kind: "oneOnOne".to_owned(),
        last_message_at: Some(Utc::now()),
        ..ChatRecord::default()
    }
}

fn all_chats() -> AgentPolicy {
    AgentPolicy {
        enabled: true,
        chats: Access::All,
        ..AgentPolicy::default()
    }
}

#[tokio::test]
async fn a_list_loads_the_newer_messages_of_all_chats_or_says_that_some_are_missing() {
    let harness = Harness::start(false).await;
    harness.hub.set_policy(all_chats());
    let chats: Vec<_> = (0..12)
        .map(|number| chat_with_news(&format!("19:many_{number}@thread.v2")))
        .collect();
    harness.store.upsert_chats(&chats).unwrap();
    let asked = json!({"since": Utc::now() - chrono::Duration::hours(1), "limit": 50});

    // The tool loads some at a time and says that there are more.
    let client = harness.client().await;
    let first = json_of(&call(&client, "recent_messages", asked.clone()).await.1);
    assert_eq!(first["messages"].as_array().unwrap().len(), 10);
    assert_eq!(first["incomplete"], true);
    let second = json_of(&call(&client, "recent_messages", asked.clone()).await.1);
    assert_eq!(second["messages"].as_array().unwrap().len(), 12);
    assert!(second["incomplete"].is_null());

    // The command goes on by itself.
    let chats: Vec<_> = (12..36)
        .map(|number| chat_with_news(&format!("19:many_{number}@thread.v2")))
        .collect();
    harness.store.upsert_chats(&chats).unwrap();
    let (_, list) = command(&harness, "message/list", asked.clone()).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 36);
    assert!(list["incomplete"].is_null());

    let unreachable = chat_with_news(UNREACHABLE_CHAT);
    harness.store.upsert_chats(&[unreachable]).unwrap();
    let (_, list) = command(&harness, "message/list", asked.clone()).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 36);
    assert_eq!(list["incomplete"], true);
    let mut asked = asked;
    asked["conversation"] = json!(UNREACHABLE_CHAT);
    let (status, _) = command(&harness, "message/list", asked.clone()).await;
    assert_ne!(status, 200);
    asked["conversation"] = json!("19:many_3@thread.v2");
    let (_, list) = command(&harness, "message/list", asked).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(list["incomplete"].is_null());
}

#[tokio::test]
async fn a_list_loads_a_chat_back_to_the_asked_time_or_says_that_it_did_not() {
    let harness = Harness::start(false).await;
    harness.hub.set_policy(all_chats());
    let ago = |minutes| Utc::now() - chrono::Duration::minutes(minutes);
    let id = "19:many_1@thread.v2";
    harness.store.upsert_chats(&[chat_with_news(id)]).unwrap();
    // The newest page ends 10 minutes ago.
    let state = SyncState {
        newest_seen: Some(Utc::now() + chrono::Duration::hours(1)),
        oldest_loaded: Some(ago(10)),
        has_more: true,
        ..SyncState::default()
    };
    harness.store.set_sync_state(id, &state).unwrap();
    let older = |message_id: &str, minutes| MessageRecord {
        conversation_id: id.to_owned(),
        message_id: message_id.to_owned(),
        body_html: "older".to_owned(),
        created_at: ago(minutes),
        ..MessageRecord::default()
    };
    let pages = [
        (ago(30), vec![older("m-30", 30)]),
        (ago(90), vec![older("m-90", 90)]),
        (ago(200), vec![older("m-200", 200)]),
    ];
    harness.older_pages.lock().unwrap().extend(pages);

    let list = |minutes| command(&harness, "message/list", json!({"since": ago(minutes)}));
    let (_, hour) = list(60).await;
    assert_eq!(hour["items"].as_array().unwrap().len(), 2, "{hour}");
    assert!(hour["incomplete"].is_null());
    assert_eq!(harness.older_pages.lock().unwrap().len(), 1);

    // The load above stored the chat without the time of its last message.
    harness.store.upsert_chats(&[chat_with_news(id)]).unwrap();
    let (_, day) = list(24 * 60).await;
    assert_eq!(day["items"].as_array().unwrap().len(), 4, "{day}");
    assert!(day["incomplete"].is_null(), "the chat begins there");
}

#[tokio::test]
async fn a_list_right_after_the_start_waits_for_what_was_written_meanwhile() {
    let harness = Harness::start_before_the_first_sync(false, false, false, false, None).await;
    harness.hub.set_policy(all_chats());
    let since = Utc::now() - chrono::Duration::hours(1);
    let all = command(&harness, "message/list", json!({"since": since}));
    let one = json!({"since": since, "conversation": "19:many_1@thread.v2"});
    let one = command(&harness, "message/list", one);
    let sync = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let chat = chat_with_news("19:many_1@thread.v2");
        harness.store.upsert_chats(&[chat]).unwrap();
        harness.hub.set_chat_list_read(true);
    };
    let ((_, all), (_, one), ()) = tokio::join!(all, one, sync);
    for list in [all, one] {
        assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
        assert!(list["incomplete"].is_null());
    }
}

#[tokio::test]
async fn a_list_that_needs_a_new_sign_in_says_that_messages_can_be_missing() {
    let harness = Harness::start(false).await;
    harness.hub.set_policy(all_chats());
    let since = Utc::now() - chrono::Duration::hours(1);
    let incomplete = async || {
        let all = command(&harness, "message/list", json!({"since": since}));
        let one = json!({"since": since, "conversation": ALLOWED_CHAT});
        let one = command(&harness, "message/list", one);
        let ((_, all), (_, one)) = tokio::join!(all, one);
        assert_eq!(all["incomplete"], one["incomplete"]);
        all["incomplete"] == true
    };
    assert!(!incomplete().await);
    harness.hub.set_sign_in_needed(true);
    assert!(incomplete().await);
    harness.hub.set_sign_in_needed(false);
    assert!(!incomplete().await);
}

#[tokio::test]
async fn the_command_pages_messages_newest_first() {
    let harness = Harness::start(false).await;
    let asked = json!({"conversation": ALLOWED_CHAT, "limit": 1});
    let (_, first) = command(&harness, "message/list", asked).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    let cursor = first["next_cursor"].as_str().unwrap();
    let asked = json!({"conversation": ALLOWED_CHAT, "limit": 1, "cursor": cursor});
    let (_, second) = command(&harness, "message/list", asked).await;
    let time = |page: &Value| page["items"][0]["time"].as_str().unwrap().to_owned();
    assert!(time(&second) <= time(&first));
    assert_ne!(second["items"][0]["id"], first["items"][0]["id"]);

    let message = first["items"][0]["id"].as_str().unwrap();
    let asked = json!({"conversation": ALLOWED_CHAT, "message": message});
    let (status, answer) = command(&harness, "message/get", asked).await;
    assert_eq!((status, &answer["id"]), (200, &json!(message)));
}

#[tokio::test]
async fn the_command_lists_and_gets_files() {
    let harness = Harness::start(false).await;
    let asked = json!({"conversation": ALLOWED_CHAT, "message": RICH_MESSAGE});
    let (_, list) = command(&harness, "file/list", asked).await;
    let file = format!("{RICH_MESSAGE}/{RICH_FILE}");
    let items = list["items"].as_array().unwrap();
    assert!(
        items.iter().any(|item| item["id"] == file.as_str()),
        "{list}"
    );
    assert!(items.iter().any(|item| item["type"] == "picture"), "{list}");
    let asked = json!({"conversation": ALLOWED_CHAT, "file": file});
    let (_, saved) = command(&harness, "file/get", asked).await;
    assert_eq!(saved["name"], "Plan.docx");
    let path = saved["path"].as_str().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"budget");
    for unknown in ["1/2", "nothing", RICH_FILE] {
        let asked = json!({"conversation": ALLOWED_CHAT, "file": unknown});
        assert_eq!(command(&harness, "file/get", asked).await.0, 404);
    }
}

#[tokio::test]
async fn what_the_command_writes_waits_for_the_review() {
    let harness = Harness::start(true).await;
    let asked = json!({"conversation": ALLOWED_CHAT, "text": "Build is green"});
    let (status, started) = command(&harness, "message/send", asked).await;
    assert_eq!((status, &started["state"]), (200, &json!("pending")));
    let proposal = started["proposal_id"].as_str().unwrap();
    let wait = json!({"proposal": proposal, "since": started["since"], "timeout_seconds": 0});
    let (_, open) = command(&harness, "proposal/wait", wait.clone()).await;
    assert!(open["state"].is_null(), "{open}");

    harness.hub.request_revision(proposal, "shorter").unwrap();
    let (_, decided) = command(&harness, "proposal/wait", wait).await;
    assert_eq!(decided["state"], "revision_requested");
    assert_eq!(decided["feedback"], "shorter");
}

#[tokio::test]
async fn a_sent_message_comes_back_with_its_id_or_the_reason() {
    let harness = Harness::start(true).await;
    for (result, state, field, value) in [
        (
            Ok(Some("1766000000000".to_owned())),
            "sent",
            "message_id",
            "1766000000000",
        ),
        (
            Err("no rights".to_owned()),
            "not_sent",
            "feedback",
            "no rights",
        ),
    ] {
        let asked = json!({"conversation": ALLOWED_CHAT, "text": "Build is green"});
        let (_, started) = command(&harness, "message/send", asked).await;
        let proposal = started["proposal_id"].as_str().unwrap().to_owned();
        harness.hub.expect_delivery(&proposal, "outbox-1");
        assert!(harness.hub.resolve(&proposal, Outcome::Sent));
        let hub = harness.hub.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            hub.settle_delivery("somebody else's", Ok(None));
            hub.settle_delivery("outbox-1", result);
        });
        let wait = json!({"proposal": proposal, "since": started["since"], "timeout_seconds": 5});
        let (_, decided) = command(&harness, "proposal/wait", wait).await;
        assert_eq!(
            (&decided["state"], &decided[field]),
            (&json!(state), &json!(value))
        );
    }
}

#[tokio::test]
async fn the_command_reads_the_calendar_with_the_rights_of_the_settings() {
    let window = json!({"since": "2026-10-01T00:00:00Z", "until": "2026-10-31T00:00:00Z"});
    let harness = Harness::start(false).await;
    let (status, answer) = command(&harness, "meeting/list", window.clone()).await;
    assert_eq!(
        (status, &answer["error"]["code"]),
        (403, &json!("access_off"))
    );
    let asked = json!({"conversation": MEETING_CHAT});
    let (_, answer) = command(&harness, "transcript/get", asked.clone()).await;
    assert_eq!(answer["error"]["code"], "access_off");

    let harness = Harness::start_with(false, true, true).await;
    let (_, answer) = command(&harness, "meeting/list", window).await;
    let first = &answer["items"][0];
    assert!(
        first["title"].is_string() && first["conversation_id"].is_string(),
        "{answer}"
    );
    let (_, answer) = command(&harness, "transcript/get", asked).await;
    assert_eq!(answer["conversation_id"], MEETING_CHAT);
    assert_eq!(answer["turns"][0]["speaker"], "Ada Example");
    let long = json!({"since": "2026-01-01T00:00:00Z", "until": "2026-12-01T00:00:00Z"});
    assert_eq!(command(&harness, "meeting/list", long).await.0, 400);
}

#[tokio::test]
async fn a_meeting_of_the_command_waits_for_the_review() {
    let harness = Harness::start(true).await;
    harness.hub.set_policy(AgentPolicy {
        meetings: true,
        ..harness.hub.saved_policy()
    });
    let start = Utc::now() + chrono::Duration::days(1);
    let end = start + chrono::Duration::minutes(30);
    let asked =
        json!({"title": "Sync", "start": start, "end": end, "invite": ["mara@example.com"]});
    let (_, started) = command(&harness, "meeting/create", asked).await;
    assert_eq!(started["state"], "pending");
    let proposal = started["proposal_id"].as_str().unwrap();
    harness.hub.resolve_meeting(
        proposal,
        mcp::MeetingOutcome::Created,
        Some("https://teams.example/new".to_owned()),
    );
    let wait = json!({"proposal": proposal, "since": started["since"], "timeout_seconds": 1});
    let (_, decided) = command(&harness, "proposal/wait", wait).await;
    assert_eq!(decided["state"], "created");
    assert_eq!(decided["join_url"], "https://teams.example/new");

    let asked = json!({"people": ["mara@example.com"], "since": start, "until": end});
    let (_, answer) = command(&harness, "availability/list", asked).await;
    assert_eq!(answer["items"][0]["busy"][0]["status"], "busy");
    let asked = json!({"people": ["nobody"], "since": start, "until": end});
    assert_eq!(command(&harness, "availability/list", asked).await.0, 400);
}

#[tokio::test]
async fn the_command_watches_the_conversations_and_kinds_it_asked_for() {
    let harness = Harness::start(true).await;
    let (_, first) = command(
        &harness,
        "event/wait",
        json!({"types": ["new_message"], "timeout_seconds": 0}),
    )
    .await;
    assert_eq!(first["items"], json!([]));
    let asked = json!({"conversation": ALLOWED_CHAT, "text": "Build is green"});
    let (_, started) = command(&harness, "message/send", asked).await;
    let proposal = started["proposal_id"].as_str().unwrap();
    assert!(harness.hub.resolve(proposal, Outcome::Discarded));
    let watch = |types: Value, conversations: Value| {
        json!({
            "since": first["since"], "types": types, "conversations": conversations,
            "timeout_seconds": 0,
        })
    };
    let asked = watch(json!(["proposal_resolved"]), json!([ALLOWED_CHAT]));
    let (_, seen) = command(&harness, "event/wait", asked).await;
    assert_eq!(seen["items"][0]["outcome"], "discarded");
    assert!(seen["items"][0]["time"].is_string());
    let (_, other) = command(
        &harness,
        "event/wait",
        watch(json!(["new_message"]), json!([])),
    )
    .await;
    assert_eq!(other["items"], json!([]));
    assert!(other["since"].is_string());
    let asked = watch(json!(["new_message"]), json!([HIDDEN_CHAT]));
    assert_eq!(command(&harness, "event/wait", asked).await.0, 404);
    for types in [json!([]), json!(["nonsense"])] {
        let (status, body) = command(&harness, "event/wait", watch(types, json!([]))).await;
        assert_eq!(status, 400);
        assert!(body.to_string().contains("late_message"), "{body}");
    }
}

#[tokio::test]
async fn a_watch_goes_on_from_the_cursor_of_an_event() {
    let harness = Harness::start(true).await;
    let from =
        |since: &Value| json!({"since": since, "types": ["user_typing"], "timeout_seconds": 0});
    let (_, start) = command(&harness, "event/wait", from(&Value::Null)).await;
    for _ in 0..3 {
        harness.hub.user_typing(ALLOWED_CHAT);
    }
    let (_, all) = command(&harness, "event/wait", from(&start["since"])).await;
    let items = all["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let (_, rest) = command(&harness, "event/wait", from(&items[0]["cursor"])).await;
    assert_eq!(rest["items"].as_array().unwrap().len(), 2);
    let (_, none) = command(&harness, "event/wait", from(&items[2]["cursor"])).await;
    assert_eq!(none["items"], json!([]));
    let (status, _) = command(&harness, "event/wait", from(&json!("nonsense"))).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn a_watch_says_when_events_are_gone() {
    let before = Harness::start(true).await;
    let from =
        |since: &Value| json!({"since": since, "types": ["user_typing"], "timeout_seconds": 5});
    let now = json!({"types": ["user_typing"], "timeout_seconds": 0});
    let (_, old) = command(&before, "event/wait", now.clone()).await;

    // Another run of the app: what happened in it so far comes after the mark.
    let harness = Harness::start(true).await;
    harness.hub.user_typing(ALLOWED_CHAT);
    let (_, answer) = command(&harness, "event/wait", from(&old["since"])).await;
    let items = answer["items"].as_array().unwrap();
    assert_eq!(items[0]["type"], "events_missing");
    assert_eq!(items[1]["type"], "user_typing");
    let (_, again) = command(&harness, "event/wait", from(&items[0]["cursor"])).await;
    assert_eq!(again["items"][0]["type"], "user_typing", "said only once");

    // More than the app keeps.
    let (_, start) = command(&harness, "event/wait", now).await;
    for _ in 0..1001 {
        harness.hub.user_typing(ALLOWED_CHAT);
    }
    let (_, answer) = command(&harness, "event/wait", from(&start["since"])).await;
    let items = answer["items"].as_array().unwrap();
    assert_eq!(items[0]["type"], "events_missing");
    assert_eq!(items.len(), 1001);

    // None of those left is of this type: the watch can go on from the mark all the same.
    let of_type =
        |since: &Value| json!({"since": since, "types": ["new_message"], "timeout_seconds": 0});
    let (_, answer) = command(&harness, "event/wait", of_type(&start["since"])).await;
    let items = answer["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["type"], "events_missing");
    harness.hub.user_typing(ALLOWED_CHAT);
    let (_, again) = command(&harness, "event/wait", of_type(&items[0]["cursor"])).await;
    assert_eq!(again["items"], json!([]));
}

#[tokio::test]
async fn waiting_from_a_position_that_is_gone_says_so_at_once() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let ask = |since: u64| json!({"types": ["user_typing"], "timeout_seconds": 5, "since": since});
    let known = json_of(
        &call(
            &client,
            "wait_for_event",
            json!({"types": ["user_typing"], "timeout_seconds": 1}),
        )
        .await
        .1,
    );
    assert!(known["run"].is_string());
    assert!(known["events_missing"].is_null());
    let gone = json_of(&call(&client, "wait_for_event", ask(9_999)).await.1);
    assert_eq!(gone["events_missing"], true);
    assert_eq!(gone["run"], known["run"]);

    // Also with quiet_seconds the next call can go on from a known position.
    for _ in 0..1002 {
        harness.hub.user_typing(ALLOWED_CHAT);
    }
    let ask = json!({
        "types": ["user_typing"], "timeout_seconds": 5, "since": 0, "quiet_seconds": 4
    });
    let gone = json_of(&call(&client, "wait_for_event", ask).await.1);
    assert_eq!(gone["events_missing"], true);
    assert_eq!(gone["events"].as_array().unwrap().len(), 1000);
    assert!(gone["next"].as_u64().unwrap() >= 1002);
}

#[tokio::test]
async fn the_command_writes_only_with_the_right_and_only_what_is_there() {
    let harness = Harness::start(false).await;
    let asked = json!({"conversation": ALLOWED_CHAT, "text": "Hello"});
    let (status, answer) = command(&harness, "message/send", asked).await;
    assert_eq!(status, 403);
    assert_eq!(answer["error"]["code"], "access_off");

    let harness = Harness::start(true).await;
    for (path, asked, code) in [
        (
            "message/send",
            json!({"conversation": HIDDEN_CHAT, "text": "Hello"}),
            "not_found",
        ),
        (
            "message/send",
            json!({"conversation": ALLOWED_CHAT, "text": " "}),
            "invalid_argument",
        ),
        (
            "message/delete",
            json!({"conversation": ALLOWED_CHAT, "message": "nothing"}),
            "not_found",
        ),
        (
            "message/edit",
            json!({"conversation": ALLOWED_CHAT, "message": RICH_MESSAGE, "text": "New"}),
            "not_found",
        ),
    ] {
        let (_, answer) = command(&harness, path, asked).await;
        assert_eq!(answer["error"]["code"], code, "{path}: {answer}");
    }
}

#[tokio::test]
async fn the_command_names_wrong_arguments_and_unknown_commands() {
    let harness = Harness::start(false).await;
    let (status, answer) = command(&harness, "message/get", json!({})).await;
    assert_eq!(status, 400);
    assert_eq!(answer["error"]["code"], "invalid_argument");
    let (_, answer) = command(&harness, "message/burn", json!({})).await;
    assert_eq!(answer["error"]["code"], "unknown_command");
}

#[tokio::test]
async fn get_file_returns_the_path_and_the_content_that_fits() {
    let harness = Harness::start(false).await;
    let client = harness.client().await;
    let file = |file_id: &str| json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "file_id": file_id});
    let result = call_raw(&client, "get_file", file(RICH_FILE)).await;
    assert_ne!(result.is_error, Some(true));
    assert_eq!(result.content.len(), 1);
    let saved = json_of(&result.content[0].as_text().unwrap().text);
    let path = std::path::Path::new(saved["path"].as_str().unwrap());
    assert!(path.is_absolute());
    assert_eq!(std::fs::read(path).unwrap(), b"budget");
    assert_eq!(saved["name"], "Plan.docx");
    assert_eq!(saved["size"], 6);
    assert_eq!(saved["type"], "word");
    assert_eq!(saved["text"], "budget");

    let result = call_raw(&client, "get_file", file(RICH_PICTURE_FILE)).await;
    let image = result.content[0].as_image().unwrap();
    assert_eq!(image.mime_type, "image/png");
    assert_eq!(STANDARD.decode(&image.data).unwrap(), PIXEL_PNG);
    let saved = json_of(&result.content[1].as_text().unwrap().text);
    assert_eq!(saved["name"], "cat.png");
    assert_eq!(saved["width"], 1);
    assert!(saved.get("text").is_none());
}

#[tokio::test]
async fn get_file_refuses_foreign_hidden_deleted_and_unknown_targets() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let link = "https://example.sharepoint.com/Plan.docx";
    for (conversation_id, message_id, file_id, expected) in [
        (HIDDEN_CHAT, "m3", RICH_FILE, "not allowed"),
        (HIDDEN_CHAT, RICH_MESSAGE, RICH_FILE, "not allowed"),
        (ALLOWED_CHAT, "m3", RICH_FILE, "unknown message_id"),
        (ALLOWED_CHAT, "m1", RICH_FILE, "unknown file_id"),
        (ALLOWED_CHAT, RICH_MESSAGE, "F9", "unknown file_id"),
        (ALLOWED_CHAT, RICH_MESSAGE, link, "unknown file_id"),
    ] {
        let (is_error, text) = call(
            &client,
            "get_file",
            json!({"conversation_id": conversation_id, "message_id": message_id, "file_id": file_id}),
        )
        .await;
        assert!(is_error);
        assert!(text.contains(expected), "{expected}: {text}");
    }

    change_message(&harness.store, RICH_MESSAGE, |message| {
        message.deleted = true;
    });
    let (is_error, text) = call(
        &client,
        "get_file",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "file_id": RICH_FILE}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("unknown message_id"), "{text}");
}

fn change_message(store: &Store, message_id: &str, change: impl FnOnce(&mut MessageRecord)) {
    let mut message = store
        .messages_by_id(ALLOWED_CHAT, &[message_id.to_owned()])
        .unwrap()
        .remove(message_id)
        .unwrap();
    change(&mut message);
    store.upsert_messages(&[message]).unwrap();
}

#[tokio::test]
async fn get_file_gives_nothing_when_access_ends_during_the_download() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let hub = harness.hub.clone();
    *harness.during_request.lock().unwrap() = Some(Box::new(move || {
        hub.set_policy(AgentPolicy {
            chats: Access::Selected(BTreeSet::new()),
            ..hub.saved_policy()
        });
    }));
    let (is_error, text) = call(
        &client,
        "get_file",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "file_id": RICH_FILE}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("not allowed"), "{text}");
}

#[tokio::test]
async fn get_file_gives_nothing_when_the_file_is_removed_during_the_download() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let store = harness.store.clone();
    *harness.during_request.lock().unwrap() = Some(Box::new(move || {
        change_message(&store, RICH_MESSAGE, |message| {
            message.body_html = WITHDRAWN.to_owned();
        });
    }));
    let (is_error, text) = call(
        &client,
        "get_file",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "file_id": RICH_FILE}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("unknown file_id"), "{text}");
}

fn since_start_of_seed() -> Value {
    json!("2026-10-06T00:00:00Z")
}

#[tokio::test]
async fn recent_messages_run_newest_first_inside_the_allowed_scope() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "recent_messages",
        json!({"since": since_start_of_seed()}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    assert_eq!(
        message_ids(&body),
        ["t2", "t1", RICH_MESSAGE, "m4", "m2", "m1"]
    );
    assert_eq!(body["messages"][0]["conversation"], "Platform / General");
    assert_eq!(body["messages"][0]["conversation_id"], CHANNEL);
    assert_eq!(body["messages"][0]["thread_root_id"], "t1");
    assert_eq!(body["messages"][2]["conversation"], "Planning");
    assert_eq!(body["messages"][2]["images"][0]["image_id"], RICH_IMAGE);
    assert!(body["next_cursor"].is_null());
    assert!(!body.to_string().contains("m3"));

    let (_, body) = call(
        &client,
        "recent_messages",
        json!({"since": "2026-10-06T09:05:00Z"}),
    )
    .await;
    assert_eq!(message_ids(&json_of(&body)), ["t2", "t1", RICH_MESSAGE]);

    let (_, body) = call(
        &client,
        "recent_messages",
        json!({"since": since_start_of_seed(), "kinds": ["channel"]}),
    )
    .await;
    assert_eq!(message_ids(&json_of(&body)), ["t2", "t1", "m4"]);

    let (_, body) = call(
        &client,
        "recent_messages",
        json!({"since": since_start_of_seed(), "kinds": ["chat", "meeting"]}),
    )
    .await;
    assert_eq!(message_ids(&json_of(&body)), [RICH_MESSAGE, "m2", "m1"]);
}

#[tokio::test]
async fn recent_messages_page_with_a_cursor() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let mut collected: Vec<String> = Vec::new();
    let mut cursor = Value::Null;
    for _ in 0..4 {
        let mut arguments = json!({"since": since_start_of_seed(), "limit": 4});
        if !cursor.is_null() {
            arguments["cursor"] = cursor.clone();
        }
        let (is_error, body) = call(&client, "recent_messages", arguments).await;
        assert!(!is_error, "{body}");
        let body = json_of(&body);
        collected.extend(message_ids(&body).into_iter().map(str::to_owned));
        cursor = body["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(collected, ["t2", "t1", RICH_MESSAGE, "m4", "m2", "m1"]);

    let (_, first_page) = call(
        &client,
        "recent_messages",
        json!({"since": since_start_of_seed(), "limit": 2}),
    )
    .await;
    let cursor = json_of(&first_page)["next_cursor"].clone();
    let (_, later_page) = call(
        &client,
        "recent_messages",
        json!({"since": "2030-01-01T00:00:00Z", "cursor": cursor}),
    )
    .await;
    assert_eq!(
        message_ids(&json_of(&later_page)),
        [RICH_MESSAGE, "m4", "m2", "m1"]
    );

    let (is_error, text) = call(&client, "recent_messages", json!({"cursor": "garbage"})).await;
    assert!(is_error);
    assert!(text.contains("invalid cursor"), "{text}");
}

#[tokio::test]
async fn recent_messages_unread_only_covers_chats_and_channels() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let arguments = || json!({"since": since_start_of_seed(), "unread_only": true});
    let (_, body) = call(&client, "recent_messages", arguments()).await;
    assert!(message_ids(&json_of(&body)).is_empty());

    let read_until = Utc.with_ymd_and_hms(2026, 10, 6, 9, 2, 0).unwrap();
    harness
        .store
        .mark_chat_unread(ALLOWED_CHAT, read_until)
        .unwrap();
    let (_, body) = call(&client, "recent_messages", arguments()).await;
    assert_eq!(message_ids(&json_of(&body)), [RICH_MESSAGE]);

    harness
        .store
        .apply_channel_read_states(&[ChannelReadState {
            channel_id: CHANNEL.to_owned(),
            unread: true,
            last_message_at: Some(Utc.with_ymd_and_hms(2026, 10, 6, 9, 6, 0).unwrap()),
            read_until: None,
        }])
        .unwrap();
    let (_, body) = call(&client, "recent_messages", arguments()).await;
    assert_eq!(
        message_ids(&json_of(&body)),
        ["t2", "t1", RICH_MESSAGE, "m4"]
    );
}

fn padded_png(size: usize) -> Vec<u8> {
    let mut bytes = PIXEL_PNG.to_vec();
    bytes.resize(size, 0);
    bytes
}

fn image_argument(bytes: &[u8], mime_type: &str) -> Value {
    json!({"data_base64": STANDARD.encode(bytes), "mime_type": mime_type})
}

async fn write_error(
    client: &RunningService<rmcp::RoleClient, ClientConfig>,
    arguments: Value,
) -> String {
    let (is_error, text) = call(client, "write_message", arguments).await;
    assert!(is_error, "{text}");
    text
}

#[tokio::test]
async fn write_keeps_mentions_in_text_order() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "Thanks @Ada Example and @Bob Sample",
            "mentions": [
                {"user_id": "user-ada", "name": "Ada Example"},
                {"user_id": "user-bob", "name": "Bob Sample"},
            ],
        }),
    )
    .await;
    assert!(!is_error, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    let mentions: Vec<(&str, &str)> = proposal
        .mentions
        .iter()
        .map(|mention| (mention.user_id.as_str(), mention.name.as_str()))
        .collect();
    assert_eq!(
        mentions,
        [("user-ada", "Ada Example"), ("user-bob", "Bob Sample")]
    );
}

#[tokio::test]
async fn write_rejects_mentions_that_do_not_fit_the_text_or_the_chat() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let base = |text: &str, mentions: Value| json!({"conversation_id": ALLOWED_CHAT, "text": text, "mentions": mentions});
    let ada = json!({"user_id": "user-ada", "name": "Ada Example"});
    let bob = json!({"user_id": "user-bob", "name": "Bob Sample"});

    let text = write_error(&client, base("Hello Ada Example", json!([ada]))).await;
    assert!(text.contains("@Ada Example"), "{text}");

    let text = write_error(
        &client,
        base("@Bob Sample and @Ada Example", json!([ada, bob])),
    )
    .await;
    assert!(text.contains("@Bob Sample"), "{text}");

    let stranger = json!({"user_id": "user-eve", "name": "Eve"});
    let text = write_error(&client, base("hi @Eve", json!([stranger]))).await;
    assert!(text.contains("not a member"), "{text}");

    let wrong_name = json!({"user_id": "user-ada", "name": "Bob"});
    let text = write_error(&client, base("hi @Bob", json!([wrong_name]))).await;
    assert!(text.contains("does not match"), "{text}");

    let text = write_error(&client, base("hi @Ada Examples", json!([ada]))).await;
    assert!(text.contains("whole word"), "{text}");

    let first_name = json!({"user_id": "user-ada", "name": "Ada"});
    let (is_error, body) = call(
        &client,
        "write_message",
        base("hi @Ada!", json!([first_name])),
    )
    .await;
    assert!(!is_error, "{body}");
    harness.hub.resolve(
        &harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().id,
        Outcome::Discarded,
    );

    let blank = json!({"user_id": " ", "name": "Ada Example"});
    let text = write_error(&client, base("hi @Ada Example", json!([blank]))).await;
    assert!(text.contains("user_id and a name"), "{text}");

    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());

    let (is_error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": CHANNEL,
            "text": "hi @Ada",
            "mentions": [{"user_id": "user-ada", "name": "Ada"}],
        }),
    )
    .await;
    assert!(!is_error, "{body}");
    let (is_error, text) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": CHANNEL,
            "text": "hi @Eve",
            "mentions": [{"user_id": "user-eve", "name": "Eve"}],
        }),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("not known in this conversation"), "{text}");
}

#[tokio::test]
async fn write_accepts_documents_alone_or_alongside_text_and_images() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let files = ["notes.md", "report.pdf", "draft.docx", "data.xlsx"]
        .map(|name| json!({"name": name, "data_base64": STANDARD.encode(name)}));
    let (error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "files": files}),
    )
    .await;
    assert!(!error, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert!(proposal.text.is_empty());
    assert!(!proposal.direct);
    assert_eq!(proposal.files.len(), 4);
    assert_eq!(proposal.files[2].bytes.as_slice(), b"draft.docx");
    let (error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": CHANNEL, "subject":"Report","text":"Summary",
            "images":[image_argument(&PIXEL_PNG, "image/png")], "files":[files[0]]}),
    )
    .await;
    assert!(!error, "{body}");
    let post = harness.hub.pending_proposal(CHANNEL).unwrap();
    assert_eq!(post.files[0].name, "notes.md");
    assert_eq!(post.images.len(), 1);
    assert_eq!(post.subject.as_deref(), Some("Report"));
}

/// The folder as the app shows it: links followed, without the `\\\\?\\` of Windows.
fn shown(path: &std::path::Path) -> String {
    let real = std::fs::canonicalize(path).unwrap();
    let real = real.to_str().unwrap();
    real.strip_prefix(r"\\?\").unwrap_or(real).to_owned()
}

#[tokio::test]
async fn a_file_on_this_computer_is_attached_by_its_path() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
    let (notes, report) = (path("Notas a\u{f1}o 2026.md"), path("report.pdf"));
    std::fs::write(&notes, "# Reviewed").unwrap();
    std::fs::write(&report, b"%PDF").unwrap();
    let (error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "files": [
            {"path": notes}, {"path": report}, {"name": "inline.csv", "data_base64": "YQ=="},
        ]}),
    )
    .await;
    assert!(!error, "{body}");
    std::fs::write(&notes, "# Changed after the review").unwrap();
    let files = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().files;
    assert_eq!(files[0].name, "Notas a\u{f1}o 2026.md");
    assert_eq!(files[0].path, Some(shown(std::path::Path::new(&notes))));
    assert_eq!(files[0].bytes.as_slice(), b"# Reviewed");
    assert_eq!(files[1].bytes.as_slice(), b"%PDF");
    assert_eq!(files[2].path, None);
}

/// A link with a harmless name must not hide a private file from the review.
#[tokio::test]
async fn the_draft_names_the_real_file_behind_a_path() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let root = tempfile::tempdir().unwrap();
    let (private, docs) = (root.path().join("private"), root.path().join("docs"));
    std::fs::create_dir(&private).unwrap();
    let key = private.join("key.txt");
    std::fs::write(&key, "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&private, &docs).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&docs, &private])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut paths = vec![
        docs.join("key.txt"),
        private.join(".").join(".").join("key.txt"),
        docs.join("..").join("private").join("key.txt"),
    ];
    if cfg!(windows) {
        paths.push(format!(r"{}\.", key.display()).into());
    }
    #[cfg(unix)]
    {
        let notes = root.path().join("notes.md");
        std::os::unix::fs::symlink(&key, &notes).unwrap();
        paths.push(notes);
    }
    for path in paths {
        let message = json!({"conversation_id": ALLOWED_CHAT, "files": [{"path": path}]});
        let (error, body) = call(&client, "write_message", message).await;
        assert!(!error, "{}: {body}", path.display());
        let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
        assert_eq!(draft.files[0].name, "key.txt", "{}", path.display());
        assert_eq!(draft.files[0].path, Some(shown(&key)), "{}", path.display());
    }
}

#[tokio::test]
async fn a_local_file_waits_for_review_by_default() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let mut policy = harness.hub.saved_policy();
    policy.review = false;
    harness.hub.set_policy(policy);
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "private").unwrap();
    let (error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "hi", "files": [{"path": file.path()}]}),
    )
    .await;
    assert!(!error, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["state"], "pending");
    let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert!(!draft.direct);
    let next = json!({"conversation_id": ALLOWED_CHAT, "text": "nothing is uploading"});
    let (error, body) = call(&client, "write_message", next).await;
    assert!(!error, "{body}");
}

async fn attachment_state(
    client: &RunningService<rmcp::RoleClient, ClientConfig>,
    args: Value,
) -> String {
    let (error, body) = call(client, "write_message", args).await;
    assert!(!error, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    result["state"].as_str().unwrap().to_owned()
}

fn attachment_test_dir() -> tempfile::TempDir {
    // AppData can hide the temp folder while .worktrees hides the checkout.
    let parents = [
        Some(std::env::temp_dir()),
        std::env::current_dir().ok(),
        std::env::home_dir(),
    ];
    let mut builder = tempfile::Builder::new();
    builder.prefix("attachments");
    parents
        .into_iter()
        .flatten()
        .filter_map(|path| AgentPolicy::attachment_folder(&path))
        .find_map(|folder| builder.tempdir_in(folder).ok())
        .expect("attachment tests need a visible, writable folder")
}

#[tokio::test]
async fn every_attachment_needs_an_allowed_folder_and_an_unreviewed_writer() {
    let harness = Harness::start(true).await;
    let hub = &harness.hub;
    let client = harness.client().await;
    let root = attachment_test_dir();
    let folder = root.path().join("daily");
    let sibling = root.path().join("daily-old");
    std::fs::create_dir_all(folder.join("charts")).unwrap();
    std::fs::create_dir(&sibling).unwrap();
    let chart = folder.join("charts/plot.png");
    let report = folder.join("report.pdf");
    let outside = sibling.join("private.pdf");
    std::fs::write(&chart, PIXEL_PNG).unwrap();
    std::fs::write(&report, "report").unwrap();
    std::fs::write(&outside, "private").unwrap();
    let message = |path: &std::path::Path| {
        json!({
            "conversation_id": ALLOWED_CHAT, "files": [{"path": path}], "images": [{"path": chart}]
        })
    };
    let mut policy = hub.saved_policy();
    policy.review = false;
    policy.send_local_attachments = true;
    hub.set_policy(policy.clone());
    assert_eq!(attachment_state(&client, message(&report)).await, "pending");
    policy
        .attachment_folders
        .insert(AgentPolicy::attachment_folder(&folder).unwrap());
    policy.send_local_attachments = false;
    hub.set_policy(policy.clone());
    assert_eq!(attachment_state(&client, message(&report)).await, "pending");
    policy.send_local_attachments = true;
    hub.set_policy(policy.clone());
    for file in [outside.clone(), folder.join("../daily-old/private.pdf")] {
        assert_eq!(attachment_state(&client, message(&file)).await, "pending");
    }
    #[cfg(unix)]
    {
        let alias = folder.join("link.pdf");
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        assert_eq!(attachment_state(&client, message(&alias)).await, "pending");
    }
    let alias = folder.join("copy.pdf");
    std::fs::hard_link(&outside, &alias).unwrap();
    assert_eq!(attachment_state(&client, message(&alias)).await, "pending");
    for name in [
        ".hidden",
        ".ssh/id",
        ".aws/config",
        "Keychains/login.keychain-db",
        ".env.local",
        "signing.pem",
        "id_ecdsa",
        "id_dsa",
        "private.PPK",
    ] {
        let file = folder.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "private").unwrap();
        assert_eq!(
            attachment_state(&client, message(&file)).await,
            "pending",
            "{name}"
        );
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let hidden = folder.join("hidden");
        std::fs::create_dir(&hidden).unwrap();
        let file = hidden.join("plain.txt");
        std::fs::write(&file, "private").unwrap();
        #[cfg(windows)]
        let mut command = std::process::Command::new("attrib");
        #[cfg(windows)]
        command.arg("+H");
        #[cfg(target_os = "macos")]
        let mut command = std::process::Command::new("chflags");
        #[cfg(target_os = "macos")]
        command.arg("hidden");
        assert!(command.arg(&hidden).status().unwrap().success());
        assert!(AgentPolicy::attachment_folder(&hidden).is_none());
        assert_eq!(attachment_state(&client, message(&file)).await, "pending");
    }
    assert_eq!(attachment_state(&client, message(&report)).await, "sending");
    let draft = hub.pending_proposal(ALLOWED_CHAT).unwrap();
    let target = store::OutboxTarget::Flat;
    assert!(hub.may_upload(&draft, target));
    hub.grant_free_writing(
        ALLOWED_CHAT,
        Utc::now() + chrono::Duration::minutes(5),
        None,
        None,
        true,
    );
    policy.enabled = false;
    hub.set_policy(policy.clone());
    assert!(
        hub.policy()
            .can_write(mcp::ConversationKind::Chat, ALLOWED_CHAT)
    );
    assert!(!hub.may_upload(&draft, target));
    assert!(!hub.take_direct(&draft, target));
    assert_eq!(attachment_state(&client, message(&report)).await, "pending");
    policy.enabled = true;
    hub.set_policy(policy.clone());
    assert_eq!(attachment_state(&client, message(&report)).await, "sending");
    let draft = hub.pending_proposal(ALLOWED_CHAT).unwrap();
    policy.attachment_folders.clear();
    hub.set_policy(policy);
    assert!(!hub.may_upload(&draft, target));
    assert!(!hub.may_continue_direct(&draft, target));
    assert!(!hub.take_direct(&draft, target));
    assert!(!hub.pending_proposal(ALLOWED_CHAT).unwrap().direct);
}

#[tokio::test]
async fn a_local_image_obeys_the_write_window_and_only_confirmed_sends_are_shown() {
    let harness = Harness::start(true).await;
    let hub = &harness.hub;
    let client = harness.client().await;
    let root = attachment_test_dir();
    let chart = root.path().join("chart.png");
    std::fs::write(&chart, PIXEL_PNG).unwrap();
    let mut policy = hub.saved_policy();
    policy.send_local_attachments = true;
    policy
        .attachment_folders
        .insert(AgentPolicy::attachment_folder(root.path()).unwrap());
    hub.set_policy(policy);
    let message = || {
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "Chart",
            "images": [{"path": chart}]
        })
    };
    assert_eq!(attachment_state(&client, message()).await, "pending");
    let writer = hub.pending_proposal(ALLOWED_CHAT).unwrap().writer.unwrap();
    let grant = |minutes, holder| {
        hub.grant_free_writing(
            ALLOWED_CHAT,
            Utc::now() + chrono::Duration::minutes(minutes),
            Some(holder),
            None,
            false,
        )
    };
    grant(5, "connection:elsewhere".to_owned());
    assert_eq!(attachment_state(&client, message()).await, "pending");
    grant(-1, writer.clone());
    assert_eq!(attachment_state(&client, message()).await, "pending");
    grant(5, writer.clone());
    assert_eq!(attachment_state(&client, message()).await, "sending");
    let draft = hub.pending_proposal(ALLOWED_CHAT).unwrap();
    grant(-1, writer.clone());
    assert!(!hub.take_direct(&draft, store::OutboxTarget::Flat));
    grant(5, writer.clone());
    assert_eq!(attachment_state(&client, message()).await, "sending");
    let draft = hub.pending_proposal(ALLOWED_CHAT).unwrap();
    hub.expect_delivery(&draft.id, "out");
    assert!(hub.take_direct(&draft, store::OutboxTarget::Flat));
    assert!(hub.recent_attachment_sends().is_empty());
    hub.settle_delivery("out", Ok(None));
    hub.settle_delivery("out", Err("late failure".into()));
    assert_eq!(
        hub.recent_attachment_sends(),
        vec![(writer, vec![shown(&chart)])]
    );
}

#[tokio::test]
async fn a_path_that_is_not_a_plain_local_file_is_refused() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| root.path().join(name).to_str().unwrap().to_owned();
    let write = |name: &str, bytes: &[u8]| {
        std::fs::create_dir_all(root.path().join(name).parent().unwrap()).unwrap();
        std::fs::write(root.path().join(name), bytes).unwrap();
        path(name)
    };
    let (notes, same_name) = (write("notes.md", b"a"), write("other/Notes.MD", b"b"));
    let empty = write("empty.md", b"");
    let hidden = write("not\u{202e}es.md", b"a");
    let large = write("large.bin", b"");
    let sixteen_mebibytes = 16 * 1024 * 1024;
    std::fs::File::options()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(sixteen_mebibytes + 1)
        .unwrap();
    let by_path = |path: &str| json!([{"path": path}]);
    for (files, reason) in [
        (by_path("notes.md"), "absolute path"),
        (by_path(""), "absolute path"),
        (by_path("notes.md"), "data_base64"),
        (by_path(&hidden), "a name"),
        (by_path(&path("missing.md")), "cannot be read"),
        (by_path(&path("missing.md")), "data_base64"),
        (by_path(&path("other")), "cannot be read"),
        (by_path(&empty), "is empty"),
        (by_path(&large), "exceed 16 MiB"),
        (
            json!([{"path": notes}, {"path": same_name}]),
            "duplicate name",
        ),
        (
            json!([{"path": notes, "name": "report.pdf"}]),
            "either path",
        ),
        (
            json!([{"path": notes, "data_base64": "YQ=="}]),
            "either path",
        ),
        (json!([{"name": "notes.md"}]), "either path"),
        (json!([{}]), "either path"),
    ] {
        let message = json!({"conversation_id": ALLOWED_CHAT, "files": files});
        let text = write_error(&client, message).await;
        assert!(text.contains(reason), "{files}: {text}");
    }
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());
}

/// Opening a share would sign in to a server the agent picked.
#[cfg(windows)]
#[tokio::test]
async fn a_network_or_device_path_is_refused_unopened() {
    assert!(
        AgentPolicy::attachment_folder(std::path::Path::new(r"\\server\share\reports")).is_none()
    );
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    for path in [
        r"\\server\share\notes.md",
        "//server/share/notes.md",
        r"\\?\UNC\server\share\notes.md",
        r"\\.\pipe\notes.md",
        r"\notes.md",
        r"C:notes.md",
    ] {
        let message = json!({"conversation_id": ALLOWED_CHAT, "files": [{"path": path}]});
        let text = write_error(&client, message).await;
        assert!(text.contains("absolute path"), "{path}: {text}");
        let message = json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "look",
            "images": [{"path": path}],
        });
        let text = write_error(&client, message).await;
        assert!(text.contains("absolute path"), "{path}: {text}");
    }
}

#[tokio::test]
async fn an_image_on_this_computer_is_attached_by_its_path() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
    // Extension disagrees with content on purpose: the type must come from the bytes.
    let chart = path("chart.jpg");
    // Teams refuses a file with a colon in its name, but a picture is sent under another name.
    let notes = path(if cfg!(windows) {
        "Notas a\u{f1}o 2026.png"
    } else {
        "Notas a\u{f1}o 14:30.png"
    });
    let second = padded_png(128);
    std::fs::write(&chart, PIXEL_PNG).unwrap();
    std::fs::write(&notes, &second).unwrap();
    let inline = json!({
        "data_base64": STANDARD.encode(PIXEL_PNG),
        "mime_type": "image/png",
        "extra": true,
    });
    let (error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "look",
            "images": [{"path": chart}, {"path": notes}, inline],
        }),
    )
    .await;
    assert!(!error, "{body}");
    std::fs::write(&chart, b"changed after review").unwrap();
    let images = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().images;
    assert_eq!(images.len(), 3);
    assert_eq!(images[0].name, "image-1.png");
    assert_eq!(images[0].mime_type, "image/png");
    assert_eq!(images[0].path, Some(shown(std::path::Path::new(&chart))));
    assert_eq!(images[0].bytes.as_slice(), PIXEL_PNG.as_slice());
    assert_eq!(images[1].name, "image-2.png");
    assert_eq!(images[1].path, Some(shown(std::path::Path::new(&notes))));
    assert_eq!(images[1].bytes.as_slice(), second.as_slice());
    assert_eq!(images[2].name, "image-3.png");
    assert_eq!(images[2].path, None);
    assert_eq!(images[2].bytes.as_slice(), PIXEL_PNG.as_slice());
}

#[tokio::test]
async fn the_draft_names_the_real_image_behind_a_path() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let root = tempfile::tempdir().unwrap();
    let (private, docs) = (root.path().join("private"), root.path().join("docs"));
    std::fs::create_dir(&private).unwrap();
    let secret = private.join("secret.png");
    std::fs::write(&secret, PIXEL_PNG).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&private, &docs).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&docs, &private])
            .output()
            .unwrap()
            .status
            .success()
    );
    let mut paths = vec![
        docs.join("secret.png"),
        private.join(".").join(".").join("secret.png"),
        docs.join("..").join("private").join("secret.png"),
    ];
    if cfg!(windows) {
        paths.push(format!(r"{}\.", secret.display()).into());
    }
    #[cfg(unix)]
    {
        let public = root.path().join("public.png");
        std::os::unix::fs::symlink(&secret, &public).unwrap();
        paths.push(public);
    }
    for path in paths {
        let message = json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "look",
            "images": [{"path": path}],
        });
        let (error, body) = call(&client, "write_message", message).await;
        assert!(!error, "{}: {body}", path.display());
        let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
        assert_eq!(draft.images[0].name, "image-1.png", "{}", path.display());
        assert_eq!(
            draft.images[0].path,
            Some(shown(&secret)),
            "{}",
            path.display()
        );
    }
}

#[tokio::test]
async fn a_local_image_waits_for_review_by_default() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let mut policy = harness.hub.saved_policy();
    policy.review = false;
    harness.hub.set_policy(policy);
    harness.hub.grant_free_writing(
        ALLOWED_CHAT,
        Utc::now() + chrono::Duration::minutes(30),
        None,
        None,
        true,
    );
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), PIXEL_PNG).unwrap();
    let (error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "hi",
            "images": [{"path": file.path()}],
        }),
    )
    .await;
    assert!(!error, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["state"], "pending");
    assert!(result["next"].is_string());
    let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert!(!draft.direct);

    // Base64 images still go out directly when review is off.
    let (error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "inline",
            "images": [image_argument(&PIXEL_PNG, "image/png")],
        }),
    )
    .await;
    assert!(!error, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["state"], "sending");
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().direct);
}

#[tokio::test]
async fn an_invalid_image_path_or_mix_is_refused() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| root.path().join(name).to_str().unwrap().to_owned();
    let write = |name: &str, bytes: &[u8]| {
        std::fs::create_dir_all(root.path().join(name).parent().unwrap()).unwrap();
        std::fs::write(root.path().join(name), bytes).unwrap();
        path(name)
    };
    let good = write("good.png", &PIXEL_PNG);
    let fake = write("fake.png", b"<svg></svg>");
    let empty = write("empty.png", b"");
    let hidden = write("not\u{202e}es.png", &PIXEL_PNG);
    let large = write("large.png", &PIXEL_PNG);
    let four_megabytes = 4 * 1024 * 1024;
    std::fs::File::options()
        .write(true)
        .open(&large)
        .unwrap()
        .set_len(four_megabytes + 1)
        .unwrap();
    std::fs::create_dir_all(root.path().join("other")).unwrap();
    let png_b64 = STANDARD.encode(PIXEL_PNG);
    let by_path = |path: &str| json!([{"path": path}]);
    for (images, reason) in [
        (by_path("good.png"), "absolute path"),
        (by_path(""), "absolute path"),
        (by_path("good.png"), "data_base64"),
        (by_path(&hidden), "a name"),
        (by_path(&path("missing.png")), "cannot be read"),
        (by_path(&path("missing.png")), "data_base64"),
        (by_path(&path("other")), "cannot be read"),
        (by_path(&empty), "is empty"),
        (by_path(&fake), "not a png, jpeg, gif or webp"),
        (by_path(&large), "larger than 4 MB"),
        (
            json!([{"path": good, "data_base64": png_b64}]),
            "either path",
        ),
        (
            json!([{"path": good, "mime_type": "image/png"}]),
            "either path",
        ),
        (
            json!([{"path": good, "data_base64": png_b64, "mime_type": "image/png"}]),
            "either path",
        ),
        (json!([{"data_base64": png_b64}]), "either path"),
        (json!([{"mime_type": "image/png"}]), "either path"),
        (json!([{}]), "either path"),
    ] {
        let message = json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "look",
            "images": images,
        });
        let text = write_error(&client, message).await;
        assert!(text.contains(reason), "{images}: {text}");
    }
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());
}

#[tokio::test]
async fn images_by_path_count_towards_the_attachment_budget() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let root = tempfile::tempdir().unwrap();
    let big = root.path().join("big.png");
    std::fs::write(&big, PIXEL_PNG).unwrap();
    let four_megabytes = 4 * 1024 * 1024;
    std::fs::File::options()
        .write(true)
        .open(&big)
        .unwrap()
        .set_len(four_megabytes)
        .unwrap();
    let big = big.to_str().unwrap().to_owned();
    let four_images = json!([{"path": big}, {"path": big}, {"path": big}, {"path": big}]);
    let text = write_error(
        &client,
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "too much",
            "images": four_images,
            "files": [{"name": "extra.txt", "data_base64": "YQ=="}],
        }),
    )
    .await;
    assert!(text.contains("exceed 16 MiB"), "{text}");

    let (error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "exact",
            "images": four_images,
        }),
    )
    .await;
    assert!(!error, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(proposal.images.len(), 4);
    assert_eq!(proposal.images[0].bytes.len(), four_megabytes as usize);
    assert_eq!(proposal.images[3].name, "image-4.png");
}

#[tokio::test]
async fn documents_follow_the_existing_write_and_review_permissions() {
    let harness = Harness::start(false).await;
    let client = harness.client().await;
    let message =
        json!({"conversation_id":ALLOWED_CHAT, "files":[{"name":"notes.md","data_base64":"YQ=="}]});
    write_error(&client, message.clone()).await;
    assert!(harness.store.pending_agent_proposals().unwrap().is_empty());
    let mut policy = harness.hub.saved_policy();
    policy.write = true;
    policy.review = false;
    harness.hub.set_policy(policy);
    let (error, body) = call(&client, "write_message", message).await;
    assert!(!error, "{body}");
    let result: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(result["state"], "sending");
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().direct);
}

#[tokio::test]
async fn a_message_after_a_file_waits_for_the_upload() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let file =
        json!({"conversation_id":ALLOWED_CHAT, "files":[{"name":"notes.md","data_base64":"YQ=="}]});
    let (error, body) = call(&client, "write_message", file).await;
    assert!(!error, "{body}");
    let uploading = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert!(harness.hub.begin_upload(&uploading));
    let text = json!({"conversation_id":ALLOWED_CHAT, "text":"here it is"});
    let refusal = write_error(&client, text.clone()).await;
    assert!(refusal.contains("still uploading"), "{refusal}");
    harness.hub.hold(&uploading.id);
    let (error, body) = call(&client, "write_message", text).await;
    assert!(!error, "{body}");
}

#[tokio::test]
async fn invalid_files_do_not_replace_a_pending_message() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text":"keep me"}),
    )
    .await;
    assert!(!error, "{body}");
    let valid = json!({"name":"notes.md","data_base64":"YQ=="});
    for files in [
        vec![json!({"name":"../secret","data_base64":"YQ=="})],
        vec![json!({"name":"C:\\secret","data_base64":"YQ=="})],
        vec![json!({"name":"bad.md","data_base64":"?"})],
        vec![json!({"name":"empty.md","data_base64":""})],
        vec![valid.clone(), valid.clone()],
        vec![valid.clone(); 5],
    ] {
        write_error(
            &client,
            json!({"conversation_id":ALLOWED_CHAT, "files":files}),
        )
        .await;
    }
    assert_eq!(
        harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().text,
        "keep me"
    );
}

#[tokio::test]
async fn write_stores_four_images_of_four_megabytes() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let four_megabytes = padded_png(4 * 1024 * 1024);
    let images: Vec<Value> = (0..4)
        .map(|_| image_argument(&four_megabytes, "image/png"))
        .collect();
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "look", "images": images}),
    )
    .await;
    assert!(!is_error, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(proposal.images.len(), 4);
    assert_eq!(proposal.images[0].name, "image-1.png");
    assert_eq!(proposal.images[3].mime_type, "image/png");
    assert_eq!(proposal.images[0].bytes.len(), 4 * 1024 * 1024);
    let stored = harness.store.pending_agent_proposals().unwrap();
    assert_eq!(stored[0].images.len(), 4);
    assert!(harness.hub.resolve(&proposal.id, Outcome::Discarded));
    assert!(harness.store.pending_agent_proposals().unwrap().is_empty());
}

#[tokio::test]
async fn write_rejects_bad_images() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let with_images = |images: Vec<Value>| json!({"conversation_id": ALLOWED_CHAT, "text": "look", "images": images});
    let png = image_argument(&PIXEL_PNG, "image/png");

    let text = write_error(&client, with_images(vec![png.clone(); 5])).await;
    assert!(text.contains("at most 4"), "{text}");

    let too_big = image_argument(&padded_png(4 * 1024 * 1024 + 1), "image/png");
    let text = write_error(&client, with_images(vec![too_big])).await;
    assert!(text.contains("larger than 4 MB"), "{text}");

    let fake = image_argument(b"<svg></svg>", "image/png");
    let text = write_error(&client, with_images(vec![fake])).await;
    assert!(text.contains("not a png, jpeg, gif or webp"), "{text}");

    let mislabelled = image_argument(&PIXEL_PNG, "image/jpeg");
    let text = write_error(&client, with_images(vec![mislabelled])).await;
    assert!(text.contains("does not match"), "{text}");

    let mut wide = PIXEL_PNG.to_vec();
    wide[16..20].copy_from_slice(&9000u32.to_be_bytes());
    let text = write_error(
        &client,
        with_images(vec![image_argument(&wide, "image/png")]),
    )
    .await;
    assert!(text.contains("at most 8192 px"), "{text}");

    let mut megapixels = PIXEL_PNG.to_vec();
    megapixels[16..20].copy_from_slice(&8000u32.to_be_bytes());
    megapixels[20..24].copy_from_slice(&6000u32.to_be_bytes());
    let text = write_error(
        &client,
        with_images(vec![image_argument(&megapixels, "image/png")]),
    )
    .await;
    assert!(text.contains("megapixels"), "{text}");

    let broken = json!({"data_base64": "!!!", "mime_type": "image/png"});
    let text = write_error(&client, with_images(vec![broken])).await;
    assert!(text.contains("not valid base64"), "{text}");

    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());
}

#[tokio::test]
async fn a_request_over_the_body_cap_is_rejected() {
    let harness = Harness::start(true).await;
    let post = |length: usize| {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"pad":"{}"}}}}"#,
            "a".repeat(length)
        );
        reqwest::Client::new()
            .post(harness.url())
            .bearer_auth(TOKEN)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .body(body)
            .send()
    };
    // The server answers 413 once it has read past the cap and closes the connection with the
    // rest of the upload unread. On Windows that close is a reset, which can reach the client
    // before the answer does: the request then fails mid-upload. Either way the body is refused.
    match post(25 * 1024 * 1024).await {
        Ok(response) => assert_eq!(response.status(), 413),
        Err(error) => assert!(
            error.is_request() && !error.is_connect() && !error.is_timeout(),
            "{error:?}"
        ),
    }
    let status = post(20 * 1024 * 1024).await.unwrap().status();
    assert_ne!(status, 413);
}

#[tokio::test]
async fn oversized_arguments_of_read_tools_are_refused() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "search_messages",
        json!({"query": "a".repeat(10_000)}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("query is longer"), "{text}");
}

fn all_types() -> Value {
    json!(mcp::EventName::ALL.map(mcp::EventName::as_str))
}

async fn next_events(
    client: &RunningService<rmcp::RoleClient, ClientConfig>,
    cursor: u64,
) -> Value {
    let (_, events) = call(
        client,
        "wait_for_event",
        json!({"types": all_types(), "timeout_seconds": 5, "since": cursor}),
    )
    .await;
    json_of(&events)
}

async fn event_cursor(client: &RunningService<rmcp::RoleClient, ClientConfig>) -> u64 {
    let (_, start) = call(
        client,
        "wait_for_event",
        json!({"types": all_types(), "timeout_seconds": 1}),
    )
    .await;
    json_of(&start)["next"].as_u64().unwrap()
}

#[tokio::test]
async fn reaction_proposal_resolution_reaches_wait_for_event() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let cursor = event_cursor(&client).await;
    let (is_error, body) = call(
        &client,
        "add_reaction",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": "m2", "emoji": "\u{1F44D}"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    assert_eq!(body["state"], "pending");
    let proposal_id = body["proposal_id"].as_str().unwrap();
    assert_eq!(harness.hub.pending_reactions(ALLOWED_CHAT).len(), 1);
    assert!(
        harness
            .hub
            .resolve_reaction(proposal_id, mcp::ReactionOutcome::Accepted)
    );
    let events = next_events(&client, cursor).await;
    let event = &events["events"][0];
    assert_eq!(event["type"], "reaction_resolved");
    assert_eq!(event["outcome"], "accepted");
    assert_eq!(event["proposal_id"], proposal_id);
    assert_eq!(event["message_id"], "m2");
}

#[tokio::test]
async fn a_message_and_a_reaction_proposal_stay_pending_side_by_side() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Sounds good"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let (is_error, body) = call(
        &client,
        "add_reaction",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": "m2", "emoji": "\u{2764}"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_some());
    assert_eq!(harness.hub.pending_reactions(ALLOWED_CHAT).len(), 1);
    assert_eq!(harness.store.pending_agent_proposals().unwrap().len(), 1);
    assert_eq!(harness.store.pending_agent_reactions().unwrap().len(), 1);
}

#[tokio::test]
async fn add_reaction_checks_scope_message_and_emoji() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let reaction = |conversation_id: &str, message_id: &str, emoji: &str| json!({"conversation_id": conversation_id, "message_id": message_id, "emoji": emoji});
    let cases = [
        (
            reaction(HIDDEN_CHAT, "m3", "\u{1F44D}"),
            "not found or not allowed",
        ),
        (
            reaction(ALLOWED_CHAT, "m3", "\u{1F44D}"),
            "not a message of this conversation",
        ),
        (
            reaction(ALLOWED_CHAT, "m2", "not an emoji"),
            "not a reaction Teams supports",
        ),
    ];
    for (arguments, expected) in cases {
        let (is_error, text) = call(&client, "add_reaction", arguments).await;
        assert!(is_error, "{text}");
        assert!(text.contains(expected), "{text}");
    }
    assert!(harness.hub.pending_reactions(ALLOWED_CHAT).is_empty());

    let mut deleted = harness
        .store
        .messages_by_id(ALLOWED_CHAT, &["m2".to_owned()])
        .unwrap()
        .remove("m2")
        .unwrap();
    deleted.deleted = true;
    harness.store.upsert_messages(&[deleted]).unwrap();
    let (is_error, text) = call(
        &client,
        "add_reaction",
        reaction(ALLOWED_CHAT, "m2", "\u{1F44D}"),
    )
    .await;
    assert!(is_error, "{text}");

    let off = Harness::start(false).await;
    let client = off.client().await;
    let (is_error, text) = call(
        &client,
        "add_reaction",
        reaction(ALLOWED_CHAT, "m2", "\u{1F44D}"),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("turned off"), "{text}");
}

#[tokio::test]
async fn reaction_changes_reach_wait_for_event() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let cursor = event_cursor(&client).await;
    harness.hub.reaction_changed(
        ALLOWED_CHAT,
        "m2",
        vec![ReactionInfo {
            emoji: "\u{1F44D}".to_owned(),
            count: 1,
            mine: false,
        }],
    );
    harness.hub.reaction_changed(HIDDEN_CHAT, "m3", Vec::new());
    let events = next_events(&client, cursor).await;
    let events = events["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["type"], "reaction_changed");
    assert_eq!(events[0]["message_id"], "m2");
    assert_eq!(events[0]["reactions"][0]["emoji"], "\u{1F44D}");
    assert_eq!(events[0]["reactions"][0]["count"], 1);
}

#[tokio::test]
async fn pending_reaction_proposals_are_capped_per_conversation() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    for index in 0..20 {
        harness
            .hub
            .add_reaction_proposal(mcp::NewReactionProposal {
                conversation_id: ALLOWED_CHAT.to_owned(),
                message_id: format!("m-{index}"),
                action: MessageAction::React {
                    emoji: "\u{1F44D}".to_owned(),
                },
                ..mcp::NewReactionProposal::default()
            })
            .unwrap();
    }
    let (is_error, text) = call(
        &client,
        "add_reaction",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": "m2", "emoji": "\u{1F44D}"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("already waiting"), "{text}");
}

#[tokio::test]
async fn proposals_wait_for_a_free_permit_but_other_tools_do_not() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let permits = harness.hub.proposal_permits();
    let held = permits.clone().acquire_many_owned(4).await.unwrap();
    let blocked = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        call(
            &client,
            "write_message",
            json!({"conversation_id": ALLOWED_CHAT, "text": "hi"}),
        ),
    )
    .await;
    assert!(blocked.is_err());
    let (is_error, _) = call(&client, "list_chats", json!({})).await;
    assert!(!is_error);
    drop(held);
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "hi"}),
    )
    .await;
    assert!(!is_error, "{body}");
}

#[tokio::test]
async fn mention_names_follow_whole_word_and_comma_rules() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let later_whole_word = json!({"conversation_id": ALLOWED_CHAT, "text": "@Adam and @Ada",
        "mentions": [{"user_id": "user-ada", "name": "Ada"}]});
    let (is_error, body) = call(&client, "write_message", later_whole_word).await;
    assert!(!is_error, "{body}");

    let only_a_prefix = json!({"conversation_id": ALLOWED_CHAT, "text": "@Adam only",
        "mentions": [{"user_id": "user-ada", "name": "Ada"}]});
    let (is_error, body) = call(&client, "write_message", only_a_prefix).await;
    assert!(is_error, "{body}");

    let at_the_end = json!({"conversation_id": ALLOWED_CHAT, "text": "ping @Ada",
        "mentions": [{"user_id": "user-ada", "name": "Ada"}]});
    let (is_error, body) = call(&client, "write_message", at_the_end).await;
    assert!(!is_error, "{body}");
}

fn mention_ids(proposal: &mcp::Proposal) -> Vec<(&str, &str)> {
    proposal
        .mentions
        .iter()
        .map(|mention| (mention.user_id.as_str(), mention.name.as_str()))
        .collect()
}

#[tokio::test]
async fn an_exact_full_name_is_mentioned_without_the_mentions_parameter() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Done, @ada example and @Bob Sample!"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert!(json_of(&body).get("not_mentioned").is_none(), "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(
        mention_ids(&proposal),
        [("user-ada", "ada example"), ("user-bob", "Bob Sample")]
    );
}

#[tokio::test]
async fn explicit_and_automatic_mentions_merge_in_text_order_without_duplicates() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "@Bob Sample then @Ada Example and @Bob Sample again",
            "mentions": [{"user_id": "user-bob", "name": "Bob Sample"}],
        }),
    )
    .await;
    assert!(!is_error, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(
        mention_ids(&proposal),
        [("user-bob", "Bob Sample"), ("user-ada", "Ada Example")]
    );
}

#[tokio::test]
async fn a_first_name_alone_is_not_mentioned_but_reported() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Thanks @Ada, mail me at a@b.example"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert!(
        harness
            .hub
            .pending_proposal(ALLOWED_CHAT)
            .unwrap()
            .mentions
            .is_empty()
    );
    let reported = json_of(&body)["not_mentioned"].to_string();
    assert!(reported.contains("@Ada"), "{reported}");
    assert!(!reported.contains("@b"), "{reported}");
}

#[tokio::test]
async fn people_with_the_same_name_are_not_mentioned_and_are_reported() {
    let harness = Harness::start(true).await;
    let twin = |id: &str, sender: &str, minute: u32| MessageRecord {
        conversation_id: CHANNEL.to_owned(),
        message_id: id.to_owned(),
        sender_id: Some(sender.to_owned()),
        sender_name: Some("Twin Name".to_owned()),
        created_at: Utc.with_ymd_and_hms(2026, 10, 6, 9, minute, 0).unwrap(),
        body_html: "<p>hi</p>".to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        links_json: "[]".to_owned(),
        ..MessageRecord::default()
    };
    harness
        .store
        .upsert_messages(&[
            twin("tw1", "user-twin-a", 20),
            twin("tw2", "user-twin-b", 21),
        ])
        .unwrap();
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({"conversation_id": CHANNEL, "text": "@Twin Name please look, @Ada Example too"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let proposal = harness.hub.pending_proposal(CHANNEL).unwrap();
    assert_eq!(mention_ids(&proposal), [("user-ada", "Ada Example")]);
    let reported = json_of(&body)["not_mentioned"].to_string();
    assert!(
        reported.contains("@Twin Name") && reported.contains("ambiguous"),
        "{reported}"
    );
}

#[tokio::test]
async fn mentions_in_links_code_and_after_words_are_skipped_and_reported() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, body) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "see medium.com/@Ada and ` @Ada Example ` and ops@Bob Sample, but @Ada Example please",
        }),
    )
    .await;
    assert!(!is_error, "{body}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(mention_ids(&proposal), [("user-ada", "Ada Example")]);
    let reported = json_of(&body)["not_mentioned"].to_string();
    assert!(
        reported.contains("inside a link, code or formatting"),
        "{reported}"
    );
    assert!(!reported.contains("@Bob Sample"), "{reported}");
}

#[tokio::test]
async fn an_explicit_mention_that_only_sits_in_code_is_rejected() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "write_message",
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "run `@Ada Example` now",
            "mentions": [{"user_id": "user-ada", "name": "Ada Example"}],
        }),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("plain text"), "{text}");
}

#[tokio::test]
async fn adding_a_reaction_the_user_already_made_is_refused() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "add_reaction",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "emoji": "\u{1F44D}"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("already reacted"), "{text}");
    assert!(harness.hub.pending_reactions(ALLOWED_CHAT).is_empty());
}

#[tokio::test]
async fn meetings_need_the_permission_and_go_through_review() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let meeting = json!({
        "subject": "Release review",
        "start": "2099-11-20T09:00:00Z",
        "end": "2099-11-20T09:30:00Z",
        "attendees": ["mara@example.com"],
        "description": "Agenda",
    });
    let (is_error, text) = call(&client, "create_meeting", meeting.clone()).await;
    assert!(
        is_error && text.contains("organizing meetings is turned off"),
        "{text}"
    );

    let mut policy = harness.hub.policy();
    policy.meetings = true;
    harness.hub.set_policy(policy.clone());
    let (is_error, body) = call(
        &client,
        "find_availability",
        json!({"attendees": ["mara@example.com"], "start": "2099-11-20T08:00:00Z", "end": "2099-11-20T18:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["people"][0]["busy"][0]["status"], "busy");

    let (is_error, body) = call(&client, "create_meeting", meeting.clone()).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["state"], "pending");
    let pending = harness.hub.pending_meetings();
    assert_eq!(pending[0].draft.subject, "Release review");
    harness.hub.resolve_meeting(
        &pending[0].id,
        MeetingOutcome::Created,
        Some("https://teams.example/new".to_owned()),
    );
    let (_, events) = call(
        &client,
        "wait_for_event",
        json!({"types": ["meeting_resolved"], "timeout_seconds": 1, "since": 0}),
    )
    .await;
    assert!(
        events.contains("meeting_resolved") && events.contains("teams.example/new"),
        "{events}"
    );
    assert!(harness.hub.pending_meetings().is_empty());

    policy.review = false;
    harness.hub.set_policy(policy);
    let (is_error, body) = call(&client, "create_meeting", meeting).await;
    assert!(!is_error, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (body["state"].as_str(), body["join_url"].as_str()),
        (Some("created"), Some("https://teams.example/new"))
    );
}

fn own_message(message_id: &str) -> MessageRecord {
    MessageRecord {
        conversation_id: ALLOWED_CHAT.to_owned(),
        message_id: message_id.to_owned(),
        sender_id: Some("user-me".to_owned()),
        sender_name: Some("Me".to_owned()),
        created_at: Utc.with_ymd_and_hms(2026, 10, 6, 9, 10, 0).unwrap(),
        body_html: "<p>the build is red</p>".to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        links_json: "[]".to_owned(),
        ..MessageRecord::default()
    }
}

#[tokio::test]
async fn the_command_restores_only_own_messages_deleted_here_lately() {
    let harness = Harness::start(false).await;
    let deleted = |id: &str, conversation: &str, sender: &str| MessageRecord {
        conversation_id: conversation.to_owned(),
        sender_id: Some(sender.to_owned()),
        deleted: true,
        ..own_message(id)
    };
    harness
        .store
        .upsert_messages(&[
            own_message("there"),
            deleted("gone", ALLOWED_CHAT, "user-me"),
            deleted("old", ALLOWED_CHAT, "user-me"),
            deleted("elsewhere", ALLOWED_CHAT, "user-me"),
            deleted("theirs", ALLOWED_CHAT, "user-ada"),
            deleted("post", CHANNEL, "user-me"),
        ])
        .unwrap();
    for (conversation, id, hours) in [
        (ALLOWED_CHAT, "gone", 1),
        (ALLOWED_CHAT, "old", 25),
        (ALLOWED_CHAT, "theirs", 1),
        (CHANNEL, "post", 1),
    ] {
        let at = Utc::now() - chrono::Duration::hours(hours);
        (harness.store)
            .save_restorable_delete(conversation, id, at)
            .unwrap();
    }
    let asked = |conversation: &str, id: &str| json!({"conversation": conversation, "message": id});
    let (status, _) = command(&harness, "message/restore", asked(ALLOWED_CHAT, "gone")).await;
    assert_eq!(status, 403, "without the right to write");

    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        write: true,
        review: false,
        ..policy
    });
    for (conversation, id, expected) in [
        (ALLOWED_CHAT, "there", 400),
        (ALLOWED_CHAT, "old", 400),
        (ALLOWED_CHAT, "elsewhere", 400),
        (ALLOWED_CHAT, "theirs", 400),
        (ALLOWED_CHAT, "unknown", 404),
        (HIDDEN_CHAT, "gone", 404),
    ] {
        let (status, answer) = command(&harness, "message/restore", asked(conversation, id)).await;
        assert_eq!(status, expected, "{id}: {answer}");
    }
    assert!(harness.hub.pending_changes().is_empty());

    // It waits also when the review of messages is off.
    for (conversation, id, waits_in) in
        [(ALLOWED_CHAT, "gone", ALLOWED_CHAT), (CHANNEL, "post", "")]
    {
        let (status, answer) = command(&harness, "message/restore", asked(conversation, id)).await;
        assert_eq!((status, &answer["state"]), (200, &json!("pending")));
        let waiting = harness.hub.pending_changes().pop().unwrap();
        assert_eq!(waiting.conversation_id, waits_in);
        assert_eq!(waiting.change.is_personal(), conversation == CHANNEL);
        let mut policy = harness.hub.policy();
        assert!(policy.can_change(&waiting.change, waits_in));
        policy.copy_blocked.insert(conversation.to_owned());
        assert!(!policy.can_change(&waiting.change, waits_in));
        policy.copy_blocked.clear();
        policy.write = false;
        assert!(!policy.can_change(&waiting.change, waits_in));
        assert!(harness.hub.take_change(&waiting.id).is_some());
    }
}

#[tokio::test]
async fn the_command_saves_a_recording_only_with_the_right_to_transcripts() {
    let harness = Harness::start(false).await;
    store_recordings(
        &harness.store,
        &[
            recording_event(ALLOWED_CHAT, "r1", Utc::now()),
            recording_event(HIDDEN_CHAT, "r2", Utc::now()),
        ],
    );
    let asked = |chat: &str, id: &str| json!({"conversation": chat, "recording": id});
    let policy = AgentPolicy {
        transcripts: true,
        ..harness.hub.saved_policy()
    };
    let without = AgentPolicy {
        transcripts: false,
        ..policy.clone()
    };
    harness.hub.set_policy(without.clone());
    let (status, _) = command(&harness, "recording/get", asked(ALLOWED_CHAT, "r1")).await;
    assert_eq!(status, 403);

    harness.hub.set_policy(policy);
    let (status, answer) = command(&harness, "recording/get", asked(ALLOWED_CHAT, "r1")).await;
    assert_eq!((status, &answer["size"]), (200, &json!(5)), "{answer}");
    let path = std::path::PathBuf::from(answer["path"].as_str().unwrap());
    assert_eq!(std::fs::read(&path).unwrap(), b"video");
    for (chat, id) in [(ALLOWED_CHAT, "r2"), (HIDDEN_CHAT, "r2")] {
        let (status, _) = command(&harness, "recording/get", asked(chat, id)).await;
        assert_eq!(status, 404);
    }

    // The right goes away while it loads: nothing of it stays.
    let hub = harness.hub.clone();
    *harness.during_request.lock().unwrap() = Some(Box::new(move || hub.set_policy(without)));
    let (status, _) = command(&harness, "recording/get", asked(ALLOWED_CHAT, "r1")).await;
    assert_eq!(status, 403);
    assert!(!path.exists());
}

#[tokio::test]
async fn the_command_asks_before_it_deletes_a_recording_of_an_own_meeting() {
    let harness = Harness::start(false).await;
    let organized_by = |organizer: &str, chat: &str, id: &str| {
        let mut event = recording_event(chat, id, Utc::now());
        let mut call: Value = serde_json::from_str(&event.call_event_json.unwrap()).unwrap();
        call["recording"]["organizer_id"] = json!(organizer);
        event.call_event_json = Some(call.to_string());
        event
    };
    store_recordings(
        &harness.store,
        &[
            organized_by("user-me", ALLOWED_CHAT, "mine"),
            organized_by("user-ada", ALLOWED_CHAT, "theirs"),
            recording_event(ALLOWED_CHAT, "nobody", Utc::now()),
            organized_by("user-me", HIDDEN_CHAT, "hidden"),
            organized_by("user-me", CHANNEL, "post"),
        ],
    );
    let asked = |chat: &str, id: &str| json!({"conversation": chat, "recording": id});
    let policy = AgentPolicy {
        meetings: false,
        ..harness.hub.saved_policy()
    };
    harness.hub.set_policy(policy.clone());
    let (status, _) = command(&harness, "recording/delete", asked(ALLOWED_CHAT, "mine")).await;
    assert_eq!(status, 403);

    harness.hub.set_policy(AgentPolicy {
        meetings: true,
        review: false,
        ..policy
    });
    for (chat, id, expected) in [
        (ALLOWED_CHAT, "theirs", 400),
        (ALLOWED_CHAT, "nobody", 400),
        (ALLOWED_CHAT, "unknown", 404),
        (HIDDEN_CHAT, "hidden", 404),
    ] {
        let (status, answer) = command(&harness, "recording/delete", asked(chat, id)).await;
        assert_eq!(status, expected, "{id}: {answer}");
    }
    assert!(harness.hub.pending_changes().is_empty());

    // It waits also when the review of messages is off.
    for (chat, id, waits_in) in [(ALLOWED_CHAT, "mine", ALLOWED_CHAT), (CHANNEL, "post", "")] {
        let (status, answer) = command(&harness, "recording/delete", asked(chat, id)).await;
        assert_eq!((status, &answer["state"]), (200, &json!("pending")));
        let waiting = harness.hub.pending_changes().pop().unwrap();
        assert_eq!(waiting.conversation_id, waits_in);
        assert_eq!(waiting.change.is_personal(), chat == CHANNEL);
        let mut policy = harness.hub.policy();
        assert!(policy.can_change(&waiting.change, waits_in));
        policy.copy_blocked.insert(chat.to_owned());
        assert!(!policy.can_change(&waiting.change, waits_in));
        policy.copy_blocked.clear();
        // Only the access to its own kind counts.
        let before = policy.clone();
        (policy.chats, policy.channels) = match chat == CHANNEL {
            true => (Access::All, Access::Selected(BTreeSet::new())),
            false => (Access::Selected(BTreeSet::new()), Access::All),
        };
        assert!(!policy.can_change(&waiting.change, waits_in));
        policy = before;
        policy.meetings = false;
        assert!(!policy.can_change(&waiting.change, waits_in));
        assert!(harness.hub.take_change(&waiting.id).is_some());
    }
}

#[tokio::test]
async fn the_command_translates_messages_it_may_read() {
    let harness = Harness::start(false).await;
    let gone = MessageRecord {
        deleted: true,
        ..own_message("gone")
    };
    harness
        .store
        .upsert_messages(&[own_message("mine"), gone])
        .unwrap();
    let asked = json!({"conversation": ALLOWED_CHAT, "message": "mine", "language": "fr"});
    let (status, answer) = command(&harness, "message/translate", asked).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        (&answer["language"], &answer["translated"]),
        (&json!("fr"), &json!(true))
    );
    let text = answer["text"].as_str().unwrap();
    assert!(text.contains("est rouge") && !text.contains('<'), "{text}");

    // Nothing to translate: the message as it is.
    let asked = json!({"conversation": ALLOWED_CHAT, "message": "mine"});
    let (_, answer) = command(&harness, "message/translate", asked).await;
    assert_eq!(answer["translated"], json!(false));
    assert_eq!(answer["text"], json!("the build is red"));

    let asked = json!({"conversation": ALLOWED_CHAT, "message": "mine", "language": "xx"});
    let (status, _) = command(&harness, "message/translate", asked).await;
    assert_eq!(status, 400);

    let hidden = harness.store.messages(HIDDEN_CHAT, None, 1).unwrap();
    let hidden = hidden[0].message_id.clone();
    for (conversation, message) in [(ALLOWED_CHAT, "gone"), (HIDDEN_CHAT, hidden.as_str())] {
        let asked = json!({"conversation": conversation, "message": message});
        let (status, answer) = command(&harness, "message/translate", asked).await;
        assert_eq!(status, 404, "{answer}");
    }

    // The access goes while Teams answers.
    let hub = harness.hub.clone();
    *harness.during_request.lock().unwrap() = Some(Box::new(move || {
        hub.set_policy(AgentPolicy {
            chats: Access::Selected(BTreeSet::new()),
            ..hub.saved_policy()
        });
    }));
    let asked = json!({"conversation": ALLOWED_CHAT, "message": "mine", "language": "fr"});
    let (status, answer) = command(&harness, "message/translate", asked).await;
    assert_eq!(status, 404, "{answer}");
}

#[tokio::test]
async fn an_agent_edits_or_deletes_only_the_users_own_messages() {
    let harness = Harness::start(true).await;
    harness
        .store
        .upsert_messages(&[own_message("mine")])
        .unwrap();
    let client = harness.client().await;
    for (tool, arguments) in [
        (
            "edit_message",
            json!({"conversation_id": ALLOWED_CHAT, "message_id": "m1", "text": "changed"}),
        ),
        (
            "delete_message",
            json!({"conversation_id": ALLOWED_CHAT, "message_id": "m1"}),
        ),
    ] {
        let (is_error, text) = call(&client, tool, arguments).await;
        assert!(is_error, "{tool}: {text}");
        assert!(text.contains("own messages"), "{tool}: {text}");
    }
    let cursor = event_cursor(&client).await;
    let (is_error, body) = call(
        &client,
        "edit_message",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": "mine", "text": "the build is green @Ada Example"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert_eq!(json_of(&body)["state"], "pending");
    let pending = harness.hub.pending_reactions(ALLOWED_CHAT);
    let [edit] = pending.as_slice() else {
        panic!("one pending change: {pending:?}")
    };
    let MessageAction::Edit { text, mentions } = &edit.action else {
        panic!("an edit: {:?}", edit.action)
    };
    assert_eq!(text, "the build is green @Ada Example");
    assert_eq!(mentions[0].user_id, "user-ada");

    let (is_error, body) = call(
        &client,
        "delete_message",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": "mine"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let delete_id = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    let pending = harness.hub.pending_reactions(ALLOWED_CHAT);
    assert_eq!(pending.len(), 1, "the delete replaces the edit");
    assert_eq!(pending[0].action, MessageAction::Delete);
    assert!(
        harness
            .hub
            .resolve_reaction(&delete_id, mcp::ReactionOutcome::Accepted)
    );
    let events = next_events(&client, cursor).await;
    let kinds: Vec<(&str, &str)> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| {
            (
                event["action"].as_str().unwrap_or_default(),
                event["outcome"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(kinds, [("edit", "superseded"), ("delete", "accepted")]);
    assert_eq!(events["events"][1]["type"], "message_change_resolved");
}

#[tokio::test]
async fn an_agent_takes_back_only_a_reaction_the_user_has() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (is_error, text) = call(
        &client,
        "remove_reaction",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": "m2", "emoji": "\u{1F44D}"}),
    )
    .await;
    assert!(is_error);
    assert!(text.contains("no such reaction"), "{text}");
    let (is_error, body) = call(
        &client,
        "remove_reaction",
        json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "emoji": "\u{1F44D}"}),
    )
    .await;
    assert!(!is_error, "{body}");
    assert_eq!(
        harness.hub.pending_reactions(ALLOWED_CHAT)[0].action,
        MessageAction::Unreact {
            emoji: "\u{1F44D}".to_owned()
        }
    );
}

#[tokio::test]
async fn wait_for_event_quiet_seconds_batches_messages_using_receipt_time() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, start) = call(
        &client,
        "wait_for_event",
        json!({"types": ["new_message"], "timeout_seconds": 1}),
    )
    .await;
    let cursor = json_of(&start)["next"].as_u64().unwrap();

    let hub = harness.hub.clone();
    let old_server_time = Utc::now() - chrono::Duration::hours(1);
    let wait_started = tokio::time::Instant::now();
    let emitter = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        hub.message_arrived(
            ALLOWED_CHAT,
            "q1",
            false,
            old_server_time,
            Some("Anna".to_owned()),
            "first",
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        hub.message_arrived(
            ALLOWED_CHAT,
            "q2",
            false,
            old_server_time,
            Some("Anna".to_owned()),
            "second",
        );
    });

    let (is_error, body) = call(
        &client,
        "wait_for_event",
        json!({"types": ["new_message"], "timeout_seconds": 5, "since": cursor, "quiet_seconds": 1}),
    )
    .await;
    emitter.await.unwrap();
    let elapsed = wait_started.elapsed();
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["message_id"], "q1");
    assert_eq!(events[1]["message_id"], "q2");
    assert!(body["next"].as_u64().unwrap() > cursor);
    assert!(
        elapsed >= Duration::from_millis(1300),
        "expected quiet wait anchored on receipt time, elapsed={elapsed:?}"
    );
}

#[tokio::test]
async fn wait_for_event_brings_only_the_types_it_was_asked_for() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let cursor = harness.hub.last_seq();
    harness
        .hub
        .message_arrived(ALLOWED_CHAT, "own1", true, Utc::now(), None, "mine");

    let other = json!({"types": ["new_message"], "timeout_seconds": 1, "since": cursor});
    let (_, body) = call(&client, "wait_for_event", other).await;
    assert_eq!(json_of(&body)["events"], json!([]));

    let asked =
        json!({"types": ["new_message", "own_message"], "timeout_seconds": 1, "since": cursor});
    let (_, body) = call(&client, "wait_for_event", asked).await;
    let body = json_of(&body);
    assert_eq!(body["events"][0]["type"], "own_message");
    assert_eq!(body["events"][0]["message_id"], "own1");
}

#[tokio::test]
async fn wait_for_event_without_a_known_type_names_all_types() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    for asked in [
        json!({}),
        json!({"types": []}),
        json!({"types": ["nonsense"]}),
    ] {
        let (is_error, text) = call(&client, "wait_for_event", asked).await;
        assert!(is_error);
        for name in mcp::EventName::ALL.map(mcp::EventName::as_str) {
            assert!(text.contains(name), "{name} is not in {text}");
        }
    }

    let tools = client.list_all_tools().await.unwrap();
    let wait = (tools.iter())
        .find(|tool| tool.name == "wait_for_event")
        .unwrap();
    assert_eq!(wait.input_schema["required"], json!(["types"]));
    let schema = json!(wait.input_schema).to_string();
    let description = wait.description.as_deref().unwrap();
    for name in mcp::EventName::ALL.map(mcp::EventName::as_str) {
        assert!(schema.contains(name), "{name} is not in {schema}");
        assert!(description.contains(name), "{name} is not described");
    }
}

#[tokio::test]
async fn a_result_nobody_waits_for_does_not_end_the_wait_and_comes_beside_the_events() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let write = json!({"conversation_id": ALLOWED_CHAT, "text": "Sounds good"});
    let (_, body) = call(&client, "write_message", write).await;
    let proposal_id = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    assert!(harness.hub.resolve(&proposal_id, Outcome::Discarded));

    let started = tokio::time::Instant::now();
    let asked = json!({"types": ["new_message"], "timeout_seconds": 1});
    let result = call_raw(&client, "wait_for_event", asked.clone()).await;
    assert!(started.elapsed() >= Duration::from_secs(1));
    let texts: Vec<Value> = (result.content.iter())
        .filter_map(|content| content.as_text())
        .map(|text| json_of(&text.text))
        .collect();
    assert_eq!(texts[0]["events"], json!([]));
    assert_eq!(
        texts[1]["your_outcomes"][0]["proposal_id"],
        proposal_id.as_str()
    );

    let result = call_raw(&client, "wait_for_event", asked).await;
    assert_eq!(result.content.len(), 1, "told once");
}

#[tokio::test]
async fn wait_for_event_quiet_seconds_timeout_keeps_cursor() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, start) = call(
        &client,
        "wait_for_event",
        json!({"types": ["new_message"], "timeout_seconds": 1}),
    )
    .await;
    let cursor = json_of(&start)["next"].as_u64().unwrap();

    harness.hub.message_arrived(
        ALLOWED_CHAT,
        "qt1",
        false,
        Utc::now(),
        Some("Anna".to_owned()),
        "waiting",
    );

    let (is_error, body) = call(
        &client,
        "wait_for_event",
        json!({"types": ["new_message"], "timeout_seconds": 1, "since": cursor, "quiet_seconds": 2}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    assert_eq!(body["events"], json!([]));
    assert_eq!(body["next"].as_u64().unwrap(), cursor);

    let (is_error, body) = call(
        &client,
        "wait_for_event",
        json!({"types": ["new_message"], "timeout_seconds": 5, "since": cursor, "quiet_seconds": 2}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    let events = body["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["message_id"], "qt1");
    assert!(body["next"].as_u64().unwrap() > cursor);
}

fn receipt_test_message(
    conversation_id: &str,
    message_id: &str,
    minute: u32,
    html: &str,
) -> MessageRecord {
    MessageRecord {
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        sender_id: Some("user-ada".to_owned()),
        sender_name: Some("Ada Example".to_owned()),
        created_at: Utc.with_ymd_and_hms(2026, 10, 6, 9, minute, 0).unwrap(),
        body_html: html.to_owned(),
        attachments_json: "[]".to_owned(),
        reactions_json: "[]".to_owned(),
        mentions_json: "[]".to_owned(),
        links_json: "[]".to_owned(),
        ..MessageRecord::default()
    }
}

#[tokio::test]
async fn read_messages_names_no_readers_while_the_account_shows_no_receipts() {
    let harness = Harness::start(true).await;
    let own = MessageRecord {
        sender_id: Some("user-me".to_owned()),
        ..receipt_test_message(ALLOWED_CHAT, "my-1", 10, "<p>own</p>")
    };
    harness.store.upsert_messages(&[own]).unwrap();
    harness
        .receipts
        .lock()
        .unwrap()
        .by_message
        .insert("my-1".to_owned(), ReadReceiptInfo::Sent);
    let client = harness.client().await;
    for (hidden, hide_during_refresh, shown, refreshes) in [
        (true, false, false, 0),
        (false, true, false, 1),
        (false, false, true, 1),
    ] {
        {
            let mut receipts = harness.receipts.lock().unwrap();
            receipts.hidden = hidden;
            receipts.hide_during_refresh = hide_during_refresh;
            receipts.refreshes.clear();
        }
        let (is_error, body) = call(
            &client,
            "read_messages",
            json!({"conversation_id": ALLOWED_CHAT}),
        )
        .await;
        assert!(!is_error, "{body}");
        let body = json_of(&body);
        let messages = body["messages"].as_array().unwrap();
        let has_receipt = messages
            .iter()
            .any(|message| message.get("read_receipt").is_some());
        assert_eq!(has_receipt, shown, "{body}");
        assert_eq!(harness.receipts.lock().unwrap().refreshes.len(), refreshes);
    }
}

#[tokio::test]
async fn read_messages_attaches_read_receipt_only_to_newest_own_chat_message() {
    let harness = Harness::start(true).await;
    let own = |id: &str, minute: u32, html: &str| MessageRecord {
        sender_id: Some("user-me".to_owned()),
        sender_name: Some("Me".to_owned()),
        ..receipt_test_message(ALLOWED_CHAT, id, minute, html)
    };
    harness
        .store
        .upsert_messages(&[
            own("my-1", 10, "<p>first own</p>"),
            own("my-2", 11, "<p>second own</p>"),
            receipt_test_message(ALLOWED_CHAT, "other-after", 12, "<p>later reply</p>"),
        ])
        .unwrap();
    {
        let mut receipts = harness.receipts.lock().unwrap();
        receipts
            .by_message
            .insert("my-1".to_owned(), ReadReceiptInfo::Sent);
        receipts.by_message.insert(
            "my-2".to_owned(),
            ReadReceiptInfo::Read {
                readers: vec![ReceiptReaderInfo {
                    name: "Anna".to_owned(),
                    at: "2026-12-25T08:00:00+00:00".to_owned(),
                }],
                total_others: 1,
            },
        );
        // Bogus entry on an incoming message proves read_messages enforces ownership itself.
        receipts
            .by_message
            .insert("other-after".to_owned(), ReadReceiptInfo::Sent);
        receipts
            .by_message
            .insert("t2".to_owned(), ReadReceiptInfo::Sent);
    }
    let client = harness.client().await;

    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    let messages = body["messages"].as_array().unwrap();
    let by_id: HashMap<&str, &Value> = messages
        .iter()
        .map(|message| (message["message_id"].as_str().unwrap(), message))
        .collect();
    assert!(by_id["my-1"].get("read_receipt").is_none());
    assert!(by_id["other-after"].get("read_receipt").is_none());
    assert_eq!(
        by_id["my-2"]["read_receipt"],
        json!({
            "status": "read",
            "readers": [{"name": "Anna", "at": "2026-12-25T08:00:00+00:00"}],
            "total_others": 1,
        })
    );
    assert_eq!(
        harness.receipts.lock().unwrap().refreshes,
        vec![ALLOWED_CHAT.to_owned()]
    );

    // If the newest own message has no receipt, read_messages must not fall back to an older one.
    harness.receipts.lock().unwrap().by_message.remove("my-2");
    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT}),
    )
    .await;
    assert!(!is_error, "{body}");
    for message in json_of(&body)["messages"].as_array().unwrap() {
        assert!(message.get("read_receipt").is_none());
    }
    assert_eq!(harness.receipts.lock().unwrap().refreshes.len(), 2);

    // Paging backwards neither refreshes nor attaches read_receipt.
    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT, "before_message_id": "other-after"}),
    )
    .await;
    assert!(!is_error, "{body}");
    for message in json_of(&body)["messages"].as_array().unwrap() {
        assert!(message.get("read_receipt").is_none());
    }

    // A newest page containing only incoming messages skips refresh_receipts.
    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT, "limit": 1}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    assert_eq!(body["messages"][0]["message_id"], "other-after");
    assert!(body["messages"][0].get("read_receipt").is_none());

    // Channels neither refresh nor attach read_receipt.
    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": CHANNEL}),
    )
    .await;
    assert!(!is_error, "{body}");
    for message in json_of(&body)["messages"].as_array().unwrap() {
        assert!(message.get("read_receipt").is_none());
    }
    assert_eq!(harness.receipts.lock().unwrap().refreshes.len(), 2);

    // recent_messages omits read_receipt even when my-1 (which has a receipt) is returned.
    let (is_error, body) = call(
        &client,
        "recent_messages",
        json!({"since": "2020-01-01T00:00:00Z"}),
    )
    .await;
    assert!(!is_error, "{body}");
    let recent = json_of(&body);
    let recent_messages = recent["messages"].as_array().unwrap();
    assert!(
        recent_messages
            .iter()
            .any(|message| message["message_id"] == "my-1")
    );
    for message in recent_messages {
        assert!(message.get("read_receipt").is_none());
    }
}

#[tokio::test]
async fn read_messages_keeps_cached_receipt_when_refresh_fails() {
    let harness = Harness::start(true).await;
    harness
        .store
        .upsert_messages(&[MessageRecord {
            sender_id: Some("USER-ME".to_owned()),
            sender_name: Some("Me".to_owned()),
            ..receipt_test_message(ALLOWED_CHAT, "my-cached", 10, "<p>cached</p>")
        }])
        .unwrap();
    {
        let mut receipts = harness.receipts.lock().unwrap();
        receipts.fail_refresh = true;
        receipts
            .by_message
            .insert("my-cached".to_owned(), ReadReceiptInfo::Sent);
    }
    let client = harness.client().await;

    let (is_error, body) = call(
        &client,
        "read_messages",
        json!({"conversation_id": ALLOWED_CHAT}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    let own = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["message_id"] == "my-cached")
        .unwrap();
    assert_eq!(own["read_receipt"], json!({"status": "sent"}));
    assert_eq!(
        harness.receipts.lock().unwrap().refreshes,
        vec![ALLOWED_CHAT.to_owned()]
    );
}

/// Plays the app for one draft_new_chat: takes the draft and gives the answer.
fn answer_next_draft(
    harness: &Harness,
    answer: Result<(), String>,
) -> tokio::task::JoinHandle<mcp::NewChatDraft> {
    let hub = harness.hub.clone();
    let mut ui = std::mem::replace(
        &mut *harness.ui.lock().unwrap(),
        tokio::sync::mpsc::unbounded_channel().1,
    );
    tokio::spawn(async move {
        loop {
            if let Some(UiEvent::NewChatDrafted(draft)) = ui.recv().await {
                hub.new_chat_answered(&draft.id, answer);
                return draft;
            }
        }
    })
}

#[tokio::test]
async fn draft_new_chat_offers_the_filled_in_chat_and_sends_nothing() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let app = answer_next_draft(&harness, Ok(()));
    let (error, text) = call(
        &client,
        "draft_new_chat",
        json!({
            "emails": ["Ann@Contoso.com", "bo@fabrikam.com"],
            "topic": "Planning",
            "text": "Hello both",
        }),
    )
    .await;
    assert!(!error, "{text}");
    let result = json_of(&text);
    assert_eq!(result["state"], "pending");
    assert_eq!(result["people"][1]["name"], "Bo External");
    let draft = app.await.unwrap();
    assert_eq!(draft.topic.as_deref(), Some("Planning"));
    assert_eq!(draft.text, "Hello both");
    let ids: Vec<_> = draft
        .people
        .iter()
        .map(|person| person.user_id.as_str())
        .collect();
    assert_eq!(ids, ["user-ann", "user-bo"]);
    assert!(
        harness.hub.pending_reactions(ALLOWED_CHAT).is_empty(),
        "nothing is proposed or sent"
    );
}

#[tokio::test]
async fn draft_new_chat_passes_on_why_the_app_did_not_open_it() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let app = answer_next_draft(
        &harness,
        Err("the user has the New chat screen open: ask them to send or close it first".to_owned()),
    );
    let (error, text) = call(
        &client,
        "draft_new_chat",
        json!({"emails": ["ann@contoso.com"], "text": "Hi"}),
    )
    .await;
    app.await.unwrap();
    assert!(error);
    assert!(text.contains("New chat screen open"), "{text}");
}

#[tokio::test]
async fn draft_new_chat_names_unknown_addresses_and_needs_write() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (error, text) = call(
        &client,
        "draft_new_chat",
        json!({"emails": ["ann@contoso.com", "nobody@example.com"], "text": "Hi"}),
    )
    .await;
    assert!(error);
    assert!(text.contains("nobody@example.com"), "{text}");
    assert!(harness.ui.lock().unwrap().try_recv().is_err());

    let read_only = Harness::start(false).await;
    let client = read_only.client().await;
    let (error, text) = call(
        &client,
        "draft_new_chat",
        json!({"emails": ["ann@contoso.com"], "text": "Hi"}),
    )
    .await;
    assert!(error);
    assert!(text.contains("writing is turned off"), "{text}");
}

#[tokio::test]
async fn the_proxy_host_reaches_mcp_only_and_nothing_like_it_does() {
    let harness = Harness::start(true).await;
    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        allowed_host: Some("teams.example.com".to_owned()),
        ..policy
    });
    let hub = harness.hub.clone();
    let source = Arc::new(FakeSource {
        store: harness.store.clone(),
        older_pages: Default::default(),
        calendar_limit: None,
        files: tempfile::tempdir().unwrap(),
        during_request: Default::default(),
        receipts: Default::default(),
        list_changes: Default::default(),
        team_changes: Default::default(),
        saved_changes: Default::default(),
        detailed: Default::default(),
    });
    let server = mcp::start(hub, source, 0, "proxy-secret".to_owned())
        .await
        .expect("server");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = |path: &str, host: &str, origin: Option<&str>, token: Option<&str>| {
        let mut request = client
            .post(format!("http://127.0.0.1:{}{path}", server.addr.port()))
            .header("Host", host)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let body = if path == "/mcp" {
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "test", "version": "1"},
            }})
        } else {
            json!({})
        };
        request.body(body.to_string()).send()
    };
    let command = format!("{}/app/status", mcp::COMMAND_ROUTE);
    let local = format!("127.0.0.1:{}", server.addr.port());
    let proxy = "teams.example.com";
    let token = Some("proxy-secret");
    for (path, host, origin, token, status) in [
        ("/mcp", proxy, None, token, 200),
        ("/mcp", proxy, Some("https://teams.example.com"), token, 200),
        ("/mcp", &local, None, token, 200),
        (&command, &local, None, token, 200),
        // The command stays on this computer.
        (&command, proxy, None, token, 403),
        ("/mcp", proxy, None, None, 401),
        ("/mcp", proxy, None, Some("wrong"), 401),
        ("/mcp", "teams.example.com.evil.test", None, token, 403),
        ("/mcp", "evil-teams.example.com", None, token, 403),
        ("/mcp", "teams.example.com:8443", None, token, 403),
        ("/mcp", proxy, Some("https://evil.example"), token, 403),
        ("/mcp", proxy, Some("http://teams.example.com"), token, 403),
    ] {
        let answer = request(path, host, origin, token).await.unwrap();
        assert_eq!(answer.status(), status, "{path} {host} {origin:?}");
    }

    server.shutdown().await;
}

#[tokio::test]
async fn the_command_hides_and_shows_only_allowed_teams() {
    let harness = Harness::start(true).await;
    let hide = json!({"team": "team-1", "hidden": true});
    let (status, answer) = command(&harness, "team/set", hide.clone()).await;
    assert_eq!(status, 403, "writing does not cover it: {answer}");
    assert_eq!(answer["error"]["code"], "access_off");

    let policy = harness.hub.saved_policy();
    harness.hub.set_policy(AgentPolicy {
        organize: true,
        ..policy
    });
    harness
        .store
        .upsert_teams(&[TeamRecord {
            id: "team-secret".to_owned(),
            name: "Secret".to_owned(),
        }])
        .unwrap();
    harness
        .store
        .upsert_channels(&[ChannelRecord {
            id: "19:secret@thread.tacv2".to_owned(),
            team_id: "team-secret".to_owned(),
            name: "General".to_owned(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    for team in ["missing", "team-secret"] {
        let (status, answer) =
            command(&harness, "team/set", json!({"team": team, "hidden": true})).await;
        assert_eq!(status, 404, "{team}: {answer}");
    }
    assert!(harness.team_changes.lock().unwrap().is_empty());

    let (status, answer) = command(&harness, "team/set", hide).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer, json!({"id": "team-1", "hidden": true}));

    harness.store.set_team_hidden("team-1", true).unwrap();
    let (status, answer) = command(
        &harness,
        "team/set",
        json!({"team": "team-1", "hidden": false}),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer, json!({"id": "team-1", "hidden": false}));

    assert_eq!(
        *harness.team_changes.lock().unwrap(),
        [("team-1".to_owned(), false), ("team-1".to_owned(), true)]
    );
}

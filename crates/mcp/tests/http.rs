use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeZone, Utc};
use mcp::{
    Access, AgentHub, AgentPolicy, AppSession, BusySlot, CreatedMeeting, EncodedImage, FileInfo,
    FilePicture, ForwardedInfo, ImageInfo, ImageKind, LinkInfo, Meeting, MeetingAttendee,
    MeetingDraft, MeetingOutcome, MentionInfo, MessageAction, MessageExtras, Outcome,
    PersonAvailability, PresenceInfo, QuoteInfo, ReactionInfo, ReadReceiptInfo, ReceiptReaderInfo,
    SavedFile, ServerHandle, SourceError, SourceFuture, TeamsSource, Transcript, TranscriptTurn,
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
    held: Option<HeldCall>,
    older_pages: OlderPages,
    /// The longest calendar interval the fake serves; longer reads fail.
    calendar_limit: Option<chrono::Duration>,
    files: tempfile::TempDir,
    /// Runs once during a file download or presence lookup.
    during_request: DuringRequest,
    receipts: Arc<Mutex<FakeReceipts>>,
}

/// Stops write_message at its first image, or a tool that `reads` at its first message, until the
/// test lets it go, as a slow one would be.
struct HeldCall {
    reads: bool,
    entered: tokio::sync::mpsc::UnboundedSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl FakeSource {
    fn hold(&self, reads: bool) {
        if let Some(held) = self.held.as_ref().filter(|held| held.reads == reads) {
            let _ = held.entered.send(());
            let _ = held.release.lock().unwrap().recv();
        }
    }
}

type DuringRequest = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

impl TeamsSource for FakeSource {
    fn store(&self) -> Result<Arc<Store>, SourceError> {
        Ok(self.store.clone())
    }

    fn me_id(&self) -> Option<String> {
        Some("user-me".to_owned())
    }

    fn presences<'a>(&'a self, people: &'a [String]) -> SourceFuture<'a, Vec<PresenceInfo>> {
        assert_eq!(people, ["user-ada", "user-bob"]);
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
        self.hold(true);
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
            self.hold(true);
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
        // Called from the blocking task that makes the draft.
        self.hold(false);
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
            self.hold(true);
            for id in conversation_ids {
                if id == UNREACHABLE_CHAT {
                    return Err(SourceError::Failed("no network".to_owned()));
                }
                if id == "19:user_other@unq.gbl.spaces"
                    || id == "19:selected_uncached@unq.gbl.spaces"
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
            self.hold(true);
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
            self.hold(true);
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

    fn transcript<'a>(&'a self, meeting_chat_id: &'a str) -> SourceFuture<'a, Transcript> {
        Box::pin(async move {
            self.hold(true);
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
    /// What the server tells the app.
    ui: tokio::sync::mpsc::UnboundedReceiver<mcp::UiEvent>,
    during_request: DuringRequest,
    receipts: Arc<Mutex<FakeReceipts>>,
}

impl Harness {
    async fn start(write: bool) -> Harness {
        Harness::start_with(write, false, false).await
    }

    async fn start_with(write: bool, calendar: bool, transcripts: bool) -> Harness {
        Harness::start_holding(write, calendar, transcripts, None).await
    }

    async fn start_holding(
        write: bool,
        calendar: bool,
        transcripts: bool,
        held: Option<HeldCall>,
    ) -> Harness {
        Harness::start_source(write, calendar, false, transcripts, None, held).await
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
        let limit = calendar_limit;
        Harness::start_source(write, calendar, calendar_details, transcripts, limit, None).await
    }

    async fn start_source(
        write: bool,
        calendar: bool,
        calendar_details: bool,
        transcripts: bool,
        calendar_limit: Option<chrono::Duration>,
        held: Option<HeldCall>,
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
        let (events, ui) = tokio::sync::mpsc::unbounded_channel();
        let hub = AgentHub::new(store.clone(), policy, events);
        let older_pages = OlderPages::default();
        let during_request = DuringRequest::default();
        let receipts = Arc::new(Mutex::new(FakeReceipts::default()));
        let server = mcp::start(
            hub.clone(),
            Arc::new(FakeSource {
                store: store.clone(),
                held,
                older_pages: older_pages.clone(),
                calendar_limit,
                files: tempfile::tempdir().unwrap(),
                during_request: during_request.clone(),
                receipts: receipts.clone(),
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
            ui,
            during_request,
            receipts,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/mcp", self.server.addr)
    }

    async fn client(&self) -> RunningService<rmcp::RoleClient, ClientConfig> {
        self.client_at(self.url(), TOKEN).await
    }

    /// A client of an agent run, with the token that run was given.
    async fn run_client(&self, token: &str) -> RunningService<rmcp::RoleClient, ClientConfig> {
        let url = format!("http://{}{}", self.server.addr, mcp::RUN_PATH);
        self.client_at(url, token).await
    }

    async fn client_at(
        &self,
        url: String,
        token: &str,
    ) -> RunningService<rmcp::RoleClient, ClientConfig> {
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
        );
        ClientConfig::default().serve(transport).await.unwrap()
    }

    async fn discovery_client(&self) -> RunningService<rmcp::RoleClient, ClientConfig> {
        self.discovery_client_at(self.url(), TOKEN).await
    }

    async fn discovery_client_at(
        &self,
        url: String,
        token: &str,
    ) -> RunningService<rmcp::RoleClient, ClientConfig> {
        let transport = StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(url).auth_header(token),
        );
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
            "schedule_wakeup",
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
            "edit_message",
            "find_availability",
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
    let (_, start) = call(&client, "wait_for_event", json!({"timeout_seconds": 1})).await;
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
        json!({"timeout_seconds": 5, "since": cursor}),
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
    let (_, events) = call(&client, "wait_for_event", json!({"timeout_seconds": 1})).await;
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

    let (_, events) = call(&client, "wait_for_event", json!({"timeout_seconds": 5})).await;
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

fn session_of(agent: &str) -> AppSession {
    AppSession {
        agent: Some(agent.to_owned()),
        ..AppSession::default()
    }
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
    for session in ["second", "first"] {
        let (error, body) = call(&global, "schedule_wakeup", args(session, "check")).await;
        assert!(error, "{body}");
        assert!(
            body.contains("If your client has its own scheduling"),
            "{body}"
        );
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
async fn a_wakeup_is_answered_and_its_call_counted_until_the_app_has_saved_it() {
    let mut harness = Harness::start(true).await;
    let wakeable = AppSession {
        can_be_woken: true,
        ..AppSession::default()
    };
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            wakeable,
        )]));
    let token = harness.hub.tokens().for_run("acp", "mine");
    let run = Arc::new(harness.run_client(&token).await);
    let ask = || {
        let run = run.clone();
        let wakeup =
            json!({"session_id": "x", "delay_seconds": 60, "reason": "CI", "prompt": "check"});
        tokio::spawn(async move { call(&run, "schedule_wakeup", wakeup).await })
    };
    let (long, short) = (
        std::time::Duration::from_secs(10),
        std::time::Duration::from_millis(200),
    );
    for saved in [Ok(()), Err("disk full".to_owned())] {
        let asked = ask();
        let event = tokio::time::timeout(long, harness.ui.recv()).await.unwrap();
        let Some(mcp::UiEvent::WakeupRequested(request)) = event else {
            panic!("{event:?}");
        };
        assert_eq!(request.credential, token);
        // The app has not saved it: the run cannot end yet, and its agent waits.
        let mark = harness.hub.take_back(&[]);
        let settled = harness.hub.writes_settled("mine", mark);
        assert!(tokio::time::timeout(short, settled).await.is_err());
        assert!(!asked.is_finished());
        request.answer(saved.clone());
        let (error, body) = tokio::time::timeout(long, asked).await.unwrap().unwrap();
        assert_eq!(error, saved.is_err(), "{body}");
        assert!(
            body.contains(if error { "disk full" } else { "due_at" }),
            "{body}"
        );
        tokio::time::timeout(long, harness.hub.writes_settled("mine", mark))
            .await
            .unwrap();
    }
    // The app goes away while a request waits for it, and is gone for the next one.
    let asked = ask();
    while harness.ui.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    harness.ui.close();
    drop(harness.ui);
    for asked in [asked, ask()] {
        let (error, body) = tokio::time::timeout(long, asked).await.unwrap().unwrap();
        assert!(error && body.contains("nothing is scheduled"), "{body}");
    }
}

#[tokio::test]
async fn a_claimed_session_id_never_borrows_another_runs_window() {
    let harness = Harness::start(true).await;
    let claude = session_of("claude");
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
    // The second run writes once the first run's message is gone; the global token then
    // replaces the second run's.
    let before = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert!(harness.hub.resolve(&before.id, Outcome::Discarded));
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
async fn a_run_token_writes_as_its_own_session_whatever_the_agent_claims() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([
            ("mine".to_owned(), session_of("copilot")),
            ("other".to_owned(), session_of("claude")),
        ]));
    // The other session may write in this chat without review.
    harness.hub.grant_free_writing(
        ALLOWED_CHAT,
        chrono::Utc::now() + chrono::Duration::hours(1),
        Some("session:other".to_owned()),
        None,
        false,
    );
    let token = harness.hub.tokens().for_run("acp", "mine");
    let client = harness.run_client(&token).await;
    let (is_error, text) = call(
        &client,
        "write_message",
        json!({"conversation_id": ALLOWED_CHAT, "text": "Hi", "session_id": "other"}),
    )
    .await;
    assert!(!is_error, "{text}");
    assert!(text.contains("pending"), "the review still applies: {text}");
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(proposal.session_id.as_deref(), Some("mine"));
    assert_eq!(proposal.writer.as_deref(), Some("session:mine"));
    assert_eq!(proposal.agent.as_deref(), Some("copilot"));

    // Once the run ends its token is worth nothing, also on the connection it already has.
    harness.hub.tokens().revoke(&token);
    let after = client
        .call_tool(rmcp::model::CallToolRequestParams::new("list_chats"))
        .await;
    assert!(after.is_err());
}

#[tokio::test]
async fn a_renamed_run_does_not_act_as_a_new_run_under_its_old_id() {
    let harness = Harness::start(true).await;
    let write = |text: &str| json!({"conversation_id": ALLOWED_CHAT, "text": text});
    let old = harness
        .run_client(&harness.hub.tokens().for_run("acp", "a"))
        .await;
    let (is_error, text) = call(&old, "list_chats", json!({})).await;
    assert!(!is_error, "{text}");
    harness.hub.rename_session("a", "b", true);
    // An older run goes on under the id the session left, and has a draft waiting.
    harness.hub.session_token("a");
    let new = harness
        .run_client(&harness.hub.tokens().for_run("acp", "a"))
        .await;
    let (is_error, text) = call(&new, "write_message", write("New")).await;
    assert!(!is_error, "{text}");
    let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(draft.writer.as_deref(), Some("session:a"));

    // The renamed run, on the connection it already had, neither replaces it nor hears of it.
    let (is_error, text) = call(&old, "write_message", write("Old")).await;
    assert!(is_error, "{text}");
    assert!(harness.hub.resolve(&draft.id, Outcome::Discarded));
    for (run, parts) in [(&old, 1), (&new, 2)] {
        // The second part tells what became of the caller's drafts.
        let result = call_raw(run, "list_chats", json!({})).await;
        assert_eq!(result.content.len(), parts, "{result:?}");
    }
    let (is_error, text) = call(&old, "write_message", write("Old")).await;
    assert!(!is_error, "{text}");
    let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(draft.writer.as_deref(), Some("session:b"));
}

#[tokio::test]
async fn a_run_that_has_no_prompt_yet_does_not_take_the_changes_asked_of_its_session() {
    let harness = Harness::start(true).await;
    let write = |text: &str| json!({"conversation_id": ALLOWED_CHAT, "text": text});
    let earlier = harness
        .run_client(&harness.hub.tokens().for_run("acp", "mine"))
        .await;
    let (is_error, text) = call(&earlier, "write_message", write("First")).await;
    assert!(!is_error, "{text}");
    let first = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    let revision = harness.hub.request_revision(&first.id, "shorter").unwrap();

    // The adapter of the run that brings them writes before it has loaded the session.
    let token = harness.hub.tokens().for_run("acp", "mine");
    harness.hub.tokens().hold(&token);
    let next = harness.run_client(&token).await;
    // It can read meanwhile, and is not told of the changes.
    let read = call_raw(&next, "list_chats", json!({})).await;
    assert_eq!(read.is_error, Some(false), "{read:?}");
    assert_eq!(read.content.len(), 1, "{read:?}");
    let early = tokio::spawn(async move { call(&next, "write_message", write("Shorter")).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!early.is_finished());
    assert_eq!(harness.hub.revision(ALLOWED_CHAT), Some(revision));
    // It took up its prompt: the same call answers them.
    harness.hub.prompt_taken(&token);
    let (is_error, text) = early.await.unwrap();
    assert!(!is_error, "{text}");
    assert!(harness.hub.revision(ALLOWED_CHAT).is_none());
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.text, "Shorter");
}

#[tokio::test]
async fn a_run_neither_replaces_nor_withdraws_another_agents_draft() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            session_of("copilot"),
        )]));
    let global = harness.client().await;
    let run = harness
        .run_client(&harness.hub.tokens().for_run("acp", "mine"))
        .await;
    let write = |text: &str| json!({"conversation_id": ALLOWED_CHAT, "text": text});
    let (is_error, body) = call(&global, "write_message", write("First")).await;
    assert!(!is_error, "{body}");
    let first = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();

    let (is_error, text) = call(&run, "write_message", write("Mine instead")).await;
    assert!(is_error, "{text}");
    assert!(text.contains("another agent's draft"), "{text}");
    assert_eq!(
        harness.hub.pending_proposal(ALLOWED_CHAT),
        Some(first.clone())
    );

    // Nor the changes the user asked the first writer for.
    let revision = harness.hub.request_revision(&first.id, "shorter").unwrap();
    let (is_error, text) = call(&run, "write_message", write("Mine instead")).await;
    assert!(is_error, "{text}");
    assert_eq!(harness.hub.revision(ALLOWED_CHAT), Some(revision));
    assert!(harness.store.pending_agent_proposals().unwrap().is_empty());

    // The first writer answers them; once the user discards that, the run may write.
    let (is_error, body) = call(&global, "write_message", write("Shorter")).await;
    assert!(!is_error, "{body}");
    assert!(harness.hub.revision(ALLOWED_CHAT).is_none());
    let second = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert!(harness.hub.resolve(&second.id, Outcome::Discarded));
    let (is_error, body) = call(&run, "write_message", write("Mine")).await;
    assert!(!is_error, "{body}");
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.writer.as_deref(), Some("session:mine"));

    // The global token is a new writer on each reconnect, so it replaces the run's draft as
    // before, and the run hears that on its next call.
    let (is_error, body) = call(&global, "write_message", write("Mine instead")).await;
    assert!(!is_error, "{body}");
    assert_eq!(
        harness.hub.pending_proposal(ALLOWED_CHAT).unwrap().text,
        "Mine instead"
    );
    let result = call_raw(&run, "list_chats", json!({})).await;
    let outcomes = result
        .content
        .get(1)
        .and_then(|content| content.as_text())
        .map(|text| json_of(&text.text))
        .unwrap();
    let outcome = &outcomes["your_outcomes"][0];
    assert_eq!(outcome["proposal_id"], pending.id.as_str());
    assert_eq!(outcome["outcome"], "superseded");
}

/// An ACP adapter has its token before the app knows a session it can load again, and one that
/// cannot load sessions never gets there.
#[tokio::test]
async fn a_run_writes_as_its_own_session_also_while_the_app_cannot_resume_it() {
    let harness = Harness::start(true).await;
    let global = harness.client().await;
    let token = harness.hub.tokens().for_run("acp", "mine");
    let run = harness.run_client(&token).await;
    let write = |text: &str| json!({"conversation_id": ALLOWED_CHAT, "text": text});
    let react =
        |emoji: &str| json!({"conversation_id": ALLOWED_CHAT, "message_id": "m2", "emoji": emoji});

    // Another agent's draft, reaction and requested changes stay.
    for (tool, arguments) in [
        ("write_message", write("First")),
        ("add_reaction", react("\u{1F44D}")),
    ] {
        let (is_error, body) = call(&global, tool, arguments).await;
        assert!(!is_error, "{body}");
    }
    let first = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    let (is_error, text) = call(&run, "write_message", write("Mine")).await;
    assert!(is_error, "{text}");
    let (is_error, text) = call(&run, "add_reaction", react("\u{2764}")).await;
    assert!(is_error, "{text}");
    let revision = harness.hub.request_revision(&first.id, "shorter").unwrap();
    let (is_error, text) = call(&run, "write_message", write("Mine")).await;
    assert!(is_error, "{text}");
    assert_eq!(harness.hub.revision(ALLOWED_CHAT), Some(revision));

    // Its own draft stays its own, on a new connection too, when the app can resume the session
    // later and when it no longer can.
    harness.hub.dismiss_revision(ALLOWED_CHAT);
    let app_sessions = |ids: &[&str]| {
        harness.hub.set_app_sessions(
            ids.iter()
                .map(|id| ((*id).to_owned(), AppSession::default()))
                .collect(),
        );
    };
    for (text, registered) in [("One", &[][..]), ("Two", &["mine"]), ("Three", &[])] {
        app_sessions(registered);
        let run = harness.run_client(&token).await;
        let (is_error, body) = call(&run, "write_message", write(text)).await;
        assert!(!is_error, "{body}");
        let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
        assert_eq!(pending.text, text);
        assert_eq!(pending.writer.as_deref(), Some("session:mine"));
    }

    // What the user asks for reaches it, but the app does not promise to wake it.
    let own = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    harness.hub.request_revision(&own.id, "warmer").unwrap();
    let (_, body) = call(&run, "wait_for_event", json!({"timeout_seconds": 5})).await;
    assert_eq!(json_of(&body)["events"][0]["feedback"], "warmer", "{body}");
    let (is_error, text) = call(
        &run,
        "schedule_wakeup",
        json!({"session_id": "mine", "delay_seconds": 60, "reason": "CI", "prompt": "check"}),
    )
    .await;
    assert!(is_error, "{text}");
}

#[tokio::test]
async fn a_change_the_prompt_carries_does_not_come_again_with_a_call_of_its_agent() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            session_of("copilot"),
        )]));
    let run = harness
        .run_client(&harness.hub.tokens().for_run("acp", "mine"))
        .await;
    let write = |text: &str| json!({"conversation_id": ALLOWED_CHAT, "text": text});
    let (is_error, body) = call(&run, "write_message", write("First")).await;
    assert!(!is_error, "{body}");
    let first = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    harness.hub.request_revision(&first, "shorter").unwrap();

    // The app continues the session with a prompt that carries the change. No call brings the
    // change a second time, nor does it say that the agent has the prompt: the change stays
    // unseen.
    harness.hub.withhold_carried(2, vec![first.clone()]);
    let result = call_raw(&run, "list_chats", json!({})).await;
    assert_eq!(result.content.len(), 1, "{:?}", result.content);
    let wait = json!({"since": 0, "timeout_seconds": 1});
    let (is_error, body) = call(&run, "wait_for_event", wait).await;
    assert!(!is_error && !body.contains("revision_requested"), "{body}");
    assert!(!harness.hub.revision(ALLOWED_CHAT).unwrap().delivered);

    // The run failed before its agent had the prompt: the change comes with the next call.
    harness.hub.release_carried(2);
    let result = call_raw(&run, "list_chats", json!({})).await;
    let outcomes = result
        .content
        .get(1)
        .and_then(|content| content.as_text())
        .map(|text| json_of(&text.text))
        .unwrap();
    let outcome = &outcomes["your_outcomes"][0];
    assert_eq!(outcome["proposal_id"], first.as_str());
    assert_eq!(outcome["outcome"], "revision_requested");
}

/// When the server last noted a call of `writer`, as the time until which requested changes to
/// its drafts count as heard shows it. A call notes it as it takes what became of its writes.
fn last_noted(hub: &AgentHub, writer: &str) -> Option<std::time::Instant> {
    hub.revision_deadline(&mcp::Revision {
        proposal_id: String::new(),
        conversation_id: ALLOWED_CHAT.to_owned(),
        original_text: String::new(),
        mentions: Vec::new(),
        files: Vec::new(),
        feedback: String::new(),
        agent: None,
        session_id: None,
        writer: Some(writer.to_owned()),
        reply_to_message_id: None,
        subject: None,
        asked_at: Utc::now(),
        delivered: false,
    })
}

#[tokio::test]
async fn a_wait_of_a_run_that_has_ended_leaves_the_requested_change_to_the_next_run() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            session_of("claude"),
        )]));
    let long = std::time::Duration::from_secs(10);
    // A command run writes a draft and waits for what the user makes of it, as it is told to.
    let command = harness.hub.session_token("mine");
    let client = harness.client_with_token(&command).await;
    let write = json!({"conversation_id": ALLOWED_CHAT, "text": "First"});
    let (is_error, body) = call(&client, "write_message", write).await;
    assert!(!is_error, "{body}");
    let proposal_id = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    let noted = last_noted(&harness.hub, "session:mine");
    let wait = CallToolRequestParams::new("wait_for_event")
        .with_arguments(json!({"timeout_seconds": 50}).as_object().cloned().unwrap());
    let waiting = tokio::spawn(async move { client.call_tool(wait).await });
    // The server is in the wait once it noted the call.
    tokio::time::timeout(long, async {
        while last_noted(&harness.hub, "session:mine") == noted {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    // The run's agent ends while the server still waits, and then the user asks for changes.
    harness.hub.take_back(std::slice::from_ref(&command));
    harness
        .hub
        .request_revision(&proposal_id, "shorter")
        .unwrap();

    // The wait ends, long before its timeout, without them: it is refused and marks nothing
    // delivered.
    let ended = tokio::time::timeout(long, waiting).await.unwrap().unwrap();
    if let Ok(result) = ended {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = result
            .content
            .first()
            .and_then(|content| content.as_text())
            .map(|text| text.text.clone())
            .unwrap_or_default();
        assert!(text.contains("no longer valid"), "{text}");
    }
    assert!(!harness.hub.revision(ALLOWED_CHAT).unwrap().delivered);

    // The next run of the session gets a token of its own, and its first call brings them.
    let next = harness.hub.session_token("mine");
    assert_ne!(next, command);
    let next_client = harness.client_with_token(&next).await;
    let result = call_raw(&next_client, "list_chats", json!({})).await;
    let outcomes = result
        .content
        .get(1)
        .and_then(|content| content.as_text())
        .map(|text| json_of(&text.text))
        .unwrap();
    let outcome = &outcomes["your_outcomes"][0];
    assert_eq!(outcome["proposal_id"], proposal_id.as_str());
    assert_eq!(outcome["outcome"], "revision_requested");
    assert_eq!(outcome["feedback"], "shorter");
    assert!(harness.hub.revision(ALLOWED_CHAT).unwrap().delivered);
}

/// On other threads than the test's: the tool reads on the server's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_tool_read_is_not_sent_once_the_token_of_its_call_is_taken_back() {
    let long = std::time::Duration::from_secs(10);
    // The token of a command's session, of an ACP run, and of an agent of the panel.
    for path in ["/mcp", mcp::RUN_PATH, mcp::READ_ONLY_PATH] {
        for taken_back in [false, true] {
            let (entered, mut reading) = tokio::sync::mpsc::unbounded_channel();
            let (release, released) = std::sync::mpsc::channel();
            let held = HeldCall {
                reads: true,
                entered,
                release: Mutex::new(released),
            };
            let harness = Harness::start_holding(true, false, false, Some(held)).await;
            harness
                .hub
                .set_app_sessions(std::collections::HashMap::from([(
                    "mine".to_owned(),
                    AppSession::default(),
                )]));
            let token = match path {
                mcp::RUN_PATH => harness.hub.tokens().for_run("acp", "mine"),
                mcp::READ_ONLY_PATH => harness.hub.tokens().read_only("acp"),
                _ => harness.hub.session_token("mine"),
            };
            let url = format!("http://{}{path}", harness.server.addr);
            let client = harness.client_at(url, &token).await;
            let read = CallToolRequestParams::new("read_messages").with_arguments(
                json!({"conversation_id": ALLOWED_CHAT})
                    .as_object()
                    .cloned()
                    .unwrap(),
            );
            let call = tokio::spawn(async move { client.call_tool(read).await });
            tokio::time::timeout(long, reading.recv())
                .await
                .unwrap()
                .unwrap();
            if taken_back {
                harness.hub.take_back(std::slice::from_ref(&token));
            }
            // The other messages it reads are not held.
            drop(release);
            if !taken_back {
                let answer = tokio::time::timeout(long, call).await.unwrap().unwrap();
                assert_ne!(answer.unwrap().is_error, Some(true), "{path}");
                continue;
            }
            // The server also ends the connection of an agent's own token, mostly before the answer.
            let wait = match path {
                "/mcp" => long,
                _ => std::time::Duration::from_millis(500),
            };
            match tokio::time::timeout(wait, call).await {
                Ok(answer) => {
                    let error = answer.unwrap().unwrap_err().to_string();
                    assert!(
                        path != "/mcp" || error.contains("no longer valid"),
                        "{error}"
                    );
                }
                Err(_) => assert_ne!(path, "/mcp"),
            }
        }
    }
}

#[tokio::test]
async fn a_write_holds_its_session_until_the_server_has_made_it_also_without_its_caller() {
    let (entered, mut writing) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let held = HeldCall {
        reads: false,
        entered,
        release: Mutex::new(released),
    };
    let harness = Harness::start_holding(true, false, false, Some(held)).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            session_of("copilot"),
        )]));
    let token = harness.hub.tokens().for_run("acp", "mine");
    let run = harness.run_client(&token).await;
    let write = CallToolRequestParams::new("write_message").with_arguments(
        json!({
            "conversation_id": ALLOWED_CHAT,
            "text": "look",
            "images": [image_argument(&PIXEL_PNG, "image/png")],
        })
        .as_object()
        .cloned()
        .unwrap(),
    );
    let call = tokio::spawn(async move { run.call_tool(write).await });
    let long = std::time::Duration::from_secs(10);
    tokio::time::timeout(long, writing.recv())
        .await
        .unwrap()
        .unwrap();

    // The caller gives up on the call and its connection ends while the server makes the draft,
    // as when the call fails in its transport: the server still makes it, so the session is not
    // free yet.
    call.abort();
    let mark = harness.hub.take_back(std::slice::from_ref(&token));
    let short = std::time::Duration::from_millis(200);
    assert!(
        tokio::time::timeout(short, harness.hub.writes_settled("mine", mark))
            .await
            .is_err()
    );
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());
    tokio::time::timeout(long, harness.hub.writes_settled("other", mark))
        .await
        .unwrap();

    // Once it is free, the draft is there.
    release.send(()).unwrap();
    tokio::time::timeout(long, harness.hub.writes_settled("mine", mark))
        .await
        .unwrap();
    let proposal = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(proposal.writer.as_deref(), Some("session:mine"));
    assert_eq!(proposal.images.len(), 1);
}

/// The app never drops a handler, but the work of one that is dropped goes on in its blocking
/// task. Here the server's runtime ends, which drops the handler and leaves that task.
#[test]
fn a_write_holds_its_session_until_it_is_made_also_when_its_handler_is_dropped() {
    let long = std::time::Duration::from_secs(10);
    let (entered, mut writing) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let held = HeldCall {
        reads: false,
        entered,
        release: Mutex::new(released),
    };
    // With one thread, all its tasks have been dropped once `shutdown_background` returns.
    let current_thread = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let server = current_thread();
    let (harness, mark) = server.block_on(async {
        let harness = Harness::start_holding(true, false, false, Some(held)).await;
        let token = harness.hub.tokens().for_run("acp", "mine");
        let run = harness.run_client(&token).await;
        let write = CallToolRequestParams::new("write_message").with_arguments(
            json!({
                "conversation_id": ALLOWED_CHAT,
                "text": "look",
                "images": [image_argument(&PIXEL_PNG, "image/png")],
            })
            .as_object()
            .cloned()
            .unwrap(),
        );
        tokio::spawn(async move { run.call_tool(write).await });
        tokio::time::timeout(long, writing.recv())
            .await
            .unwrap()
            .unwrap();
        let mark = harness.hub.take_back(std::slice::from_ref(&token));
        (harness, mark)
    });

    server.shutdown_background();
    assert!(harness.hub.writes_pending("mine", mark));
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());

    // Once the session is free, the draft is there.
    release.send(()).unwrap();
    current_thread()
        .block_on(async {
            tokio::time::timeout(long, harness.hub.writes_settled("mine", mark)).await
        })
        .unwrap();
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_some());
}

#[tokio::test]
async fn a_write_sent_by_a_run_that_has_ended_does_not_replace_the_next_runs_draft() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            session_of("claude"),
        )]));
    let long = std::time::Duration::from_secs(10);
    let write = |text: &str| {
        CallToolRequestParams::new("write_message").with_arguments(
            json!({"conversation_id": ALLOWED_CHAT, "text": text})
                .as_object()
                .cloned()
                .unwrap(),
        )
    };
    // A command run with the session's token, and an ACP run with its own, both of session
    // `mine`, connected while their agents run.
    let command = harness.hub.session_token("mine");
    let command_client = harness.client_with_token(&command).await;
    let acp = harness.hub.tokens().for_run("acp", "mine");
    let acp_client = harness.run_client(&acp).await;

    // Their agents end: the app takes their tokens back and waits for what the server took up.
    let mark = harness.hub.take_back(&[command.clone(), acp]);
    tokio::time::timeout(long, harness.hub.writes_settled("mine", mark))
        .await
        .unwrap();

    // The next run of the session gets a token of its own and writes its draft.
    let next = harness.hub.session_token("mine");
    assert_ne!(next, command);
    let next_client = harness.client_with_token(&next).await;
    let result = next_client.call_tool(write("Next")).await.unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");

    // A write the ended runs still send is refused, and the draft stays the next run's: the
    // session writer would replace it without asking.
    for client in [&command_client, &acp_client] {
        let late = tokio::time::timeout(long, client.call_tool(write("Late")))
            .await
            .unwrap();
        assert!(late.is_err());
    }
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.text, "Next");
    assert_eq!(pending.writer.as_deref(), Some("session:mine"));
}

/// Reads from `stream` until what came so far holds `done`, or the stream ends.
async fn read_until(stream: &mut TcpStream, done: impl Fn(&str) -> bool) -> String {
    let mut received = String::new();
    let mut buffer = [0; 4096];
    while !done(&received) {
        let read = stream.read(&mut buffer).await.unwrap();
        if read == 0 {
            break;
        }
        received.push_str(&String::from_utf8_lossy(&buffer[..read]));
    }
    received
}

/// A call the server's token check let in, whose handler starts only after its run ended, is
/// refused in `call_with_outcomes` and leaves the next run's draft alone. Its first check refuses
/// it here; that `begin_write` refuses a token taken back between that check and the write is the
/// hub test `a_write_let_in_before_its_run_ended_is_refused_once_its_token_is_taken_back`.
#[tokio::test]
async fn a_write_let_in_before_its_run_ended_does_not_replace_the_next_runs_draft() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([(
            "mine".to_owned(),
            session_of("claude"),
        )]));
    let long = std::time::Duration::from_secs(10);
    // A command run's agent opens its MCP session with the session's token.
    let command = harness.hub.session_token("mine");
    let http = reqwest::Client::new();
    let post = |body: Value, session: Option<&str>| {
        let request = http
            .post(harness.url())
            .header("Authorization", format!("Bearer {command}"))
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .body(body.to_string());
        let request = match session {
            Some(session) => request.header("Mcp-Session-Id", session),
            None => request,
        };
        request.send()
    };
    let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "late-agent", "version": "1.0"},
    }});
    let opened = post(initialize, None).await.unwrap();
    let session = opened.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(opened.text().await.unwrap().contains("\"result\""));
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let ready = post(ready, Some(&session)).await.unwrap();
    assert_eq!(ready.status(), reqwest::StatusCode::ACCEPTED);

    // The agent sends a write and ends. The server lets the request in, as its token is still
    // valid, and the handler waits for the body: `100 Continue` comes only once the token check
    // has passed and the server reads the body.
    let late = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
        "name": "write_message",
        "arguments": {"conversation_id": ALLOWED_CHAT, "text": "Late"},
    }})
    .to_string();
    let mut stream = TcpStream::connect(harness.server.addr).await.unwrap();
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {command}\r\nAccept: application/json, text/event-stream\r\nContent-Type: application/json\r\nMcp-Session-Id: {session}\r\nContent-Length: {}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n",
        harness.server.addr,
        late.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let let_in = tokio::time::timeout(
        long,
        read_until(&mut stream, |text| text.contains("\r\n\r\n")),
    )
    .await
    .unwrap();
    assert!(let_in.starts_with("HTTP/1.1 100"), "{let_in}");

    // The run ends before its call was counted, so nothing holds the session. The next run gets
    // a token of its own and writes its draft.
    let mark = harness.hub.take_back(std::slice::from_ref(&command));
    tokio::time::timeout(long, harness.hub.writes_settled("mine", mark))
        .await
        .unwrap();
    let next = harness.hub.session_token("mine");
    let next_client = harness.client_with_token(&next).await;
    let write = json!({"conversation_id": ALLOWED_CHAT, "text": "Next"});
    let (is_error, body) = call(&next_client, "write_message", write).await;
    assert!(!is_error, "{body}");

    // Only now the handler of the late call starts. It is refused, so the draft stays the next
    // run's: the session's writer would replace it without asking.
    stream.write_all(late.as_bytes()).await.unwrap();
    let answer = tokio::time::timeout(long, read_until(&mut stream, |_| false))
        .await
        .unwrap();
    assert!(answer.contains("no longer valid"), "{answer}");
    let pending = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    assert_eq!(pending.text, "Next");
    assert_eq!(pending.writer.as_deref(), Some("session:mine"));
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
            held: None,
            older_pages: OlderPages::default(),
            calendar_limit: None,
            files: tempfile::tempdir().unwrap(),
            during_request: DuringRequest::default(),
            receipts: Arc::new(Mutex::new(FakeReceipts::default())),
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

#[tokio::test(flavor = "multi_thread")]
async fn get_transcript_returns_nothing_once_its_permission_is_gone() {
    let long = std::time::Duration::from_secs(10);
    let changes: [(fn(&mut AgentPolicy), &str); 2] = [
        (|policy| policy.transcripts = false, "ranscript"),
        (
            |policy| policy.chats = Access::Selected(BTreeSet::new()),
            "not found or not allowed",
        ),
    ];
    for (change, expected) in changes {
        let (entered, mut reading) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel();
        let held = HeldCall {
            reads: true,
            entered,
            release: Mutex::new(released),
        };
        let harness = Harness::start_holding(true, false, true, Some(held)).await;
        let client = harness.client().await;
        let read = tokio::spawn(async move {
            let chat = json!({"meeting_chat_id": MEETING_CHAT});
            call(&client, "get_transcript", chat).await
        });
        tokio::time::timeout(long, reading.recv())
            .await
            .unwrap()
            .unwrap();
        let mut policy = harness.hub.policy();
        change(&mut policy);
        harness.hub.set_policy(policy);
        drop(release);
        let (is_error, text) = tokio::time::timeout(long, read).await.unwrap().unwrap();
        assert!(is_error && text.contains(expected), "{text}");
        assert!(!text.contains("Welcome everyone"), "{text}");
    }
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

#[tokio::test(flavor = "multi_thread")]
async fn get_image_returns_nothing_once_its_chat_is_taken_away() {
    let long = std::time::Duration::from_secs(10);
    let (entered, mut reading) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel();
    let held = HeldCall {
        reads: true,
        entered,
        release: Mutex::new(released),
    };
    let harness = Harness::start_holding(true, false, true, Some(held)).await;
    let client = harness.client().await;
    let read = tokio::spawn(async move {
        let image = json!({"conversation_id": ALLOWED_CHAT, "message_id": RICH_MESSAGE, "image_id": RICH_IMAGE});
        call_raw(&client, "get_image", image).await
    });
    tokio::time::timeout(long, reading.recv())
        .await
        .unwrap()
        .unwrap();
    let mut policy = harness.hub.policy();
    policy.chats = Access::Selected(BTreeSet::new());
    harness.hub.set_policy(policy);
    drop(release);
    let result = tokio::time::timeout(long, read).await.unwrap().unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(result.content.iter().all(|part| part.as_image().is_none()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_taken_back_during_a_read_counts_for_its_result() {
    let long = std::time::Duration::from_secs(10);
    let window = json!({"start": "2026-10-07T08:00:00Z", "end": "2026-10-07T12:00:00Z"});
    let people = json!({"attendees": ["ada@example.com"], "start": "2099-10-07T08:00:00Z", "end": "2099-10-07T12:00:00Z"});
    // The tool, how many of its reads end before the change, the change, and whether it fails.
    type Change = fn(&mut AgentPolicy);
    let cases: [(&str, Value, usize, Change, bool); 5] = [
        (
            "recent_messages",
            json!({"since": "2020-01-01T00:00:00Z"}),
            0,
            |policy| policy.chats = Access::Selected(BTreeSet::new()),
            false,
        ),
        (
            "find_availability",
            people,
            0,
            |policy| policy.meetings = false,
            true,
        ),
        (
            "list_meetings",
            window.clone(),
            1,
            |policy| policy.calendar = false,
            true,
        ),
        (
            "list_meetings",
            window.clone(),
            1,
            |policy| policy.calendar_details = false,
            true,
        ),
        (
            "list_meetings",
            window,
            1,
            |policy| policy.transcripts = false,
            false,
        ),
    ];
    for (tool, arguments, reads_before, change, fails) in cases {
        let (entered, mut reading) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel();
        let held = HeldCall {
            reads: true,
            entered,
            release: Mutex::new(released),
        };
        let harness = Harness::start_holding(true, false, true, Some(held)).await;
        // Newer than what the app has of it, so it is refreshed first.
        let mut chat = harness.store.chat(ALLOWED_CHAT).unwrap().unwrap();
        chat.last_message_at = Some(Utc::now());
        harness.store.upsert_chats(&[chat]).unwrap();
        let mut policy = harness.hub.policy();
        policy.calendar = true;
        policy.calendar_details = true;
        policy.transcripts = true;
        policy.meetings = true;
        harness.hub.set_policy(policy.clone());
        let client = harness.client().await;
        let read = tokio::spawn(async move { call(&client, tool, arguments).await });
        for _ in 0..reads_before {
            tokio::time::timeout(long, reading.recv())
                .await
                .unwrap()
                .unwrap();
            release.send(()).unwrap();
        }
        tokio::time::timeout(long, reading.recv())
            .await
            .unwrap()
            .unwrap();
        change(&mut policy);
        harness.hub.set_policy(policy);
        drop(release);
        let (is_error, text) = tokio::time::timeout(long, read).await.unwrap().unwrap();
        assert_eq!(is_error, fails, "{tool}: {text}");
        if tool == "recent_messages" {
            assert!(!text.contains(ALLOWED_CHAT), "{text}");
        } else if !fails {
            let listed = json_of(&text);
            let listed = listed["meetings"].as_array().unwrap();
            assert!(!listed.is_empty());
            let unchecked = |meeting: &Value| meeting["has_transcript"].is_null();
            assert!(listed.iter().all(unchecked), "{text}");
        }
    }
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
    // The tokens of single agents do not open it: a command would escape what binds their run.
    for token in [
        String::new(),
        harness.hub.session_token("cli-run"),
        harness.hub.tokens().for_run("acp", "acp-run"),
        harness.hub.tokens().read_only("panel"),
    ] {
        let response = reqwest::Client::new()
            .post(format!(
                "http://{}{}/app/status",
                harness.server.addr,
                mcp::COMMAND_ROUTE
            ))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401);
    }
    let (status, answer) = command(&harness, "app/status", json!({})).await;
    assert_eq!((status, &answer["connected"]), (200, &json!(true)));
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
    let (_, first) = command(&harness, "event/wait", json!({"timeout_seconds": 0})).await;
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
    assert_eq!(other["since"], seen["since"]);
    let asked = watch(json!([]), json!([HIDDEN_CHAT]));
    assert_eq!(command(&harness, "event/wait", asked).await.0, 404);
    let asked = watch(json!(["nonsense"]), json!([]));
    assert_eq!(command(&harness, "event/wait", asked).await.0, 400);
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
async fn a_run_token_opens_only_the_tools_the_app_would_approve() {
    let harness = Harness::start(true).await;
    let token = harness.hub.tokens().for_run("acp", "acp-run");
    let client = harness.run_client(&token).await;
    let tools = client.list_all_tools().await.unwrap();
    let mut offered: Vec<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    let mut approved = mcp::PANEL_READ_ONLY_TOOLS.to_vec();
    approved.extend(["write_message", "add_reaction"]);
    approved.extend(["wait_for_event", "schedule_wakeup"]);
    offered.sort();
    approved.sort();
    assert_eq!(offered, approved);
    let told = |client: &RunningService<rmcp::RoleClient, ClientConfig>| {
        let info = client.peer_info().unwrap();
        info.instructions.clone().unwrap_or_default()
    };
    assert!(told(&client).contains("cannot edit or delete messages"));
    assert!(!told(&harness.client().await).contains("cannot edit or delete messages"));
    // Nor does one work that is called without being offered.
    let meeting = CallToolRequestParams::new("create_meeting").with_arguments(Default::default());
    assert!(client.call_tool(meeting).await.is_err());
}

#[tokio::test]
async fn a_run_whose_agent_asks_for_files_attaches_none_by_its_path() {
    let harness = Harness::start(true).await;
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "private").unwrap();
    let by_path = json!({"conversation_id": ALLOWED_CHAT, "files": [{"path": file.path()}]});
    let contents = json!({"name": "notes.md", "data_base64": "YQ=="});
    let by_contents = json!({"conversation_id": ALLOWED_CHAT, "files": [contents]});
    // An ACP agent has a token of its run, any other one that of its session.
    let token = harness.hub.tokens().for_run("acp", "acp-run");
    let client = harness.run_client(&token).await;
    let (error, body) = call(&client, "write_message", by_path.clone()).await;
    assert!(error, "{body}");
    assert!(body.contains("data_base64"), "{body}");
    let picture = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(picture.path(), PIXEL_PNG).unwrap();
    let picture = json!({
        "conversation_id": ALLOWED_CHAT,
        "text": "look",
        "images": [{"path": picture.path()}],
    });
    let (error, body) = call(&client, "write_message", picture).await;
    assert!(error, "{body}");
    assert!(body.contains("mime_type"), "{body}");
    assert!(harness.hub.pending_proposal(ALLOWED_CHAT).is_none());
    let (error, body) = call(&client, "write_message", by_contents).await;
    assert!(!error, "{body}");
    let draft = harness.hub.pending_proposal(ALLOWED_CHAT).unwrap();
    harness.hub.resolve(&draft.id, Outcome::Discarded);

    let other = harness.hub.session_token("cli-run");
    let client = harness.client_with_token(&other).await;
    let (error, body) = call(&client, "write_message", by_path).await;
    assert!(!error, "{body}");
}

#[tokio::test]
async fn a_file_read_from_this_computer_always_waits_for_the_user() {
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
async fn an_image_read_from_this_computer_always_waits_for_the_user() {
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

async fn next_events(
    client: &RunningService<rmcp::RoleClient, ClientConfig>,
    cursor: u64,
) -> Value {
    let (_, events) = call(
        client,
        "wait_for_event",
        json!({"timeout_seconds": 5, "since": cursor}),
    )
    .await;
    json_of(&events)
}

async fn event_cursor(client: &RunningService<rmcp::RoleClient, ClientConfig>) -> u64 {
    let (_, start) = call(client, "wait_for_event", json!({"timeout_seconds": 1})).await;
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
async fn a_pending_reaction_is_replaced_only_by_the_run_that_proposed_it() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([
            ("mine".to_owned(), session_of("claude")),
            ("other".to_owned(), session_of("claude")),
        ]));
    let mine = harness
        .run_client(&harness.hub.tokens().for_run("acp", "mine"))
        .await;
    let other = harness
        .run_client(&harness.hub.tokens().for_run("acp", "other"))
        .await;
    let global = harness.client().await;
    let reaction =
        |emoji: &str| json!({"conversation_id": ALLOWED_CHAT, "message_id": "m2", "emoji": emoji});
    let (is_error, body) = call(&mine, "add_reaction", reaction("\u{1F44D}")).await;
    assert!(!is_error, "{body}");
    let first = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    let (is_error, text) = call(&other, "add_reaction", reaction("\u{2764}")).await;
    assert!(is_error, "{text}");
    assert!(text.contains("another agent"), "{text}");
    let pending = harness.hub.pending_reactions(ALLOWED_CHAT);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, first);
    assert_eq!(pending[0].writer.as_deref(), Some("session:mine"));
    assert_eq!(
        harness.store.pending_agent_reactions().unwrap()[0].id,
        first
    );

    // The run that proposed it may still change its mind.
    let (is_error, body) = call(&mine, "add_reaction", reaction("\u{2764}")).await;
    assert!(!is_error, "{body}");
    let own = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    let pending = harness.hub.pending_reactions(ALLOWED_CHAT);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, own);

    // The global token replaces it as before, and the run hears it was superseded.
    let (is_error, body) = call(&global, "add_reaction", reaction("\u{1F44D}")).await;
    assert!(!is_error, "{body}");
    let pending = harness.hub.pending_reactions(ALLOWED_CHAT);
    assert_eq!(pending.len(), 1);
    assert!(
        pending[0]
            .writer
            .as_deref()
            .is_some_and(|writer| writer.starts_with("connection:")),
        "{pending:?}"
    );
    let outcomes = harness.hub.take_outcomes(&["session:mine".to_owned()]);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].proposal_id, own);
    assert_eq!(outcomes[0].outcome, "superseded");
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
        json!({"timeout_seconds": 1, "since": 0}),
    )
    .await;
    assert!(
        events.contains("meeting_resolved") && events.contains("teams.example/new"),
        "{events}"
    );
    // The same client on a new connection cannot show that the meeting was its own: it learns the
    // decision, not the link. A run of the app learns neither.
    let wait = json!({"timeout_seconds": 1, "since": 0});
    let reconnected = harness.client().await;
    let (_, events) = call(&reconnected, "wait_for_event", wait.clone()).await;
    assert!(
        events.contains("meeting_resolved") && !events.contains("teams.example/new"),
        "{events}"
    );
    let run = harness
        .client_with_token(&harness.hub.session_token("run"))
        .await;
    let (_, events) = call(&run, "wait_for_event", wait).await;
    assert!(!events.contains("meeting_resolved"), "{events}");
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

#[tokio::test]
async fn a_meeting_result_reaches_only_the_run_that_proposed_it() {
    let harness = Harness::start(true).await;
    harness
        .hub
        .set_app_sessions(std::collections::HashMap::from([
            ("mine".to_owned(), AppSession::default()),
            ("other".to_owned(), AppSession::default()),
        ]));
    let mut policy = harness.hub.policy();
    policy.meetings = true;
    harness.hub.set_policy(policy);
    let mine = harness
        .client_with_token(&harness.hub.session_token("mine"))
        .await;
    let other = harness
        .client_with_token(&harness.hub.session_token("other"))
        .await;
    let global = harness.client().await;
    let (is_error, body) = call(
        &mine,
        "create_meeting",
        json!({
            "subject": "Release review",
            "start": "2099-11-20T09:00:00Z",
            "end": "2099-11-20T09:30:00Z",
            "attendees": ["mara@example.com"],
            "description": "Agenda",
        }),
    )
    .await;
    assert!(!is_error, "{body}");
    let proposal_id = json_of(&body)["proposal_id"].as_str().unwrap().to_owned();
    harness.hub.resolve_meeting(
        &proposal_id,
        MeetingOutcome::Created,
        Some("https://teams.example/new".to_owned()),
    );
    let wait = json!({"timeout_seconds": 1, "since": 0});
    for client in [&other, &global] {
        let (_, events) = call(client, "wait_for_event", wait.clone()).await;
        assert!(!events.contains("meeting_resolved"), "{events}");
    }
    let (_, events) = call(&mine, "wait_for_event", wait.clone()).await;
    assert!(
        events.contains("meeting_resolved") && events.contains("teams.example/new"),
        "{events}"
    );
    // A later run of the same session asks on a new connection, before it calls any other tool:
    // with a run token on /mcp-run, or with the session's own credential on /mcp.
    let continued = harness
        .run_client(&harness.hub.tokens().for_run("acp", "mine"))
        .await;
    let reconnected = harness
        .client_with_token(&harness.hub.session_token("mine"))
        .await;
    for client in [&continued, &reconnected] {
        let (_, events) = call(client, "wait_for_event", wait.clone()).await;
        assert!(events.contains("teams.example/new"), "{events}");
    }
    let stranger = harness
        .client_with_token(&harness.hub.session_token("other"))
        .await;
    let (_, events) = call(&stranger, "wait_for_event", wait).await;
    assert!(!events.contains("teams.example/new"), "{events}");
}

#[tokio::test]
async fn the_read_only_endpoint_serves_no_skills_and_no_events() {
    let harness = Harness::start(false).await;
    let token = harness.hub.tokens().read_only("panel");
    let url = format!("http://{}{}", harness.server.addr, mcp::READ_ONLY_PATH);
    let client = harness.client_at(url.clone(), &token).await;
    let capabilities = &client.peer_info().unwrap().capabilities;
    assert!(capabilities.tools.is_some());
    assert!(capabilities.resources.is_none());
    assert!(capabilities.extensions.is_none());
    assert!(client.list_resources(None).await.is_err());
    assert!(client.list_skills(None).await.is_err());
    let skill = GetSkillRequestParams::new("skill://teams-catch-up/SKILL.md");
    assert!(client.get_skill(skill).await.is_err());
    let events = harness.discovery_client_at(url, &token).await;
    for (method, params) in [
        ("events/list", json!({})),
        ("events/poll", json!({"name": "teams.proposal_resolved"})),
    ] {
        let request = ClientRequest::CustomRequest(CustomRequest::new(method, Some(params)));
        let error = events.send_request(request).await.unwrap_err();
        let rmcp::ServiceError::McpError(error) = error else {
            panic!("expected MCP error");
        };
        assert_eq!(error.code, ErrorCode::METHOD_NOT_FOUND, "{method}");
    }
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
    let (_, start) = call(&client, "wait_for_event", json!({"timeout_seconds": 1})).await;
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
        json!({"timeout_seconds": 5, "since": cursor, "quiet_seconds": 1}),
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
async fn wait_for_event_quiet_seconds_timeout_keeps_cursor() {
    let harness = Harness::start(true).await;
    let client = harness.client().await;
    let (_, start) = call(&client, "wait_for_event", json!({"timeout_seconds": 1})).await;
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
        json!({"timeout_seconds": 1, "since": cursor, "quiet_seconds": 2}),
    )
    .await;
    assert!(!is_error, "{body}");
    let body = json_of(&body);
    assert_eq!(body["events"], json!([]));
    assert_eq!(body["next"].as_u64().unwrap(), cursor);

    let (is_error, body) = call(
        &client,
        "wait_for_event",
        json!({"timeout_seconds": 5, "since": cursor, "quiet_seconds": 2}),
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

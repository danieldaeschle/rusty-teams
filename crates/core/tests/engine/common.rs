use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chatsvc::ConversationRef;
use chrono::{DateTime, Duration, TimeZone, Utc};
use graph::{
    Channel, Chat, DriveFolder, LinkAccess, Member, Message, MessageExtras, MessageTarget,
    OutgoingMention, Photo, Presence, Recipient, ShareRole, SharedFile, Team, UploadDestination,
    UploadedFile, User,
};
use serde_json::{Value, json};
use store::{ChannelRecord, Store, TeamRecord};
use teams_core::{
    ChatsPage, DeltaPage, Error, NOTES_CHAT_ID, Remote, RemotePage, Result, SyncConfig, SyncEngine,
    substrate_search,
};

pub(crate) const ME: &str = "user-me";
pub(crate) const CHAT: &str = "19:chat@thread.v2";
pub(crate) const CHANNEL: &str = "19:channel@thread.tacv2";
/// The fake's older-page link of a chat: the messages that arrived before the time after it.
pub(crate) const CHAT_LINK_PREFIX: &str = "chat-before:";
pub(crate) fn base() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 6, 8, 0, 0).unwrap()
}
pub(crate) fn missing_thread() -> Error {
    let body = json!({"errorCode":404, "message":r#"{"subCode":"LocationLookupFailed"}"#});
    chatsvc::Error::Session(session::Error::api(404, "chatsvc", body)).into()
}
pub(crate) fn message(id: u32, minute: i64, body: &str) -> Message {
    serde_json::from_value(json!({
        "id": format!("m{id:04}"),
        "messageType": "message",
        "createdDateTime": (base() + Duration::minutes(minute)).to_rfc3339(),
        "from": {"user": {"id": "user-ada", "displayName": "Ada Example"}},
        "body": {"contentType": "html", "content": body},
    }))
    .unwrap()
}
pub(crate) fn numbered(count: u32) -> Vec<Message> {
    (1..=count)
        .map(|index| message(index, i64::from(index), &format!("<p>n{index}</p>")))
        .collect()
}
pub(crate) fn chat(
    id: &str,
    topic: Option<&str>,
    last_minute: i64,
    read_minute: i64,
    from: &str,
    hidden: bool,
) -> Chat {
    serde_json::from_value(json!({
        "id": id,
        "topic": topic,
        "chatType": if topic.is_some() { "group" } else { "oneOnOne" },
        "lastUpdatedDateTime": (base() + Duration::minutes(last_minute)).to_rfc3339(),
        "members": [
            {"userId": ME, "displayName": "Me Myself"},
            {"userId": "user-ada", "displayName": "Ada Example"}
        ],
        "lastMessagePreview": {"id": "p", "createdDateTime": (base() + Duration::minutes(last_minute)).to_rfc3339(), "from": {"user": {"id": from}}},
        "viewpoint": {"lastMessageReadDateTime": (base() + Duration::minutes(read_minute)).to_rfc3339(), "isHidden": hidden},
    }))
    .unwrap()
}
fn empty_one_on_one(id: &str) -> Chat {
    Chat {
        last_message_preview: None,
        ..chat(id, None, 40, 40, ME, false)
    }
}
pub(crate) fn translated(messages: &[chatsvc::TranslateRequest]) -> Vec<chatsvc::Translation> {
    messages
        .iter()
        .map(|request| chatsvc::Translation {
            message_id: request.message_id.clone(),
            version: None,
            status: chatsvc::TranslationStatus::Done,
            content_html: Some("<p>translated</p>".to_owned()),
            subject: None,
            title: None,
        })
        .collect()
}
pub(crate) type ScheduledCall = (String, String, serde_json::Value, DateTime<Utc>, String);
/// A chat picture as sent: chat id, JPEG.
pub(crate) type SentPicture = (String, Vec<u8>);
#[derive(Default)]
pub(crate) struct Fake {
    pub(crate) chats: Mutex<Vec<Chat>>,
    pub(crate) fetchable_chats: Mutex<Vec<Chat>>,
    pub(crate) single_chat_calls: Mutex<usize>,
    pub(crate) copy_blocked: Mutex<bool>,
    /// Lookup status to answer for a chat id before the fetchable list, such as a generic 403.
    pub(crate) chat_failures: Mutex<HashMap<String, u16>>,
    /// When set, an older chat-list page waits until this is notified.
    pub(crate) pause_older_pages: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub(crate) chat_messages: Mutex<Vec<Message>>,
    pub(crate) lagging_message: Mutex<Option<(usize, Message)>>,
    pub(crate) channel_pages: Mutex<Vec<Vec<Message>>>,
    /// How many items each newest page of a channel or chat was asked for.
    pub(crate) newest_page_sizes: Mutex<Vec<usize>>,
    pub(crate) teams: Mutex<Vec<Team>>,
    /// `/me/joinedTeams` answers with this HTTP status, as Graph does for some guests (403).
    pub(crate) teams_status: Mutex<Option<u16>>,
    pub(crate) failing_team: Mutex<Option<String>>,
    /// The answer of `incomingChannels` for every team.
    pub(crate) incoming: Mutex<Vec<Value>>,
    pub(crate) incoming_fails: Mutex<bool>,
    /// The team whose answer fails alone.
    pub(crate) incoming_fails_for: Mutex<Option<String>>,
    /// The answer of `associatedTeams`; each of these teams has one shared channel.
    pub(crate) associated: Mutex<Vec<Team>>,
    pub(crate) failing_cards: Mutex<bool>,
    pub(crate) chat_calls: Mutex<usize>,
    pub(crate) chat_messages_fail: Mutex<bool>,
    /// Fails the next cancel of a scheduled message.
    pub(crate) fail_cancel_scheduled: Mutex<bool>,
    /// The chat service knows no thread for the chat: its newest page answers HTTP 404
    /// `LocationLookupFailed`.
    pub(crate) chat_thread_missing: Mutex<bool>,
    /// An older-page link the service answers once with HTTP 404, as for an expired link.
    pub(crate) expired_chat_link: Mutex<Option<String>>,
    /// Every older-page link is refused: with this HTTP status, or with 0 as a link the client
    /// no longer follows (`Error::StaleOlderLink`).
    pub(crate) refused_chat_links: Mutex<Option<u16>>,
    /// The older-page link of every chat page read, `None` for the newest page.
    pub(crate) chat_links: Mutex<Vec<Option<String>>>,
    /// Chat pages answered in turn before the pages cut from `chat_messages`.
    pub(crate) chat_pages: Mutex<std::collections::VecDeque<RemotePage>>,
    pub(crate) channel_link_repeats: Mutex<bool>,
    pub(crate) chat_page_calls: Mutex<usize>,
    pub(crate) team_calls: Mutex<usize>,
    pub(crate) team_threads: Mutex<Vec<String>>,
    pub(crate) calls: Mutex<Vec<String>>,
    pub(crate) delta_items: Mutex<Vec<Message>>,
    pub(crate) thread_replies: Mutex<Vec<Message>>,
    /// What the channel feed names as sent to the channel as well; none makes the feed fail.
    pub(crate) feed_shared_replies: Mutex<Option<Vec<String>>>,
    /// The thread state the feed names, read together with the shared replies.
    pub(crate) feed_threads: Mutex<Vec<chatsvc::ThreadState>>,
    /// What `rc_list` answers by channel (a test sets the next answer before each read); a channel
    /// without one is not faked and records nothing.
    pub(crate) rc_lists: Mutex<HashMap<String, chatsvc::RcList>>,
    /// While set, the next `rc_list` waits for it after it was recorded.
    pub(crate) rc_list_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Reading the replies of this root fails with this status.
    pub(crate) failing_replies: Mutex<Option<(String, u16)>>,
    pub(crate) delta_fails: Mutex<bool>,
    /// When set, `channel_delta_at` fails with this HTTP status (e.g., 503/429/410/0).
    pub(crate) delta_error_status: Mutex<Option<u16>>,
    pub(crate) channel_delta_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Holds the next thread read write until it is notified.
    pub(crate) thread_read_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// The store the reply chain write looks into: how many messages `CHANNEL` had then.
    pub(crate) store_probe: Mutex<Option<Arc<Store>>>,
    pub(crate) stored_at_reply_chain_write: Mutex<Vec<usize>>,
    /// While set, a delta read from a link links on to this page and never completes.
    pub(crate) delta_next: Mutex<Option<String>>,
    /// When a chat message or channel post was sent, instead of the fixed time.
    pub(crate) sent_at: Mutex<Option<DateTime<Utc>>>,
    pub(crate) photos: Mutex<HashMap<String, Vec<u8>>>,
    pub(crate) photo_requests: Mutex<Vec<Vec<String>>>,
    pub(crate) presence_answers: Mutex<Vec<Presence>>,
    pub(crate) presence_subscriptions: Mutex<Vec<(String, Vec<String>, bool)>>,
    pub(crate) hosted_requests: Mutex<Vec<String>>,
    pub(crate) external_requests: Mutex<Vec<String>>,
    pub(crate) mentions_sent: Mutex<Vec<Vec<OutgoingMention>>>,
    pub(crate) extras_sent: Mutex<Vec<MessageExtras>>,
    pub(crate) subjects_sent: Mutex<Vec<Option<String>>>,
    pub cross_post_failures: Mutex<chatsvc::cross_posts::FailedChannels>,
    pub(crate) chatsvc_posts: Mutex<Vec<(String, String, String, serde_json::Value)>>,
    pub(crate) folder_requests: Mutex<usize>,
    pub(crate) directory_users: Mutex<Vec<User>>,
    pub(crate) roster_delay: std::time::Duration,
    pub(crate) denied_roster: bool,
    pub(crate) channel_roster: Mutex<Option<Vec<Member>>>,
    pub(crate) user_names: Mutex<HashMap<String, String>>,
    pub(crate) missing_mention_scopes: bool,
    pub(crate) horizons: Mutex<Vec<chatsvc::MemberHorizon>>,
    pub(crate) horizon_calls: Mutex<usize>,
    pub(crate) horizons_fail: Mutex<bool>,
    pub(crate) pause_horizons_at:
        Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) thread_activities: Mutex<Vec<chatsvc::ThreadActivity>>,
    pub(crate) apps: Mutex<Vec<chatsvc::ChatApp>>,
    pub(crate) app_calls: Mutex<usize>,
    pub(crate) user_apps: Mutex<Vec<chatsvc::ChatApp>>,
    pub(crate) user_app_calls: Mutex<usize>,
    pub(crate) user_apps_fail: Mutex<bool>,
    pub(crate) user_apps_delay: Mutex<std::time::Duration>,
    pub(crate) app_bar_pinned: Mutex<Vec<chatsvc::PinnedApp>>,
    pub(crate) personal_apps: Mutex<Vec<chatsvc::PersonalApp>>,
    pub(crate) app_bar_pinned_fail: Mutex<bool>,
    pub(crate) app_bar_pinned_strict_fail: Mutex<bool>,
    pub(crate) saved_app_bar_pinned: Mutex<Vec<Vec<chatsvc::PinnedApp>>>,
    pub(crate) save_app_bar_pinned_fail: Mutex<bool>,
    pub(crate) bot_profiles: Mutex<Vec<chatsvc::BotProfile>>,
    pub(crate) bot_profiles_fail: Mutex<bool>,
    pub(crate) apps_fail: Mutex<bool>,
    pub(crate) apps_delay: Mutex<std::time::Duration>,
    /// Only this chat answers with `apps_delay`; `None` delays every chat.
    pub(crate) apps_slow_chat: Mutex<Option<String>>,
    pub(crate) invokes: Mutex<Vec<chatsvc::InvokeRequest>>,
    pub(crate) invoke_answer: Mutex<Option<chatsvc::InvokeResponse>>,
    pub(crate) extension_answer: Mutex<Option<teams_core::ExtensionAnswer>>,
    pub(crate) muted_states: Mutex<Vec<(String, bool)>>,
    pub(crate) hidden_states: Mutex<Vec<(String, bool)>>,
    /// Chats hidden at a time (chatsvc `hiddenTime`), without the hidden flag.
    pub(crate) timed_hides: Mutex<Vec<(String, i64)>>,
    pub(crate) next_hide_error: Mutex<Option<Error>>,
    pub(crate) next_clear_history_error: Mutex<Option<Error>>,
    /// Chats whose history another client removed, up to a time in milliseconds.
    pub(crate) cleared_histories: Mutex<HashMap<String, i64>>,
    pub(crate) retention: Mutex<HashMap<String, i64>>,
    pub(crate) read_states: Mutex<Vec<(String, chatsvc::ReadHorizon)>>,
    /// Conversations too old for the first page of the states.
    pub(crate) old_states: Mutex<Vec<String>>,
    pub(crate) notes_placeholder: Mutex<bool>,
    pub(crate) chats_fail: Mutex<bool>,
    pub(crate) muted_fails: Mutex<bool>,
    pub(crate) read_horizon_fails: Mutex<bool>,
    /// Holds back the answer to the next read mark.
    pub(crate) read_horizon_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub(crate) link_pages: Mutex<Vec<chatsvc::MessageLinks>>,
    pub(crate) link_page_calls: Mutex<Vec<String>>,
    pub(crate) link_page_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    pub(crate) emotion_page_gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// The page of the chat service that starts at this message.
    pub(crate) emotion_pages: Mutex<HashMap<String, serde_json::Value>>,
    pub(crate) links_put: Mutex<Vec<(String, String)>>,
    pub(crate) link_info_calls: Mutex<usize>,
    pub(crate) translate_calls: Mutex<Vec<String>>,
    pub(crate) scheduled: Mutex<Vec<ScheduledCall>>,
    pub(crate) next_schedule_error: Mutex<Option<Error>>,
    pub(crate) own_status_answer: Mutex<chatsvc::PresenceStatus>,
    pub(crate) availability_puts: Mutex<Vec<Option<chatsvc::ForcedAvailability>>>,
    pub(crate) note_puts: Mutex<Vec<Option<chatsvc::StatusNote>>>,
    pub(crate) window_answer: Mutex<Option<chatsvc::MessageWindow>>,
    pub(crate) window_requests: Mutex<Vec<(String, chatsvc::WindowDirection)>>,
    pub(crate) search_identities: Mutex<Vec<substrate_search::SearchIdentity>>,
    pub(crate) suggested_people: Mutex<Vec<substrate_search::SearchPerson>>,
    pub(crate) omit_member_email: Mutex<bool>,
    pub(crate) delete_status: Mutex<Option<u16>>,
    pub(crate) cloud_file: Mutex<Option<UploadedFile>>,
    pub(crate) activity_feed: Mutex<chatsvc::ActivitySnapshot>,
    pub(crate) activity_feed_calls: Mutex<usize>,
    pub(crate) app_channel_horizon_ms: Mutex<i64>,
    pub(crate) chat_pictures: Mutex<Vec<SentPicture>>,
    pub(crate) allow_paste_internet_image: Mutex<Option<bool>>,
    pub(crate) next_post_error: Mutex<Option<Error>>,
    /// Every `set_read_bookmark` fails while it is set.
    pub(crate) read_bookmark_fails: Mutex<bool>,
    /// The next `set_thread_read` fails with it.
    pub(crate) next_thread_read_error: Mutex<Option<Error>>,
    /// The client message id of each chatsvc post, in order.
    pub(crate) chatsvc_client_ids: Mutex<Vec<Option<String>>>,
    pub(crate) created_one_on_one_id: Mutex<Option<String>>,
    /// Optional `(entered, release)` gates to pause specific async remote calls deterministically.
    pub(crate) pause_newest_chat_fetch:
        Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) pause_channel_delta:
        Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) pause_user_photos:
        Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) pause_activity_feed:
        Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) pause_chats_at: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    pub(crate) pause_channels: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}
impl Fake {
    pub(crate) fn set_chat_messages(&self, messages: Vec<Message>) {
        *self.chat_messages.lock().unwrap() = messages;
    }
}
pub(crate) fn page_of(items: Vec<Message>, next_link: Option<String>) -> Result<RemotePage> {
    Ok(RemotePage {
        items,
        next_link,
        older_unfollowed: false,
        oldest_at: None,
    })
}
pub(crate) struct Handle(pub(crate) Arc<Fake>);
impl std::ops::Deref for Handle {
    type Target = Fake;

    fn deref(&self) -> &Fake {
        &self.0
    }
}
pub(crate) fn describe(target: &MessageTarget) -> String {
    match target {
        MessageTarget::Chat { message_id, .. } => message_id.clone(),
        MessageTarget::Channel {
            message_id,
            root_id,
            ..
        } => format!("channel:{}:{message_id}", root_id.as_deref().unwrap_or("-")),
    }
}
pub(crate) fn unsupported<T>() -> Result<T> {
    Err(Error::Unsupported("not faked"))
}
impl Fake {
    pub(crate) fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    pub(crate) fn sorted_chats(&self) -> Vec<Chat> {
        let mut chats = self.chats.lock().unwrap().clone();
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.last_message_time()));
        chats
    }

    pub(crate) fn chats_from(&self, offset: usize, top: usize) -> ChatsPage {
        *self.chat_page_calls.lock().unwrap() += 1;
        let chats = self.sorted_chats();
        let items: Vec<Chat> = chats.iter().skip(offset).take(top).cloned().collect();
        let next_link =
            (offset + top < chats.len()).then(|| format!("chats:{}:{top}", offset + top));
        let sorted_from = items.first().and_then(|chat| chat.last_change_date_time);
        let sorted_down_to = items.last().and_then(|chat| chat.last_change_date_time);
        ChatsPage {
            items,
            next_link,
            sorted_from,
            sorted_down_to,
        }
    }
}
impl chatsvc::messages::MessageTransport for &Handle {
    async fn send(&self, request: session::Request) -> chatsvc::Result<session::ApiResponse> {
        self.record(format!("{} {}", request.method.as_str(), request.url));
        let (status, body) = match request.method {
            session::Method::Get => (404, json!({})),
            session::Method::Post => {
                assert_eq!(request.url, chatsvc::members::threads_url("emea"));
                let id = self.created_one_on_one_id.lock().unwrap();
                (
                    201,
                    json!({"id": id.as_ref().expect("unexpected thread creation")}),
                )
            }
            _ => panic!("unexpected thread request"),
        };
        Ok(session::ApiResponse {
            status,
            body,
            retry_after: None,
        })
    }
}

pub(crate) fn drive_folder(id: &str, drive_id: &str, name: &str) -> graph::DriveEntry {
    serde_json::from_value(json!({
        "id": id, "name": name, "webUrl": format!("https://contoso.sharepoint.com/{id}"),
        "parentReference": {"driveId": drive_id}, "folder": {"childCount": 3},
    }))
    .unwrap()
}

impl Remote for Handle {
    async fn list_children(&self, folder: &graph::DriveFolder) -> Result<Vec<graph::DriveEntry>> {
        Ok(vec![drive_folder("own", &folder.drive_id, "Homework")])
    }

    async fn drive_entry_by_url(&self, web_url: &str) -> Result<graph::DriveEntry> {
        if web_url.ends_with("/Gone") {
            return Err(Error::Unsupported("a folder that is gone"));
        }
        Ok(drive_folder("linked", "drive-2", "root"))
    }

    async fn server_suggestions(
        &self,
        identity: &substrate_search::SearchIdentity,
        _search_session: &substrate_search::SearchSession,
        text: &str,
    ) -> Result<substrate_search::Suggestions> {
        self.search_identities
            .lock()
            .unwrap()
            .push(identity.clone());
        self.record(format!("server_suggestions:{text}"));
        Ok(substrate_search::Suggestions {
            people: self.suggested_people.lock().unwrap().clone(),
            ..Default::default()
        })
    }

    async fn me(&self) -> Result<User> {
        Ok(serde_json::from_value(json!({"id": ME, "displayName": "Me Myself"})).unwrap())
    }

    async fn chats_page(&self, top: usize) -> Result<ChatsPage> {
        Ok(self.chats_from(0, top))
    }

    async fn chats_at(&self, next_link: &str) -> Result<ChatsPage> {
        let gate = self.pause_older_pages.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let gate = self.pause_chats_at.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        if *self.chats_fail.lock().unwrap() {
            return Err(Error::Unsupported("forced failure"));
        }
        let mut parts = next_link.trim_start_matches("chats:").split(':');
        let offset = parts.next().unwrap().parse().unwrap();
        let top = parts.next().unwrap().parse().unwrap();
        Ok(self.chats_from(offset, top))
    }

    async fn chat_copy_blocked(&self, _: &str) -> Result<bool> {
        Ok(*self.copy_blocked.lock().unwrap())
    }

    async fn chat(&self, chat_id: &str) -> Result<Chat> {
        *self.single_chat_calls.lock().unwrap() += 1;
        if let Some(status) = self.chat_failures.lock().unwrap().get(chat_id).copied() {
            return Err(Error::Graph(graph::Error::Session(session::Error::api(
                status,
                chat_id,
                json!({}),
            ))));
        }
        if self
            .team_threads
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == chat_id)
        {
            return Err(Error::UnknownConversation(chat_id.to_owned()));
        }
        if chat_id == NOTES_CHAT_ID {
            return Err(Error::Graph(graph::Error::Session(session::Error::api(
                400,
                chat_id,
                json!({"error": {"code": "BadRequest", "message": "Resource is not a ChatThread"}}),
            ))));
        }
        let found = self
            .fetchable_chats
            .lock()
            .unwrap()
            .iter()
            .find(|candidate| candidate.id == chat_id)
            .cloned();
        found.ok_or_else(|| {
            Error::Graph(graph::Error::Session(session::Error::api(
                404,
                chat_id,
                json!({}),
            )))
        })
    }

    async fn user_names(&self, user_ids: &[String]) -> HashMap<String, String> {
        self.record(format!("user names {}", user_ids.join(",")));
        self.user_names.lock().unwrap().clone()
    }

    async fn channel_roster(&self, channel_id: &str) -> Result<Vec<Member>> {
        self.record(format!("full roster {channel_id}"));
        Ok(vec![
            serde_json::from_value(json!({"userId":ME,"displayName":"Me Myself"})).unwrap(),
            serde_json::from_value(json!({"userId":"quiet","displayName":"Ada Artist"})).unwrap(),
        ])
    }

    async fn chat_members(&self, _chat_id: &str) -> Result<Vec<Member>> {
        let ada = if *self.omit_member_email.lock().unwrap() {
            json!({"userId": "user-ada", "tenantId": "tenant-1", "displayName": "Ada Example"})
        } else {
            json!({
                "userId": "user-ada", "tenantId": "tenant-1", "displayName": "Ada Example",
                "email": "ada@example.com"
            })
        };
        Ok(vec![
            serde_json::from_value(
                json!({"userId": ME, "tenantId": "tenant-1", "displayName": "Me Myself"}),
            )
            .unwrap(),
            serde_json::from_value(ada).unwrap(),
        ])
    }

    async fn my_tenant_id(&self) -> Result<String> {
        Ok("tenant-1".to_owned())
    }

    async fn joined_teams(&self) -> Result<Vec<Team>> {
        *self.team_calls.lock().unwrap() += 1;
        if let Some(status) = *self.teams_status.lock().unwrap() {
            return Err(graph::Error::Session(session::Error::api(
                status,
                "https://graph.microsoft.com/v1.0/me/joinedTeams",
                json!({"error": {"message": match status {
                    401 => r#"Unauthorized: Additional claims required {"access_token":{"capolids":{"essential":true}}}"#,
                    _ => "Forbidden",
                }}}),
            ))
            .into());
        }
        Ok(self.teams.lock().unwrap().clone())
    }

    async fn channels_for_teams(&self, team_ids: &[String]) -> Result<Vec<Result<Vec<Channel>>>> {
        let gate = self.pause_channels.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        let failing = self.failing_team.lock().unwrap().clone();
        Ok(team_ids
            .iter()
            .map(|team_id| {
                if failing.as_deref() == Some(team_id.as_str()) {
                    return Err(Error::Unsupported("forced failure"));
                }
                let hosts = self.associated.lock().unwrap();
                let (id, name, kind) = if hosts.iter().any(|team| &team.id == team_id) {
                    ("19:hosted@thread.tacv2", "Hosted", "unknownFutureValue")
                } else {
                    (CHANNEL, "General", "standard")
                };
                let channel = json!({"id": id, "displayName": name, "membershipType": kind});
                Ok(vec![serde_json::from_value(channel).unwrap()])
            })
            .collect())
    }

    async fn associated_teams(&self) -> Result<Vec<Team>> {
        Ok(self.associated.lock().unwrap().clone())
    }

    async fn incoming_channels_for_teams(
        &self,
        team_ids: &[String],
    ) -> Result<Vec<Result<Vec<graph::IncomingChannel>>>> {
        if *self.incoming_fails.lock().unwrap() {
            return Err(Error::Unsupported("forced failure"));
        }
        let channels = self.incoming.lock().unwrap().clone();
        Ok(team_ids
            .iter()
            .map(|team_id| {
                if self.incoming_fails_for.lock().unwrap().as_ref() == Some(team_id) {
                    return Err(Error::Unsupported("forced failure"));
                }
                Ok((channels.iter())
                    .map(|channel| serde_json::from_value(channel.clone()).unwrap())
                    .collect())
            })
            .collect())
    }

    async fn chat_messages(
        &self,
        _chat_id: &str,
        older_link: Option<&str>,
        top: usize,
    ) -> Result<RemotePage> {
        if older_link.is_none() {
            self.newest_page_sizes.lock().unwrap().push(top);
            let gate = self.pause_newest_chat_fetch.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                entered.notify_one();
                release.notified().await;
            }
        }
        self.chat_links
            .lock()
            .unwrap()
            .push(older_link.map(str::to_owned));
        let calls = {
            let mut calls = self.chat_calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        let mut lagging = self.lagging_message.lock().unwrap();
        if lagging
            .as_ref()
            .is_some_and(|(visible_from, _)| calls >= *visible_from)
            && let Some((_, message)) = lagging.take()
        {
            self.chat_messages.lock().unwrap().push(message);
        }
        drop(lagging);
        if *self.chat_messages_fail.lock().unwrap() {
            return Err(Error::Unsupported("forced failure"));
        }
        if older_link.is_none() && *self.chat_thread_missing.lock().unwrap() {
            return Err(Error::Graph(graph::Error::Session(session::Error::api(
                404,
                "https://chatsvc.invalid/messages",
                json!({"errorCode": 404, "message": "{\"subCode\":\"LocationLookupFailed\"}"}),
            ))));
        }
        if older_link.is_some()
            && let Some(status) = *self.refused_chat_links.lock().unwrap()
        {
            return Err(match status {
                0 => Error::StaleOlderLink,
                status => Error::Graph(graph::Error::Session(session::Error::api(
                    status,
                    "https://chatsvc.invalid/messages",
                    json!({"errorCode": status}),
                ))),
            });
        }
        {
            let mut expired = self.expired_chat_link.lock().unwrap();
            if older_link.is_some() && expired.as_deref() == older_link {
                *expired = None;
                return Err(Error::Graph(graph::Error::Session(session::Error::api(
                    404,
                    "https://chatsvc.invalid/messages",
                    json!({"errorCode": 404}),
                ))));
            }
        }
        if let Some(page) = self.chat_pages.lock().unwrap().pop_front() {
            return Ok(page);
        }
        // Canned pages above may carry any link; the generated ones carry a time.
        let before = older_link.map(|link| {
            let time = link
                .strip_prefix(CHAT_LINK_PREFIX)
                .expect("a chat page link");
            DateTime::parse_from_rfc3339(time)
                .unwrap()
                .with_timezone(&Utc)
        });
        let mut matching: Vec<Message> = self
            .chat_messages
            .lock()
            .unwrap()
            .iter()
            .filter(|message| {
                before.is_none_or(|before| message.created_date_time.unwrap() < before)
            })
            .cloned()
            .collect();
        matching.sort_by_key(|message| std::cmp::Reverse(message.created_date_time));
        let has_more = matching.len() > top;
        matching.truncate(top);
        let next_link = matching
            .last()
            .and_then(|oldest| oldest.created_date_time)
            .filter(|_| has_more)
            .map(|oldest| format!("{CHAT_LINK_PREFIX}{}", oldest.to_rfc3339()));
        page_of(matching, next_link)
    }

    async fn chat_message_window(
        &self,
        _chat_id: &str,
        anchor_id: &str,
        direction: chatsvc::WindowDirection,
        _page_size: usize,
    ) -> Result<chatsvc::MessageWindow> {
        self.window_requests
            .lock()
            .unwrap()
            .push((anchor_id.to_owned(), direction));
        self.window_answer
            .lock()
            .unwrap()
            .clone()
            .ok_or(Error::Unsupported("no window"))
    }

    async fn chat_messages_by_id(
        &self,
        chat_id: &str,
        message_ids: &[String],
    ) -> Result<Vec<Result<Message>>> {
        let mut messages = Vec::new();
        for message_id in message_ids {
            messages.push(self.chat_message(chat_id, message_id).await);
        }
        Ok(messages)
    }

    async fn chat_message(&self, _chat_id: &str, message_id: &str) -> Result<Message> {
        self.record(format!("chat_message {message_id}"));
        self.chat_messages
            .lock()
            .unwrap()
            .iter()
            .find(|message| message.id == message_id)
            .cloned()
            .ok_or(Error::Unsupported("missing message"))
    }

    async fn channel_messages(
        &self,
        _team_id: &str,
        _channel_id: &str,
        top: usize,
    ) -> Result<RemotePage> {
        self.newest_page_sizes.lock().unwrap().push(top);
        let pages = self.channel_pages.lock().unwrap();
        page_of(
            pages[0].clone(),
            (pages.len() > 1).then(|| "page:1".to_owned()),
        )
    }

    async fn channel_messages_at(&self, next_link: &str) -> Result<RemotePage> {
        let index: usize = next_link.trim_start_matches("page:").parse().unwrap();
        let pages = self.channel_pages.lock().unwrap();
        if *self.channel_link_repeats.lock().unwrap() {
            return page_of(pages[index].clone(), Some(next_link.to_owned()));
        }
        page_of(
            pages[index].clone(),
            (pages.len() > index + 1).then(|| format!("page:{}", index + 1)),
        )
    }

    async fn channel_message(
        &self,
        _team_id: &str,
        _channel_id: &str,
        message_id: &str,
    ) -> Result<Message> {
        self.record(format!("channel_message {message_id}"));
        self.channel_pages
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .find(|message| message.id == message_id)
            .cloned()
            .ok_or(Error::Unsupported("missing message"))
    }

    async fn channel_reply(
        &self,
        _team_id: &str,
        _channel_id: &str,
        message_id: &str,
        reply_id: &str,
    ) -> Result<Message> {
        self.record(format!("channel_reply {message_id} {reply_id}"));
        self.channel_pages
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .filter(|root| root.id == message_id)
            .flat_map(|root| root.replies.iter())
            .find(|reply| reply.id == reply_id)
            .cloned()
            .ok_or(Error::Unsupported("missing reply"))
    }

    async fn channel_delta(
        &self,
        _team_id: &str,
        _channel_id: &str,
        modified_after: Option<DateTime<Utc>>,
    ) -> Result<DeltaPage> {
        self.record(format!("channel_delta since={}", modified_after.is_some()));
        let gate = self.channel_delta_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if *self.delta_fails.lock().unwrap() {
            return unsupported();
        }
        Ok(DeltaPage {
            items: self
                .delta_items
                .lock()
                .unwrap()
                .iter()
                .filter(|message| {
                    // Match the Graph filter when a fixture supplies lastModifiedDateTime.
                    match (message.last_modified_date_time, modified_after) {
                        (Some(changed), Some(since)) => changed > since,
                        _ => true,
                    }
                })
                .cloned()
                .collect(),
            next_link: None,
            delta_link: Some("delta:1".to_owned()),
        })
    }

    async fn channel_delta_at(&self, link: &str) -> Result<DeltaPage> {
        let gate = self.pause_channel_delta.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        self.record(format!("channel_delta_at {link}"));
        if let Some(status) = *self.delta_error_status.lock().unwrap() {
            return Err(Error::Graph(graph::Error::Session(session::Error::api(
                status,
                link,
                json!({}),
            ))));
        }
        if *self.delta_fails.lock().unwrap() {
            return unsupported();
        }
        let next_link = self.delta_next.lock().unwrap().clone();
        Ok(DeltaPage {
            items: std::mem::take(&mut *self.delta_items.lock().unwrap()),
            delta_link: next_link.is_none().then(|| "delta:2".to_owned()),
            next_link,
        })
    }

    async fn channel_replies(
        &self,
        _team_id: &str,
        _channel_id: &str,
        root_ids: &[String],
    ) -> Result<Vec<Result<Vec<Message>>>> {
        let replies = self.thread_replies.lock().unwrap().clone();
        let failing = self.failing_replies.lock().unwrap().clone();
        Ok(root_ids
            .iter()
            .map(|root_id| {
                if let Some((_, status)) = failing.as_ref().filter(|(id, _)| id == root_id) {
                    return Err(Error::Graph(graph::Error::Session(session::Error::api(
                        *status,
                        root_id,
                        json!({}),
                    ))));
                }
                Ok(replies
                    .iter()
                    .filter(|reply| reply.reply_to_id.as_deref() == Some(root_id.as_str()))
                    .cloned()
                    .collect())
            })
            .collect())
    }

    async fn send_channel_message(
        &self,
        _team_id: &str,
        _channel_id: &str,
        html: &str,
        subject: Option<&str>,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Message> {
        self.record(format!("post subject={subject:?}"));
        self.mentions_sent.lock().unwrap().push(mentions.to_vec());
        self.extras_sent.lock().unwrap().push(extras.clone());
        let mut sent = message(9001, 501, html);
        if let Some(sent_at) = *self.sent_at.lock().unwrap() {
            sent.created_date_time = Some(sent_at);
        }
        Ok(sent)
    }

    async fn reply_to_channel_message(
        &self,
        _team_id: &str,
        _channel_id: &str,
        message_id: &str,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
    ) -> Result<Message> {
        self.record(format!("reply to {message_id}"));
        self.mentions_sent.lock().unwrap().push(mentions.to_vec());
        self.extras_sent.lock().unwrap().push(extras.clone());
        Ok(message(9002, 502, html))
    }

    async fn find_posted(
        &self,
        conversation_id: &str,
        client_message_id: &str,
    ) -> Result<Option<String>> {
        self.record(format!("find posted {conversation_id} {client_message_id}"));
        let known = client_message_id == "known" && !conversation_id.contains(";messageid=");
        Ok(known.then(|| "77".to_owned()))
    }

    async fn retry_cross_post(&self, id: &str) -> Result<chatsvc::cross_posts::FailedChannels> {
        self.record(format!("retry cross post {id}"));
        Ok(self.cross_post_failures.lock().unwrap().clone())
    }

    async fn repeat_cross_post_edit(
        &self,
        id: &str,
        _channel_id: &str,
        message_id: &str,
    ) -> Result<chatsvc::cross_posts::FailedChannels> {
        self.record(format!("repeat edit {id} {message_id}"));
        Ok(self.cross_post_failures.lock().unwrap().clone())
    }

    async fn cross_post_channels(&self, _id: &str) -> Result<Vec<String>> {
        Ok(vec![
            "19:general@thread.tacv2".into(),
            "19:other@thread.tacv2".into(),
        ])
    }

    async fn delete_cross_post(&self, id: &str) -> Result<chatsvc::cross_posts::FailedChannels> {
        self.record(format!("delete cross post {id}"));
        Ok(self.cross_post_failures.lock().unwrap().clone())
    }

    async fn delete_cross_post_in(&self, id: &str, channel_id: &str, user_id: &str) -> Result<()> {
        self.record(format!(
            "delete cross post {id} in {channel_id} of {user_id}"
        ));
        Ok(())
    }

    async fn create_cross_post(
        &self,
        post: &chatsvc::cross_posts::NewCrossPost<'_>,
    ) -> Result<chatsvc::cross_posts::CrossPost> {
        self.record(format!(
            "cross post {} and {}",
            post.channel_id,
            post.other_channels.join(" ")
        ));
        self.chatsvc_posts.lock().unwrap().push((
            post.channel_id.to_owned(),
            post.html.to_owned(),
            post.display_name.to_owned(),
            post.properties.clone(),
        ));
        Ok(chatsvc::cross_posts::CrossPost {
            id: "cross-1".to_owned(),
            message_id: "1727203440000".to_owned(),
            failed: chatsvc::cross_posts::FailedChannels {
                channel_ids: post.other_channels[1..].to_vec(),
                can_retry: true,
            },
        })
    }

    async fn post_chatsvc_message(
        &self,
        client_message_id: Option<&str>,
        conversation: &chatsvc::ConversationRef,
        html: &str,
        display_name: &str,
        properties: &serde_json::Value,
    ) -> Result<String> {
        self.chatsvc_client_ids
            .lock()
            .unwrap()
            .push(client_message_id.map(str::to_owned));
        let conversation_id = conversation.conversation_id();
        self.record(format!("chatsvc post {conversation_id}"));
        if let Some(error) = self.next_post_error.lock().unwrap().take() {
            return Err(error);
        }
        self.chatsvc_posts.lock().unwrap().push((
            conversation_id,
            html.to_owned(),
            display_name.to_owned(),
            properties.clone(),
        ));
        let sent_at = *self.sent_at.lock().unwrap();
        Ok(sent_at.map_or_else(
            || "1727203440000".to_owned(),
            |sent_at| sent_at.timestamp_millis().to_string(),
        ))
    }

    async fn upload_ams_image(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<chatsvc::ams::AmsImage> {
        self.record(format!(
            "ams upload {conversation_id} {filename} {}",
            bytes.len()
        ));
        Ok(chatsvc::ams::AmsImage {
            object_id: "0-ams".to_owned(),
            url:
                "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-ams/views/imgpsh_fullsize"
                    .to_owned(),
        })
    }

    async fn upload_ams_voice(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<chatsvc::ams::AmsImage> {
        self.record(format!(
            "ams voice {conversation_id} {filename} {}",
            bytes.len()
        ));
        Ok(chatsvc::ams::AmsImage {
            object_id: "0-ams".to_owned(),
            url: "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-ams/views/audio"
                .to_owned(),
        })
    }

    async fn upload_ams_clip(
        &self,
        conversation_id: &str,
        clip: &chatsvc::ams::ClipUpload,
    ) -> Result<chatsvc::ams::AmsImage> {
        self.record(format!("ams clip {conversation_id} {}", clip.video.len()));
        Ok(chatsvc::ams::AmsImage {
            object_id: "0-ams".to_owned(),
            url: "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-ams/views/video"
                .to_owned(),
        })
    }

    async fn set_message_cards(
        &self,
        conversation: &chatsvc::ConversationRef,
        message_id: &str,
        cards: &str,
    ) -> Result<()> {
        self.record(format!(
            "cards {} {message_id} {cards}",
            conversation.conversation_id()
        ));
        if *self.failing_cards.lock().unwrap() {
            return Err(teams_core::Error::Folders("cards refused".to_owned()));
        }
        Ok(())
    }

    async fn set_chat_picture(&self, chat_id: &str, jpeg: &[u8]) -> Result<String> {
        self.record(format!("chat picture {chat_id}"));
        self.chat_pictures
            .lock()
            .unwrap()
            .push((chat_id.to_owned(), jpeg.to_vec()));
        Ok(
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-picture/views/avatar_fullsize"
                .to_owned(),
        )
    }

    async fn remove_chat_picture(&self, chat_id: &str) -> Result<()> {
        self.record(format!("remove chat picture {chat_id}"));
        Ok(())
    }

    async fn remove_chat_member(&self, chat_id: &str, user_id: &str) -> Result<()> {
        self.record(format!("remove member {chat_id} {user_id}"));
        Ok(())
    }

    async fn add_chat_members(
        &self,
        chat_id: &str,
        user_ids: &[String],
        share: chatsvc::HistoryShare,
    ) -> Result<()> {
        self.record(format!(
            "add members {chat_id} {} {share:?}",
            user_ids.join(",")
        ));
        Ok(())
    }

    async fn chat_states(&self) -> Result<Vec<chatsvc::ConversationState>> {
        if *self.muted_fails.lock().unwrap() {
            return Err(Error::Unsupported("forced failure"));
        }
        let muted = self.muted_states.lock().unwrap().clone();
        let hidden = self.hidden_states.lock().unwrap().clone();
        let mut states: Vec<chatsvc::ConversationState> = muted
            .into_iter()
            .map(|(id, muted)| chatsvc::ConversationState {
                id,
                muted,
                hidden: None,
                read: chatsvc::ReadHorizon::default(),
                ..chatsvc::ConversationState::default()
            })
            .collect();
        states.extend(
            hidden
                .into_iter()
                .map(|(id, hidden)| chatsvc::ConversationState {
                    id,
                    muted: false,
                    hidden: Some(hidden),
                    read: chatsvc::ReadHorizon::default(),
                    ..chatsvc::ConversationState::default()
                }),
        );
        let cleared = self.cleared_histories.lock().unwrap().clone();
        states.extend(
            cleared
                .into_iter()
                .map(|(id, cleared_ms)| chatsvc::ConversationState {
                    id,
                    history_cleared_ms: Some(cleared_ms),
                    ..chatsvc::ConversationState::default()
                }),
        );
        let retention = self.retention.lock().unwrap().clone();
        states.extend(
            retention
                .into_iter()
                .map(|(id, until)| chatsvc::ConversationState {
                    id,
                    retained_from_ms: Some(until),
                    ..chatsvc::ConversationState::default()
                }),
        );
        let timed = self.timed_hides.lock().unwrap().clone();
        states.extend(
            timed
                .into_iter()
                .map(|(id, hidden_at_ms)| chatsvc::ConversationState {
                    id,
                    hidden_at_ms: Some(hidden_at_ms),
                    ..chatsvc::ConversationState::default()
                }),
        );
        let read = self.read_states.lock().unwrap().clone();
        states.extend(
            read.into_iter()
                .map(|(id, read)| chatsvc::ConversationState {
                    id,
                    muted: false,
                    hidden: None,
                    read,
                    ..chatsvc::ConversationState::default()
                }),
        );
        if !*self.notes_placeholder.lock().unwrap()
            && !states.iter().any(|state| state.id == NOTES_CHAT_ID)
        {
            states.push(chatsvc::ConversationState {
                id: NOTES_CHAT_ID.to_owned(),
                hidden: Some(true),
                ..chatsvc::ConversationState::default()
            });
        }
        Ok(states)
    }

    async fn recent_chat_states(&self) -> Result<Vec<chatsvc::ConversationState>> {
        let mut states = self.chat_states().await?;
        let old = self.old_states.lock().unwrap().clone();
        states.retain(|state| !old.contains(&state.id));
        Ok(states)
    }

    async fn set_chat_muted(&self, chat_id: &str, muted: bool) -> Result<()> {
        self.record(format!("mute {chat_id} {muted}"));
        Ok(())
    }

    async fn set_read_horizon(&self, conversation_id: &str, horizon: &str) -> Result<()> {
        if *self.read_horizon_fails.lock().unwrap() {
            return Err(Error::Unsupported("forced failure"));
        }
        self.record(format!("read horizon {conversation_id} {horizon}"));
        let gate = self.read_horizon_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        Ok(())
    }

    async fn set_read_bookmark(&self, conversation_id: &str, bookmark: &str) -> Result<()> {
        if *self.read_bookmark_fails.lock().unwrap() {
            return Err(Error::Unsupported("a bookmark that the test refuses"));
        }
        self.record(format!("read bookmark {conversation_id} {bookmark}"));
        Ok(())
    }

    async fn set_chat_hidden_at(&self, chat_id: &str, hidden_at_ms: Option<i64>) -> Result<()> {
        let hidden = hidden_at_ms.map_or("none".to_owned(), |_| "now".to_owned());
        self.record(format!("hidden at {chat_id} {hidden}"));
        self.next_hide_error
            .lock()
            .unwrap()
            .take()
            .map_or(Ok(()), Err)
    }

    async fn clear_chat_history(&self, chat_id: &str, cleared_until_ms: i64) -> Result<()> {
        self.record(format!("clear history {chat_id} {cleared_until_ms}"));
        self.next_clear_history_error
            .lock()
            .unwrap()
            .take()
            .map_or(Ok(()), Err)
    }

    async fn set_channel_notifications(
        &self,
        channel_id: &str,
        notifications: store::ChannelNotifications,
    ) -> Result<()> {
        self.record(format!(
            "channel notifications {channel_id} {} {}",
            notifications.level.key(),
            notifications.include_replies
        ));
        Ok(())
    }

    async fn send_typing(&self, conversation: &ConversationRef) -> Result<()> {
        self.record(format!("typing {}", conversation.conversation_id()));
        Ok(())
    }

    async fn set_reaction(&self, target: &MessageTarget, reaction_type: &str) -> Result<()> {
        self.record(format!("set_reaction {} {reaction_type}", describe(target)));
        Ok(())
    }

    async fn unset_reaction(&self, target: &MessageTarget, reaction_type: &str) -> Result<()> {
        self.record(format!(
            "unset_reaction {} {reaction_type}",
            describe(target)
        ));
        Ok(())
    }

    async fn edit_message(
        &self,
        target: &MessageTarget,
        html: &str,
        mentions: &[OutgoingMention],
        extras: &MessageExtras,
        subject: Option<&str>,
    ) -> Result<chatsvc::cross_posts::FailedChannels> {
        self.record(format!("edit {} {html}", describe(target)));
        self.subjects_sent
            .lock()
            .unwrap()
            .push(subject.map(str::to_owned));
        self.mentions_sent.lock().unwrap().push(mentions.to_vec());
        self.extras_sent.lock().unwrap().push(extras.clone());
        Ok(self.cross_post_failures.lock().unwrap().clone())
    }

    async fn cloud_file_reference(&self, _file: &graph::CloudFile) -> Result<UploadedFile> {
        Ok(self.cloud_file.lock().unwrap().clone().unwrap())
    }

    async fn delete_file(&self, file: &store::DiscardedUpload) -> Result<()> {
        self.record(format!("delete_file {}", file.item_id));
        if let Some(status) = *self.delete_status.lock().unwrap() {
            return Err(graph::Error::Session(session::Error::api(
                status,
                "https://graph.microsoft.com/v1.0/drives/drive/items/item",
                json!({}),
            ))
            .into());
        }
        Ok(())
    }

    async fn soft_delete_message(&self, user_id: &str, target: &MessageTarget) -> Result<()> {
        self.record(format!("soft_delete {user_id} {}", describe(target)));
        Ok(())
    }

    async fn undo_soft_delete_message(&self, user_id: &str, target: &MessageTarget) -> Result<()> {
        self.record(format!("undo_soft_delete {user_id} {}", describe(target)));
        Ok(())
    }

    async fn create_one_on_one(&self, my_user_id: &str, user_id: &str) -> Result<Chat> {
        let id = chatsvc::ThreadMembers::with_transport(self, "emea")
            .one_to_one_id(my_user_id, user_id)
            .await?;
        Ok(empty_one_on_one(&id))
    }

    async fn ensure_one_on_one(&self, my_user_id: &str, user_id: &str) -> Result<Chat> {
        let id = chatsvc::ThreadMembers::with_transport(self, "emea")
            .ensure_one_to_one(my_user_id, user_id)
            .await?;
        Ok(empty_one_on_one(&id))
    }

    async fn create_group(
        &self,
        my_user_id: &str,
        user_ids: &[String],
        topic: Option<&str>,
    ) -> Result<Chat> {
        self.record(format!(
            "group {my_user_id} {} {topic:?}",
            user_ids.join(",")
        ));
        Ok(chat("19:group@thread.v2", topic, 41, 41, ME, false))
    }

    async fn channel_files_folder(&self, team_id: &str, channel_id: &str) -> Result<DriveFolder> {
        *self.folder_requests.lock().unwrap() += 1;
        self.record(format!("files_folder {team_id} {channel_id}"));
        Ok(DriveFolder {
            drive_id: "drive-1".into(),
            item_id: "folder-1".into(),
        })
    }

    async fn upload_file(
        &self,
        destination: &UploadDestination,
        file_name: &str,
        bytes: &[u8],
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        let target = match destination {
            UploadDestination::ChatFiles => "chat-files".to_owned(),
            UploadDestination::Folder(folder) => format!("{}/{}", folder.drive_id, folder.item_id),
        };
        self.record(format!("upload {target} {file_name} {}", bytes.len()));
        progress(50);
        progress(100);
        Ok(UploadedFile {
            drive_id: "drive-1".into(),
            item_id: "item-1".into(),
            name: file_name.to_owned(),
            web_url: "https://files.example/web".into(),
            web_dav_url: Some("https://files.example/dav".into()),
            etag: "\"{GUID-1},2\"".into(),
            home_drive: false,
        })
    }

    async fn resolve_share(&self, open_url: &str) -> Result<SharedFile> {
        self.record(format!("resolve {open_url}"));
        Ok(SharedFile {
            name: "big.bin".into(),
            size: 2 * graph::DOWNLOAD_CHUNK_BYTES + 3,
            download_url: if open_url.contains("short") {
                "https://dl.example/short".into()
            } else if open_url.contains("grown") {
                "https://dl.example/grown".into()
            } else {
                "https://dl.example/big".into()
            },
        })
    }

    async fn library_item_version(
        &self,
        drive_id: &str,
        item_id: &str,
        version_id: &str,
    ) -> Result<teams_core::DriveItemVersion> {
        self.record(format!("resolve version {drive_id}/{item_id} {version_id}"));
        Ok(teams_core::DriveItemVersion {
            id: version_id.into(),
            modified_at: None,
            modified_by: None,
            size: Some(2 * graph::DOWNLOAD_CHUNK_BYTES + 3),
            download_url: Some("https://dl.example/version".into()),
        })
    }

    async fn resolve_drive_item(&self, drive_id: &str, item_id: &str) -> Result<SharedFile> {
        self.record(format!("resolve item {drive_id}/{item_id}"));
        Ok(SharedFile {
            name: "big.bin".into(),
            size: 2 * graph::DOWNLOAD_CHUNK_BYTES + 3,
            download_url: "https://dl.example/fresh".into(),
        })
    }

    async fn download_range(
        &self,
        download_url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<Vec<u8>> {
        let total = 2 * graph::DOWNLOAD_CHUNK_BYTES + 3;
        let shown_end = end.map_or(String::new(), |end| end.to_string());
        self.record(format!("range {download_url} {start}-{shown_end}"));
        let length = match end {
            _ if download_url.contains("short") => 1,
            Some(end) => end - start + 1,
            None if download_url.contains("grown") => total - start + 10,
            None => total - start,
        };
        Ok(vec![7; length as usize])
    }

    async fn share_file(
        &self,
        file: &UploadedFile,
        recipients: &[Recipient],
        role: ShareRole,
    ) -> Result<Option<String>> {
        let recipients: Vec<&str> = recipients
            .iter()
            .map(|recipient| match recipient {
                Recipient::ObjectId(id) | Recipient::Email(id) => id.as_str(),
            })
            .collect();
        let write = match role {
            ShareRole::Read => "",
            ShareRole::Write => " to edit",
        };
        self.record(format!(
            "share {} {}{write}",
            file.item_id,
            recipients.join(",")
        ));
        Ok(file
            .home_drive
            .then(|| "https://files.example/share".to_owned()))
    }

    async fn link_access(&self, url: &str, recipients: &[Recipient]) -> Result<Option<LinkAccess>> {
        self.record(format!("check {url} {}", recipients.len()));
        Ok(Some(LinkAccess {
            someone_lacks: true,
            later_people_lack: true,
            can_invite: true,
        }))
    }

    async fn grant_link(
        &self,
        url: &str,
        recipients: &[Recipient],
        _role: ShareRole,
    ) -> Result<()> {
        self.record(format!("grant {url} {}", recipients.len()));
        Ok(())
    }

    async fn external_image(&self, url: &str) -> Result<Photo> {
        self.external_requests.lock().unwrap().push(url.to_owned());
        self.hosted_content(url).await
    }

    async fn hosted_content(&self, url: &str) -> Result<Photo> {
        self.hosted_requests.lock().unwrap().push(url.to_owned());
        if url.contains("broken") {
            return unsupported();
        }
        if url.ends_with("/views/avatar_fullsize") {
            let mut bytes = Vec::new();
            image::RgbImage::new(4, 4)
                .write_to(
                    &mut std::io::Cursor::new(&mut bytes),
                    image::ImageFormat::Png,
                )
                .unwrap();
            return Ok(Photo {
                bytes,
                content_type: "image/png".to_owned(),
            });
        }
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend([
            0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 40, 0, 0, 0, 20,
        ]);
        Ok(Photo {
            bytes,
            content_type: String::new(),
        })
    }

    async fn allow_paste_internet_image(&self) -> Result<bool> {
        Ok(self
            .allow_paste_internet_image
            .lock()
            .unwrap()
            .unwrap_or(true))
    }

    async fn user_photos(&self, user_ids: &[String]) -> Result<Vec<Result<Option<Photo>>>> {
        let gate = self.pause_user_photos.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        self.photo_requests.lock().unwrap().push(user_ids.to_vec());
        let photos = self.photos.lock().unwrap();
        Ok(user_ids
            .iter()
            .map(|user_id| {
                Ok(photos.get(user_id).map(|bytes| Photo {
                    bytes: bytes.clone(),
                    content_type: "image/jpeg".to_owned(),
                }))
            })
            .collect())
    }

    async fn chat_thread_activities(&self, _chat_id: &str) -> Result<Vec<chatsvc::ThreadActivity>> {
        Ok(self.thread_activities.lock().unwrap().clone())
    }

    async fn consumption_horizons(
        &self,
        _conversation_id: &str,
    ) -> Result<Vec<chatsvc::MemberHorizon>> {
        *self.horizon_calls.lock().unwrap() += 1;
        if *self.horizons_fail.lock().unwrap() {
            return Err(Error::Unsupported("forced failure"));
        }
        let answer = self.horizons.lock().unwrap().clone();
        let gate = self.pause_horizons_at.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        Ok(answer)
    }

    async fn forward_messages(
        &self,
        source_conversation_id: &str,
        target_conversation_id: &str,
        message_ids: &[String],
        comment_html: &str,
    ) -> Result<chatsvc::ForwardResult> {
        self.record(format!(
            "forward {source_conversation_id} {target_conversation_id} {} {comment_html}",
            message_ids.join(",")
        ));
        Ok(chatsvc::ForwardResult {
            thread_id: target_conversation_id.to_owned(),
            message_id: "99".to_owned(),
        })
    }

    async fn set_saved(
        &self,
        conversation_id: &str,
        root_id: &str,
        message_id: &str,
        saved: bool,
    ) -> Result<()> {
        self.record(format!(
            "save {conversation_id} {root_id} {message_id} {saved}"
        ));
        Ok(())
    }

    async fn set_post_followed(
        &self,
        user_id: &str,
        channel_id: &str,
        root_id: &str,
        followed: bool,
    ) -> Result<Option<String>> {
        self.record(format!(
            "follow {user_id} {channel_id} {root_id} {followed}"
        ));
        Ok(None)
    }

    async fn set_thread_read(
        &self,
        channel_id: &str,
        root_id: &str,
        mark: chatsvc::ThreadReadMark,
    ) -> Result<()> {
        if let Some(error) = self.next_thread_read_error.lock().unwrap().take() {
            return Err(error);
        }
        let gate = self.thread_read_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        let mark = match mark {
            chatsvc::ThreadReadMark::Newest(ch) => format!("ch {ch}"),
            chatsvc::ThreadReadMark::NewestAndClearUnread(ch) => format!("ch {ch} chb 0"),
            chatsvc::ThreadReadMark::ClearUnread => "chb 0".to_owned(),
        };
        self.record(format!("thread read {channel_id} {root_id} {mark}"));
        Ok(())
    }

    async fn set_reply_chain_horizon(&self, channel_id: &str, horizon: &str) -> Result<()> {
        let store = self.store_probe.lock().unwrap().clone();
        if let Some(store) = store {
            let stored = store.message_count(channel_id).unwrap_or(0);
            self.stored_at_reply_chain_write
                .lock()
                .unwrap()
                .push(stored);
        }
        self.record(format!("rclch {channel_id} {horizon}"));
        Ok(())
    }

    async fn add_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab: &teams_core::NewTab,
    ) -> Result<Option<String>> {
        self.record(format!("add tab {team_id} {channel_id} {}", tab.name));
        Ok(Some("tab-new".to_owned()))
    }

    async fn rename_channel_tab(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
        name: &str,
    ) -> Result<()> {
        self.record(format!("rename tab {team_id} {channel_id} {tab_id} {name}"));
        Ok(())
    }

    async fn pin_message(&self, chat_id: &str, message_id: &str) -> Result<()> {
        self.record(format!("pin {chat_id} {message_id}"));
        Ok(())
    }

    async fn unpin_message(
        &self,
        chat_id: &str,
        message_id: &str,
        parent_id: Option<&str>,
    ) -> Result<()> {
        self.record(format!("unpin {chat_id} {message_id} {parent_id:?}"));
        Ok(())
    }

    async fn channel_pinned_posts(
        &self,
        team_thread_id: &str,
        channel_id: &str,
    ) -> Result<Vec<chatsvc::PinnedMessage>> {
        self.record(format!("channel pins {team_thread_id} {channel_id}"));
        Ok(vec![chatsvc::PinnedMessage {
            message_id: "30".to_owned(),
            pinned_at: None,
            parent_id: None,
        }])
    }

    async fn set_post_pinned(
        &self,
        team_thread_id: &str,
        channel_id: &str,
        post_id: &str,
        pinned: bool,
    ) -> Result<()> {
        self.record(format!(
            "post pin {team_thread_id} {channel_id} {post_id} {pinned}"
        ));
        Ok(())
    }

    async fn activity_feed(&self) -> Result<chatsvc::ActivitySnapshot> {
        let gate = self.pause_activity_feed.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        *self.activity_feed_calls.lock().unwrap() += 1;
        Ok(self.activity_feed.lock().unwrap().clone())
    }

    async fn mark_activity_read(&self, message_id: &str) -> Result<()> {
        self.record(format!("activity read {message_id}"));
        Ok(())
    }

    async fn mark_activity_unread(&self, message_id: &str) -> Result<()> {
        self.record(format!("activity unread {message_id}"));
        Ok(())
    }

    async fn remove_activity(&self, message_id: &str) -> Result<()> {
        self.record(format!("activity removed {message_id}"));
        Ok(())
    }

    async fn delete_call_log(&self, message_ids: &[String]) -> Result<()> {
        self.record(format!("call deleted {}", message_ids.join(" ")));
        Ok(())
    }

    async fn mark_all_activity_read(&self, _now_ms: i64) -> Result<()> {
        self.record("activity all read".to_owned());
        Ok(())
    }

    async fn app_consumption_horizon(&self) -> Result<chatsvc::AppConsumptionHorizon> {
        Ok(chatsvc::AppConsumptionHorizon {
            channel_ms: *self.app_channel_horizon_ms.lock().unwrap(),
            ..chatsvc::AppConsumptionHorizon::default()
        })
    }

    async fn mark_all_channels_read(&self, now_ms: i64) -> Result<chatsvc::AppConsumptionHorizon> {
        self.record("mark all channels read".to_owned());
        *self.app_channel_horizon_ms.lock().unwrap() = now_ms;
        self.app_consumption_horizon().await
    }

    async fn chat_apps(&self, chat_id: &str) -> Result<Vec<chatsvc::ChatApp>> {
        *self.app_calls.lock().unwrap() += 1;
        let slow = self
            .apps_slow_chat
            .lock()
            .unwrap()
            .as_deref()
            .is_none_or(|slow| slow == chat_id);
        if slow {
            let delay = *self.apps_delay.lock().unwrap();
            tokio::time::sleep(delay).await;
        }
        if *self.apps_fail.lock().unwrap() {
            return Err(teams_core::Error::Unsupported("chat apps"));
        }
        Ok(self.apps.lock().unwrap().clone())
    }

    async fn team_apps(&self, _team_thread_id: &str) -> Result<Vec<chatsvc::ChatApp>> {
        Ok(self.apps.lock().unwrap().clone())
    }

    async fn user_apps(&self) -> Result<Vec<chatsvc::ChatApp>> {
        *self.user_app_calls.lock().unwrap() += 1;
        let delay = *self.user_apps_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        if *self.user_apps_fail.lock().unwrap() {
            return Err(teams_core::Error::Unsupported("user apps"));
        }
        Ok(self.user_apps.lock().unwrap().clone())
    }

    async fn app_bar_pinned(&self) -> Result<Vec<chatsvc::PinnedApp>> {
        if *self.app_bar_pinned_fail.lock().unwrap() {
            return Err(teams_core::Error::Unsupported("app bar pinned apps"));
        }
        Ok(self.app_bar_pinned.lock().unwrap().clone())
    }

    async fn personal_apps(&self) -> Result<(Vec<chatsvc::PersonalApp>, Vec<chatsvc::PinnedApp>)> {
        let apps = self.personal_apps.lock().unwrap().clone();
        Ok((apps, self.app_bar_pinned().await?))
    }

    async fn app_bar_pinned_strict(&self) -> Result<Vec<chatsvc::PinnedApp>> {
        if *self.app_bar_pinned_strict_fail.lock().unwrap() {
            return Err(teams_core::Error::Unsupported("incomplete pinned apps"));
        }
        self.app_bar_pinned().await
    }

    async fn save_app_bar_pinned(&self, apps: &[chatsvc::PinnedApp]) -> Result<()> {
        if *self.save_app_bar_pinned_fail.lock().unwrap() {
            return Err(teams_core::Error::Unsupported("save app bar pinned apps"));
        }
        self.saved_app_bar_pinned
            .lock()
            .unwrap()
            .push(apps.to_vec());
        *self.app_bar_pinned.lock().unwrap() = apps.to_vec();
        Ok(())
    }

    async fn bot_profiles(&self, _bot_ids: &[String]) -> Result<Vec<chatsvc::BotProfile>> {
        if *self.bot_profiles_fail.lock().unwrap() {
            return Err(chatsvc::Error::Session(session::Error::api(
                503,
                "bot_profiles",
                serde_json::Value::Null,
            ))
            .into());
        }
        Ok(self.bot_profiles.lock().unwrap().clone())
    }

    async fn create_scheduled(
        &self,
        inner_thread_id: &str,
        html: &str,
        properties: &serde_json::Value,
        send_at: DateTime<Utc>,
        display_name: &str,
    ) -> Result<chatsvc::ScheduledDraft> {
        self.scheduled.lock().unwrap().push((
            inner_thread_id.to_owned(),
            html.to_owned(),
            properties.clone(),
            send_at,
            display_name.to_owned(),
        ));
        if let Some(error) = self.next_schedule_error.lock().unwrap().take() {
            return Err(error);
        }
        Ok(chatsvc::ScheduledDraft {
            id: "d1".to_owned(),
            client_message_id: "1".to_owned(),
            inner_thread_id: inner_thread_id.to_owned(),
            send_at,
            html: html.to_owned(),
            properties: properties.clone(),
            delivery_state: None,
        })
    }

    async fn cancel_scheduled(&self, draft_id: &str) -> Result<()> {
        self.record(format!("cancel scheduled {draft_id}"));
        if std::mem::take(&mut *self.fail_cancel_scheduled.lock().unwrap()) {
            return Err(Error::Unsupported("scripted cancel failure"));
        }
        Ok(())
    }

    async fn update_scheduled(
        &self,
        draft: &chatsvc::ScheduledDraft,
        html: &str,
        properties: &serde_json::Value,
        display_name: &str,
    ) -> Result<chatsvc::ScheduledDraft> {
        self.scheduled.lock().unwrap().push((
            draft.inner_thread_id.clone(),
            html.to_owned(),
            properties.clone(),
            draft.send_at,
            display_name.to_owned(),
        ));
        Ok(chatsvc::ScheduledDraft {
            html: html.to_owned(),
            properties: properties.clone(),
            ..draft.clone()
        })
    }

    async fn ask_extension(
        &self,
        invoke: chatsvc::InvokeRequest,
    ) -> Result<teams_core::ExtensionAnswer> {
        self.invokes.lock().unwrap().push(invoke);
        let answer = self.extension_answer.lock().unwrap().clone();
        Ok(answer.unwrap_or(teams_core::ExtensionAnswer::Nothing))
    }

    async fn invoke_card(&self, invoke: chatsvc::InvokeRequest) -> Result<chatsvc::InvokeResponse> {
        self.invokes.lock().unwrap().push(invoke);
        Ok(self
            .invoke_answer
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(chatsvc::InvokeResponse::Empty))
    }

    async fn message_links(
        &self,
        conversation: &chatsvc::ConversationRef,
        _page_size: usize,
    ) -> Result<Vec<chatsvc::MessageLinks>> {
        self.link_page_calls
            .lock()
            .unwrap()
            .push(conversation.conversation_id());
        let gate = self.link_page_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        Ok(self.link_pages.lock().unwrap().clone())
    }

    async fn channel_feed(
        &self,
        team_thread_id: &str,
        channel_id: &str,
    ) -> Result<chatsvc::ChannelFeed> {
        self.record(format!("channel_feed {team_thread_id} {channel_id}"));
        match self.feed_shared_replies.lock().unwrap().clone() {
            Some(shared_reply_ids) => Ok(chatsvc::ChannelFeed {
                shared_reply_ids,
                threads: self.feed_threads.lock().unwrap().clone(),
            }),
            None => unsupported(),
        }
    }

    async fn rc_list(&self, channel_id: &str, since_ms: i64) -> Result<chatsvc::RcList> {
        let list = self.rc_lists.lock().unwrap().get(channel_id).cloned();
        match list {
            Some(list) => {
                self.record(format!("rc_list {channel_id} {since_ms}"));
                let gate = self.rc_list_gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                Ok(list)
            }
            None => unsupported(),
        }
    }

    async fn message_emotions(
        &self,
        _conversation: &chatsvc::ConversationRef,
        newest_message_id: &str,
        _page_size: usize,
    ) -> Result<Vec<chatsvc::MessageEmotions>> {
        if let Some(page) = self.emotion_pages.lock().unwrap().get(newest_message_id) {
            return Ok(chatsvc::parse_message_emotions(page));
        }
        let gate = self.emotion_page_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            self.record("message_emotions".to_owned());
            gate.acquire().await.unwrap().forget();
        }
        unsupported()
    }

    async fn set_message_links(&self, target: &MessageTarget, links_json: &str) -> Result<()> {
        self.links_put
            .lock()
            .unwrap()
            .push((describe(target), links_json.to_owned()));
        Ok(())
    }

    async fn translate_chat_messages(
        &self,
        chat_id: &str,
        to_language: &str,
        messages: &[chatsvc::TranslateRequest],
        _trigger: &chatsvc::TranslationTrigger,
    ) -> Result<Vec<chatsvc::Translation>> {
        self.translate_calls
            .lock()
            .unwrap()
            .push(format!("chat {chat_id} {to_language} {}", messages.len()));
        Ok(translated(messages))
    }

    async fn translate_channel_messages(
        &self,
        team_id: &str,
        channel_id: &str,
        root_id: &str,
        to_language: &str,
        messages: &[chatsvc::TranslateRequest],
        _trigger: &chatsvc::TranslationTrigger,
    ) -> Result<Vec<chatsvc::Translation>> {
        self.translate_calls.lock().unwrap().push(format!(
            "channel {team_id} {channel_id} {root_id} {to_language} {}",
            messages.len()
        ));
        Ok(translated(messages))
    }

    async fn link_info(&self, url: &str) -> Result<chatsvc::LinkInfo> {
        *self.link_info_calls.lock().unwrap() += 1;
        Ok(chatsvc::LinkInfo {
            url: url.to_owned(),
            title: Some("Example".into()),
            description: Some("Example page".into()),
            ..chatsvc::LinkInfo::default()
        })
    }

    async fn presences(&self, user_ids: &[String]) -> Result<Vec<Presence>> {
        let answers = self.presence_answers.lock().unwrap();
        Ok(answers
            .iter()
            .filter(|presence| user_ids.contains(&presence.user_id))
            .cloned()
            .collect())
    }

    async fn subscribe_presence(
        &self,
        endpoint_id: &str,
        _trouter_uri: &str,
        user_ids: &[String],
        purge: bool,
    ) -> Result<()> {
        self.presence_subscriptions.lock().unwrap().push((
            endpoint_id.to_owned(),
            user_ids.to_vec(),
            purge,
        ));
        Ok(())
    }

    async fn own_status(&self, _user_id: &str) -> Result<chatsvc::PresenceStatus> {
        Ok(self.own_status_answer.lock().unwrap().clone())
    }

    async fn set_availability(&self, forced: Option<&chatsvc::ForcedAvailability>) -> Result<()> {
        self.availability_puts.lock().unwrap().push(forced.copied());
        Ok(())
    }

    async fn set_status_note(&self, note: Option<&chatsvc::StatusNote>) -> Result<()> {
        self.note_puts.lock().unwrap().push(note.cloned());
        Ok(())
    }

    async fn channel_members(&self, team_id: &str, channel_id: &str) -> Result<Vec<Member>> {
        self.record(format!("roster {team_id} {channel_id}"));
        if !self.roster_delay.is_zero() {
            tokio::time::sleep(self.roster_delay).await;
        }
        if self.missing_mention_scopes {
            return Err(graph::Error::Session(session::Error::LoginRequired(String::new())).into());
        }
        if self.denied_roster {
            return Err(graph::Error::NotAMember.into());
        }
        self.channel_roster.lock().unwrap().clone().ok_or_else(|| {
            graph::Error::Session(session::Error::api(0, "offline", json!({}))).into()
        })
    }

    async fn team_tag_cards(&self, thread: &str) -> Result<Vec<chatsvc::pins::TagCard>> {
        self.record(format!("cards {thread}"));
        Ok(vec![chatsvc::pins::TagCard {
            tag_id: "short".into(),
            tag_name: "Artists".into(),
            member_count: Some(3),
        }])
    }

    async fn team_tags(&self, team_id: &str) -> Result<Vec<graph::Tag>> {
        self.record(format!("tags {team_id}"));
        if self.missing_mention_scopes {
            return Err(graph::Error::Session(session::Error::LoginRequired(String::new())).into());
        }
        Ok(vec![
            serde_json::from_value(json!({"id":"empty", "displayName":"Empty", "memberCount":0}))
                .unwrap(),
            serde_json::from_value(
                json!({"id": "tag-design", "displayName": "Designers", "memberCount": 4}),
            )
            .unwrap(),
        ])
    }

    async fn search_people(&self, query: &str) -> Result<Vec<User>> {
        self.record(format!("search {query}"));
        let configured = self.directory_users.lock().unwrap().clone();
        if !configured.is_empty() {
            return Ok(configured);
        }
        let needle = query.trim().trim_start_matches('@').to_lowercase();
        if !needle.is_empty() && "ada example".contains(&needle) {
            return Ok(vec![
                serde_json::from_value(json!({"id": "user-ada", "displayName": "Ada Example"}))
                    .unwrap(),
            ]);
        }
        Ok(Vec::new())
    }
}
pub(crate) fn engine_with(fake: &Arc<Fake>, config: SyncConfig) -> SyncEngine<Handle> {
    SyncEngine::with_config(
        Handle(fake.clone()),
        Arc::new(Store::open_in_memory().unwrap()),
        config,
    )
}
pub(crate) fn small_pages() -> SyncConfig {
    SyncConfig {
        page_size: 10,
        open_limit: 10,
        ..SyncConfig::default()
    }
}
pub(crate) async fn chat_engine(fake: &Arc<Fake>, config: SyncConfig) -> SyncEngine<Handle> {
    *fake.chats.lock().unwrap() = vec![chat(CHAT, Some("Planning"), 5, 5, ME, false)];
    let engine = engine_with(fake, config);
    engine.refresh_sidebar().await.unwrap();
    engine
}
pub(crate) fn store_alpha_team(engine: &SyncEngine<Handle>) {
    engine
        .store()
        .upsert_teams(&[TeamRecord {
            id: "alpha".into(),
            name: "Alpha".into(),
        }])
        .unwrap();
    let channel = |id: &str, name: &str, membership_type: Option<&str>| ChannelRecord {
        id: id.into(),
        team_id: "alpha".into(),
        name: name.into(),
        membership_type: membership_type.map(str::to_owned),
        last_message_at: None,
        unread: false,
    };
    engine
        .store()
        .upsert_channels(&[
            channel("19:general@thread.tacv2", "General", Some("standard")),
            channel("19:secret@thread.tacv2", "Secret", Some("private")),
        ])
        .unwrap();
}

/// The team's General channel, which is not the channel under test: the feed takes the team's
/// thread id and the channel id, and the two must not be mixed up.
pub(crate) const GENERAL: &str = "19:general@thread.tacv2";

/// The channel is laid out as Threads in the store, as the sidebar refresh stores it from Teams.
pub(crate) fn make_threaded(engine: &SyncEngine<Handle>) {
    engine
        .store()
        .upsert_channels(&[store::ChannelRecord {
            id: GENERAL.into(),
            team_id: "team-1".into(),
            name: "General".into(),
            membership_type: Some("standard".into()),
            last_message_at: None,
            unread: false,
        }])
        .unwrap();
    let layout = |channel_id: &str, general, threaded| store::ChannelLayoutRecord {
        channel_id: channel_id.into(),
        general,
        hidden: false,
        tabs: Vec::new(),
        notifications: store::ChannelNotifications::default(),
        substrate_group_id: None,
        threaded,
        external_members: false,
        access: Default::default(),
    };
    engine
        .store()
        .replace_team_layout(&[store::TeamLayoutRecord {
            team_id: "team-1".into(),
            copy_blocked: false,
            hidden: false,
            rights: store::TeamRights::default(),
            channels: vec![layout(GENERAL, true, false), layout(CHANNEL, false, true)],
        }])
        .unwrap();
}

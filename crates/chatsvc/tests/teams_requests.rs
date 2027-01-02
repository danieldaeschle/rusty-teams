//! Our writes against what Teams web sends, see `fixtures/teams_requests.json`. Everything others
//! see must look the same (GUARDRAILS.md): a refactor that changes a request fails here.

mod contract;

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use chatsvc::cards::{CardActions, CardTransport, apps_in_answer};
use chatsvc::contact_book::{Contact, ContactBook, ContactCategory};
use chatsvc::cross_posts::{CrossPosts, NewCrossPost};
use chatsvc::custom_emojis::{CustomEmojis, EmojiCreation};
use chatsvc::followed_people::FollowedPeople;
use chatsvc::live_share::{LiveShare, LiveSharePlace, LiveShareRequest};
use chatsvc::message_extensions::{CommandCaller, CommandPlace};
use chatsvc::message_report::ReportReason;
use chatsvc::messages::{ConversationRef, EditChanges, MessageTransport, Messages};
use chatsvc::pins::{CsaTransport, NewTab, Pins, TabTarget};
use chatsvc::policy_case::{PolicyCase, PolicyDecision};
use chatsvc::presence::{
    ActivityReporting, ForcedAvailability, ForcedKind, PresenceService, StatusMention, StatusNote,
    WorkLocationKind,
};
use chatsvc::recap::RecordingFile;
use chatsvc::sound_settings::{PersonalSoundSettings, SoundSettings};
use chatsvc::sounds::AlertSound;
use chatsvc::workplace::{CheckIn, WifiNetwork, WorkplaceService};
use chatsvc::{
    ActivityFeed, AppBarClient, ChatRequests, ChatSettingChange, ChatSettingsClient, Conversations,
    CreateTeamOutcome, HistoryShare, MissedActivityEmails, NewTeam, PinnedApp, Result,
    ScheduledDrafts, TeamAdmin, TeamPrivacy, ThreadMembers, ThreadReadMark, UserSettings,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{ApiResponse, Method, Request, Scope};

const CHAT: &str = "19:chat@thread.v2";
const CHANNEL: &str = "19:channel@thread.tacv2";
const PERSON: &str = "00000000-0000-0000-0000-0000000000aa";
const SERVICE: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/";
const PRESENCE_SERVICE: &str = "https://presence.teams.microsoft.com/";
const LOCATION_SERVICE: &str = "https://teams.cloud.microsoft/loc/emea/";
const MIDDLE_TIER: &str = "https://teams.cloud.microsoft/api/mt/emea/";
const LIVE_SHARE: &str = "https://teams.microsoft.com/api/platform/livesync/v1/";
const PERSONAL_PRESENCE_SERVICE: &str = "https://teams.live.com/ups/global/";
const PERSONAL_SERVICE: &str = "https://teams.live.com/api/chatsvc/consumer/";

#[derive(Default)]
struct Recorder {
    requests: Mutex<Vec<Request>>,
    answers: Mutex<VecDeque<Value>>,
}

impl MessageTransport for &Recorder {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        Ok(self.record(request))
    }
}

impl CardTransport for &Recorder {
    async fn send(&self, request: Request, _scope: Scope) -> Result<ApiResponse> {
        Ok(self.record(request))
    }
}

impl CsaTransport for &Recorder {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        Ok(self.record(request))
    }
}

impl Recorder {
    /// The one write, after the reads that come before it.
    fn write(&self) -> Request {
        let mut requests = self.requests.lock().unwrap();
        requests.retain(|request| request.method != Method::Get);
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests.pop().unwrap()
    }

    fn answering(answer: Value) -> Recorder {
        Recorder {
            answers: Mutex::new(VecDeque::from([answer])),
            ..Recorder::default()
        }
    }

    fn record(&self, request: Request) -> ApiResponse {
        self.requests.lock().unwrap().push(request);
        ApiResponse {
            status: 200,
            body: self.answers.lock().unwrap().pop_front().unwrap_or_default(),
            retry_after: None,
        }
    }

    fn only(&self) -> Request {
        let mut requests = self.requests.lock().unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests.pop().unwrap()
    }
}

fn decoded(text: &str) -> String {
    percent_encoding::percent_decode_str(text)
        .decode_utf8()
        .unwrap()
        .into_owned()
}

fn check(name: &str, request: &Request) {
    let fixtures: Value =
        serde_json::from_str(include_str!("fixtures/teams_requests.json")).unwrap();
    let expected = &fixtures["requests"][name];
    assert!(expected.is_object(), "no fixture for {name:?}");
    assert_eq!(expected["method"], request.method.as_str(), "{name}");
    let path = expected["path"]
        .as_str()
        .unwrap()
        .replace("{conversation}", CHAT)
        .replace("{channel}", CHANNEL)
        .replace("{thread}", &format!("{CHANNEL};messageid=99"))
        .replace("{message}", "42")
        .replace("{draft}", "42")
        .replace("{app}", "app")
        .replace("{endpoint}", "device")
        .replace("{person}", &format!("8:orgid:{PERSON}"));
    let service = match expected["service"].as_str() {
        Some("presence") => PRESENCE_SERVICE,
        Some("personal") => PERSONAL_SERVICE,
        Some("personal presence") => PERSONAL_PRESENCE_SERVICE,
        Some("middle tier") => MIDDLE_TIER,
        Some("live share") => LIVE_SHARE,
        Some("chat list service") => "https://teams.cloud.microsoft/api/csa/emea/api/v1/",
        Some("location") => LOCATION_SERVICE,
        Some("sharepoint") => "https://contoso-my.sharepoint.com/_api/v2.1/",
        Some("provisioning") => "https://teams.cloud.microsoft/fabric/emea/templates/api/",
        _ => SERVICE,
    };
    let sent = decoded(request.url.strip_prefix(service).expect("another service"));
    assert_eq!(sent, path, "{name}");
    contract::check_body(
        name,
        expected,
        request.body.as_ref().unwrap_or(&Value::Null),
    );
}

#[test]
fn access_to_a_recording_is_requested_as_teams_does() {
    let file = RecordingFile {
        drive_id: "b!drive".into(),
        item_id: "item".into(),
    };
    let request = file.access_request(
        "https://contoso-my.sharepoint.com",
        "I'd like access, please",
    );
    check("request access to a recording", &request);
}

#[tokio::test]
async fn activities_are_marked_and_removed_as_teams_does() {
    let recorder = Recorder::default();
    let feed = ActivityFeed::with_transport(&recorder, "emea");
    feed.mark_read("42").await.unwrap();
    check("mark an activity read", &recorder.only());
    feed.mark_unread("42").await.unwrap();
    check("mark an activity unread", &recorder.only());
    feed.remove("42").await.unwrap();
    check("remove an activity", &recorder.only());
}

#[tokio::test]
async fn live_share_is_asked_as_teams_does() {
    let place = LiveSharePlace {
        app_id: "app".into(),
        origin: "https://video.example".into(),
        chat_id: CHAT.into(),
        join_url: Some("https://teams.example/join".into()),
        own_mri: format!("8:orgid:{PERSON}"),
    };
    let servers = json!({"broadcaster": {"frsTenantInfo": {"tenantId": "t"}}});
    let container = json!({"containerState": "Added"});
    let token = LiveShareRequest::Token {
        container_id: Some("container".into()),
        user_name: "Ada".into(),
    };
    let keep = LiveShareRequest::KeepContainer("container".into());
    let register = LiveShareRequest::Register("client".into());
    let user = LiveShareRequest::UserOf("client".into());
    for (name, asked, answer) in [
        ("servers", LiveShareRequest::Servers, servers),
        ("container", LiveShareRequest::Container, container.clone()),
        ("keep the container", keep, container),
        ("token", token, json!("secret")),
        ("register a client", register, Value::Null),
        ("user of a client", user, json!({"userId": "user"})),
    ] {
        let recorder = Recorder::answering(answer);
        let service = LiveShare::with_transport(&recorder);
        service.ask(&place, &asked).await.unwrap();
        check(&format!("live share: {name}"), &recorder.only());
    }
    let recorder = Recorder::answering(json!({"containerState": "NotFound"}));
    let without_link = LiveSharePlace {
        join_url: None,
        ..place
    };
    let service = LiveShare::with_transport(&recorder);
    let asked = service.ask(&without_link, &LiveShareRequest::Container);
    asked.await.unwrap();
    check(
        "live share: container without a join link",
        &recorder.only(),
    );
}

#[tokio::test]
async fn a_call_is_deleted_as_teams_does() {
    let log = json!({"callId": "call", "callState": "missed"}).to_string();
    let recorder = Recorder::answering(json!({"properties": {"call-log": log}}));
    Messages::with_transport(&recorder, "emea")
        .delete_call_log(&["42".to_owned()])
        .await
        .unwrap();
    let request = recorder.write();
    check("delete a call from the history", &request);
    let body = request.body.unwrap();
    let written: Value = serde_json::from_str(body["call-log"].as_str().unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"callId": "call", "callState": "missed", "isDeleted": true})
    );
}

#[tokio::test]
async fn apps_are_pinned_as_teams_does() {
    let recorder = Recorder::default();
    let pinned = PinnedApp {
        app_id: "app".into(),
        order: 1.,
    };
    let bar = AppBarClient::with_transport(&recorder, "emea");
    bar.save_pinned_apps(&[pinned]).await.unwrap();
    check("pin apps to the app bar", &recorder.only());
}

#[tokio::test]
async fn the_use_of_an_app_is_noted_as_teams_does() {
    let used = json!({"appId": "old", "lastUsedTimeStamp": "2026-12-01T08:00:00.000Z"});
    let recorder = Recorder::answering(json!({"value": {"apps": ["old"], "appsMru": [used]}}));
    let bar = AppBarClient::with_transport(&recorder, "emea");
    bar.note_app_use("app", chrono::Utc::now()).await.unwrap();
    check("note the use of an app", &recorder.write());
}

#[tokio::test]
async fn messages_are_written_as_teams_does() {
    let chat = ConversationRef::chat(CHAT);
    macro_rules! sent {
        ($recorder:expr, |$messages:ident| $write:expr) => {{
            let recorder = $recorder;
            let $messages = Messages::with_transport(&recorder, "emea");
            $write.await.unwrap();
            recorder.only()
        }};
    }
    let posted = || Recorder::answering(json!({"OriginalArrivalTime": 42}));
    let properties = json!({
        "importance": "", "subject": "Plan", "mentions": "[]", "cards": "[]", "links": "[]",
        "files": "[]", "qtdMsgs": "[]", "isSharedInMain": true,
    });
    let request = sent!(posted(), |messages| messages.post_message(
        &chat,
        "<p>hi</p>",
        "Ada",
        &properties
    ));
    check("send a message", &request);
    let mut limited = properties.clone();
    limited["replyPermission"] = json!("AuthorAndOwners");
    let request = sent!(posted(), |messages| messages.post_message(
        &chat,
        "<p>hi</p>",
        "Ada",
        &limited
    ));
    check("send a message", &request);
    let request = sent!(posted(), |messages| messages.post_message(
        &ConversationRef::channel_reply(CHANNEL, "99"),
        "<p>hi</p>",
        "Ada",
        &properties
    ));
    check("send a reply in a thread", &request);
    let quiet = Recorder::default;
    let recorder = quiet();
    Messages::with_transport(&recorder, "emea")
        .edit_message_with(
            &chat,
            "42",
            "<p>hi</p>",
            &EditChanges {
                mentions: Some("[]"),
                subject: Some("Plan"),
                qtd_msgs: Some("[]"),
                importance: Some("high"),
                new_files: &[json!({"itemid": "f1"})],
                removed_files: &["f2".to_owned()],
            },
        )
        .await
        .unwrap();
    // The first request reads what the message has, so the edit keeps it.
    let request = recorder.requests.lock().unwrap().pop().unwrap();
    check("edit a message", &request);
    let violation = json!({
        "state": 1, "verdictDetails": 4, "dlpAction": 3, "genericStreamItemId": "7",
    });
    let copy = json!({
        "content": "<p>hi</p>", "properties": {"genericStreamMetadata": {"policyTip": {}}},
    });
    let case = PolicyCase::new(violation, &copy).unwrap();
    let reason = Some("Test data".to_owned());
    let recorder = quiet();
    Messages::with_transport(&recorder, "emea")
        .decide_policy(&chat, "42", &case, &PolicyDecision::Override { reason })
        .await
        .unwrap();
    check("decide about a blocked message", &recorder.write());
    let request = sent!(quiet(), |messages| messages
        .soft_delete_message(&chat, "42"));
    check("delete a message", &request);
    let request = sent!(quiet(), |messages| messages.undelete_message(&chat, "42"));
    check("take a deletion back", &request);
    for (reason, name) in [
        (ReportReason::Inappropriate, "report a message"),
        (ReportReason::SecurityRisk, "report a message"),
        (
            ReportReason::NotASecurityRisk,
            "report a wrong warning about a link",
        ),
    ] {
        let recorder = Recorder::answering(json!({"version": "1700000000000"}));
        Messages::with_transport(&recorder, "emea")
            .report_message(&chat, "42", reason, "our own site")
            .await
            .unwrap();
        check(name, &recorder.write());
    }
    let request = sent!(quiet(), |messages| messages
        .set_emotion(&chat, "42", "like"));
    check("react", &request);
    let request = sent!(quiet(), |messages| messages
        .unset_emotion(&chat, "42", "like"));
    check("take a reaction back", &request);
    let forwarded = json!([{"statusCode": 201, "threadId": CHAT, "messageId": "43"}]);
    let request = sent!(Recorder::answering(forwarded), |messages| messages
        .forward_messages(CHAT, "19:other@thread.v2", &["42".to_owned()], ""));
    check("forward messages", &request);
}

#[tokio::test]
async fn the_profanity_filter_is_saved_beside_the_other_accessibility_settings() {
    let stored = json!({"startCaptionsAutomatically": true}).to_string();
    let recorder = Recorder::answering(json!({"callAccessibilitySettings": stored}));
    let settings =
        ChatSettingsClient::with_settings(UserSettings::with_transport(&recorder, "emea"));
    let saved = settings
        .write(ChatSettingChange::ProfanityFilter(false))
        .await
        .unwrap();
    assert!(!saved.filters_profanity());
    let request = recorder.write();
    check("show profane words in live captions", &request);
    let body = request.body.unwrap();
    let written: Value =
        serde_json::from_str(body["callAccessibilitySettings"].as_str().unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"startCaptionsAutomatically": true, "profanityFilterEnabled": false})
    );
}

#[tokio::test]
async fn an_emoji_is_added_and_deleted_as_teams_does() {
    let key = "team-party;0-weu-d1-abc";
    let recorder = Recorder::answering(json!({"id": key, "shortcuts": ["team-party"]}));
    let added = CustomEmojis::with_transport(&recorder)
        .create("team-party", "0-weu-d1-abc")
        .await
        .unwrap();
    assert!(matches!(added, EmojiCreation::Added(emoji) if emoji.key == key));
    check("add an emoji for the organization", &recorder.only());
    let recorder = Recorder::default();
    let emojis = CustomEmojis::with_transport(&recorder);
    emojis.delete(key).await.unwrap();
    check("delete an emoji of the organization", &recorder.write());
    assert!(emojis.delete("like").await.is_err());
}

#[tokio::test]
async fn one_post_goes_to_several_channels() {
    let recorder = Recorder::answering(json!({
        "crossPostId": "cross-1",
        "parentMessageId": "1767225600000",
        "failedChannelIds": {"19:other@thread.tacv2": 429},
    }));
    let posts = CrossPosts::with_transport(&recorder);
    let created = posts
        .create(&NewCrossPost {
            client_message_id: "1234567890",
            channel_id: CHANNEL,
            other_channels: &["19:other@thread.tacv2".to_owned()],
            html: "<p>Hello</p>",
            author: &format!("8:orgid:{PERSON}"),
            display_name: "Ada Example",
            properties: &json!({"subject": "News"}),
        })
        .await
        .unwrap();
    check("post in several channels", &recorder.only());
    assert_eq!(created.id, "cross-1");
    assert_eq!(created.message_id, "1767225600000");
    assert_eq!(created.failed.channel_ids, ["19:other@thread.tacv2"]);
    assert!(created.failed.can_retry);

    let recorder = Recorder::answering(json!({"successfulChannelIds": [CHANNEL]}));
    let posts = CrossPosts::with_transport(&recorder);
    assert_eq!(posts.channels("cross-1").await.unwrap(), [CHANNEL]);
    check("channels of a cross-post", &recorder.only());
}

#[tokio::test]
async fn a_post_in_several_channels_is_changed_as_teams_does() {
    let picture = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-a/views/imgo";
    let recorder = Recorder::answering(json!({
        "id": "1767225600000",
        "from": format!("https://example.com/v1/users/ME/contacts/8:orgid:{PERSON}"),
        "imdisplayname": "Ada Example",
        "clientmessageid": "1234567890",
        "composetime": "2026-01-01T00:00:00.000Z",
        "originalarrivaltime": "2026-01-01T00:00:00.000Z",
        "properties": {"crossPostId": "cross-1", "subject": "News"},
    }));
    let html = format!("<p>Changed <img src=\"{picture}\"></p>");
    let edited = Messages::with_transport(&recorder, "emea")
        .edited(
            &ConversationRef::channel_root(CHANNEL),
            "1767225600000",
            &html,
            &EditChanges::default(),
        )
        .await
        .unwrap();
    assert_eq!(edited.cross_post_id().as_deref(), Some("cross-1"));

    let channels = [CHANNEL.to_owned(), "19:other@thread.tacv2".to_owned()];
    let recorder = Recorder::answering(json!({}));
    let posts = CrossPosts::with_transport(&recorder);
    let failed = (posts.edit("cross-1", CHANNEL, &channels, &edited))
        .await
        .unwrap();
    assert!(failed.channel_ids.is_empty());
    check("edit a cross-post", &recorder.only());

    let recorder = Recorder::answering(json!({}));
    let posts = CrossPosts::with_transport(&recorder);
    posts.retry("cross-1").await.unwrap();
    check("retry a cross-post", &recorder.only());

    let recorder = Recorder::answering(json!({}));
    let posts = CrossPosts::with_transport(&recorder);
    posts.delete_everywhere("cross-1").await.unwrap();
    check("delete a cross-post", &recorder.only());

    let recorder = Recorder::answering(json!({}));
    let posts = CrossPosts::with_transport(&recorder);
    posts.delete_in("cross-1", CHANNEL, PERSON).await.unwrap();
    check("delete a cross-post in one channel", &recorder.only());
}

#[tokio::test]
async fn suggested_replies_are_switched_off() {
    let recorder = Recorder::answering(json!({}));
    let settings =
        ChatSettingsClient::with_settings(UserSettings::with_transport(&recorder, "emea"));
    let saved = settings
        .write(ChatSettingChange::SuggestedReplies(false))
        .await
        .unwrap();
    assert!(!saved.settings().suggested_replies);
    let request = recorder.write();
    check("switch suggested replies", &request);
    let body = request.body.unwrap();
    assert_eq!(
        body["suggestedRepliesSettings"],
        json!("{\"suggestionsEnabled\":false}")
    );
}

#[tokio::test]
async fn missed_activity_emails_are_saved_beside_the_other_personal_settings() {
    let stored = json!({
        "toastSettings": {"Like": true},
        "emailSettings": {"EmailNotificationDelay": "Hourly", "EmailDigestDelay": "Daily"},
    });
    let recorder = Recorder::answering(json!({"userPersonalSettings": stored.to_string()}));
    let settings =
        ChatSettingsClient::with_settings(UserSettings::with_transport(&recorder, "emea"));
    settings
        .write(ChatSettingChange::MissedActivityEmails(
            MissedActivityEmails::Never,
        ))
        .await
        .unwrap();
    let request = recorder.write();
    check("choose when to be mailed about missed activity", &request);
    let body = request.body.unwrap();
    let written: Value =
        serde_json::from_str(body["userPersonalSettings"].as_str().unwrap()).unwrap();
    assert_eq!(
        written,
        json!({
            "toastSettings": {"Like": true},
            "emailSettings": {"EmailNotificationDelay": "Never", "EmailDigestDelay": "Daily"},
        })
    );
}

#[tokio::test]
async fn a_personal_account_keeps_its_chosen_sound() {
    let stored = json!({"toastSettings": {"Like": true}}).to_string();
    let recorder = Recorder::answering(json!({"userPersonalSettings": stored}));
    let previous = SoundSettings::default();
    let updated = SoundSettings {
        notification_sound_type: AlertSound::Tap,
        ..previous.clone()
    };
    let sounds = PersonalSoundSettings::new(&recorder);
    sounds.write(&previous, &updated).await.unwrap();
    let request = recorder.write();
    check("choose a sound on a personal account", &request);
    let body = request.body.unwrap();
    let written: Value =
        serde_json::from_str(body["userPersonalSettings"].as_str().unwrap()).unwrap();
    assert_eq!(
        written,
        json!({"toastSettings": {"Like": true, "alertSoundType": "Tap"}})
    );

    let recorder = Recorder::answering(body);
    let sounds = PersonalSoundSettings::new(&recorder);
    assert_eq!(sounds.read(previous.ringtones).await.unwrap(), updated);
}

#[tokio::test]
async fn personal_reactions_are_written_as_teams_does() {
    let recorder = Recorder::default();
    let messages = Messages::for_personal(&recorder);
    chatsvc::personal::set_reaction(&messages, CHAT, "42", "\u{1F525}")
        .await
        .unwrap();
    check("react on a personal account", &recorder.only());

    chatsvc::personal::unset_reaction(&messages, CHAT, "42", "\u{1F525}")
        .await
        .unwrap();
    let removals = recorder.requests.lock().unwrap();
    for request in removals.iter() {
        check("take a reaction back on a personal account", request);
    }
    // The glyph is the key this app stored a reaction under before.
    let keys: Vec<_> = removals
        .iter()
        .map(|request| request.body.as_ref().unwrap()["emotions"]["key"].clone())
        .collect();
    assert_eq!(keys, ["fire", "\u{1F525}"]);
}

#[tokio::test]
async fn group_chats_are_changed_as_teams_does() {
    let people = [PERSON.to_owned()];
    macro_rules! sent {
        (|$members:ident| $write:expr) => {{
            let recorder = Recorder::answering(json!({"id": CHAT}));
            let $members = ThreadMembers::with_transport(&recorder, "emea");
            $write.await.unwrap();
            recorder.only()
        }};
    }
    let share = HistoryShare::None;
    let request = sent!(|members| members.add(CHAT, &people, share, 1_000));
    check("add people to a chat", &request);
    let request = sent!(|members| members.remove(CHAT, PERSON));
    check("remove somebody from a chat", &request);
    let request = sent!(|members| members.set_topic(CHAT, "Plan"));
    check("rename a chat", &request);
    let request = sent!(|members| members.create_group(&people, Some("Plan")));
    check("create a group chat", &request);
}

#[tokio::test]
async fn the_replies_of_a_thread_are_marked_as_read_as_teams_does() {
    let recorder = Recorder::default();
    let messages = Messages::with_transport(&recorder, "emea");
    messages
        .set_thread_read(CHAT, "42", ThreadReadMark::Newest(1_000))
        .await
        .unwrap();
    check("mark the replies of a thread as read", &recorder.only());
    messages
        .set_thread_read(CHAT, "42", ThreadReadMark::ClearUnread)
        .await
        .unwrap();
    check("clear the unread mark of a thread", &recorder.only());
    messages
        .set_thread_read(CHAT, "42", ThreadReadMark::NewestAndClearUnread(1_000))
        .await
        .unwrap();
    check(
        "mark the new replies of a thread marked unread as read",
        &recorder.only(),
    );
}

#[tokio::test]
async fn chats_are_marked_as_teams_does() {
    let recorder = Recorder::default();
    let chat = ConversationRef::chat(CHAT);
    let messages = Messages::with_transport(&recorder, "emea");
    messages.send_typing(&chat).await.unwrap();
    check("show that somebody types", &recorder.only());
    let conversations = Conversations::with_transport(&recorder, "emea");
    let horizon = "1000;1000;42";
    conversations.set_read_horizon(CHAT, horizon).await.unwrap();
    check("mark a chat as read", &recorder.only());
    conversations
        .set_read_bookmark(CHAT, horizon)
        .await
        .unwrap();
    check("mark a chat as unread", &recorder.only());
    check(
        "mark a chat as unread on a personal account",
        &chatsvc::personal::read_horizon::set_read_bookmark_request(CHAT, horizon),
    );
    check(
        "clear the unread mark on a personal account",
        &chatsvc::personal::read_horizon::set_read_bookmark_request(CHAT, "0;1000;0"),
    );
    conversations
        .set_reply_chain_horizon(CHAT, "1000;1001;42")
        .await
        .unwrap();
    check(
        "move the reply chain horizon of a channel",
        &recorder.only(),
    );
    conversations.set_alerts(CHAT, false).await.unwrap();
    check("mute a chat", &recorder.only());
    conversations
        .set_hidden_at(CHAT, Some(1_000))
        .await
        .unwrap();
    let hidden = std::mem::take(&mut *recorder.requests.lock().unwrap());
    let [time, history] = hidden.as_slice() else {
        panic!("{hidden:?}");
    };
    check("hide a chat, time", time);
    check("hide a chat, history", history);
    let monday = "2026-10-12T06:00:00Z".parse().unwrap();
    (conversations.quiet_send_suggestion(CHAT, monday).await).unwrap();
    check("no suggested send time for a while", &recorder.only());
}

#[tokio::test]
async fn drafts_are_written_as_teams_does() {
    let recorder = Recorder::default();
    let drafts =
        ScheduledDrafts::with_transport(&recorder, "emea").with_retry_delay(Duration::ZERO);
    let properties = json!({"importance": "", "subject": ""});
    let send_at = DateTime::<Utc>::from_timestamp(1_790_000_000, 0).unwrap();
    let mut draft = drafts
        .create(CHAT, "<p>hi</p>", &properties, send_at, "Ada")
        .await
        .unwrap();
    // The new draft is looked up after it was written.
    let sent = std::mem::take(&mut *recorder.requests.lock().unwrap());
    check("schedule a message", &sent[0]);
    draft.id = "42".into();
    drafts
        .update(&draft, "<p>hi</p>", &properties, "Ada")
        .await
        .unwrap();
    check("change a scheduled message", &recorder.only());
    for (name, id) in [("save a draft", None), ("change a draft", Some("42"))] {
        drafts
            .save_compose(CHAT, "<p>hi</p>", &properties, "Ada", "7", id)
            .await
            .unwrap();
        check(name, &recorder.only());
    }
    drafts.cancel("42").await.unwrap();
    check("delete a draft", &recorder.only());
}

#[tokio::test]
async fn the_status_is_set_as_teams_does() {
    let recorder = Recorder::default();
    let presence = PresenceService::with_transport(&recorder);
    let until = DateTime::<Utc>::from_timestamp(1_790_000_000, 0).unwrap();
    let forced = |kind, expires_at| ForcedAvailability { kind, expires_at };
    let busy = forced(ForcedKind::Busy, Some(until));
    presence.set_availability(Some(&busy)).await.unwrap();
    check("set the status", &recorder.only());
    let offline = forced(ForcedKind::Offline, None);
    presence.set_availability(Some(&offline)).await.unwrap();
    check("show as offline", &recorder.only());
    presence.set_availability(None).await.unwrap();
    check("reset the status", &recorder.only());
    let note = StatusNote {
        text: "In a workshop".into(),
        show_when_messaged: true,
        expires_at: Some(until),
        mentions: Vec::new(),
    };
    presence.set_note(Some(&note)).await.unwrap();
    check("set the status message", &recorder.only());
    let note = StatusNote {
        text: "Ask Mara Example".into(),
        mentions: vec![StatusMention {
            user_id: "mara".into(),
            name: "Mara Example".into(),
            at: 4,
        }],
        ..note
    };
    presence.set_note(Some(&note)).await.unwrap();
    check("set the status message", &recorder.only());
    presence
        .set_work_location(Some((WorkLocationKind::Office, until)))
        .await
        .unwrap();
    check("set the work location", &recorder.only());
    presence.report_activity("device", true).await.unwrap();
    check("report activity", &recorder.only());
    presence
        .register_endpoint("device", ActivityReporting::Transport)
        .await
        .unwrap();
    check("register this device", &recorder.only());
    presence.unregister_endpoint("device").await.unwrap();
    check("remove this device", &recorder.only());
}

#[tokio::test]
async fn the_office_network_sets_the_work_location_as_teams_does() {
    let recorder = Recorder::answering(json!({"placeId": "place", "name": "Building 1"}));
    let base = LOCATION_SERVICE.trim_end_matches('/').to_owned();
    let workplace = WorkplaceService::with_transport(&recorder, base);
    let network = WifiNetwork {
        name: "Contoso".into(),
        access_point: "00:01:02:03:04:05".into(),
    };
    let at = DateTime::<Utc>::from_timestamp(1_790_000_000, 0).unwrap();
    let place = workplace.check_in("device", &network, at).await.unwrap();
    assert_eq!(place, CheckIn::Building("Building 1".into()));
    check("join the office network", &recorder.only());
    workplace.check_out("device").await.unwrap();
    check("leave the office network", &recorder.only());
}

#[tokio::test]
async fn a_personal_status_is_set_as_teams_does() {
    let recorder = Recorder::default();
    let device = Some("device".to_owned());
    let presence = chatsvc::personal::presence_service_with(&recorder, device);
    let busy = ForcedAvailability {
        kind: ForcedKind::Busy,
        expires_at: None,
    };
    presence.set_availability(Some(&busy)).await.unwrap();
    let request = recorder.only();
    check("set the status of a personal account", &request);
    for (name, value) in [
        ("x-ms-client-consumer-type", "teams4life"),
        ("x-ms-client-type", "cdlworker"),
        ("behavioroverride", "redirectAs404"),
        ("x-ms-endpoint-id", "device"),
    ] {
        let sent: Vec<_> = request
            .headers
            .iter()
            .filter(|(sent, _)| sent == name)
            .collect();
        assert_eq!(sent.len(), 1, "{name}");
        assert_eq!(sent[0].1, value);
    }
    presence.set_availability(None).await.unwrap();
    check("reset the status of a personal account", &recorder.only());
    presence
        .register_endpoint("device", ActivityReporting::Transport)
        .await
        .unwrap();
    check(
        "register this device for a personal account",
        &recorder.only(),
    );
    let endpoint = chatsvc::TrouterEndpoint {
        endpoint_id: "device".to_owned(),
        trouter_uri: "https://trouter.example.test/unifiedPresenceService".to_owned(),
    };
    let me = ["8:live:someone".to_owned()];
    presence.follow_only(&endpoint, &me).await.unwrap();
    check("follow the own personal status", &recorder.only());
}

#[tokio::test]
async fn an_app_is_asked_from_the_message_box_as_teams_does() {
    let apps = apps_in_answer(&json!({"value": {"definitions": [{
        "id": "app", "name": "Tasks", "inputExtensions": [{"botId": "bot", "commands": [
            {"id": "find", "title": "Find", "parameters": [{"name": "text"}]},
        ]}],
    }]}}));
    let command = &apps[0].commands[0];
    let caller = CommandCaller {
        app_id: "app".to_owned(),
        conversation_id: CHAT.to_owned(),
        display_name: "Ada".to_owned(),
    };
    let (message, data) = (json!({"id": "5"}), json!({"title": "Plan"}));
    let compose = CommandPlace::Compose;
    for (name, request) in [
        ("search in an app", caller.search(command, " release ", 0)),
        (
            "pick a result of an app",
            caller.pick(command, json!({"id": 1})),
        ),
        (
            "open an app's action on a message",
            caller.open_action(command, CommandPlace::Message, Some(&message), "dark"),
        ),
        (
            "submit an app's action",
            caller.submit_action(command, compose, None, "default", data),
        ),
    ] {
        let recorder = Recorder::default();
        let cards = CardActions::with_transport(&recorder, "emea", "emea");
        cards.ask_extension(request).await.unwrap();
        check(name, &recorder.only());
    }
}

#[tokio::test]
async fn an_agent_is_removed_and_a_status_followed_as_teams_does() {
    let recorder = Recorder::answering(json!({"value": {
        "definitions": [{"id": "app", "bots": [{"id": "28:helper"}]}],
        "entitlements": [{"id": "app", "state": "Installed"}],
    }}));
    let cards = CardActions::with_transport(&recorder, "emea", "emea");
    cards.remove_bot_app(CHAT, "28:helper").await.unwrap();
    check("remove an agent from a chat", &recorder.write());

    let recorder = Recorder::default();
    let cards = CardActions::with_transport(&recorder, "emea", "emea");
    cards.remove_app(CHAT, "app").await.unwrap();
    check("remove an app from a chat", &recorder.only());

    let recorder = Recorder::default();
    let cards = CardActions::with_transport(&recorder, "emea", "emea");
    let definition = json!({"id": "app", "name": "Polls"});
    cards.add_app(CHAT, &definition).await.unwrap();
    check("add an app to a chat", &recorder.only());

    let recorder = Recorder::default();
    let cards = CardActions::with_transport(&recorder, "emea", "emea");
    cards.remove_chat_picture(CHAT).await.unwrap();
    check("remove the picture of a chat", &recorder.only());

    let contact = json!({"value": [{
        "id": "contact", "mri": format!("8:orgid:{PERSON}"), "defaultEmail": "ada@example.com",
        "systemTags": [{"displayName": "SfbFavorites"}],
    }]});
    let recorder = Recorder::answering(contact);
    let people = FollowedPeople::with_transport(&recorder, "emea");
    people.follow(PERSON, "tenant").await.unwrap();
    check("follow the status of a contact", &recorder.write());

    let recorder = Recorder::answering(json!({"value": []}));
    let people = FollowedPeople::with_transport(&recorder, "emea");
    people.follow(PERSON, "tenant").await.unwrap();
    check("follow the status of somebody new", &recorder.write());
}

#[tokio::test]
async fn contacts_change_in_the_address_book_of_teams() {
    let ada = Contact {
        id: "contact".into(),
        user_id: PERSON.into(),
        tenant_id: "tenant".into(),
        first_name: "Ada".into(),
        job_title: "Engineer".into(),
        emails: vec!["ada@example.com".into()],
        mobile_phone: "+1 555 0100".into(),
        notes: "Met in Zurich".into(),
        ..Contact::default()
    };
    let recorder = Recorder::answering(json!({"id": "contact"}));
    let book = ContactBook::with_transport(&recorder, "emea");
    book.create(&ada).await.unwrap();
    check("add a contact", &recorder.write());

    macro_rules! sent {
        ($name:expr, |$book:ident| $write:expr) => {{
            let recorder = Recorder::answering(json!({"value": [{"id": "contact"}]}));
            let $book = ContactBook::with_transport(&recorder, "emea");
            // The list answers the change too, only the request counts here.
            let _ = $write.await;
            check($name, &recorder.write());
        }};
    }
    let before = Contact::default();
    let changed = Contact {
        emails: vec!["ada@example.com".into()],
        ..Contact::default()
    };
    sent!("change a contact", |book| book
        .update("contact", &before, &changed));
    sent!("delete a contact", |book| book.delete("contact"));
    sent!("make a contact a favorite", |book| book
        .set_favorite("contact", true));
    let category = ContactCategory {
        name: "Team".into(),
        color: Some(15),
    };
    sent!("put a contact into a category", |book| book
        .set_category("contact", &category, true));
}

#[tokio::test]
async fn a_chat_request_is_answered_as_teams_does() {
    macro_rules! sent {
        ($name:expr, |$requests:ident| $write:expr) => {{
            let recorder = Recorder::answering(json!({}));
            let $requests = ChatRequests::with_transports(&recorder, &recorder, "emea");
            $write.await.unwrap();
            check($name, &recorder.write());
        }};
    }
    sent!("accept the chat of a person", |requests| requests
        .accept_person(PERSON));
    sent!("accept a group chat", |requests| requests
        .accept_group(CHAT, PERSON));
    sent!("block a person", |requests| requests.block(PERSON));
    sent!("unblock a person", |requests| requests.unblock(PERSON));
    sent!("add a VIP", |requests| requests
        .set_priority_contact(PERSON, true));
    sent!("remove a VIP", |requests| requests
        .set_priority_contact(PERSON, false));
}

#[tokio::test]
async fn the_choice_for_a_second_call_is_saved_as_teams_does() {
    let recorder = Recorder::answering(json!({}));
    let client = chatsvc::busy_on_busy::BusyOnBusyClient::with_transport(&recorder, "emea");
    client
        .write(chatsvc::busy_on_busy::BusyOnBusy::PlayBusySignal)
        .await
        .unwrap();
    check("choose what happens with a second call", &recorder.write());
}

#[tokio::test]
async fn a_team_is_created_as_teams_does() {
    let recorder = Recorder::answering(json!({"value": {
        "displayName": "Planning",
        "skypeThreadId": "19:team@thread.tacv2",
        "siteInfo": {"groupId": "group"},
    }}));
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let outcome = admin
        .create_team(&NewTeam {
            name: "Planning",
            description: "",
            privacy: TeamPrivacy::Private,
            check_name: false,
        })
        .await
        .unwrap();
    assert_eq!(
        outcome,
        CreateTeamOutcome::Created {
            team_thread_id: "19:team@thread.tacv2".into(),
            group_id: Some("group".into()),
        }
    );
    check("create a team", &recorder.only());
}

#[tokio::test]
async fn join_requests_are_answered_as_teams_does() {
    let recorder = Recorder::answering(json!({}));
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let person = format!("8:orgid:{PERSON}");
    admin
        .answer_join_request("group", &person, true)
        .await
        .unwrap();
    check("answer a join request", &recorder.only());
    admin
        .answer_join_requests("group", &[person], false)
        .await
        .unwrap();
    check("answer all join requests", &recorder.only());
}

#[tokio::test]
async fn a_channel_is_left_as_teams_does() {
    let recorder = Recorder::answering(json!({}));
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    admin
        .leave_channel("19:team@thread.tacv2", CHAT, PERSON)
        .await
        .unwrap();
    check("leave a channel", &recorder.only());
}

#[tokio::test]
async fn a_team_is_changed_as_teams_does() {
    use chatsvc::TeamChange;

    let recorder = Recorder::answering(json!({}));
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let edit = TeamChange::Edit {
        name: Some("Platform".into()),
        description: Some("Builds and releases".into()),
        privacy: None,
        check_name: false,
    };
    let publish = TeamChange::Edit {
        name: None,
        description: None,
        privacy: Some(chatsvc::TeamPrivacy::Public),
        check_name: false,
    };
    let archive = TeamChange::Archive {
        read_only_site: true,
    };
    for (fixture, change) in [
        ("edit a team", edit),
        ("make a team public", publish),
        ("archive a team", archive),
        ("restore a team", TeamChange::Restore),
        ("delete a team", TeamChange::Delete),
    ] {
        admin
            .change_team("19:team@thread.tacv2", "group", &change)
            .await
            .unwrap();
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn a_team_picture_is_sent_as_teams_does() {
    let recorder = Recorder::default();
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    admin
        .set_team_picture("19:team@thread.tacv2", "group", "anBlZw==")
        .await
        .unwrap();
    let sent = recorder.only();
    check("change the picture of a team", &sent);
    assert_eq!(sent.body_base64.as_deref(), Some("anBlZw=="));
}

#[tokio::test]
async fn a_deleted_channel_is_restored_as_teams_does() {
    use chatsvc::{ExistingChannel, Mailbox};

    let recorder = Recorder::answering(json!([]));
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    for (fixture, substrate_group_id) in [
        ("restore a channel", None),
        ("restore a shared channel", Some("private")),
    ] {
        let channel = ExistingChannel {
            team_thread_id: "19:team@thread.tacv2",
            group_id: "group",
            channel_id: "19:channel@thread.tacv2",
            substrate_group_id,
        };
        let mailbox = Mailbox {
            object_id: "me",
            tenant_id: "tenant",
        };
        admin.restore_channel(channel, mailbox).await.unwrap();
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn sharing_a_channel_is_written_as_teams_does() {
    use chatsvc::{ChannelShare, SharedChannel};

    let recorder = Recorder::default();
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let channel = SharedChannel {
        team_group_id: "group",
        substrate_group_id: "shared",
        tenant_id: "tenant",
    };
    let person = || vec!["person".to_owned()];
    let own_team = ChannelShare::Team {
        group_id: "own".to_owned(),
        thread_id: "19:own@thread.tacv2".to_owned(),
    };
    for (fixture, with) in [
        (
            "share a channel with people",
            ChannelShare::People(person()),
        ),
        (
            "invite a team owner to a channel",
            ChannelShare::TeamOwners(person()),
        ),
        ("share a channel with an own team", own_team),
    ] {
        let refused = admin.share_channel(channel, &with).await.unwrap();
        assert!(refused.is_empty());
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn invites_to_shared_channels_are_answered_as_teams_does() {
    let recorder = Recorder::default();
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let team = "19:own@thread.tacv2";
    (admin.accept_channel_invitation("invite", team).await).unwrap();
    check("accept an invite to a shared channel", &recorder.only());
    admin.decline_channel_invitation("invite").await.unwrap();
    check("decline an invite to a shared channel", &recorder.only());
    admin.remove_channel_invitation("invite").await.unwrap();
    check("remove an invite to a shared channel", &recorder.only());
}

/// Only read, but page by page.
#[tokio::test]
async fn the_activity_of_all_teams_is_read_to_the_last_page() {
    let page = |name: &str, next: &str| {
        json!({
            "startDate": "2026-10-01",
            "endDate": "2026-10-07",
            "teams": [{"id": name, "displayName": name}],
            "paging": {"nextCursor": next},
        })
    };
    let recorder = Recorder::default();
    (recorder.answers.lock().unwrap()).extend([page("first", "a%2Bb"), page("second", "")]);
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let range = chatsvc::ActivityRange::Month;
    let activity = admin.teams_activity(range).await.unwrap();
    assert_eq!(activity.cut_off, None);
    let names: Vec<_> = (activity.teams.iter()).map(|team| &team.name).collect();
    assert_eq!(names, ["first", "second"]);
    let sent = recorder.requests.lock().unwrap();
    let urls: Vec<_> = sent.iter().map(|request| &request.url).collect();
    let url = "https://teams.cloud.microsoft/api/mt/emea/beta/analytics/me/teams/summary-timeseries\
               ?metric=all&timeperiod=last-thirty-days&includeTimeseries=activeUsers&pagesize=40";
    assert_eq!(
        urls,
        [
            &format!("{url}&nextCursor="),
            &format!("{url}&nextCursor=a%2Bb")
        ]
    );
}

#[tokio::test]
async fn the_teams_read_so_far_stay_when_a_later_page_fails() {
    let recorder = Recorder::default();
    (recorder.answers.lock().unwrap()).extend([
        json!({"teams": [{"id": "first"}], "paging": {"nextCursor": "next"}}),
        json!({"errorCode": 1}),
    ]);
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let range = chatsvc::ActivityRange::Week;
    let activity = admin.teams_activity(range).await.unwrap();
    assert_eq!(activity.teams.len(), 1);
    assert!(activity.cut_off.is_some());
    let broken = Recorder::answering(json!({"errorCode": 1}));
    let admin = TeamAdmin::with_transports(&broken, &broken, "emea");
    assert!(admin.teams_activity(range).await.is_err());
}

#[tokio::test]
async fn archiving_a_channel_is_written_as_teams_does() {
    use chatsvc::ChannelArchiving;

    let recorder = Recorder::default();
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let archive = |read_only_site| ChannelArchiving::Archive { read_only_site };
    for (fixture, change) in [
        ("archive a channel", archive(false)),
        ("archive a channel and its site", archive(true)),
        ("bring an archived channel back", ChannelArchiving::Restore),
    ] {
        admin
            .archive_channel("group", CHANNEL, change)
            .await
            .unwrap();
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn the_email_address_of_a_channel_is_written_as_teams_does() {
    use chatsvc::ChannelEmailSenders;

    let recorder = Recorder::answering(json!({"errorCode": "NotFound"}));
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    let _ = admin.channel_email(CHANNEL, true).await;
    check("give a channel an email address", &recorder.write());
    recorder.requests.lock().unwrap().clear();
    let domains = ["contoso.com".to_owned()];
    for (fixture, senders) in [
        (
            "anyone can send email to a channel",
            ChannelEmailSenders::Anyone,
        ),
        (
            "some domains can send email to a channel",
            ChannelEmailSenders::Domains,
        ),
    ] {
        let written = admin.set_channel_email_senders(CHANNEL, senders, &domains);
        written.await.unwrap();
        check(fixture, &recorder.only());
    }
    admin.remove_channel_email(CHANNEL).await.unwrap();
    check("remove the email address of a channel", &recorder.only());
}

#[tokio::test]
async fn the_settings_of_a_team_are_written_as_teams_does() {
    use chatsvc::{
        GeneralChannelPosting, GiphyRating, JoinCodeRequest, TeamPermission, TeamSettingChange,
    };

    let recorder = Recorder::default();
    let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
    for (fixture, change) in [
        (
            "let members create channels",
            TeamSettingChange::Members(TeamPermission::CreateChannels, true),
        ),
        (
            "keep guests from deleting channels",
            TeamSettingChange::Guests(TeamPermission::DeleteChannels, false),
        ),
        (
            "choose the GIFs of a team",
            TeamSettingChange::GiphyRating(GiphyRating::Strict),
        ),
        (
            "choose who posts in the General channel",
            TeamSettingChange::GeneralChannelPosting(GeneralChannelPosting::OwnersPost),
        ),
    ] {
        admin
            .change_team_setting("19:team@thread.tacv2", change)
            .await
            .unwrap();
        check(fixture, &recorder.only());
    }
    for (fixture, request) in [
        ("make a team code", JoinCodeRequest::New),
        ("remove the team code", JoinCodeRequest::Remove),
    ] {
        let recorder = Recorder::answering(json!("ab12cd3"));
        let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
        admin
            .team_join_code("19:team@thread.tacv2", request)
            .await
            .unwrap();
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn tag_changes_are_written_as_teams_does() {
    use chatsvc::pins::{Pins, TagChange};

    let (tag_id, people) = ("design".to_owned(), vec![PERSON.to_owned()]);
    for (fixture, change) in [
        (
            "create a tag",
            TagChange::Create {
                name: "Design".into(),
                people: people.clone(),
            },
        ),
        (
            "rename a tag",
            TagChange::Rename {
                tag_id: tag_id.clone(),
                version: 7,
                name: "Design".into(),
            },
        ),
        (
            "delete a tag",
            TagChange::Delete {
                tag_id: tag_id.clone(),
            },
        ),
        (
            "add people to a tag",
            TagChange::AddPeople {
                tag_id: tag_id.clone(),
                tag_name: "Design".into(),
                people: people.clone(),
            },
        ),
        (
            "remove people from a tag",
            TagChange::RemovePeople { tag_id, people },
        ),
    ] {
        let recorder = Recorder::answering(json!({}));
        let pins = Pins::with_transport(&recorder, "emea");
        pins.change_tag("19:team@thread.tacv2", &change)
            .await
            .unwrap();
        let request = recorder.only();
        check(fixture, &request);
        let version = (fixture == "rename a tag").then(|| ("if-match".to_owned(), "7".to_owned()));
        assert_eq!(request.headers, Vec::from_iter(version), "{fixture}");
        if let Some(body) = &request.body
            && let Some(sent) = body.get("memberIds")
        {
            assert_eq!(sent, &json!([format!("8:orgid:{PERSON}")]));
        }
    }
}

#[tokio::test]
async fn tag_settings_are_written_as_teams_does() {
    use chatsvc::pins::{Pins, TeamTagSettings};

    let answer = json!({"onlyOwnersCanUpdate": true, "disallowedSources": ["shifts"],
        "enableAutomaticTags": false, "version": 5});
    let recorder = Recorder::answering(answer.clone());
    let settings: TeamTagSettings = serde_json::from_value(answer).unwrap();
    Pins::with_transport(&recorder, "emea")
        .change_tag_settings("19:team@thread.tacv2", &settings)
        .await
        .unwrap();
    let request = recorder.only();
    check("choose who changes the tags of a team", &request);
    assert_eq!(request.headers, [("if-match".to_owned(), "5".to_owned())]);
}

#[tokio::test]
async fn private_and_shared_channels_are_created_as_teams_web_does() {
    use chatsvc::ChannelPrivacy::{Private, Shared};
    for (fixture, privacy) in [
        ("create a private channel", Private),
        (
            "create a shared channel for the team",
            Shared { with_team: true },
        ),
        (
            "create a shared channel for chosen people",
            Shared { with_team: false },
        ),
    ] {
        let recorder = Recorder::answering(json!({}));
        let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
        let channel = chatsvc::NewChannel {
            team_thread_id: "19:team@thread.tacv2",
            group_id: "group",
            name: "Planning",
            description: "",
            privacy,
        };
        let mailbox = chatsvc::Mailbox {
            object_id: "me",
            tenant_id: "tenant",
        };
        admin.create_channel(&channel, mailbox).await.unwrap();
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn channel_edit_description_only_matches_teams_web() {
    for (fixture, substrate_group_id, description) in [
        ("edit channel description", None, "Updated"),
        ("clear channel description", None, ""),
        ("edit provisioned description", Some("private"), "Updated"),
        ("clear provisioned description", Some("private"), ""),
    ] {
        let recorder = Recorder::answering(json!({}));
        let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
        admin
            .update_channel(
                chatsvc::ExistingChannel {
                    team_thread_id: "19:team@thread.tacv2",
                    group_id: "group",
                    channel_id: "19:channel@thread.tacv2",
                    substrate_group_id,
                },
                chatsvc::ChannelEdit {
                    name: None,
                    description: Some(description),
                },
                chatsvc::Mailbox {
                    object_id: "me",
                    tenant_id: "tenant",
                },
            )
            .await
            .unwrap();
        check(fixture, &recorder.only());
    }
}

#[tokio::test]
async fn channel_layout_writes_only_modality() {
    for (name, threaded) in [("switch to threads", true), ("switch to posts", false)] {
        let recorder = Recorder::answering(json!({}));
        let admin = TeamAdmin::with_transports(&recorder, &recorder, "emea");
        admin
            .set_channel_layout(
                chatsvc::ExistingChannel {
                    team_thread_id: "19:team@thread.tacv2",
                    group_id: "group",
                    channel_id: "19:channel@thread.tacv2",
                    substrate_group_id: None,
                },
                threaded,
            )
            .await
            .unwrap();
        check(name, &recorder.only());
    }
}

#[tokio::test]
async fn chat_tabs_are_changed_as_teams_does() {
    let pinbar = json!({"children": [
        {"type": "tab", "pinBarItemId": "tab-1", "displayName": "Plan"},
    ]});
    let add = async |target| {
        let recorder = Recorder::answering(pinbar.clone());
        let name = "Budget 50%".to_owned();
        let pins = Pins::with_transport(&recorder, "emea");
        pins.add_tab(CHAT, &NewTab { name, target }).await.unwrap();
        recorder.write()
    };
    let link = TabTarget::Link("https://example.com/budget".to_owned());
    check("add a link as a tab", &add(link).await);
    let file = TabTarget::File {
        object_id: "file-1".to_owned(),
        url: "https://contoso.sharepoint.com/sites/plan/Docs/Budget.xlsx".to_owned(),
        site_url: "https://contoso.sharepoint.com/sites/plan".to_owned(),
        extension: "XLSX".to_owned(),
    };
    check("add a file as a tab", &add(file).await);
    let app = TabTarget::App {
        app_id: "app".to_owned(),
        entity_id: Some("poll-1".to_owned()),
        content_url: "https://app.example/poll".to_owned(),
        website_url: Some("https://app.example/".to_owned()),
        remove_url: None,
    };
    check("add an app as a tab", &add(app).await);

    let recorder = Recorder::answering(pinbar.clone());
    let pins = Pins::with_transport(&recorder, "emea");
    pins.rename_tab(CHAT, "tab-1", "Plan 50%").await.unwrap();
    check("rename a tab", &recorder.write());

    let recorder = Recorder::answering(pinbar.clone());
    let pins = Pins::with_transport(&recorder, "emea");
    pins.remove_tab(CHAT, "tab-1").await.unwrap();
    check("remove a tab", &recorder.write());
}

#[tokio::test]
async fn channel_settings_write_uses_thread_property_json() {
    let recorder = Recorder::answering(json!({}));
    let members = ThreadMembers::with_transport(&recorder, "emea");
    let settings = chatsvc::ChannelModerationSettings {
        post_permissions: chatsvc::ChannelPostPermission::Moderators,
        allow_replies: chatsvc::ChannelModerationChoice::Moderators,
        allow_pin_posts: chatsvc::ChannelModerationChoice::Everyone,
        allow_bots_post: true,
        allow_connectors_post: false,
    };
    members
        .set_channel_settings(CHANNEL, &settings)
        .await
        .unwrap();
    check("update channel settings", &recorder.only());
}

#[tokio::test]
async fn channel_moderator_change_uses_thread_members_put() {
    let recorder = Recorder::answering(json!({}));
    let members = ThreadMembers::with_transport(&recorder, "emea");
    members
        .set_channel_moderators(
            CHANNEL,
            &[chatsvc::ModeratorUpdate {
                user_id: PERSON.to_owned(),
                is_moderator: true,
            }],
        )
        .await
        .unwrap();
    check("add standard channel moderators", &recorder.only());

    let recorder = Recorder::answering(json!({}));
    let members = ThreadMembers::with_transport(&recorder, "emea");
    members
        .set_channel_moderators(
            CHANNEL,
            &[chatsvc::ModeratorUpdate {
                user_id: PERSON.to_owned(),
                is_moderator: false,
            }],
        )
        .await
        .unwrap();
    check("remove standard channel moderators", &recorder.only());
}

#[tokio::test]
async fn shared_or_private_channel_moderator_change_uses_provisioning() {
    let middle_tier = Recorder::answering(json!({}));
    let provisioning = Recorder::answering(json!({"results": [{"status": "Success"}]}));
    let admin = chatsvc::TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
    admin
        .set_channel_moderators(
            CHANNEL,
            &[chatsvc::ModeratorUpdate {
                user_id: PERSON.to_owned(),
                is_moderator: true,
            }],
        )
        .await
        .unwrap();
    check(
        "update shared or private channel moderators",
        &provisioning.only(),
    );

    let provisioning = Recorder::answering(json!({"results": [{"status": "Success"}]}));
    let admin = chatsvc::TeamAdmin::with_transports(&middle_tier, &provisioning, "emea");
    admin
        .set_channel_moderators(
            CHANNEL,
            &[chatsvc::ModeratorUpdate {
                user_id: PERSON.to_owned(),
                is_moderator: false,
            }],
        )
        .await
        .unwrap();
    check(
        "update shared or private channel moderators",
        &provisioning.only(),
    );

    let failing = Recorder::answering(json!({"results": [{"status": "Failed"}]}));
    let admin = chatsvc::TeamAdmin::with_transports(&middle_tier, &failing, "emea");
    assert!(
        admin
            .set_channel_moderators(
                CHANNEL,
                &[chatsvc::ModeratorUpdate {
                    user_id: PERSON.to_owned(),
                    is_moderator: true,
                }],
            )
            .await
            .is_err()
    );
}

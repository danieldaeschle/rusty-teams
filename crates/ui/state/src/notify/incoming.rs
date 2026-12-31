use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, Utc};
use store::{ChannelNotifications, MessageRecord, Sidebar, Store};
use teams_core::GroupMentionKind;

use super::rules::{ChannelSignals, ChatKind, ChatSignals, Incoming, Preview};
use crate::app_state::chat_title;
use crate::sidebar_model::localized_preview;
use app_ui_kit::search_filters::same_user;

const RECENT_WINDOW: usize = 20;
/// How long a chat the chat list did not know yet keeps its messages waiting, and how old a
/// waiting message may be when the chat shows up, so a long wait does not pop up old ones.
const UNLISTED_KEPT: chrono::TimeDelta = chrono::TimeDelta::minutes(30);
/// How much older than the chat's first sighting a waiting message may be: written just before
/// it, or clocks that differ. Older history (a team or chat joined with its past messages) stays
/// quiet.
const UNLISTED_GRACE: chrono::TimeDelta = chrono::TimeDelta::minutes(5);
const LATE_ARRIVALS_KEPT: usize = 500;
/// How old a message may be to count as arrived just now: not what came while the computer slept.
const JUST_NOW: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

#[derive(Default)]
pub struct LateArrivals {
    keys: HashSet<(String, String)>,
    order: VecDeque<(String, String)>,
}

impl LateArrivals {
    pub fn insert(&mut self, conversation_id: &str, message_ids: Vec<String>) {
        for message_id in message_ids {
            let key = (conversation_id.to_owned(), message_id);
            if self.keys.insert(key.clone()) {
                self.order.push_back(key);
            }
        }
        while self.order.len() > LATE_ARRIVALS_KEPT {
            if let Some(oldest) = self.order.pop_front() {
                self.keys.remove(&oldest);
            }
        }
    }

    pub fn contains(&self, conversation_id: &str, message_id: &str) -> bool {
        self.keys
            .contains(&(conversation_id.to_owned(), message_id.to_owned()))
    }
}

/// New messages of others whether read or not: the conversation in front marks itself as read, at
/// times before its new message is there.
#[derive(Default)]
struct JustArrived {
    known: HashMap<(String, String), DateTime<Utc>>,
    waiting: Vec<Incoming>,
}

impl JustArrived {
    fn is_new(&mut self, record: &MessageRecord) -> bool {
        let now = Utc::now();
        self.known
            .retain(|_, created_at| now - *created_at < JUST_NOW);
        let key = (record.conversation_id.clone(), record.message_id.clone());
        now - record.created_at < JUST_NOW && self.known.insert(key, record.created_at).is_none()
    }
}

pub struct IncomingTracker {
    started: DateTime<Utc>,
    watermarks: HashMap<String, DateTime<Utc>>,
    /// My user ids in the account's other loaded orgs. A chat that a guest org lists can carry
    /// what I wrote under my home id, and the other way round.
    own_elsewhere: Vec<String>,
    /// Chats whose messages came before the chat list had them, the first messages of a new
    /// chat, and since when. Their watermark stays, so the messages count once it does.
    unlisted: HashMap<String, DateTime<Utc>>,
    just_arrived: JustArrived,
}

impl IncomingTracker {
    pub fn new(started: DateTime<Utc>) -> Self {
        IncomingTracker {
            started,
            watermarks: HashMap::new(),
            own_elsewhere: Vec::new(),
            unlisted: HashMap::new(),
            just_arrived: JustArrived::default(),
        }
    }

    /// The messages that arrived since the last call, for the conversation in front.
    pub fn take_just_arrived(&mut self) -> Vec<Incoming> {
        std::mem::take(&mut self.just_arrived.waiting)
    }

    fn note_just_arrived(
        &mut self,
        records: &[MessageRecord],
        store: &Store,
        sidebar: &Sidebar,
        my_user_id: Option<&str>,
    ) {
        for record in records {
            if record.created_at > self.started
                && !record.deleted
                && record.call_event_json.is_none()
                && !is_own(record, my_user_id, &self.own_elsewhere)
                && self.just_arrived.is_new(record)
            {
                let incoming = build_incoming(record, store, sidebar, my_user_id);
                self.just_arrived.waiting.extend(incoming);
            }
        }
    }

    /// The messages missed since a drop or a sleep are about to be read, for all chats at once: old
    /// ones stay quiet.
    pub fn catches_up(&mut self, now: DateTime<Utc>) {
        self.started = self.started.max(now - UNLISTED_KEPT);
    }

    pub fn set_own_elsewhere(&mut self, user_ids: Vec<String>) {
        self.own_elsewhere = user_ids;
    }

    pub fn collect(
        &mut self,
        store: &Store,
        sidebar: &Sidebar,
        my_user_id: Option<&str>,
        late_arrivals: &LateArrivals,
        conversation_id: &str,
    ) -> Vec<Incoming> {
        let now = Utc::now();
        if chat_context(sidebar, conversation_id).is_none() {
            self.unlisted
                .entry(conversation_id.to_owned())
                .or_insert(now);
            return Vec::new();
        }
        let waited_until = self.unlisted.get(conversation_id).map(|since| {
            let seen = self
                .watermarks
                .get(conversation_id)
                .copied()
                .unwrap_or(self.started);
            seen.max(*since - UNLISTED_GRACE)
                .max(now - UNLISTED_KEPT)
                .max(self.started)
        });
        // A chat that waited can hold more new messages than one look reads, so it reads all of
        // them: at most the last 30 minutes, and its first message is not cut off. It stops
        // waiting only once that read worked; a failed one is tried again on the next look.
        let records = match waited_until {
            Some(seen) => store.messages_between(conversation_id, seen, DateTime::<Utc>::MAX_UTC),
            None => store.messages(conversation_id, None, RECENT_WINDOW),
        };
        let Ok(records) = records else {
            return Vec::new();
        };
        if let Some(seen) = waited_until {
            self.unlisted.remove(conversation_id);
            self.watermarks.insert(conversation_id.to_owned(), seen);
        }
        let records = records
            .into_iter()
            .filter(|record| !late_arrivals.contains(&record.conversation_id, &record.message_id))
            .collect();
        self.fresh(records, store, sidebar, my_user_id)
    }

    /// The waiting messages of chats the chat list now has.
    pub fn collect_unlisted(
        &mut self,
        store: &Store,
        sidebar: &Sidebar,
        my_user_id: Option<&str>,
        late_arrivals: &LateArrivals,
    ) -> Vec<Incoming> {
        // A chat still not listed after the wait is given up: what it holds counts as seen,
        // except its last few minutes, which may hold a message that arrived just now.
        let now = Utc::now();
        let watermarks = &mut self.watermarks;
        self.unlisted.retain(|conversation_id, since| {
            let given_up =
                now - *since > UNLISTED_KEPT && chat_context(sidebar, conversation_id).is_none();
            if given_up {
                let seen = watermarks.entry(conversation_id.clone()).or_default();
                *seen = (*seen).max(now - UNLISTED_GRACE);
            }
            !given_up
        });
        let listed: Vec<String> = self
            .unlisted
            .keys()
            .filter(|conversation_id| chat_context(sidebar, conversation_id).is_some())
            .cloned()
            .collect();
        listed
            .iter()
            .flat_map(|conversation_id| {
                self.collect(store, sidebar, my_user_id, late_arrivals, conversation_id)
            })
            .collect()
    }

    pub fn has_unlisted(&self) -> bool {
        !self.unlisted.is_empty()
    }

    fn fresh(
        &mut self,
        records: Vec<MessageRecord>,
        store: &Store,
        sidebar: &Sidebar,
        my_user_id: Option<&str>,
    ) -> Vec<Incoming> {
        self.note_just_arrived(&records, store, sidebar, my_user_id);
        let mut incoming = Vec::new();
        let newest_own = newest_own_message(&records, my_user_id, &self.own_elsewhere);
        for record in records {
            let watermark = self
                .watermarks
                .get(&record.conversation_id)
                .copied()
                .unwrap_or(self.started)
                .max(self.started);
            if record.created_at <= watermark {
                continue;
            }
            self.watermarks
                .insert(record.conversation_id.clone(), record.created_at);
            if record.deleted
                || record.call_event_json.is_some()
                || is_own(&record, my_user_id, &self.own_elsewhere)
                || seen_elsewhere(
                    &record,
                    sidebar,
                    my_user_id,
                    &self.own_elsewhere,
                    &newest_own,
                )
            {
                continue;
            }
            if let Some(entry) = build_incoming(&record, store, sidebar, my_user_id) {
                incoming.push(entry);
            }
        }
        incoming
    }
}

fn is_own(record: &MessageRecord, my_user_id: Option<&str>, own_elsewhere: &[String]) -> bool {
    record.sender_id.as_deref().is_some_and(|sender| {
        my_user_id == Some(sender) || own_elsewhere.iter().any(|mine| mine == sender)
    })
}

/// Teams' "Mute until I join or send a message": a message of mine anywhere in the cached
/// chat, or a call in it that I was in. A join is known once that call has ended.
fn took_part(store: &Store, conversation_id: &str, my_user_id: Option<&str>) -> bool {
    let Some(me) = my_user_id else {
        return false;
    };
    store.has_message_from(conversation_id, me).unwrap_or(false)
        || store
            .call_events_naming(conversation_id, me)
            .unwrap_or_default()
            .iter()
            .filter_map(|json| teams_core::CallEvent::from_json(json))
            .any(|event| event.joined_by(me))
}

fn newest_own_message(
    records: &[MessageRecord],
    my_user_id: Option<&str>,
    own_elsewhere: &[String],
) -> HashMap<String, DateTime<Utc>> {
    let mut newest = HashMap::new();
    for record in records
        .iter()
        .filter(|record| is_own(record, my_user_id, own_elsewhere))
    {
        let entry = newest
            .entry(record.conversation_id.clone())
            .or_insert(record.created_at);
        *entry = (*entry).max(record.created_at);
    }
    newest
}

fn seen_elsewhere(
    record: &MessageRecord,
    sidebar: &Sidebar,
    my_user_id: Option<&str>,
    own_elsewhere: &[String],
    newest_own: &HashMap<String, DateTime<Utc>>,
) -> bool {
    let read_on_another_device = sidebar
        .chats
        .iter()
        .find(|chat| chat.id == record.conversation_id)
        .and_then(|chat| chat.last_read_at)
        .is_some_and(|read_at| read_at >= record.created_at);
    let answered_later = newest_own
        .get(&record.conversation_id)
        .is_some_and(|own_at| *own_at >= record.created_at);
    read_on_another_device || answered_later || reacted_by_me(record, my_user_id, own_elsewhere)
}

fn reacted_by_me(
    record: &MessageRecord,
    my_user_id: Option<&str>,
    own_elsewhere: &[String],
) -> bool {
    teams_core::reactions(record).iter().any(|reaction| {
        reaction.user_id.as_deref().is_some_and(|user_id| {
            my_user_id == Some(user_id) || own_elsewhere.iter().any(|mine| mine == user_id)
        })
    })
}

pub fn build_incoming(
    record: &MessageRecord,
    store: &Store,
    sidebar: &Sidebar,
    my_user_id: Option<&str>,
) -> Option<Incoming> {
    let (kind, chat_name) = chat_context(sidebar, &record.conversation_id)?;
    let signals = match kind {
        ChatKind::Channel { .. } => channel_signals(record, store, sidebar, my_user_id),
        _ => ChannelSignals::default(),
    };
    let chat = chat_signals(store, sidebar, &record.conversation_id, my_user_id);
    let muted = is_muted_chat(sidebar, &record.conversation_id);
    // A muted chat notifies for personal mentions only, not for @everyone, as in Teams (MC793965).
    let personal = mentions_me(record, my_user_id);
    let everyone = !muted
        && !matches!(kind, ChatKind::Channel { .. })
        && teams_core::mentions_whole_chat(record);
    Some(Incoming {
        conversation_id: record.conversation_id.clone(),
        message_id: record.message_id.clone(),
        kind,
        chat_title: chat_name,
        sender_id: record.sender_id.clone(),
        sender_name: record.sender_name.clone().unwrap_or_default(),
        preview: preview_of(record),
        mentions_me: personal || everyone,
        everyone_only: everyone && !personal,
        mentions_everyone: everyone,
        muted,
        signals,
        chat,
        created_at: record.created_at,
        importance: record.importance,
    })
}

fn chat_signals(
    store: &Store,
    sidebar: &Sidebar,
    conversation_id: &str,
    my_user_id: Option<&str>,
) -> ChatSignals {
    let meeting_chat = sidebar
        .chats
        .iter()
        .find(|chat| chat.id == conversation_id && chat.kind.eq_ignore_ascii_case("meeting"));
    let meeting = meeting_chat.is_some();
    let participated = meeting && took_part(store, conversation_id, my_user_id);
    ChatSignals {
        meeting,
        participated,
        meeting_answer: meeting_chat.and_then(|chat| chat.meeting_answer),
        ..ChatSignals::default()
    }
}

fn is_muted_chat(sidebar: &Sidebar, conversation_id: &str) -> bool {
    sidebar
        .chats
        .iter()
        .any(|chat| chat.id == conversation_id && chat.muted)
}

fn chat_context(sidebar: &Sidebar, conversation_id: &str) -> Option<(ChatKind, String)> {
    if let Some(chat) = sidebar.chats.iter().find(|chat| chat.id == conversation_id) {
        let kind = if chat.kind.eq_ignore_ascii_case("oneOnOne") {
            ChatKind::Direct
        } else {
            ChatKind::Group {
                member_count: chat.members.len().max(2),
            }
        };
        return Some((kind, chat_title(chat)));
    }
    sidebar.teams.iter().find_map(|team| {
        team.channels
            .iter()
            .find(|channel| channel.id == conversation_id)
            .map(|channel| {
                (
                    ChatKind::Channel {
                        team: team.team.name.clone(),
                        channel: channel.name.clone(),
                    },
                    channel.name.clone(),
                )
            })
    })
}

fn channel_signals(
    record: &MessageRecord,
    store: &Store,
    sidebar: &Sidebar,
    my_user_id: Option<&str>,
) -> ChannelSignals {
    let in_my_thread = match (record.reply_to_id.as_deref(), my_user_id) {
        (Some(root_id), Some(me)) => store
            .thread_has_sender(&record.conversation_id, root_id, me)
            .unwrap_or(false),
        _ => false,
    };
    let group_kinds: Vec<GroupMentionKind> = teams_core::mentions(record)
        .iter()
        .filter(|mention| mention.group)
        .map(|mention| mention.group_kind.unwrap_or(GroupMentionKind::Channel))
        .collect();
    ChannelSignals {
        mentions_channel: group_kinds.contains(&GroupMentionKind::Channel),
        mentions_team: group_kinds.contains(&GroupMentionKind::Team),
        mentions_other_group: group_kinds.contains(&GroupMentionKind::Chat),
        mentions_tag: group_kinds.contains(&GroupMentionKind::Tag),
        in_my_thread,
        hidden: channel_hidden(sidebar, &record.conversation_id),
        is_reply: record.reply_to_id.is_some(),
        notifications: channel_notifications(sidebar, &record.conversation_id),
    }
}

/// A channel message that waited before its toast, with its text and the channel's settings as they
/// are now. `None` once it was deleted.
pub fn after_waiting(mut incoming: Incoming, store: &Store, sidebar: &Sidebar) -> Option<Incoming> {
    let record = store
        .messages_between(
            &incoming.conversation_id,
            incoming.created_at,
            incoming.created_at,
        )
        .unwrap_or_default()
        .into_iter()
        .find(|record| record.message_id == incoming.message_id);
    if let Some(record) = record {
        if record.deleted {
            return None;
        }
        incoming.preview = preview_of(&record);
    }
    incoming.signals.hidden = channel_hidden(sidebar, &incoming.conversation_id);
    incoming.signals.notifications = channel_notifications(sidebar, &incoming.conversation_id);
    Some(incoming)
}

fn channel_notifications(sidebar: &Sidebar, conversation_id: &str) -> ChannelNotifications {
    sidebar
        .teams
        .iter()
        .find(|team| {
            team.channels
                .iter()
                .any(|channel| channel.id == conversation_id)
        })
        .map(|team| team.channel_notifications(conversation_id))
        .unwrap_or_default()
}

fn channel_hidden(sidebar: &Sidebar, conversation_id: &str) -> bool {
    sidebar.teams.iter().any(|team| {
        team.channels
            .iter()
            .any(|channel| channel.id == conversation_id)
            && (team.hidden
                || team
                    .hidden_channel_ids
                    .iter()
                    .any(|channel_id| channel_id == conversation_id))
    })
}

pub(crate) fn mentions_me(record: &MessageRecord, my_user_id: Option<&str>) -> bool {
    let Some(me) = my_user_id else {
        return false;
    };
    teams_core::mentions(record)
        .iter()
        .filter_map(|mention| mention.mentioned_user())
        .any(|mentioned| same_user(mentioned, me))
}

pub fn preview_of(record: &MessageRecord) -> Preview {
    if let Some(preview) = teams_core::preview_with_emoji(&record.body_html) {
        return if preview.emoji.is_empty() && preview.mentions.is_empty() {
            Preview::Text(preview.text)
        } else {
            Preview::EmojiText(preview)
        };
    }
    // The line of the chat list, but a picture with its icon and a file by its name.
    let attachments = teams_core::attachments(record);
    match teams_core::message_preview(&record.body_html, &attachments) {
        Some(line) if line == teams_core::IMAGE_PREVIEW => Preview::Image,
        Some(line) if line != teams_core::FILE_PREVIEW => Preview::Text(localized_preview(&line)),
        _ => {
            let mut names = attachments
                .into_iter()
                .filter_map(|attachment| attachment.name);
            let name = names.next();
            Preview::Text(name.unwrap_or_else(|| app_base::ui_locale::tr("state.notify.file")))
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::Duration;
    use store::{
        ChannelNotificationLevel, ChannelRecord, ChatRecord, MemberRecord, SidebarTeam, TeamRecord,
    };
    use teams_core::DesktopNotifications;

    use super::*;
    use crate::notify::rules::{Decision, Environment, Settings, decide};

    fn sidebar() -> Sidebar {
        Sidebar {
            chats: vec![
                ChatRecord {
                    id: "direct".into(),
                    kind: "oneOnOne".into(),
                    title: "Mara".into(),
                    ..Default::default()
                },
                ChatRecord {
                    id: "group".into(),
                    kind: "group".into(),
                    title: "Team".into(),
                    members: vec![MemberRecord::default(); 5],
                    ..Default::default()
                },
            ],
            teams: vec![
                team("team-open", false, &["channel-open"], &[]),
                team("team-hidden", true, &["channel-in-hidden-team"], &[]),
                team(
                    "team-partial",
                    false,
                    &["channel-hidden", "channel-shown"],
                    &["channel-hidden"],
                ),
            ],
        }
    }

    fn team(
        team_id: &str,
        hidden: bool,
        channel_ids: &[&str],
        hidden_channel_ids: &[&str],
    ) -> SidebarTeam {
        SidebarTeam {
            access: Default::default(),
            rights: Default::default(),
            team: TeamRecord {
                id: team_id.into(),
                name: "Team".into(),
            },
            channels: channel_ids
                .iter()
                .map(|id| ChannelRecord {
                    id: (*id).into(),
                    team_id: team_id.into(),
                    name: "General".into(),
                    membership_type: None,
                    last_message_at: None,
                    unread: false,
                })
                .collect(),
            hidden,
            hidden_channel_ids: hidden_channel_ids
                .iter()
                .map(|id| (*id).to_owned())
                .collect(),
            threaded_channel_ids: Vec::new(),
            notifications: HashMap::new(),
            mentions: Default::default(),
        }
    }

    fn collect_one(message: MessageRecord, store: &Store) -> Incoming {
        build_incoming(&message, store, &sidebar(), Some("me")).unwrap()
    }

    fn record(conversation: &str, sender: &str, at: DateTime<Utc>, html: &str) -> MessageRecord {
        MessageRecord {
            subject: None,
            conversation_id: conversation.into(),
            message_id: format!("{conversation}-{}", at.timestamp_millis()),
            reply_to_id: None,
            sender_id: Some(sender.into()),
            sender_name: Some("Sender".into()),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            created_at: at,
            edited_at: None,
            deleted: false,
            body_html: html.into(),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        }
    }

    #[test]
    fn incoming_in_a_muted_chat_is_marked_muted() {
        let mut quiet = sidebar();
        quiet.chats[1].muted = true;
        let message = record("group", "u1", Utc::now(), "hi");
        let store = Store::open_in_memory().unwrap();
        let build =
            |sidebar: &Sidebar| build_incoming(&message, &store, sidebar, Some("me")).unwrap();
        assert!(build(&quiet).muted);
        assert!(!build(&sidebar()).muted);
    }

    #[test]
    fn meeting_chats_know_whether_i_took_part() {
        let mut with_meeting = sidebar();
        with_meeting.chats[1].kind = "meeting".into();
        let store = Store::open_in_memory().unwrap();
        let message = record("group", "u1", Utc::now(), "hi");
        let first = build_incoming(&message, &store, &with_meeting, Some("me")).unwrap();
        assert!(first.chat.meeting);
        assert!(!first.chat.participated);
        let own = record("group", "me", Utc::now() - Duration::minutes(1), "hello");
        store.upsert_messages(&[own]).unwrap();
        let later = build_incoming(&message, &store, &with_meeting, Some("me")).unwrap();
        assert!(later.chat.participated);
        assert!(
            !build_incoming(&message, &store, &sidebar(), Some("me"))
                .unwrap()
                .chat
                .meeting
        );
    }

    #[test]
    fn joining_the_meeting_counts_as_taking_part_without_writing() {
        let mut with_meeting = sidebar();
        with_meeting.chats[1].kind = "meeting".into();
        let store = Store::open_in_memory().unwrap();
        let call = |id: &str, participants: &[&str], minutes: i64| {
            let mut event = record("group", "", Utc::now() - Duration::minutes(minutes), "");
            event.message_id = format!("call-{id}");
            event.sender_id = None;
            event.call_event_json = Some(
                teams_core::CallEvent {
                    huddle: false,
                    phase: teams_core::CallPhase::Ended,
                    call_type: teams_core::CallType::Meeting,
                    call_id: id.to_owned(),
                    duration_seconds: Some(1800),
                    initiator_id: Some("u1".to_owned()),
                    initiator_name: None,
                    participant_ids: participants.iter().map(|id| (*id).to_owned()).collect(),
                    participant_names: Vec::new(),
                    recording: None,
                }
                .to_json(),
            );
            event
        };
        let message = record("group", "u1", Utc::now(), "hi");
        store
            .upsert_messages(&[call("a", &["u1", "u2"], 90)])
            .unwrap();
        // A started call lists nobody yet, so it does not count.
        let mut started = call("s", &[], 30);
        started.call_event_json = started.call_event_json.map(|json| {
            let mut event = teams_core::CallEvent::from_json(&json).unwrap();
            event.phase = teams_core::CallPhase::Started;
            event.to_json()
        });
        store.upsert_messages(&[started]).unwrap();
        let without_me = build_incoming(&message, &store, &with_meeting, Some("me")).unwrap();
        assert!(!without_me.chat.participated);
        store
            .upsert_messages(&[call("b", &["u1", "me"], 60)])
            .unwrap();
        let joined = build_incoming(&message, &store, &with_meeting, Some("me")).unwrap();
        assert!(joined.chat.participated);
    }

    #[test]
    fn a_join_counts_however_much_was_written_after_it() {
        let mut with_meeting = sidebar();
        with_meeting.chats[1].kind = "meeting".into();
        let store = Store::open_in_memory().unwrap();
        let mut joined = record("group", "", Utc::now() - Duration::days(7), "");
        joined.message_id = "call-last-week".into();
        joined.sender_id = None;
        joined.call_event_json = Some(
            teams_core::CallEvent {
                huddle: false,
                phase: teams_core::CallPhase::Ended,
                call_type: teams_core::CallType::Meeting,
                call_id: "last-week".into(),
                duration_seconds: Some(1800),
                initiator_id: Some("u1".into()),
                initiator_name: None,
                participant_ids: vec!["u1".into(), "me".into()],
                participant_names: Vec::new(),
                recording: None,
            }
            .to_json(),
        );
        let chatter: Vec<_> = (1..=40)
            .map(|minutes| record("group", "u1", Utc::now() - Duration::minutes(minutes), "hi"))
            .collect();
        store.upsert_messages(&[joined]).unwrap();
        store.upsert_messages(&chatter).unwrap();
        let message = record("group", "u1", Utc::now(), "hi");
        let incoming = build_incoming(&message, &store, &with_meeting, Some("me")).unwrap();
        assert!(incoming.chat.participated);
    }

    #[test]
    fn a_new_chats_first_message_counts_once_the_chat_list_has_it() {
        let start = Utc::now() - Duration::minutes(1);
        let store = Store::open_in_memory().unwrap();
        store
            .upsert_messages(&[record("new", "u1", start + Duration::seconds(5), "hi")])
            .unwrap();
        let late = LateArrivals::default();
        let mut listed = sidebar();
        listed.chats.push(ChatRecord {
            id: "new".into(),
            kind: "oneOnOne".into(),
            title: "Ada".into(),
            ..Default::default()
        });
        let mut tracker = IncomingTracker::new(start);

        assert!(
            tracker
                .collect(&store, &sidebar(), Some("me"), &late, "new")
                .is_empty()
        );
        assert!(tracker.has_unlisted());
        assert!(
            tracker
                .collect_unlisted(&store, &sidebar(), Some("me"), &late)
                .is_empty()
        );
        let found = tracker.collect_unlisted(&store, &listed, Some("me"), &late);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].preview, Preview::Text("hi".into()));
        assert!(!tracker.has_unlisted());
        assert!(
            tracker
                .collect_unlisted(&store, &listed, Some("me"), &late)
                .is_empty()
        );
        assert!(
            tracker
                .collect(&store, &listed, Some("me"), &late, "new")
                .is_empty()
        );
    }

    #[test]
    fn old_missed_messages_stay_quiet_when_they_are_read() {
        let now = Utc::now();
        let store = Store::open_in_memory().unwrap();
        let mut listed = sidebar();
        listed.chats.push(ChatRecord {
            id: "missed".into(),
            kind: "oneOnOne".into(),
            title: "Ada".into(),
            ..Default::default()
        });
        store
            .upsert_messages(&[
                record("missed", "u1", now - Duration::hours(3), "old"),
                record("missed", "u1", now - Duration::minutes(1), "recent"),
            ])
            .unwrap();
        let late = LateArrivals::default();
        let mut tracker = IncomingTracker::new(now - Duration::hours(9));
        tracker.catches_up(now);
        let found = tracker.collect(&store, &listed, Some("me"), &late, "missed");
        let shown: Vec<_> = found.iter().map(|incoming| &incoming.preview).collect();
        assert_eq!(shown, [&Preview::Text("recent".into())]);
    }

    #[test]
    fn a_new_chat_listed_after_many_messages_announces_its_first() {
        let start = Utc::now() - Duration::minutes(1);
        let store = Store::open_in_memory().unwrap();
        let records: Vec<_> = (0..=RECENT_WINDOW as i64)
            .map(|index| {
                let at = start + Duration::seconds(5 + index);
                record("new", "u1", at, &index.to_string())
            })
            .collect();
        store.upsert_messages(&records).unwrap();
        let late = LateArrivals::default();
        let mut listed = sidebar();
        listed.chats.push(ChatRecord {
            id: "new".into(),
            kind: "group".into(),
            title: "Project".into(),
            ..Default::default()
        });
        let mut tracker = IncomingTracker::new(start);
        assert!(
            tracker
                .collect(&store, &sidebar(), Some("me"), &late, "new")
                .is_empty()
        );

        // More messages than one look reads came before the chat list had the chat.
        let found = tracker.collect_unlisted(&store, &listed, Some("me"), &late);
        assert_eq!(found.len(), RECENT_WINDOW + 1);
        assert_eq!(found[0].preview, Preview::Text("0".into()));
        assert!(
            tracker
                .collect(&store, &listed, Some("me"), &late, "new")
                .is_empty()
        );
    }

    #[test]
    fn a_chat_listed_late_announces_what_waited_unless_it_waited_too_long() {
        let now = Utc::now();
        let start = now - Duration::hours(2);
        let late = LateArrivals::default();
        let mut listed = sidebar();
        listed.chats.push(ChatRecord {
            id: "new".into(),
            kind: "oneOnOne".into(),
            title: "Ada".into(),
            ..Default::default()
        });
        let previews = |found: Vec<Incoming>| -> Vec<Preview> {
            found.into_iter().map(|found| found.preview).collect()
        };
        let texts = |texts: &[&str]| -> Vec<Preview> {
            texts
                .iter()
                .map(|text| Preview::Text((*text).into()))
                .collect()
        };
        let store_ages = |ages: &[i64]| {
            let store = Store::open_in_memory().unwrap();
            let records: Vec<_> = ages
                .iter()
                .map(|age| record("new", "u1", now - Duration::minutes(*age), &age.to_string()))
                .collect();
            store.upsert_messages(&records).unwrap();
            store
        };
        for by_reload in [true, false] {
            let listed_now = |tracker: &mut IncomingTracker, store: &Store| {
                if by_reload {
                    tracker.collect_unlisted(store, &listed, Some("me"), &late)
                } else {
                    tracker.collect(store, &listed, Some("me"), &late, "new")
                }
            };
            // Listed ten minutes after its first message: that counts, history before does not.
            let store = store_ages(&[25, 9]);
            let mut tracker = IncomingTracker::new(start);
            tracker
                .unlisted
                .insert("new".into(), now - Duration::minutes(10));
            let found = listed_now(&mut tracker, &store);
            assert_eq!(previews(found), texts(&["9"]), "by reload: {by_reload}");
            assert!(!tracker.has_unlisted());

            // Listed after a long wait: only what is at most 30 minutes old.
            let store = store_ages(&[39, 29]);
            let mut tracker = IncomingTracker::new(start);
            tracker
                .unlisted
                .insert("new".into(), now - Duration::minutes(40));
            let found = listed_now(&mut tracker, &store);
            assert_eq!(previews(found), texts(&["29"]), "by reload: {by_reload}");
        }

        // A chat still unlisted after the wait is given up, and its old messages stay quiet when
        // it shows up later; one that came just before, or a newer one, still counts.
        let store = store_ages(&[39, 1]);
        let mut tracker = IncomingTracker::new(start);
        tracker
            .unlisted
            .insert("new".into(), now - Duration::minutes(40));
        assert!(
            tracker
                .collect_unlisted(&store, &sidebar(), Some("me"), &late)
                .is_empty()
        );
        assert!(!tracker.has_unlisted());
        let fresh = record("new", "u1", Utc::now() + Duration::seconds(1), "fresh");
        store.upsert_messages(&[fresh]).unwrap();
        let found = tracker.collect(&store, &listed, Some("me"), &late, "new");
        assert_eq!(previews(found), texts(&["1", "fresh"]));
    }

    #[test]
    fn history_before_start_is_ignored() {
        let start = Utc::now();
        let mut tracker = IncomingTracker::new(start);
        let old = record("direct", "u1", start - Duration::minutes(5), "alt");
        let new = record("direct", "u1", start + Duration::seconds(5), "neu");
        let found = tracker.fresh(
            vec![old, new],
            &Store::open_in_memory().unwrap(),
            &sidebar(),
            Some("me"),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].preview, Preview::Text("neu".into()));
    }

    #[test]
    fn same_message_is_not_reported_twice() {
        let start = Utc::now();
        let mut tracker = IncomingTracker::new(start);
        let message = record("direct", "u1", start + Duration::seconds(5), "neu");
        let store = Store::open_in_memory().unwrap();
        let sidebar = sidebar();
        let first = tracker.fresh(vec![message.clone()], &store, &sidebar, None);
        assert_eq!(first.len(), 1);
        assert!(
            tracker
                .fresh(vec![message], &store, &sidebar, None)
                .is_empty()
        );
    }

    #[test]
    fn own_messages_from_other_devices_are_skipped() {
        let start = Utc::now();
        let mut tracker = IncomingTracker::new(start);
        let own = record("direct", "me", start + Duration::seconds(5), "ich");
        let store = Store::open_in_memory().unwrap();
        let found = tracker.fresh(vec![own], &store, &sidebar(), Some("me"));
        assert!(found.is_empty());
    }

    #[test]
    fn what_i_wrote_under_my_id_in_another_org_is_skipped() {
        let start = Utc::now();
        let store = Store::open_in_memory().unwrap();
        let theirs = record("group", "them", start + Duration::seconds(5), "hello");
        let own = record(
            "group",
            "me-at-home",
            start + Duration::seconds(6),
            "answer",
        );
        let later = record("group", "them", start + Duration::seconds(7), "thanks");

        let mut unaware = IncomingTracker::new(start);
        let found = unaware.fresh(
            vec![theirs.clone(), own.clone(), later.clone()],
            &store,
            &sidebar(),
            Some("me-as-guest"),
        );
        assert_eq!(found.len(), 3);

        let mut tracker = IncomingTracker::new(start);
        tracker.set_own_elsewhere(vec!["me-at-home".to_owned()]);
        let found = tracker.fresh(
            vec![theirs, own, later.clone()],
            &store,
            &sidebar(),
            Some("me-as-guest"),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].message_id, later.message_id);

        let mut reacted = record("direct", "them", start + Duration::seconds(8), "link");
        reacted.reactions_json =
            r#"[{"reaction_type":"👍","user_id":"me-at-home","user_name":null,"created_at":null}]"#
                .into();
        let found = tracker.fresh(vec![reacted], &store, &sidebar(), Some("me-as-guest"));
        assert!(found.is_empty());
    }

    #[test]
    fn message_first_stored_by_my_reaction_from_the_phone_is_skipped() {
        let start = Utc::now();
        let mut tracker = IncomingTracker::new(start);
        let mut reacted = record("direct", "u1", start + Duration::seconds(5), "PR link");
        reacted.reactions_json =
            r#"[{"reaction_type":"👍🏼","user_id":"me","user_name":null,"created_at":null}]"#.into();
        let mut liked_by_other = record("group", "u1", start + Duration::seconds(6), "hi");
        liked_by_other.reactions_json =
            r#"[{"reaction_type":"👍","user_id":"u2","user_name":null,"created_at":null}]"#.into();
        let store = Store::open_in_memory().unwrap();
        let found = tracker.fresh(
            vec![reacted, liked_by_other],
            &store,
            &sidebar(),
            Some("me"),
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].conversation_id, "group");
    }

    #[test]
    fn message_stored_late_by_an_update_is_not_an_arrival() {
        let start = Utc::now();
        let store = Store::open_in_memory().unwrap();
        let late = record("direct", "u1", start + Duration::seconds(5), "PR link");
        let arrived = record("direct", "u1", start + Duration::seconds(6), "neu");
        store.upsert_messages(&[late.clone(), arrived]).unwrap();
        let mut late_arrivals = LateArrivals::default();
        late_arrivals.insert("direct", vec![late.message_id.clone()]);
        let found = IncomingTracker::new(start).collect(
            &store,
            &sidebar(),
            Some("me"),
            &late_arrivals,
            "direct",
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].preview, Preview::Text("neu".into()));
    }

    #[test]
    fn late_arrivals_forget_the_oldest_beyond_the_limit() {
        let mut late_arrivals = LateArrivals::default();
        late_arrivals.insert(
            "c",
            (0..=LATE_ARRIVALS_KEPT).map(|n| n.to_string()).collect(),
        );
        assert!(!late_arrivals.contains("c", "0"));
        assert!(late_arrivals.contains("c", "1"));
        assert!(late_arrivals.contains("c", &LATE_ARRIVALS_KEPT.to_string()));
        assert!(!late_arrivals.contains("other", "1"));
    }

    #[test]
    fn message_read_on_another_device_is_skipped() {
        let start = Utc::now();
        let at = start + Duration::seconds(5);
        let store = Store::open_in_memory().unwrap();
        let mut read = sidebar();
        read.chats[0].last_read_at = Some(at);
        let found = IncomingTracker::new(start).fresh(
            vec![record("direct", "u1", at, "x")],
            &store,
            &read,
            Some("me"),
        );
        assert!(found.is_empty());
        read.chats[0].last_read_at = Some(at - Duration::milliseconds(1));
        let found = IncomingTracker::new(start).fresh(
            vec![record("direct", "u1", at, "x")],
            &store,
            &read,
            Some("me"),
        );
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn message_answered_from_another_device_is_skipped() {
        let start = Utc::now();
        let theirs = record("direct", "u1", start + Duration::seconds(5), "frage");
        let mine = record("direct", "me", start + Duration::seconds(9), "antwort");
        let store = Store::open_in_memory().unwrap();
        let found = IncomingTracker::new(start).fresh(
            vec![theirs.clone(), mine],
            &store,
            &sidebar(),
            Some("me"),
        );
        assert!(found.is_empty());
        let found = IncomingTracker::new(start).fresh(vec![theirs], &store, &sidebar(), Some("me"));
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn detects_mention_of_me_and_group_size() {
        let start = Utc::now();
        let mut message = record(
            "group",
            "u1",
            start + Duration::seconds(5),
            "<at>Me</at> hi",
        );
        message.mentions_json = r#"[{"user_id":"me","name":"Me"}]"#.into();
        let found = collect_one(message.clone(), &Store::open_in_memory().unwrap());
        assert!(found.mentions_me);
        assert_eq!(found.kind, ChatKind::Group { member_count: 5 });
        let other = build_incoming(
            &message,
            &Store::open_in_memory().unwrap(),
            &sidebar(),
            Some("other"),
        );
        assert!(!other.unwrap().mentions_me);
    }

    #[test]
    fn everyone_in_a_group_chat_counts_as_a_mention_but_a_channel_mention_does_not() {
        let store = Store::open_in_memory().unwrap();
        let mut message = record("group", "u1", Utc::now(), "<at>Everyone</at>");
        message.mentions_json =
            r#"[{"user_id":null,"name":"Everyone","target_id":"group","group":true}]"#.into();
        assert!(collect_one(message, &store).mentions_me);
        let mut post = record("channel-open", "u1", Utc::now(), "<at>channel</at>");
        post.mentions_json =
            r#"[{"user_id":null,"name":"channel","target_id":"channel-open","group":true}]"#.into();
        assert!(!collect_one(post, &store).mentions_me);
    }

    #[test]
    fn a_muted_chat_notifies_for_my_name_but_not_for_everyone() {
        let store = Store::open_in_memory().unwrap();
        let message = |mentions: &str| {
            let mut message = record("group", "u1", Utc::now(), "hi");
            message.mentions_json = mentions.into();
            message
        };
        let plain = message("[]");
        let everyone =
            message(r#"[{"user_id":null,"name":"Everyone","target_id":"group","group":true}]"#);
        let personal = message(r#"[{"user_id":"me","name":"Me"}]"#);
        let both = message(
            r#"[{"user_id":"me","name":"Me"},{"user_id":null,"name":"Everyone","target_id":"group","group":true}]"#,
        );
        let decision_with =
            |message: &MessageRecord, sidebar: &Sidebar, desktop: DesktopNotifications| {
                let mut incoming = build_incoming(message, &store, sidebar, Some("me")).unwrap();
                incoming.chat.desktop = desktop;
                decide(&Settings::default(), &incoming, Environment::default())
            };
        let decision = |message: &MessageRecord, sidebar: &Sidebar| {
            decision_with(message, sidebar, DesktopNotifications::MatchAllChats)
        };
        let silent = Decision {
            toast: false,
            sound: false,
            urgent_sound: false,
        };
        let audible = Decision {
            toast: true,
            sound: true,
            urgent_sound: false,
        };
        let mut muted = sidebar();
        muted.chats[1].muted = true;
        assert_eq!(decision(&plain, &muted), silent);
        assert_eq!(decision(&everyone, &muted), silent);
        assert_eq!(decision(&personal, &muted), audible);
        assert_eq!(decision(&both, &muted), audible);
        assert_eq!(decision(&everyone, &sidebar()), audible);
        // The tray mention dot follows mentions_me, so a muted @everyone must not set it.
        let incoming = build_incoming(&everyone, &store, &muted, Some("me")).unwrap();
        assert!(incoming.muted && !incoming.mentions_me);
        assert_eq!(
            decision_with(&everyone, &muted, DesktopNotifications::On),
            silent
        );
        assert_eq!(
            decision_with(&personal, &muted, DesktopNotifications::Off),
            silent
        );
        // Only an @everyone without a personal mention follows "Everyone in chat @mentions".
        let everyone_only = |message: &MessageRecord| {
            build_incoming(message, &store, &sidebar(), Some("me"))
                .unwrap()
                .everyone_only
        };
        assert!(everyone_only(&everyone));
        assert!(!everyone_only(&both));
        assert!(!everyone_only(&personal));
        assert!(!everyone_only(&plain));
        let mentions_everyone = |message: &MessageRecord| {
            build_incoming(message, &store, &sidebar(), Some("me"))
                .unwrap()
                .mentions_everyone
        };
        assert!(mentions_everyone(&everyone));
        assert!(mentions_everyone(&both));
        assert!(!mentions_everyone(&personal));
    }

    #[test]
    fn unknown_conversation_yields_nothing() {
        let message = record("nowhere", "u1", Utc::now(), "x");
        assert!(
            build_incoming(
                &message,
                &Store::open_in_memory().unwrap(),
                &sidebar(),
                None
            )
            .is_none()
        );
    }

    #[test]
    fn org_emoji_reach_the_toast_with_their_picture() {
        let body = r#"<p>ok <customemoji id="MC13" alt="ship" source="https://example.com/ship.png"></customemoji></p>"#;
        let preview = preview_of(&record("direct", "u1", Utc::now(), body));
        assert_eq!(preview.text(), Some("ok :ship:"));
        assert_eq!(preview.emoji().len(), 1);
        assert_eq!(preview.emoji()[0].url, "https://example.com/ship.png");
    }

    #[test]
    fn empty_body_without_image_falls_back_to_file_label() {
        let message = record("direct", "u1", Utc::now(), "");
        let found = build_incoming(
            &message,
            &Store::open_in_memory().unwrap(),
            &sidebar(),
            None,
        )
        .unwrap();
        assert_eq!(
            found.preview,
            Preview::Text(app_base::ui_locale::tr("state.notify.file"))
        );
    }

    #[test]
    fn a_message_without_text_names_what_it_holds() {
        let tr = app_base::ui_locale::tr;
        let of_type = |content_type: &str| serde_json::json!({ "content_type": content_type });
        let named = |content_type: &str, name: &str| serde_json::json!({ "content_type": content_type, "name": name });
        let card = "application/vnd.microsoft.card.adaptive";
        let voice = "application/vnd.microsoft.card.audio";
        let loop_card = "application/vnd.microsoft.card.fluidEmbedCard";
        let forward = "forwardedMessageReference";
        let mut card_with_text = of_type(card);
        card_with_text["content"] =
            r#"{"type":"AdaptiveCard","body":[{"type":"TextBlock","text":"Build   passed"}]}"#
                .into();
        let picture = r#"<img src="https://example.com/a.png">"#;
        let gif =
            r#"<img alt="Party (GIF Image)" src="https://media2.giphy.com/media/a/giphy.gif">"#;
        let video = r#"<video src="https://example.com/v.mp4"></video>"#;
        let mut forwarded_picture = of_type(forward);
        forwarded_picture["content"] =
            serde_json::json!({ "originalMessageId": "1", "originalMessageContent": picture })
                .to_string()
                .into();
        let cases = [
            ("", vec![of_type(card)], tr("sidebar.preview.card")),
            (
                "",
                vec![named(card, "card.json")],
                tr("sidebar.preview.card"),
            ),
            ("", vec![card_with_text.clone()], "Build passed".to_owned()),
            ("", vec![of_type(voice)], tr("sidebar.preview.audio")),
            (
                "",
                vec![named(voice, "voice.mp4")],
                tr("sidebar.preview.audio"),
            ),
            ("", vec![of_type(loop_card)], tr("sidebar.preview.loop")),
            ("", vec![of_type(forward)], tr("sidebar.preview.forward")),
            ("", vec![forwarded_picture], tr("sidebar.preview.forward")),
            (
                "",
                vec![named("reference", "plan.pdf")],
                "plan.pdf".to_owned(),
            ),
            (
                "",
                vec![card_with_text, named("reference", "plan.pdf")],
                "plan.pdf".to_owned(),
            ),
            ("", vec![of_type("reference")], tr("state.notify.file")),
            (
                "",
                vec![named("image/png", "photo.png")],
                "photo.png".to_owned(),
            ),
            ("<p>Look</p>", vec![of_type(card)], "Look".to_owned()),
            (gif, vec![], tr("sidebar.preview.gif")),
            (video, vec![], tr("sidebar.preview.video")),
        ];
        for (body, attachments, expected) in cases {
            let mut message = record("direct", "u1", Utc::now(), body);
            message.attachments_json = serde_json::to_string(&attachments).unwrap();
            assert_eq!(
                preview_of(&message).text(),
                Some(expected.as_str()),
                "{body} {attachments:?}"
            );
        }
        // An own picture, also beside a card or as the comment to a forward.
        for beside in [None, Some(of_type(card)), Some(of_type(forward))] {
            let mut message = record("direct", "u1", Utc::now(), picture);
            message.attachments_json = serde_json::json!(Vec::from_iter(beside)).to_string();
            assert_eq!(preview_of(&message), Preview::Image);
        }
    }

    #[test]
    fn group_mention_sets_channel_signal() {
        let store = Store::open_in_memory().unwrap();
        let mut message = record("channel-open", "u1", Utc::now(), "<at>channel</at>");
        message.mentions_json =
            r#"[{"user_id":null,"name":"channel","target_id":"channel-open","group":true}]"#.into();
        assert!(
            collect_one(message.clone(), &store)
                .signals
                .mentions_channel
        );
        message.mentions_json = r#"[{"user_id":null,"name":"Team","target_id":"19:team","group":true,"group_kind":"team"}]"#.into();
        let signals = collect_one(message.clone(), &store).signals;
        assert!(
            signals.mentions_team && !signals.mentions_channel && !signals.mentions_other_group
        );
        message.mentions_json = r#"[{"user_id":null,"name":"On call","target_id":"tag-1","group":true,"group_kind":"tag"}]"#.into();
        let signals = collect_one(message.clone(), &store).signals;
        assert!(signals.mentions_tag && !signals.mentions_channel && !signals.mentions_other_group);
        message.mentions_json = r#"[{"user_id":null,"name":"bot","target_id":"bot-1"}]"#.into();
        assert!(!collect_one(message, &store).signals.mentions_channel);
    }

    #[test]
    fn reply_in_my_thread_sets_signal() {
        let store = Store::open_in_memory().unwrap();
        let start = Utc::now();
        let mut root = record("channel-open", "me", start, "root");
        root.message_id = "root".into();
        store.upsert_messages(&[root]).unwrap();
        let mut reply = record("channel-open", "u1", start + Duration::seconds(1), "reply");
        reply.reply_to_id = Some("root".into());
        assert!(collect_one(reply.clone(), &store).signals.in_my_thread);
        reply.reply_to_id = Some("unknown-root".into());
        assert!(!collect_one(reply, &store).signals.in_my_thread);
        let top_level = record("channel-open", "u1", start, "post");
        assert!(!collect_one(top_level, &store).signals.in_my_thread);
    }

    #[test]
    fn hidden_channels_are_flagged() {
        let store = Store::open_in_memory().unwrap();
        let signals =
            |channel: &str| collect_one(record(channel, "u1", Utc::now(), "x"), &store).signals;
        assert!(!signals("channel-open").hidden);
        assert!(signals("channel-in-hidden-team").hidden);
        assert!(signals("channel-hidden").hidden);
        assert!(!signals("channel-shown").hidden);
    }

    #[test]
    fn a_channel_message_that_waited_follows_an_edit_a_deletion_and_hiding() {
        let store = Store::open_in_memory().unwrap();
        let mut message = record("channel-open", "u1", Utc::now(), "first");
        store.upsert_messages(&[message.clone()]).unwrap();
        let waited = collect_one(message.clone(), &store);
        let after = |sidebar: &Sidebar| after_waiting(waited.clone(), &store, sidebar);
        assert_eq!(after(&sidebar()), Some(waited.clone()));

        let mut hidden = sidebar();
        hidden.teams[0].hidden = true;
        assert!(after(&hidden).unwrap().signals.hidden);

        message.body_html = "second".into();
        message.edited_at = Some(Utc::now());
        store.upsert_messages(&[message.clone()]).unwrap();
        assert_eq!(after(&sidebar()).unwrap().preview.text(), Some("second"));

        message.deleted = true;
        store.upsert_messages(&[message]).unwrap();
        assert_eq!(after(&sidebar()), None);
    }

    #[test]
    fn channel_notifications_and_reply_flag_come_from_the_sidebar() {
        let store = Store::open_in_memory().unwrap();
        let banner = ChannelNotifications {
            level: ChannelNotificationLevel::BannerAndFeed,
            include_replies: true,
        };
        let mut configured = sidebar();
        configured.teams[0]
            .notifications
            .insert("channel-open".into(), banner);
        let mut reply = record("channel-open", "u1", Utc::now(), "x");
        let build = |message: &MessageRecord| {
            build_incoming(message, &store, &configured, Some("me"))
                .unwrap()
                .signals
        };
        assert_eq!(build(&reply).notifications, banner);
        assert!(!build(&reply).is_reply);
        reply.reply_to_id = Some("root".into());
        assert!(build(&reply).is_reply);
        let other = record("channel-shown", "u1", Utc::now(), "x");
        assert_eq!(build(&other).notifications, ChannelNotifications::default());
    }

    #[test]
    fn chats_carry_no_channel_signals() {
        let store = Store::open_in_memory().unwrap();
        let found = collect_one(record("group", "u1", Utc::now(), "x"), &store);
        assert_eq!(found.signals, ChannelSignals::default());
    }

    fn just_arrived(
        store: &Store,
        tracker: &mut IncomingTracker,
        read_at: Option<DateTime<Utc>>,
    ) -> Vec<String> {
        let mut sidebar = sidebar();
        sidebar.chats[0].last_read_at = read_at;
        tracker.collect(
            store,
            &sidebar,
            Some("me"),
            &LateArrivals::default(),
            "direct",
        );
        let arrived = tracker.take_just_arrived().into_iter();
        arrived.map(|incoming| incoming.message_id).collect()
    }

    #[test]
    fn a_message_of_the_open_chat_arrives_once_although_it_counts_as_read() {
        let now = Utc::now();
        let store = Store::open_in_memory().unwrap();
        let mut tracker = IncomingTracker::new(now - Duration::hours(8));
        let theirs = record("direct", "u1", now - Duration::seconds(2), "hi");
        let mine = record("direct", "me", now - Duration::seconds(1), "hello");
        store.upsert_messages(&[mine]).unwrap();
        assert!(just_arrived(&store, &mut tracker, None).is_empty());
        // It was written before mine and came after it.
        store
            .upsert_messages(std::slice::from_ref(&theirs))
            .unwrap();
        assert_eq!(
            just_arrived(&store, &mut tracker, Some(now)),
            [theirs.message_id]
        );
        assert!(just_arrived(&store, &mut tracker, Some(now)).is_empty());
    }

    #[test]
    fn what_came_while_the_computer_slept_did_not_arrive_just_now() {
        let now = Utc::now();
        let store = Store::open_in_memory().unwrap();
        let mut tracker = IncomingTracker::new(now - Duration::hours(8));
        let at_night = record("direct", "u1", now - Duration::hours(3), "hi");
        store.upsert_messages(&[at_night]).unwrap();
        assert!(just_arrived(&store, &mut tracker, None).is_empty());
    }
}

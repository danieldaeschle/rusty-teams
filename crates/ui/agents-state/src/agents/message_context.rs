use std::collections::{HashMap, HashSet};

use agents::{
    AgentAction, AgentProfile, ChangedMessages, MessageContext, ThreadMessage, build_prompt,
};
use chrono::Local;
use store::MessageRecord;

use crate::app_state::{AppState, Selection, selection_for, selection_title};
use crate::people::local_names;
use crate::rows::message_text;

const THREAD_LIMIT: usize = 20;
const UNKNOWN_SENDER: &str = "Unknown";
const SESSION_PLACEHOLDER: &str = "(session id)";
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M";

fn earlier_records(
    state: &AppState,
    selection: Option<&Selection>,
    record: &MessageRecord,
) -> Vec<MessageRecord> {
    let conversation_id = record.conversation_id.as_str();
    let mut earlier = match selection {
        Some(Selection::Channel(_)) => {
            let root_id = record
                .reply_to_id
                .clone()
                .unwrap_or_else(|| record.message_id.clone());
            let mut thread = state
                .store
                .thread_messages(conversation_id, &root_id)
                .unwrap_or_default();
            thread.retain(|entry| entry.created_at < record.created_at);
            thread
        }
        _ => state
            .store
            .messages(conversation_id, Some(record.created_at), THREAD_LIMIT)
            .unwrap_or_default(),
    };
    earlier.retain(|entry| !entry.deleted);
    let skipped = earlier.len().saturating_sub(THREAD_LIMIT);
    earlier.split_off(skipped)
}

pub fn message_line(state: &AppState, conversation_id: &str, message_id: &str) -> Option<String> {
    let record = state
        .store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()?
        .remove(message_id)?;
    message_text(&record)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

pub fn build(state: &AppState, conversation_id: &str, message_id: &str) -> Option<MessageContext> {
    let record = state
        .store
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()?
        .remove(message_id)
        .filter(|record| !record.deleted)?;
    let names = local_names(state);
    let sender_of = |entry: &MessageRecord| {
        entry
            .sender_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                entry
                    .sender_id
                    .as_ref()
                    .and_then(|user_id| names.get(user_id).cloned())
            })
            .unwrap_or_else(|| UNKNOWN_SENDER.to_owned())
    };
    let selection = selection_for(&state.sidebar, conversation_id);
    let chat = selection
        .as_ref()
        .map(|selection| selection_title(&state.sidebar, selection))
        .unwrap_or_else(|| "Chat".to_owned());
    let thread = earlier_records(state, selection.as_ref(), &record)
        .iter()
        .map(|entry| ThreadMessage {
            sender: sender_of(entry),
            text: message_text(entry),
            time: entry
                .created_at
                .with_timezone(&Local)
                .format(TIME_FORMAT)
                .to_string(),
        })
        .collect();
    Some(MessageContext {
        sender: sender_of(&record),
        chat,
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        message: message_text(&record),
        thread,
    })
}

pub fn preview_prompt(
    state: &AppState,
    action: &AgentAction,
    agent: &AgentProfile,
    conversation_id: &str,
    message_id: &str,
    extra: &str,
) -> Option<String> {
    let context = build(state, conversation_id, message_id)?;
    Some(build_prompt(
        action,
        &context,
        extra,
        SESSION_PLACEHOLDER,
        agent,
    ))
}

/// The messages a panel session was given: message id to the text it got, or `None` once it was
/// told that the message is deleted. Text only, so neither a reaction nor a sender name that
/// loads late counts as a change.
pub type GivenMessages = HashMap<String, Option<String>>;

/// What one question tells the session of the chat's messages.
#[derive(Default)]
pub struct ToldMessages {
    /// The recent messages, which every prompt may carry.
    pub recent: GivenMessages,
    /// What [`changed_messages`] says about those given before.
    pub changed: GivenMessages,
    /// The prompt goes to a session that keeps what it was given: of `recent` it carries only the
    /// messages that are new to it. One edited since then is in `changed`, or is told next time.
    pub only_new: bool,
}

impl ToldMessages {
    /// Once the agent has them. A session that started in place of the one that was asked has
    /// nothing `given` yet and got no changes either, only the recent messages.
    pub fn add_to(mut self, given: &mut GivenMessages) {
        self.changed.retain(|id, _| given.contains_key(id));
        for (id, text) in self.recent {
            if !(self.only_new && given.contains_key(&id)) {
                given.insert(id, text);
            }
        }
        given.extend(self.changed);
    }
}

/// Newest non-deleted messages of a chat, oldest-first, capped at [`THREAD_LIMIT`].
pub fn recent_thread(state: &AppState, conversation_id: &str) -> Vec<ThreadMessage> {
    recent_thread_with_ids(state, conversation_id)
        .into_iter()
        .map(|(_, message)| message)
        .collect()
}

/// Same as [`recent_thread`], paired with each message's stable `message_id` for delta tracking.
pub fn recent_thread_with_ids(
    state: &AppState,
    conversation_id: &str,
) -> Vec<(String, ThreadMessage)> {
    let mut records = recent_records(state, conversation_id);
    records.retain(|entry| !entry.deleted);
    let skipped = records.len().saturating_sub(THREAD_LIMIT);
    thread_messages(state, &records[skipped..])
}

/// The stored messages behind [`recent_thread_with_ids`], deleted ones included.
fn recent_records(state: &AppState, conversation_id: &str) -> Vec<MessageRecord> {
    // Deleted rows still count toward the SQL limit, so widen the query until enough live
    // messages are found, the conversation is exhausted, or the safety cap is reached.
    let mut fetch = THREAD_LIMIT;
    loop {
        let page = state
            .store
            .messages(conversation_id, None, fetch)
            .unwrap_or_default();
        let live = page.iter().filter(|entry| !entry.deleted).count();
        if live >= THREAD_LIMIT || page.len() < fetch || fetch >= 2_000 {
            return page;
        }
        fetch = fetch.saturating_mul(2).min(2_000);
    }
}

fn thread_messages(state: &AppState, records: &[MessageRecord]) -> Vec<(String, ThreadMessage)> {
    let names = local_names(state);
    let sender_of = |entry: &MessageRecord| {
        entry
            .sender_name
            .clone()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| {
                entry
                    .sender_id
                    .as_ref()
                    .and_then(|user_id| names.get(user_id).cloned())
            })
            .unwrap_or_else(|| UNKNOWN_SENDER.to_owned())
    };
    records
        .iter()
        .map(|entry| {
            let message = ThreadMessage {
                sender: sender_of(entry),
                // A deleted row can keep its body; nothing of it goes to an agent.
                text: if entry.deleted {
                    String::new()
                } else {
                    message_text(entry)
                },
                time: entry
                    .created_at
                    .with_timezone(&Local)
                    .format(TIME_FORMAT)
                    .to_string(),
            };
            (entry.message_id.clone(), message)
        })
        .collect()
}

/// What changed in the messages a session was `given`, and the entries of `given` to replace once
/// the agent has been told. A message counts as deleted only when its stored row says so: one the
/// store does not have is left out.
/// When the store cannot be read, `given` stays as it is, so that a change is told later.
/// With nothing `given` (a restored session) it is not known which messages the session saw, so
/// the deleted ones among the recent messages are named.
pub fn changed_messages(
    state: &AppState,
    conversation_id: &str,
    given: &GivenMessages,
) -> (ChangedMessages, GivenMessages) {
    let records = if given.is_empty() {
        let mut live = 0;
        let mut deleted: Vec<MessageRecord> = recent_records(state, conversation_id)
            .into_iter()
            .rev()
            .take_while(|entry| {
                live += usize::from(!entry.deleted);
                live <= THREAD_LIMIT
            })
            .filter(|entry| entry.deleted)
            .take(THREAD_LIMIT)
            .collect();
        deleted.reverse();
        deleted
    } else {
        // By id, not from the recent messages: an older one can be edited too.
        let ids: Vec<String> = given.keys().cloned().collect();
        let Ok(records) = state.store.messages_by_id(conversation_id, &ids) else {
            return (ChangedMessages::default(), given.clone());
        };
        let mut records: Vec<MessageRecord> = records.into_values().collect();
        records.sort_by(|a, b| (a.created_at, &a.message_id).cmp(&(b.created_at, &b.message_id)));
        records
    };
    let mut changed = ChangedMessages::default();
    let mut told = GivenMessages::new();
    let mut same = Vec::new();
    for (record, (id, message)) in records.iter().zip(thread_messages(state, &records)) {
        let now = (!record.deleted).then(|| message.text.clone());
        if given.get(&id) == Some(&now) {
            if now.is_some() {
                same.push(message);
            }
            continue;
        }
        if now.is_some() {
            changed.edited.push(message);
        } else {
            changed.deleted.push(message);
        }
        told.insert(id, now);
    }
    let labels: HashSet<(&str, &str)> = changed
        .edited
        .iter()
        .chain(&changed.deleted)
        .map(|message| (message.sender.as_str(), message.time.as_str()))
        .collect();
    same.retain(|message| labels.contains(&(message.sender.as_str(), message.time.as_str())));
    changed.unchanged = same;
    (changed, told)
}

pub fn chat_title(state: &AppState, conversation_id: &str) -> String {
    selection_for(&state.sidebar, conversation_id)
        .as_ref()
        .map(|selection| selection_title(&state.sidebar, selection))
        .unwrap_or_else(|| "Chat".to_owned())
}

/// Plain-text ask for a local write-with profile: chat title, recent thread, question.
pub fn ask_prompt(chat: &str, thread: &[ThreadMessage], question: &str) -> String {
    let thread_block = if thread.is_empty() {
        "(no messages yet)".to_owned()
    } else {
        thread
            .iter()
            .map(|entry| format!("{} ({}): {}", entry.sender, entry.time, entry.text))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!("Chat \"{chat}\"\n\n{thread_block}\n\nQuestion: {question}")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};
    use store::{ChatRecord, Store};

    use super::*;
    use crate::app_state::Mode;

    fn message(id: &str, reply_to: Option<&str>, minute: u32, sender: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "19:chat".to_owned(),
            message_id: id.to_owned(),
            reply_to_id: reply_to.map(str::to_owned),
            sender_name: Some(sender.to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 10, 1, 9, minute, 0).unwrap(),
            body_html: format!("<p>text {id}</p>"),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            links_json: "[]".to_owned(),
            ..MessageRecord::default()
        }
    }

    fn state_with(records: &[MessageRecord]) -> AppState {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.upsert_messages(records).unwrap();
        let mut state = AppState::new(store, Mode::default());
        state.sidebar.chats.push(ChatRecord {
            id: "19:chat".to_owned(),
            kind: "chat".to_owned(),
            title: "Ops".to_owned(),
            member_summary: String::new(),
            last_message_at: None,
            preview_at: None,
            last_read_at: None,
            unread: false,
            muted: false,
            members: Vec::new(),
            last_message_preview: None,
            last_message_sender_id: None,
            last_message_sender_name: None,
            last_message_deleted: false,
            last_event_system: false,
            keeps_stored_preview: false,
            without_last_message: false,
            keeps_stored_time: false,
            picture_url: None,
            picture_known: false,
            read_from_server: false,
        });
        state
    }

    #[test]
    fn chat_context_takes_up_to_twenty_earlier_messages_oldest_first() {
        let records: Vec<MessageRecord> = (0..30)
            .map(|minute| message(&format!("m{minute}"), None, minute, "Ada"))
            .collect();
        let state = state_with(&records);
        let context = build(&state, "19:chat", "m25").unwrap();
        assert_eq!(context.chat, "Ops");
        assert_eq!(context.sender, "Ada");
        assert_eq!(context.message, "text m25");
        assert_eq!(context.thread.len(), 20);
        assert_eq!(context.thread[0].text, "text m5");
        assert_eq!(context.thread[19].text, "text m24");
    }

    #[test]
    fn deleted_and_missing_messages_give_no_context() {
        let mut deleted = message("m1", None, 1, "Ada");
        deleted.deleted = true;
        let state = state_with(&[deleted]);
        assert!(build(&state, "19:chat", "m1").is_none());
        assert!(build(&state, "19:chat", "nope").is_none());
    }

    #[test]
    fn channel_context_follows_the_thread_root() {
        let records = [
            message("root", None, 1, "Ada"),
            message("other", None, 2, "Bo"),
            message("reply-1", Some("root"), 3, "Cy"),
            message("reply-2", Some("root"), 4, "Di"),
        ];
        let mut state = state_with(&records);
        state.sidebar.chats.clear();
        state.sidebar.teams.push(store::SidebarTeam {
            rights: Default::default(),
            team: store::TeamRecord {
                id: "team".to_owned(),
                name: "Platform".to_owned(),
            },
            channels: vec![store::ChannelRecord {
                id: "19:chat".to_owned(),
                team_id: "team".to_owned(),
                name: "Releases".to_owned(),
                membership_type: None,
                last_message_at: None,
                unread: false,
            }],
            hidden: false,
            hidden_channel_ids: Vec::new(),
            threaded_channel_ids: Vec::new(),
            notifications: Default::default(),
            mentions: Default::default(),
        });
        let context = build(&state, "19:chat", "reply-2").unwrap();
        let texts: Vec<&str> = context
            .thread
            .iter()
            .map(|entry| entry.text.as_str())
            .collect();
        assert_eq!(texts, ["text root", "text reply-1"]);
    }

    #[test]
    fn preview_renders_the_template_with_a_session_placeholder() {
        let state = state_with(&[message("m1", None, 1, "Ada")]);
        let action = AgentAction::answer_this("claude");
        let agent = AgentProfile::claude_wsl();
        let prompt = preview_prompt(&state, &action, &agent, "19:chat", "m1", "").unwrap();
        assert!(prompt.starts_with("I was asked something in a Teams chat."));
        assert!(prompt.contains("From: Ada\nChat: Ops\n"));
        assert!(prompt.contains("session_id \"(session id)\""));
    }

    #[test]
    fn recent_thread_keeps_the_newest_twenty_non_deleted() {
        let mut records: Vec<MessageRecord> = (0..25)
            .map(|minute| message(&format!("m{minute}"), None, minute, "Ada"))
            .collect();
        records[0].deleted = true;
        let state = state_with(&records);
        let thread = recent_thread(&state, "19:chat");
        assert_eq!(thread.len(), 20);
        assert_eq!(thread[0].text, "text m5");
        assert_eq!(thread[19].text, "text m24");
        assert_eq!(chat_title(&state, "19:chat"), "Ops");
        let prompt = ask_prompt("Ops", &thread, "Summarize this chat");
        assert!(prompt.contains("Chat \"Ops\""));
        assert!(prompt.contains("text m5"));
        assert!(prompt.contains("Question: Summarize this chat"));
    }

    #[test]
    fn a_session_is_told_once_what_changed_in_the_messages_it_was_given() {
        let texts = |messages: &[ThreadMessage]| -> Vec<String> {
            messages.iter().map(|entry| entry.text.clone()).collect()
        };
        let mut friday = message("m1", None, 1, "Ada");
        friday.body_html = "<p>Friday</p>".to_owned();
        let mut gone = message("m2", None, 2, "Ben");
        let beside = message("m3", None, 2, "Ben");
        let mut late_name = message("m4", None, 3, "");
        let state = state_with(&[
            friday.clone(),
            gone.clone(),
            beside.clone(),
            late_name.clone(),
        ]);
        let mut given: GivenMessages = recent_thread_with_ids(&state, "19:chat")
            .into_iter()
            .map(|(id, message)| (id, Some(message.text)))
            .collect();
        // Never stored here (another device removed it, say): not known to be deleted.
        given.insert("m0".to_owned(), Some("old".to_owned()));

        // A reaction and a name that loads late are no change, nor are messages that push the
        // given ones out of the recent twenty.
        friday.reactions_json = r#"[{"key":"like"}]"#.to_owned();
        late_name.sender_name = Some("Cy".to_owned());
        let newer: Vec<MessageRecord> = (10..35)
            .map(|minute| message(&format!("n{minute}"), None, minute, "Ada"))
            .collect();
        state.store.upsert_messages(&newer).unwrap();
        state
            .store
            .upsert_messages(&[friday.clone(), late_name])
            .unwrap();
        let (changed, told) = changed_messages(&state, "19:chat", &given);
        assert_eq!(changed, ChangedMessages::default());
        assert!(told.is_empty());

        // Out of the recent twenty or not, an edit and a deletion are told.
        friday.body_html = "<p>Monday</p>".to_owned();
        gone.deleted = true;
        state
            .store
            .upsert_messages(&[friday, gone.clone()])
            .unwrap();
        let (changed, told) = changed_messages(&state, "19:chat", &given);
        assert_eq!(texts(&changed.edited), ["Monday"]);
        assert_eq!(changed.deleted.len(), 1);
        assert_eq!(changed.deleted[0].sender, "Ben");
        assert_eq!(
            changed.deleted[0].text, "",
            "what was deleted is not said again"
        );
        assert_eq!(texts(&changed.unchanged), ["text m3"]);

        // Told only once the turn reached the agent: until then it is found again.
        assert_eq!(changed_messages(&state, "19:chat", &given).0, changed);
        // A session that started afresh instead did not get them.
        let mut fresh = GivenMessages::new();
        let told_now = ToldMessages {
            recent: GivenMessages::from([("m9".to_owned(), None)]),
            changed: told.clone(),
            only_new: true,
        };
        told_now.add_to(&mut fresh);
        assert_eq!(fresh.into_keys().collect::<Vec<_>>(), ["m9"]);
        // An edit that came between the two looks was not told to a session that has the message.
        for (only_new, expected) in [(true, "A"), (false, "B")] {
            let text = |text: &str| Some(text.to_owned());
            let mut held = GivenMessages::from([("m1".to_owned(), text("A"))]);
            ToldMessages {
                recent: GivenMessages::from([
                    ("m1".to_owned(), text("B")),
                    ("m2".to_owned(), text("C")),
                ]),
                only_new,
                ..Default::default()
            }
            .add_to(&mut held);
            assert_eq!(held["m1"], text(expected));
            assert_eq!(held["m2"], text("C"));
        }
        ToldMessages {
            changed: told,
            ..Default::default()
        }
        .add_to(&mut given);
        let (changed, _) = changed_messages(&state, "19:chat", &given);
        assert_eq!(changed, ChangedMessages::default());

        // A restored session: nobody knows what it saw, so recent deletions are named.
        let (changed, _) =
            changed_messages(&state_with(&[gone, beside]), "19:chat", &HashMap::new());
        assert_eq!(changed.deleted.len(), 1);
        assert!(changed.edited.is_empty());
    }

    #[test]
    fn recent_thread_reaches_past_deleted_newest_messages() {
        let mut records: Vec<MessageRecord> = (0..25)
            .map(|minute| message(&format!("m{minute}"), None, minute, "Ada"))
            .collect();
        records[24].deleted = true;
        let state = state_with(&records);
        let thread = recent_thread(&state, "19:chat");
        assert_eq!(thread.len(), 20);
        assert_eq!(thread[0].text, "text m4");
        assert_eq!(thread[19].text, "text m23");
    }
}

use std::collections::HashSet;

use chatsvc::message_report::{ReportReason, ReportedMessage};
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;
use store::MessageRecord;
use teams_core::{PinnedMessage, PolicyRule, SavedMessage};

use crate::app_state::{AppEvent, AppState, Selection, selection_for};
use crate::channel_menu::{post_pin_failure, post_pin_notice};
use crate::format;
use crate::forward_selection::{FORWARD_IMAGE_LIMIT, FORWARD_SELECTION_LIMIT, image_limit_reason};
use crate::image_view_gallery::{MediaViewerRequest, VideoClipRequest, ViewerRequest};
use crate::notice::short_error;
use crate::rows::{MessageRow, ReadBy, message_text, read_by, reply_excerpt};
use crate::runtime;

#[derive(Default)]
pub struct SavedSet {
    items: Vec<SavedMessage>,
    keys: HashSet<(String, String)>,
}

impl SavedSet {
    pub fn items(&self) -> &[SavedMessage] {
        &self.items
    }

    pub fn contains(&self, conversation_id: &str, message_id: &str) -> bool {
        self.keys
            .contains(&(conversation_id.to_owned(), message_id.to_owned()))
    }

    pub fn replace(&mut self, items: Vec<SavedMessage>) {
        self.keys = items.iter().map(saved_key).collect();
        self.items = items;
    }

    pub fn insert(&mut self, item: SavedMessage) {
        if self.keys.insert(saved_key(&item)) {
            self.items.insert(0, item);
        }
    }

    pub fn remove(&mut self, conversation_id: &str, message_id: &str) -> Option<SavedMessage> {
        let key = (conversation_id.to_owned(), message_id.to_owned());
        if !self.keys.remove(&key) {
            return None;
        }
        let position = self.items.iter().position(|item| saved_key(item) == key)?;
        Some(self.items.remove(position))
    }
}

impl AppState {
    /// What the user can report this message for. Without a reason there is no "Report".
    pub fn report_reasons(&self, message: &MessageRow, in_chat: bool) -> Vec<ReportReason> {
        // A message still sending has no server id yet.
        let sent = self.mode.demo || message.key.parse::<u64>().is_ok();
        if !sent || message.deleted {
            return Vec::new();
        }
        self.reports.reasons(ReportedMessage {
            own: message.own,
            in_chat,
            link_warning: (message.policy_mark)
                .is_some_and(|mark| mark.rule == PolicyRule::HarmfulLink),
        })
    }
}

fn saved_key(item: &SavedMessage) -> (String, String) {
    (item.conversation_id.clone(), item.message_id.clone())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardSource {
    pub conversation_id: String,
    /// 1 to 5 messages, oldest first.
    pub messages: Vec<ForwardItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardItem {
    pub message_id: String,
    pub author: String,
    pub time: String,
    pub text: String,
    pub has_files: bool,
}

/// The recording of a meeting, sent as a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedRecap {
    pub url: String,
    pub title: String,
    pub date_line: String,
    /// Only the owner of the recording can let more people see it.
    pub can_grant: bool,
}

/// What the dialog with the "To" field sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardRequest {
    Messages(ForwardSource),
    Recap(SharedRecap),
}

impl ForwardSource {
    pub fn message_ids(&self) -> Vec<String> {
        self.messages
            .iter()
            .map(|item| item.message_id.clone())
            .collect()
    }
}

fn saved_entry(record: &MessageRecord, is_channel: bool) -> SavedMessage {
    SavedMessage {
        conversation_id: record.conversation_id.clone(),
        message_id: record.message_id.clone(),
        root_id: record
            .reply_to_id
            .clone()
            .filter(|_| is_channel)
            .unwrap_or_else(|| record.message_id.clone()),
        author_id: record.sender_id.clone(),
        author_name: record.sender_name.clone(),
        preview: reply_excerpt(record),
        saved_at: Utc::now(),
        topic: None,
    }
}

/// Teams web: `maxNumberOfMultiplePinnedMessages`, for the messages of a chat.
const MAX_PINNED_MESSAGES: usize = 10;

impl AppState {
    pub fn message_record(&self, conversation_id: &str, message_id: &str) -> Option<MessageRecord> {
        self.store
            .messages_by_id(conversation_id, &[message_id.to_owned()])
            .ok()?
            .remove(message_id)
            .filter(|record| !record.deleted)
    }

    /// Teams names nobody while the own read receipts are off.
    pub fn message_read_by(&self, chat_id: &str, message_id: &str) -> Option<ReadBy> {
        if self.mode.demo {
            return crate::demo::read_by(chat_id);
        }
        let engine = self.engine.as_ref()?;
        self.account_chat_settings()
            .read_receipts
            .then(|| read_by(engine.receipt_state(chat_id, message_id)))
            .flatten()
    }

    pub fn is_saved(&self, conversation_id: &str, message_id: &str) -> bool {
        self.saved.contains(conversation_id, message_id)
    }

    pub fn pinned_messages(&self, chat_id: &str) -> &[PinnedMessage] {
        self.pins.get(chat_id).map_or(&[], Vec::as_slice)
    }

    pub fn is_pinned(&self, chat_id: &str, message_id: &str) -> bool {
        self.pinned_messages(chat_id)
            .iter()
            .any(|pin| pin.message_id == message_id)
    }

    pub fn refresh_saved(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let receiver = runtime::spawn(async move { engine.list_saved().await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(items)) = receiver.await {
                this.update(cx, |state, cx| {
                    state.saved.replace(items);
                    cx.emit(AppEvent::Saved);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn toggle_saved(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .saved
            .items()
            .iter()
            .find(|item| item.conversation_id == conversation_id && item.message_id == message_id)
            .cloned();
        match existing {
            Some(entry) => self.set_saved(entry, false, cx),
            None => {
                let Some(record) = self.message_record(conversation_id, message_id) else {
                    return;
                };
                let is_channel = matches!(
                    selection_for(&self.sidebar, conversation_id),
                    Some(Selection::Channel(_))
                );
                self.set_saved(saved_entry(&record, is_channel), true, cx);
            }
        }
    }

    pub fn set_saved(&mut self, entry: SavedMessage, saved: bool, cx: &mut Context<Self>) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let restore = if saved {
            self.saved.insert(entry.clone());
            None
        } else {
            self.saved.remove(&entry.conversation_id, &entry.message_id)
        };
        cx.emit(AppEvent::Saved);
        cx.notify();
        let Some(engine) = engine_or_demo else {
            return;
        };
        let (conversation_id, message_id) =
            (entry.conversation_id.clone(), entry.message_id.clone());
        let root_id = (entry.root_id != entry.message_id).then(|| entry.root_id.clone());
        self.run_chat_action(
            if saved {
                app_base::ui_locale::tr("state.label.save")
            } else {
                app_base::ui_locale::tr("state.label.unsave")
            },
            async move {
                engine
                    .set_saved(&conversation_id, &message_id, root_id.as_deref(), saved)
                    .await
            },
            move |state, cx| {
                if saved {
                    state
                        .saved
                        .remove(&entry.conversation_id, &entry.message_id);
                } else {
                    state.saved.insert(restore.unwrap_or(entry));
                }
                cx.emit(AppEvent::Saved);
                cx.notify();
            },
            |_, _| {},
            cx,
        );
    }

    pub fn refresh_pins(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let chat_id = chat_id.to_owned();
        let requested_id = chat_id.clone();
        let receiver = runtime::spawn(async move { engine.pinbar(&requested_id).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(bar)) = receiver.await {
                this.update(cx, |state, cx| {
                    state.chat_tabs.insert(chat_id.clone(), bar.tabs);
                    state.store_pins(&chat_id, bar.messages, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn store_pins(&mut self, chat_id: &str, pins: Vec<PinnedMessage>, cx: &mut Context<Self>) {
        self.pins.insert(chat_id.to_owned(), pins);
        cx.emit(AppEvent::Pins(chat_id.to_owned()));
        cx.notify();
    }

    pub fn toggle_pinned(&mut self, chat_id: &str, message_id: &str, cx: &mut Context<Self>) {
        let pinned = self.is_pinned(chat_id, message_id);
        self.set_pinned(chat_id, message_id, !pinned, cx);
    }

    pub fn set_pinned(
        &mut self,
        chat_id: &str,
        message_id: &str,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let channel = self.channel_name(chat_id).is_some();
        if pinned
            && !channel
            && !self.is_pinned(chat_id, message_id)
            && self.pinned_messages(chat_id).len() >= MAX_PINNED_MESSAGES
        {
            let text = app_base::ui_locale::tr_with(
                "state.channel.max_pinned_messages",
                &[("count", &MAX_PINNED_MESSAGES.to_string())],
            );
            self.raise_notice(text, None, cx);
            return;
        }
        let previous = self.pinned_messages(chat_id).to_vec();
        let parent_id = previous
            .iter()
            .find(|pin| pin.message_id == message_id)
            .and_then(|pin| pin.parent_id.clone());
        let mut updated: Vec<PinnedMessage> = previous
            .iter()
            .filter(|pin| pin.message_id != message_id)
            .cloned()
            .collect();
        if pinned {
            updated.insert(
                0,
                PinnedMessage {
                    message_id: message_id.to_owned(),
                    pinned_at: Some(Utc::now()),
                    parent_id: None,
                },
            );
        }
        self.store_pins(chat_id, updated, cx);
        let Some(engine) = engine_or_demo else {
            if channel {
                self.raise_notice(post_pin_notice(pinned), None, cx);
            }
            return;
        };
        let (owned_chat, owned_message, revert_chat) = (
            chat_id.to_owned(),
            message_id.to_owned(),
            chat_id.to_owned(),
        );
        let call = async move {
            if pinned {
                engine.pin_message(&owned_chat, &owned_message).await
            } else {
                engine
                    .unpin_message(&owned_chat, &owned_message, parent_id.as_deref())
                    .await
            }
        };
        let revert = move |state: &mut Self, cx: &mut Context<Self>| {
            state.store_pins(&revert_chat, previous, cx)
        };
        if channel {
            self.run_channel_action(
                post_pin_failure(pinned),
                call,
                revert,
                Some(post_pin_notice(pinned)),
                cx,
            );
        } else {
            self.run_chat_action(
                if pinned {
                    app_base::ui_locale::tr("state.label.pin")
                } else {
                    app_base::ui_locale::tr("state.label.unpin")
                },
                call,
                revert,
                |_, _| {},
                cx,
            );
        }
    }

    pub fn copy_message_link(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(engine) = self.engine.clone() else {
            if !self.mode.demo {
                return;
            }
            let link = teams_core::chat_message_link(conversation_id, message_id, None);
            cx.write_to_clipboard(ClipboardItem::new_string(link));
            self.raise_notice(
                app_base::ui_locale::tr("state.message.link_copied"),
                None,
                cx,
            );
            return;
        };
        let (conversation_id, message_id) = (conversation_id.to_owned(), message_id.to_owned());
        let receiver =
            runtime::spawn(async move { engine.message_link(&conversation_id, &message_id).await });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(link)) => Ok(link),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(_) => Err(app_base::ui_locale::tr("state.cancelled")),
            };
            this.update(cx, |state, cx| match outcome {
                Ok(link) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(link));
                    state.raise_notice(
                        app_base::ui_locale::tr("state.message.link_copied"),
                        None,
                        cx,
                    );
                }
                Err(reason) => state.raise_notice(
                    app_base::ui_locale::tr_with(
                        "state.message.copy_link_failed",
                        &[("reason", &reason)],
                    ),
                    None,
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    pub fn request_forward(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.request_forward_messages(conversation_id, &[message_id.to_owned()], cx);
    }

    pub fn request_forward_messages(
        &mut self,
        conversation_id: &str,
        message_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.forward"), None, cx);
            return;
        }
        let me = self.directory.me.as_ref().map(|me| me.user_id.as_str());
        let mut records: Vec<MessageRecord> = message_ids
            .iter()
            .filter_map(|message_id| self.message_record(conversation_id, message_id))
            .filter(|record| !teams_core::hides_content(record, me))
            .collect();
        if records.is_empty() {
            return;
        }
        records.sort_by_key(|record| record.created_at);
        records.truncate(FORWARD_SELECTION_LIMIT);
        if records.iter().map(image_count).sum::<usize>() > FORWARD_IMAGE_LIMIT {
            self.raise_notice(image_limit_reason(), None, cx);
            return;
        }
        let now = Local::now();
        self.forward_request = Some(ForwardRequest::Messages(ForwardSource {
            conversation_id: records[0].conversation_id.clone(),
            messages: records
                .iter()
                .map(|record| ForwardItem {
                    message_id: record.message_id.clone(),
                    author: record
                        .sender_name
                        .clone()
                        .unwrap_or_else(|| app_base::ui_locale::tr("state.message.unknown_author")),
                    time: forward_time(record.created_at, now),
                    text: message_text(record),
                    has_files: has_files(record),
                })
                .collect(),
        }));
        cx.emit(AppEvent::Forward);
        cx.notify();
    }

    pub fn request_recap_share(&mut self, recap: SharedRecap, cx: &mut Context<Self>) {
        self.forward_request = Some(ForwardRequest::Recap(recap));
        cx.emit(AppEvent::Forward);
        cx.notify();
    }

    pub fn request_image_viewer(
        &mut self,
        window: WindowId,
        request: ViewerRequest,
        cx: &mut Context<Self>,
    ) {
        self.request_media_viewer(window, MediaViewerRequest::Image(request), cx);
    }

    pub fn request_video_viewer(
        &mut self,
        window: WindowId,
        request: VideoClipRequest,
        cx: &mut Context<Self>,
    ) {
        self.request_media_viewer(window, MediaViewerRequest::Video(request), cx);
    }

    fn request_media_viewer(
        &mut self,
        window: WindowId,
        request: MediaViewerRequest,
        cx: &mut Context<Self>,
    ) {
        let video = matches!(request, MediaViewerRequest::Video(_));
        self.media_viewer_request = Some((window, request));
        cx.emit(AppEvent::MediaViewer { window, video });
        cx.notify();
    }

    /// Only the window that asked gets the request, the others leave it alone.
    pub fn take_media_viewer_request(&mut self, window: WindowId) -> Option<MediaViewerRequest> {
        take_for_window(&mut self.media_viewer_request, window)
    }

    pub fn take_forward_request(&mut self) -> Option<ForwardRequest> {
        self.forward_request.take()
    }

    pub fn forward_locally(
        &mut self,
        request: &ForwardRequest,
        target: &Selection,
        comment: &str,
        cx: &mut Context<Self>,
    ) {
        let Selection::Chat(chat_id) = target else {
            return;
        };
        let Some(chat) = self.sidebar.chats.iter().find(|chat| &chat.id == chat_id) else {
            return;
        };
        let now = chrono::Utc::now();
        let (chat, record) = match request {
            ForwardRequest::Messages(source) => {
                crate::demo::forwarded_message(chat, source, comment, now)
            }
            ForwardRequest::Recap(recap) => {
                crate::demo::shared_recap_message(chat, recap, comment, now)
            }
        };
        let _ = self.store.upsert_chats(&[chat]);
        let _ = self.store.upsert_messages(&[record]);
        self.reload_sidebar(cx);
        cx.emit(AppEvent::Messages(chat_id.clone()));
    }

    pub fn mark_unread_from_message(
        &mut self,
        chat_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(record) = self.message_record(chat_id, message_id) else {
            return;
        };
        self.mark_chat_unread_from(chat_id, Some(record.created_at), cx);
    }
}

/// Teams refuses to forward more than [`FORWARD_IMAGE_LIMIT`] pictures at once.
/// Whether a file of OneDrive or SharePoint goes along with the message.
pub fn has_files(record: &MessageRecord) -> bool {
    teams_core::attachments(record)
        .iter()
        .any(|attachment| attachment.is_file())
}

fn image_count(record: &MessageRecord) -> usize {
    teams_core::images(record).len()
}

fn forward_time(time: DateTime<Utc>, now: DateTime<Local>) -> String {
    format::list_time_label(time, now.date_naive(), app_base::format::Zone::Local)
}

fn take_for_window<T>(slot: &mut Option<(WindowId, T)>, window: WindowId) -> Option<T> {
    match slot {
        Some((asked, _)) if *asked == window => slot.take().map(|(_, value)| value),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use gpui_kit::{AppContext as _, WindowId};
    use teams_core::SavedMessage;

    use super::{MAX_PINNED_MESSAGES, SavedSet, take_for_window};
    use crate::app_state::{AppState, Mode};

    #[test]
    fn viewer_request_goes_only_to_the_window_that_asked() {
        let asker = WindowId::from(1u64);
        let other = WindowId::from(2u64);
        let mut slot = Some((asker, "request"));
        assert_eq!(take_for_window(&mut slot, other), None);
        assert!(slot.is_some(), "an other window must leave the request");
        assert_eq!(take_for_window(&mut slot, asker), Some("request"));
        assert_eq!(take_for_window(&mut slot, asker), None);
    }

    fn saved(message_id: &str) -> SavedMessage {
        SavedMessage {
            conversation_id: "chat".into(),
            message_id: message_id.into(),
            root_id: message_id.into(),
            author_id: None,
            author_name: None,
            preview: "text".into(),
            saved_at: Utc.with_ymd_and_hms(2026, 10, 9, 8, 0, 0).unwrap(),
            topic: None,
        }
    }

    #[test]
    fn saving_then_unsaving_a_message_updates_the_lookup() {
        let mut set = SavedSet::default();
        set.insert(saved("m1"));
        assert!(set.contains("chat", "m1"));
        assert!(!set.contains("other", "m1"));
        assert!(set.remove("chat", "m1").is_some());
        assert!(!set.contains("chat", "m1"));
        assert!(set.items().is_empty());
    }

    #[test]
    fn newest_saved_message_comes_first() {
        let mut set = SavedSet::default();
        set.insert(saved("m1"));
        set.insert(saved("m2"));
        set.insert(saved("m2"));
        let ids: Vec<&str> = set
            .items()
            .iter()
            .map(|item| item.message_id.as_str())
            .collect();
        assert_eq!(ids, vec!["m2", "m1"]);
    }

    #[test]
    fn replacing_the_set_rebuilds_the_lookup() {
        let mut set = SavedSet::default();
        set.insert(saved("m1"));
        set.replace(vec![saved("m2")]);
        assert!(!set.contains("chat", "m1"));
        assert!(set.contains("chat", "m2"));
        assert_eq!(
            set.remove("chat", "m2").map(|item| item.message_id),
            Some("m2".into())
        );
        assert_eq!(set.remove("chat", "m2"), None);
    }

    #[gpui_kit::test]
    fn an_eleventh_pin_in_a_chat_only_says_so(cx: &mut gpui_kit::TestAppContext) {
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        app.update(cx, |state, cx| {
            let [chat, channel] = ["demo-chat-jonas", "demo-channel-1-1"];
            assert!(state.channel_name(channel).is_some());
            for conversation in [chat, channel] {
                state.pins.insert(conversation.to_owned(), Vec::new());
                for number in 0..MAX_PINNED_MESSAGES {
                    state.set_pinned(conversation, &format!("m{number}"), true, cx);
                }
            }
            state.notice = None;
            state.set_pinned(chat, "one-more", true, cx);
            assert_eq!(state.pinned_messages(chat).len(), MAX_PINNED_MESSAGES);
            let notice = state.notice.take().expect("a notice");
            assert!(notice.text.starts_with("Max of 10 pinned messages"));
            state.set_pinned(chat, "m0", true, cx);
            assert!(state.is_pinned(chat, "m0"));
            state.set_pinned(chat, "m0", false, cx);
            state.set_pinned(chat, "one-more", true, cx);
            assert!(state.is_pinned(chat, "one-more"));
            state.set_pinned(channel, "one-more", true, cx);
            assert!(state.is_pinned(channel, "one-more"));
        });
    }
}

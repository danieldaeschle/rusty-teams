use std::collections::HashSet;
use std::future::Future;

use chatsvc::HistoryShare;
use chrono::{DateTime, Duration, Utc};
use gpui_kit::*;
use store::{ChannelNotifications, ChatRecord, MemberRecord};
use teams_core::GroupPicture;
use teams_core::roster_event::{RosterChange, RosterEvent, SharedHistory, merge_members};

use crate::app_state::{AppState, NewChatStart, Selection, chat_title};
use crate::data::existing_one_on_one;
use crate::notice::{NoticeAction, short_error, truncated};
use crate::sidebar_model::{
    Section, SectionInput, Step, build_sections, next_chat_id, step_id, step_unread_id,
    visible_chat_ids,
};

pub const TITLE_LIMIT: usize = 40;
const GROUP_CHAT_KIND: &str = "group";
/// Locale key of the notice when a picture change is already on its way.
pub const PICTURE_IN_FLIGHT: &str = "group_picture.in_flight";

/// What a chat goes back to when marking it as unread fails.
pub(crate) struct UnreadMark {
    before: ChatRecord,
    was_kept: bool,
    /// The read time the latest mark wrote.
    marked_at: DateTime<Utc>,
    /// A pending personal read receipt dropped by this mark, restored if the mark fails.
    replaced_receipt: Option<String>,
    pub(crate) on_their_way: usize,
}

impl UnreadMark {
    fn is_still_in(&self, chat: &ChatRecord) -> bool {
        chat.unread
            && chat.last_read_at.map(|at| at.timestamp_millis())
                == Some(self.marked_at.timestamp_millis())
    }
}

impl AppState {
    pub fn keeps_unread(&self, chat_id: &str) -> bool {
        self.keep_unread.contains(chat_id)
    }

    /// A chat marked as unread on another device while it is open here stays unread, like one
    /// marked here. Once it is read there, new messages here may mark it read again.
    pub(crate) fn follow_unread_mark(&mut self, chat_id: String, marked_unread: bool) {
        if !marked_unread {
            self.keep_unread.remove(&chat_id);
        } else if !self.work_read_marks.is_on_its_way(&chat_id)
            && !self
                .pending_receipts
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .contains_key(&chat_id)
        {
            // A read on its way removes the mark. When it is done, it looks for a newer one.
            self.keep_unread.insert(chat_id);
        }
    }

    /// A chat that is opened is read as usual, also when it was marked as unread before.
    pub fn stop_keeping_unread(&mut self, chat_id: &str) {
        self.keep_unread.remove(chat_id);
    }

    /// Writing in the chat or a click on it ends its mark as unread. A request stays unread until it
    /// is accepted: the sender must not learn that it was read.
    pub fn read_kept_unread(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        if self.is_chat_request(chat_id) {
            self.stop_keeping_unread(chat_id);
        } else if self.keeps_unread(chat_id) {
            self.mark_chat_read(chat_id, cx);
        }
    }

    pub fn mark_chat_unread(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        self.mark_chat_unread_from(chat_id, None, cx);
    }

    pub fn mark_chat_unread_from(
        &mut self,
        chat_id: &str,
        message_created_at: Option<DateTime<Utc>>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(last_message_at) = chat.last_message_at else {
            return;
        };
        enum UnreadTarget {
            Demo,
            Work(std::sync::Arc<crate::backend::Engine>),
            Personal(session::Session),
        }
        let target = if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.chat"), None, cx);
            return;
        } else if let Some(engine) = self.engine.clone() {
            UnreadTarget::Work(engine)
        } else if self.mode.demo {
            UnreadTarget::Demo
        } else if let Some(session) = self.personal_session.clone() {
            UnreadTarget::Personal(session)
        } else {
            return;
        };
        let target_created_at = message_created_at.unwrap_or(last_message_at);
        let last_read_at = target_created_at - Duration::milliseconds(1);
        // The sidebar already shows a chat as read while its read mark is on the way.
        let before = self.store.chat(chat_id).ok().flatten().unwrap_or(chat);
        let _ = self.store.mark_chat_unread(chat_id, last_read_at);
        let was_kept = !self.keep_unread.insert(chat_id.to_owned());
        let replaced_receipt = if matches!(target, UnreadTarget::Personal(_)) {
            self.pending_receipts
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(chat_id)
        } else {
            None
        };
        self.show_changed_chat(chat_id, cx);
        let personal_message_id = match &target {
            UnreadTarget::Demo => return,
            UnreadTarget::Work(_) => None,
            UnreadTarget::Personal(_) => Some(
                self.store
                    .messages_between(chat_id, target_created_at, target_created_at)
                    .ok()
                    .and_then(|messages| messages.into_iter().next())
                    .map(|message| message.message_id)
                    .unwrap_or_else(|| target_created_at.timestamp_millis().to_string()),
            ),
        };
        let personal_turns =
            matches!(target, UnreadTarget::Personal(_)).then(|| self.personal_mark_turns.clone());
        let earlier = self.unread_marks.remove(chat_id);
        let on_their_way = earlier.as_ref().map_or(0, |mark| mark.on_their_way) + 1;
        // A second mark goes back to what the chat was before the first one.
        let (before, was_kept, replaced_receipt) = match earlier {
            Some(mark) if mark.is_still_in(&before) => (
                mark.before,
                mark.was_kept,
                mark.replaced_receipt.or(replaced_receipt),
            ),
            _ => (before, was_kept, replaced_receipt),
        };
        self.unread_marks.insert(
            chat_id.to_owned(),
            UnreadMark {
                before,
                was_kept,
                marked_at: last_read_at,
                replaced_receipt,
                on_their_way,
            },
        );
        let owned_id = chat_id.to_owned();
        let failed_id = owned_id.clone();
        let marked_id = owned_id.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.mark_unread"),
            async move {
                match target {
                    UnreadTarget::Demo => Ok(()),
                    UnreadTarget::Work(engine) => match message_created_at {
                        Some(created_at) => engine.mark_unread_from(&owned_id, created_at).await,
                        None => engine.mark_unread(&owned_id).await,
                    },
                    UnreadTarget::Personal(session) => {
                        let _turn = match personal_turns {
                            Some(turns) => Some(
                                crate::app_state::personal_turn_to_mark(&turns, &owned_id).await,
                            ),
                            None => None,
                        };
                        let message_id = personal_message_id
                            .unwrap_or_else(|| target_created_at.timestamp_millis().to_string());
                        let bookmark = chatsvc::read_horizon::bookmark_at(
                            target_created_at,
                            &message_id,
                            Utc::now(),
                        );
                        chatsvc::personal::read_horizon::set_read_bookmark(
                            &session, &owned_id, &bookmark,
                        )
                        .await
                        .map_err(Into::into)
                    }
                }
            },
            move |state, cx| {
                if let Some(mark) = state.finish_unread_mark(&failed_id) {
                    state.undo_unread_mark(&failed_id, &mark);
                    state.show_changed_chat(&failed_id, cx);
                }
            },
            move |state, _| state.unread_mark_sent(&marked_id, last_read_at),
            cx,
        );
    }

    /// The mark is on the server, so a later one that fails goes back to it.
    pub(crate) fn unread_mark_sent(&mut self, chat_id: &str, marked_at: DateTime<Utc>) {
        self.finish_unread_mark(chat_id);
        if let Some(mark) = self.unread_marks.get_mut(chat_id) {
            mark.before.unread = true;
            mark.before.last_read_at = Some(marked_at);
            mark.was_kept = true;
        }
    }

    /// Returns the mark once no request for the chat is on its way any more.
    fn finish_unread_mark(&mut self, chat_id: &str) -> Option<UnreadMark> {
        let mark = self.unread_marks.get_mut(chat_id)?;
        mark.on_their_way -= 1;
        if mark.on_their_way > 0 {
            return None;
        }
        self.unread_marks.remove(chat_id)
    }

    fn undo_unread_mark(&mut self, chat_id: &str, mark: &UnreadMark) {
        let before = &mark.before;
        let now = self.store.chat(chat_id).ok().flatten();
        let is_read = now.as_ref().is_some_and(|now| !now.unread);
        // Anything else was read or listed anew while the request was on its way.
        if let Some(now) = now.filter(|now| mark.is_still_in(now)) {
            let newer_message = now.last_message_at > before.last_message_at;
            if before.unread || newer_message {
                let read_at = before.last_read_at.unwrap_or(mark.marked_at);
                let _ = self.store.mark_chat_unread(chat_id, read_at);
            } else {
                let read_at = before.last_read_at.or(before.last_message_at);
                let _ = self
                    .store
                    .mark_chat_read(chat_id, read_at.unwrap_or(mark.marked_at));
                if let Some(receipt) = mark.replaced_receipt.as_ref() {
                    self.pending_receipts
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .entry(chat_id.to_owned())
                        .or_insert_with(|| receipt.clone());
                }
            }
        }
        if !mark.was_kept || is_read {
            self.keep_unread.remove(chat_id);
        }
    }

    pub fn set_chat_muted(&mut self, chat_id: &str, muted: bool, cx: &mut Context<Self>) {
        if self.chat_record(chat_id).is_none() {
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let _ = self.store.set_chat_muted(chat_id, muted);
        self.show_changed_chat(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let owned_id = chat_id.to_owned();
        let revert_id = owned_id.clone();
        self.run_chat_action(
            if muted {
                app_base::ui_locale::tr("state.label.mute")
            } else {
                app_base::ui_locale::tr("state.label.unmute")
            },
            async move { engine.set_chat_muted(&owned_id, muted).await },
            move |state, cx| {
                let _ = state.store.set_chat_muted(&revert_id, !muted);
                state.show_changed_chat(&revert_id, cx);
            },
            |_, _| {},
            cx,
        );
    }

    pub fn set_channel_notifications(
        &mut self,
        channel_id: &str,
        notifications: ChannelNotifications,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = self.channel_notifications(channel_id) else {
            return;
        };
        if previous == notifications {
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let _ = self
            .store
            .set_channel_notifications(channel_id, notifications);
        self.show_changed_teams(cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let owned_id = channel_id.to_owned();
        let revert_id = owned_id.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.change_notifications"),
            async move {
                engine
                    .set_channel_notifications(&owned_id, notifications)
                    .await
            },
            move |state, cx| {
                let _ = state.store.set_channel_notifications(&revert_id, previous);
                state.show_changed_teams(cx);
            },
            |_, _| {},
            cx,
        );
    }

    pub fn channel_notifications(&self, channel_id: &str) -> Option<ChannelNotifications> {
        self.sidebar.teams.iter().find_map(|team| {
            team.channels
                .iter()
                .any(|channel| channel.id == channel_id)
                .then(|| team.channel_notifications(channel_id))
        })
    }

    pub fn hide_chat(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        self.remove_chat_locally(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let hide_chat = chat.clone();
        let undo_chat = chat.clone();
        let text = app_base::ui_locale::tr_with(
            "state.chat.hidden",
            &[("title", &truncated(&chat_title(&chat), TITLE_LIMIT))],
        );
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.hide"),
            async move {
                engine
                    .hide_chat(&hide_chat.id)
                    .await
                    .or_else(|error| ignore_missing_one_on_one(&engine, &hide_chat, error))
            },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            move |state, cx| {
                let undo = NoticeAction::new(
                    &app_base::ui_locale::tr("state.label.undo"),
                    move |state, cx| state.undo_hide_chat(&undo_chat, cx),
                );
                state.raise_notice(text, Some(undo), cx);
            },
            cx,
        );
    }

    fn undo_hide_chat(&mut self, chat: &ChatRecord, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx).flatten() else {
            return;
        };
        let chat = chat.clone();
        let chat_id = chat.id.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.undo"),
            async move {
                engine
                    .unhide_chat(&chat.id)
                    .await
                    .or_else(|error| restore_missing_one_on_one(&engine, &chat, error))
            },
            |_, _| {},
            move |state, cx| state.show_changed_chat(&chat_id, cx),
            cx,
        );
    }

    pub fn is_chat_request(&self, chat_id: &str) -> bool {
        let mut chats = self.sidebar.chats.iter();
        chats.any(|chat| chat.id == chat_id && chat.request == Some(true))
    }

    /// `person_id` is the other person of a 1:1 chat, `None` in a group.
    pub fn accept_chat(&mut self, chat_id: &str, person_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let mut accepted = chat.clone();
        accepted.request = Some(false);
        let _ = self.store.upsert_chats(std::slice::from_ref(&accepted));
        self.show_changed_chat(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return self.read_kept_unread(chat_id, cx);
        };
        let (chat_id, person_id) = (chat_id.to_owned(), person_id.map(str::to_owned));
        let accepted_id = chat_id.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.accept_chat"),
            async move { engine.accept_chat(&chat_id, person_id.as_deref()).await },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            move |state, cx| state.read_kept_unread(&accepted_id, cx),
            cx,
        );
    }

    pub fn block_chat_person(&mut self, chat_id: &str, person_id: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        self.remove_chat_locally(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let (chat_id, person_id) = (chat_id.to_owned(), person_id.to_owned());
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.block_person"),
            async move { engine.block_chat_person(&chat_id, &person_id).await },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            |_, _| {},
            cx,
        );
    }

    pub fn leave_chat(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        self.remove_chat_locally(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let owned_id = chat_id.to_owned();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.leave_chat"),
            async move { engine.leave_chat(&owned_id).await },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            |_, _| {},
            cx,
        );
    }

    pub fn remove_chat_member(&mut self, chat_id: &str, user_id: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let mut without_member = chat.clone();
        without_member
            .members
            .retain(|member| member.user_id.as_deref() != Some(user_id));
        let _ = self
            .store
            .upsert_chats(std::slice::from_ref(&without_member));
        self.show_changed_chat(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let (owned_chat_id, owned_user_id) = (chat_id.to_owned(), user_id.to_owned());
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.remove_from_chat"),
            async move {
                engine
                    .remove_chat_member(&owned_chat_id, &owned_user_id)
                    .await
            },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            |_, _| {},
            cx,
        );
    }

    pub fn remove_chat_agent(&mut self, chat_id: &str, bot_id: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let agent = chat
            .bots
            .iter()
            .chain(&chat.members)
            .find(|bot| bot.user_id.as_deref() == Some(bot_id))
            .cloned();
        let mut without_agent = chat;
        without_agent
            .bots
            .retain(|bot| bot.user_id.as_deref() != Some(bot_id));
        without_agent
            .members
            .retain(|member| member.user_id.as_deref() != Some(bot_id));
        let _ = self
            .store
            .upsert_chats(std::slice::from_ref(&without_agent));
        self.show_changed_chat(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let (owned_chat_id, owned_bot_id) = (chat_id.to_owned(), bot_id.to_owned());
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.remove_from_chat"),
            async move {
                engine
                    .remove_chat_agent(&owned_chat_id, &owned_bot_id)
                    .await
            },
            move |state, cx| state.put_agent_back(&without_agent.id, agent, cx),
            |_, _| {},
            cx,
        );
    }

    /// Only this one: other people or agents may have come or gone while the request ran.
    fn put_agent_back(
        &mut self,
        chat_id: &str,
        agent: Option<MemberRecord>,
        cx: &mut Context<Self>,
    ) {
        let (Some(mut chat), Some(agent)) = (self.chat_record(chat_id), agent) else {
            return;
        };
        if !chat.bots.iter().any(|bot| bot.user_id == agent.user_id) {
            chat.bots.push(agent);
        }
        self.restore_chat_locally(&chat, cx);
    }

    pub fn add_chat_members(
        &mut self,
        chat_id: &str,
        people: Vec<MemberRecord>,
        share: HistoryShare,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let mut with_members = chat.clone();
        merge_members(&mut with_members.members, &people);
        let _ = self.store.upsert_chats(std::slice::from_ref(&with_members));
        self.show_changed_chat(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            self.add_demo_roster_line(chat_id, &people, share, cx);
            return;
        };
        let owned_chat_id = chat_id.to_owned();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.add_people"),
            async move {
                engine
                    .add_chat_members(&owned_chat_id, &people, share)
                    .await
            },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            |_, _| {},
            cx,
        );
    }

    fn add_demo_roster_line(
        &mut self,
        chat_id: &str,
        people: &[MemberRecord],
        share: HistoryShare,
        cx: &mut Context<Self>,
    ) {
        let me = self.directory.me.as_ref();
        let event = RosterEvent {
            change: RosterChange::Added,
            initiator_id: me.map(|person| person.user_id.clone()),
            initiator_name: me.map(|person| person.display_name.clone()),
            member_ids: people
                .iter()
                .filter_map(|person| person.user_id.clone())
                .collect(),
            member_names: people
                .iter()
                .map(|person| Some(person.display_name.clone()))
                .collect(),
            unknown_members: 0,
            history: match share {
                HistoryShare::None => SharedHistory::None,
                HistoryShare::Days(days) => SharedHistory::Days(days),
                HistoryShare::All => SharedHistory::All,
            },
            topic: None,
            app_name: None,
        };
        self.store_demo_roster_line(chat_id, &event, cx);
    }

    fn store_demo_roster_line(
        &mut self,
        chat_id: &str,
        event: &RosterEvent,
        cx: &mut Context<Self>,
    ) {
        let now = Utc::now();
        let record = crate::demo::roster_record(
            chat_id,
            &format!("demo-roster-{}", now.timestamp_millis()),
            now,
            event,
        );
        let _ = self.store.upsert_messages(std::slice::from_ref(&record));
        cx.emit(crate::app_state::AppEvent::Messages(chat_id.to_owned()));
        cx.notify();
    }

    /// Teams' "Remove chat history": hidden for me only until a newer message arrives.
    pub fn remove_chat_history(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        // Teams removes the history up to the last message, which only the chat's row knows.
        let last_message_at = self.store.newest_known_at(chat_id).ok().flatten();
        self.remove_chat_locally(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let clear_chat = chat.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.remove_history"),
            async move {
                engine
                    .remove_chat_history_until(&clear_chat.id, last_message_at)
                    .await
                    .or_else(|error| ignore_missing_one_on_one(&engine, &clear_chat, error))
            },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            |_, _| {},
            cx,
        );
    }

    pub fn rename_chat(&mut self, chat_id: &str, topic: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_record(chat_id) else {
            return;
        };
        let topic = topic.trim().to_owned();
        if topic == chat.title.trim() || chatsvc::topic_problem(&topic).is_some() {
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let mut renamed = chat.clone();
        renamed.title = topic.clone();
        let _ = self.store.upsert_chats(std::slice::from_ref(&renamed));
        self.show_changed_chat(chat_id, cx);
        let Some(engine) = engine_or_demo else {
            let me = self.directory.me.as_ref();
            let event = RosterEvent {
                change: RosterChange::Renamed,
                initiator_id: me.map(|person| person.user_id.clone()),
                initiator_name: me.map(|person| person.display_name.clone()),
                member_ids: Vec::new(),
                member_names: Vec::new(),
                unknown_members: 0,
                history: SharedHistory::None,
                topic: (!topic.is_empty()).then(|| topic.clone()),
                app_name: None,
            };
            self.store_demo_roster_line(chat_id, &event, cx);
            return;
        };
        let owned_id = chat_id.to_owned();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.rename_group"),
            async move { engine.rename_chat(&owned_id, &topic).await },
            move |state, cx| state.restore_chat_locally(&chat, cx),
            |_, _| {},
            cx,
        );
    }

    /// Teams' "Change picture" on a group chat, with the picture from `teams_core::prepare_group_picture`.
    /// The chat shows the new picture once it is set; there is no roster line for it here.
    pub fn set_chat_picture(
        &mut self,
        chat_id: &str,
        picture: GroupPicture,
        cx: &mut Context<Self>,
    ) {
        let Some(mut chat) = self.chat_record(chat_id) else {
            return;
        };
        if chat.kind != GROUP_CHAT_KIND {
            return;
        }
        if self.pictures_in_flight.contains(chat_id) {
            self.raise_notice(app_base::ui_locale::tr(PICTURE_IN_FLIGHT), None, cx);
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(engine) = engine_or_demo else {
            // Demo mode keeps the picture in memory under a made-up chat service url.
            let url = crate::demo::new_group_picture_url();
            self.directory.set_avatar(
                &teams_core::chat_picture_key(&url),
                crate::data::avatar_state_from("image/jpeg", picture.jpeg, false),
            );
            self.release_retired_avatar_textures(cx);
            chat.picture_url = Some(url);
            chat.picture_known = true;
            let _ = self.store.upsert_chats(std::slice::from_ref(&chat));
            self.reload_sidebar(cx);
            cx.emit(crate::app_state::AppEvent::Directory);
            cx.notify();
            return;
        };
        self.pictures_in_flight.insert(chat_id.to_owned());
        let owned_id = chat_id.to_owned();
        let (failed_id, done_id) = (owned_id.clone(), owned_id.clone());
        let log = self.diagnostics.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.change_picture"),
            async move {
                let outcome = engine.set_chat_picture(&owned_id, picture).await;
                if let Err(error) = &outcome {
                    log.record(format!("group picture: not set: {error}"));
                }
                outcome
            },
            move |state, _| {
                state.pictures_in_flight.remove(&failed_id);
            },
            move |state, _| {
                state.pictures_in_flight.remove(&done_id);
            },
            cx,
        );
    }

    /// Teams' "Remove picture" on a group chat: back to the default avatar.
    pub fn remove_chat_picture(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let Some(mut chat) = self.chat_record(chat_id) else {
            return;
        };
        if chat.kind != GROUP_CHAT_KIND || chat.picture_url.is_none() {
            return;
        }
        if self.pictures_in_flight.contains(chat_id) {
            self.raise_notice(app_base::ui_locale::tr(PICTURE_IN_FLIGHT), None, cx);
            return;
        }
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(engine) = engine_or_demo else {
            chat.picture_url = None;
            chat.picture_known = true;
            let _ = self.store.upsert_chats(std::slice::from_ref(&chat));
            self.reload_sidebar(cx);
            cx.emit(crate::app_state::AppEvent::Directory);
            cx.notify();
            return;
        };
        self.pictures_in_flight.insert(chat_id.to_owned());
        let owned_id = chat_id.to_owned();
        let (failed_id, done_id) = (owned_id.clone(), owned_id.clone());
        let log = self.diagnostics.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("group_picture.remove_picture"),
            async move {
                let outcome = engine.remove_chat_picture(&owned_id).await;
                if let Err(error) = &outcome {
                    log.record(format!("group picture: not removed: {error}"));
                }
                outcome
            },
            move |state, _| {
                state.pictures_in_flight.remove(&failed_id);
            },
            move |state, _| {
                state.pictures_in_flight.remove(&done_id);
            },
            cx,
        );
    }

    /// Teams turns adding people to a 1:1 into a new group chat draft with everyone.
    pub fn start_group_chat_with(&mut self, people: Vec<MemberRecord>, cx: &mut Context<Self>) {
        let start = NewChatStart {
            people,
            ..NewChatStart::default()
        };
        self.show_new_chat(start, cx);
    }

    /// A Teams "chat with" link: the chat with that person, or a new one with everybody, with the
    /// text in the compose box. False when nobody can be looked up.
    pub(crate) fn open_new_chat_link(
        &mut self,
        link: &str,
        addresses: Vec<String>,
        group_name: Option<String>,
        text: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.mode.read_only {
            return false;
        }
        let start = move |people| NewChatStart {
            people,
            group_name,
            text,
        };
        if self.mode.demo {
            let people = addresses
                .iter()
                .map(|address| crate::demo::member_for_address(address))
                .collect::<Option<Vec<_>>>();
            let found = people.is_some();
            if let Some(people) = people {
                self.start_chat(start(people), cx);
            }
            return found;
        }
        let Some(engine) = self.engine.clone() else {
            return false;
        };
        let link = link.to_owned();
        let before = self.place();
        let lookup =
            app_base::runtime::spawn(crate::app_state::people_of_addresses(engine, addresses));
        cx.spawn(async move |this, cx| {
            let people = lookup.await.ok().flatten();
            this.update(cx, |state, cx| {
                // The user went somewhere else meanwhile.
                if state.place() != before {
                    return;
                }
                match people {
                    Some(people) => state.start_chat(start(people), cx),
                    None => crate::external_browser::open_url(cx, &state.store.clone(), &link),
                }
            })
            .ok();
        })
        .detach();
        true
    }

    /// An agent's draft_new_chat (MCP): New chat with the people, group name and message filled
    /// in. Nothing is created or sent until the user presses Send. It never takes over a New chat
    /// the user has open, and never fills in the compose box of a chat that exists.
    pub fn start_drafted_chat(
        &mut self,
        people: Vec<MemberRecord>,
        group_name: Option<String>,
        text: String,
        cx: &mut Context<Self>,
    ) -> Result<(), DraftRefused> {
        // The agent heard of an existing chat before. When it came up since, the text still opens
        // in New chat: the user asked for it.
        match self.check_drafted_chat(&people) {
            Ok(()) | Err(DraftRefused::ChatExists(_)) => {}
            Err(refused) => return Err(refused),
        }
        let start = NewChatStart {
            people,
            group_name,
            text: Some(text),
        };
        self.start_chat(start, cx);
        Ok(())
    }

    /// Whether `start_drafted_chat` would open New chat for these people now.
    pub fn check_drafted_chat(&self, people: &[MemberRecord]) -> Result<(), DraftRefused> {
        if self.mode.read_only {
            return Err(DraftRefused::ReadOnly);
        }
        if self.new_chat {
            return Err(DraftRefused::NewChatOpen);
        }
        let me = self.directory.me.as_ref().map(|me| me.user_id.clone());
        let mut others = people
            .iter()
            .filter(|person| person.user_id.is_some() && person.user_id != me);
        if let (Some(person), None) = (others.next(), others.next())
            && let Some(user_id) = person.user_id.as_deref()
            && let Some(chat) =
                existing_one_on_one(&self.sidebar.chats, self.directory.me.as_ref(), user_id)
        {
            return Err(DraftRefused::ChatExists(chat.id.clone()));
        }
        Ok(())
    }

    fn start_chat(&mut self, mut start: NewChatStart, cx: &mut Context<Self>) {
        let me = self.directory.me.as_ref().map(|me| me.user_id.clone());
        let mut seen = HashSet::new();
        start
            .people
            .retain(|person| person.user_id != me && seen.insert(person.user_id.clone()));
        if let ([person], None) = (start.people.as_slice(), &start.text)
            && let Some(user_id) = person.user_id.as_deref()
            && let Some(chat) =
                existing_one_on_one(&self.sidebar.chats, self.directory.me.as_ref(), user_id)
        {
            let chat = Selection::Chat(chat.id.clone());
            self.show_conversation(chat, cx);
            return;
        }
        self.show_new_chat(start, cx);
    }

    fn show_new_chat(&mut self, start: NewChatStart, cx: &mut Context<Self>) {
        self.new_chat_start = start;
        self.start_new_chat(cx);
    }

    /// Teams offers no file attachments in a chat with people from another organization.
    pub fn chat_has_external_member(&self, chat_id: &str) -> bool {
        self.sidebar
            .chats
            .iter()
            .find(|chat| chat.id == chat_id)
            .is_some_and(|chat| {
                chat.members.iter().any(|member| {
                    member
                        .user_id
                        .as_deref()
                        .is_some_and(|user_id| self.directory.is_external(user_id))
                })
            })
    }

    pub(crate) fn chat_record(&self, chat_id: &str) -> Option<ChatRecord> {
        self.sidebar
            .chats
            .iter()
            .find(|chat| chat.id == chat_id)
            .cloned()
    }

    /// `None` stops the action. `Some(None)` is demo mode, which only changes the local store.
    pub fn chat_action_engine(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Option<std::sync::Arc<crate::backend::Engine>>> {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.chat"), None, cx);
            return None;
        }
        match self.engine.clone() {
            Some(engine) => Some(Some(engine)),
            None if self.mode.demo => Some(None),
            None => None,
        }
    }

    /// Whether chat menu actions backed only by the work sync engine are available.
    /// Personal accounts (including `--demo-personal`) currently support marking chats
    /// read/unread only; hiding the rest avoids dead clicks (`GUARDRAILS.md`).
    pub fn supports_full_chat_menu(&self) -> bool {
        self.engine.is_some()
            || (self.personal_session.is_none()
                && self.mode.context != crate::account_context::TeamsContext::Personal)
    }

    /// The user left it, by another way than the menu.
    pub fn chat_left(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        self.remove_chat_locally(chat_id, cx);
    }

    fn remove_chat_locally(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let was_selected = self.selection == Some(Selection::Chat(chat_id.to_owned()));
        let next = was_selected
            .then(|| self.next_chat_after(chat_id))
            .flatten();
        let _ = self.store.remove_chats(&[chat_id.to_owned()]);
        self.show_changed_chat(chat_id, cx);
        if was_selected {
            self.leave_removed_selection(next, cx);
        }
    }

    pub(crate) fn leave_removed_selection(&mut self, next: Option<String>, cx: &mut Context<Self>) {
        match next {
            Some(next_id) => self.select(self.list_selection(next_id), cx),
            None => {
                self.selection = None;
                cx.emit(crate::app_state::AppEvent::Selection);
                cx.notify();
            }
        }
    }

    fn restore_chat_locally(&mut self, chat: &ChatRecord, cx: &mut Context<Self>) {
        let _ = restore_chat(&self.store, chat);
        if let Some(engine) = &self.engine {
            engine.recount_opened_chat(&chat.id);
        }
        self.show_changed_chat(&chat.id, cx);
    }

    pub(crate) fn next_chat_after(&self, chat_id: &str) -> Option<String> {
        next_chat_id(&self.chat_sections(), chat_id)
    }

    /// A row of the chat list is a chat or a channel kept in a chat folder.
    fn list_selection(&self, id: String) -> Selection {
        crate::app_state::selection_for(&self.sidebar, &id).unwrap_or(Selection::Chat(id))
    }

    fn list_position(&self) -> Option<&str> {
        match &self.selection {
            Some(Selection::Chat(id) | Selection::Channel(id)) => Some(id.as_str()),
            _ => None,
        }
    }

    pub fn adjacent_chat_selection(&self, step: Step) -> Option<Selection> {
        step_id(
            &visible_chat_ids(&self.chat_sections()),
            self.list_position(),
            step,
        )
        .map(|id| self.list_selection(id))
    }

    pub fn adjacent_unread_chat_selection(&self, step: Step) -> Option<Selection> {
        step_unread_id(&self.chat_sections(), self.list_position(), step)
            .map(|id| self.list_selection(id))
    }

    /// Teams keeps the open chat and chats with a draft in a section that lists only unread ones.
    pub fn chats_kept_when_read(&self) -> HashSet<String> {
        let open = self.selection.as_ref();
        self.local_previews
            .keys()
            .cloned()
            .chain(open.map(|open| open.conversation_id().to_owned()))
            .collect()
    }

    fn chat_sections(&self) -> Vec<Section> {
        let kept_when_read = self.chats_kept_when_read();
        let input = SectionInput {
            chats: &self.sidebar.chats,
            teams: &self.sidebar.teams,
            directory: &self.directory,
            collapsed: &self.collapsed,
            expanded_lists: &self.expanded_lists,
            kept_when_read: &kept_when_read,
            typing: &self.typing,
            now: Utc::now(),
            offset: app_base::format::Zone::Local,
        };
        build_sections(&input)
    }

    pub fn run_chat_action(
        &mut self,
        label: impl Into<String>,
        call: impl Future<Output = teams_core::Result<()>> + Send + 'static,
        revert: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        on_success: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.run_chat_action_value(
            label,
            call,
            revert,
            |state, (), cx| on_success(state, cx),
            cx,
        );
    }

    pub(crate) fn run_chat_action_value<T: Send + 'static>(
        &mut self,
        label: impl Into<String>,
        call: impl Future<Output = teams_core::Result<T>> + Send + 'static,
        revert: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        on_success: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let label = label.into();
        let receiver = crate::runtime::spawn(call);
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(_) => Err(app_base::ui_locale::tr("state.cancelled")),
            };
            this.update(cx, |state, cx| match outcome {
                Ok(value) => on_success(state, value, cx),
                Err(reason) => {
                    revert(state, cx);
                    state.raise_notice(
                        app_base::ui_locale::tr_with(
                            "state.action_failed",
                            &[("label", &label), ("reason", &reason)],
                        ),
                        None,
                        cx,
                    );
                }
            })
            .ok();
        })
        .detach();
    }
}

fn restore_chat(store: &store::Store, chat: &ChatRecord) -> store::Result<()> {
    store.upsert_chats(std::slice::from_ref(chat))?;
    store.set_chat_muted(&chat.id, chat.muted)
}

fn ignore_missing_one_on_one(
    engine: &crate::backend::Engine,
    chat: &ChatRecord,
    error: teams_core::Error,
) -> teams_core::Result<()> {
    if engine.is_missing_unconfirmed_one_on_one(chat, &error)? {
        Ok(())
    } else {
        Err(error)
    }
}

fn restore_missing_one_on_one(
    engine: &crate::backend::Engine,
    chat: &ChatRecord,
    error: teams_core::Error,
) -> teams_core::Result<()> {
    ignore_missing_one_on_one(engine, chat, error)?;
    let store = engine.store();
    if store.chat(&chat.id)?.is_none() && !reversed_one_on_one_exists(store, &chat.id)? {
        restore_chat(store, chat)?;
    }
    Ok(())
}

fn reversed_one_on_one_exists(store: &store::Store, chat_id: &str) -> store::Result<bool> {
    let Some([first, second]) = teams_core::native::one_on_one_ids(chat_id) else {
        return Ok(false);
    };
    Ok(first != second
        && store
            .chat(&format!("19:{second}_{first}@unq.gbl.spaces"))?
            .is_some())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext, TestAppContext};
    use store::{ChatRecord, Store};

    use super::{DraftRefused, ignore_missing_one_on_one, restore_missing_one_on_one};
    use crate::app_state::{AppState, Mode, Selection, test_engine};
    use crate::data::AvatarState;

    fn chat(id: &str, kind: &str) -> ChatRecord {
        ChatRecord {
            id: id.into(),
            kind: kind.into(),
            title: id.into(),
            ..Default::default()
        }
    }

    fn missing_thread() -> teams_core::Error {
        let body = serde_json::json!({"message": r#"{"subCode":"LocationLookupFailed"}"#});
        chatsvc::Error::Session(session::Error::api(404, "chatsvc", body)).into()
    }

    fn confirmed_chats(chat: &ChatRecord) -> [ChatRecord; 3] {
        [
            ChatRecord {
                last_message_preview: Some("Hello".into()),
                ..chat.clone()
            },
            ChatRecord {
                last_message_deleted: true,
                ..chat.clone()
            },
            ChatRecord {
                last_message_sender_id: Some("ada".into()),
                ..chat.clone()
            },
        ]
    }

    #[gpui_kit::test]
    fn only_an_unconfirmed_one_on_one_ignores_a_missing_thread_after_removal(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let local = chat("19:ada_me@unq.gbl.spaces", "oneOnOne");
        app.update(cx, |state, cx| {
            state.engine = Some(engine.clone());
            let mut remove = |chat: &ChatRecord| {
                store.upsert_chats(std::slice::from_ref(chat)).unwrap();
                state.reload_sidebar(cx);
                let snapshot = state.chat_record(&chat.id).unwrap();
                state.remove_chat_locally(&chat.id, cx);
                assert!(store.chat(&chat.id).unwrap().is_none());
                snapshot
            };
            let snapshot = remove(&local);
            ignore_missing_one_on_one(&engine, &snapshot, missing_thread()).unwrap();
            let unavailable =
                chatsvc::Error::Session(session::Error::api(503, "chatsvc", serde_json::json!({})));
            assert!(matches!(
                ignore_missing_one_on_one(&engine, &snapshot, unavailable.into()),
                Err(teams_core::Error::Graph(graph::Error::Session(
                    session::Error::Api { status: 503, .. }
                )))
            ));
            for confirmed in confirmed_chats(&local) {
                assert!(
                    ignore_missing_one_on_one(&engine, &remove(&confirmed), missing_thread())
                        .unwrap_err()
                        .is_missing_thread()
                );
            }
        });
    }

    fn member(user_id: &str) -> store::MemberRecord {
        store::MemberRecord {
            user_id: Some(user_id.into()),
            display_name: user_id.into(),
        }
    }

    #[gpui_kit::test]
    fn an_agent_draft_never_takes_over_new_chat_or_an_existing_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        app.update(cx, |state, cx| {
            state.directory.me = Some(crate::data::Person {
                user_id: "me".into(),
                display_name: "Me".into(),
            });
            state.sidebar.chats = vec![ChatRecord {
                members: vec![member("me"), member("ann")],
                ..chat("19:ann_me@unq.gbl.spaces", "oneOnOne")
            }];
            assert_eq!(
                state.check_drafted_chat(&[member("ann")]),
                Err(DraftRefused::ChatExists("19:ann_me@unq.gbl.spaces".into()))
            );
            assert!(!state.new_chat);

            let both = vec![member("ann"), member("bo")];
            let drafted =
                state.start_drafted_chat(both.clone(), Some("Plan".into()), "Hi".into(), cx);
            assert_eq!(drafted, Ok(()));
            assert!(state.new_chat);
            assert_eq!(state.new_chat_start.people, both);
            assert_eq!(state.new_chat_start.group_name.as_deref(), Some("Plan"));
            assert_eq!(state.new_chat_start.text.as_deref(), Some("Hi"));

            assert_eq!(
                state.start_drafted_chat(vec![member("cy")], None, "Other".into(), cx),
                Err(DraftRefused::NewChatOpen)
            );
            assert_eq!(state.new_chat_start.text.as_deref(), Some("Hi"));
        });

        let read_only = Mode {
            read_only: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store.clone(), read_only));
        app.update(cx, |state, cx| {
            assert_eq!(
                state.start_drafted_chat(vec![member("bo")], None, "Hi".into(), cx),
                Err(DraftRefused::ReadOnly)
            );
        });
    }

    #[test]
    fn undo_hide_restores_only_a_missing_local_one_on_one() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let mut hidden = chat("19:ada_me@unq.gbl.spaces", "oneOnOne");
        hidden.muted = true;
        let offline = teams_core::Error::Unsupported("offline");
        assert!(matches!(
            restore_missing_one_on_one(&engine, &hidden, offline),
            Err(teams_core::Error::Unsupported("offline"))
        ));
        for confirmed in confirmed_chats(&hidden) {
            assert!(
                restore_missing_one_on_one(&engine, &confirmed, missing_thread())
                    .unwrap_err()
                    .is_missing_thread()
            );
            assert!(store.chat(&hidden.id).unwrap().is_none());
        }

        restore_missing_one_on_one(&engine, &hidden, missing_thread()).unwrap();
        let restored = store.chat(&hidden.id).unwrap().unwrap();
        assert!(restored.muted);
        assert_eq!(restored.title, hidden.title);

        hidden.title = "Stale".into();
        restore_missing_one_on_one(&engine, &hidden, missing_thread()).unwrap();
        assert_eq!(
            store.chat(&hidden.id).unwrap().unwrap().title,
            restored.title
        );

        store
            .remove_chats(std::slice::from_ref(&hidden.id))
            .unwrap();
        let reversed = chat("19:me_ada@unq.gbl.spaces", "oneOnOne");
        store.upsert_chats(std::slice::from_ref(&reversed)).unwrap();
        restore_missing_one_on_one(&engine, &hidden, missing_thread()).unwrap();
        assert!(store.chat(&hidden.id).unwrap().is_none());
        assert!(store.chat(&reversed.id).unwrap().is_some());
    }

    #[gpui_kit::test]
    fn sidebar_reloads_keep_a_previewed_one_on_one_removed(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut listed = chat("19:ada_me@unq.gbl.spaces", "oneOnOne");
        listed.last_message_preview = Some("Hello".into());
        store.upsert_chats(std::slice::from_ref(&listed)).unwrap();
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            assert!(state.chat_record(&listed.id).is_some());
            state.remove_chat_locally(&listed.id, cx);
            assert!(state.chat_record(&listed.id).is_none());
            state.reload_sidebar(cx);
            assert!(state.chat_record(&listed.id).is_none());
            state.reload_sidebar_after_sync(cx);
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(app.read(cx).chat_record(&listed.id).is_none()));
    }

    fn listed_chat(id: &str, minute: Option<i64>, unread: bool) -> ChatRecord {
        let at = |minute| chrono::DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap();
        ChatRecord {
            last_message_at: minute.map(at),
            last_read_at: Some(at(0)),
            unread,
            members: vec![member("me"), member("ann")],
            ..chat(id, "group")
        }
    }

    /// The list as it is now must be the one a full read gives.
    fn assert_as_after_a_full_read(state: &mut AppState, cx: &mut gpui_kit::Context<AppState>) {
        let shown = |state: &AppState| {
            (
                state.sidebar.chats.clone(),
                state.directory.unread_counts.clone(),
                state.directory.unread_importance.clone(),
            )
        };
        let now = shown(state);
        state.reload_sidebar(cx);
        assert_eq!(now, shown(state));
    }

    #[gpui_kit::test]
    fn an_action_on_a_channel_shows_what_a_full_read_would(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let team = |id: &str| store::TeamRecord {
            id: id.into(),
            name: id.to_uppercase(),
        };
        let channel = |id: &str, team_id: &str, unread| store::ChannelRecord {
            id: id.into(),
            team_id: team_id.into(),
            name: if id.starts_with('g') { "General" } else { id }.into(),
            membership_type: None,
            last_message_at: None,
            unread,
        };
        store.upsert_teams(&[team("t1"), team("t2")]).unwrap();
        store
            .upsert_channels(&[
                channel("g1", "t1", false),
                channel("c1", "t1", true),
                channel("g2", "t2", false),
            ])
            .unwrap();
        store
            .upsert_chats(&[listed_chat("a", Some(1), true)])
            .unwrap();
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            let all = store::ChannelNotifications {
                include_replies: true,
                ..Default::default()
            };
            let actions: [&dyn Fn(&mut AppState, &mut gpui_kit::Context<AppState>); 6] = [
                &|state, cx| state.mark_all_channels_read(cx),
                &|state, cx| state.set_channel_notifications("c1", all, cx),
                &|state, cx| state.set_channel_shown("c1", false, cx),
                &|state, cx| state.set_team_shown("t2", false, cx),
                &|state, cx| state.set_channel_shown("c1", true, cx),
                &|state, cx| state.set_team_shown("t2", true, cx),
            ];
            for action in actions {
                let before = state.sidebar.clone();
                action(state, cx);
                let now = state.sidebar.clone();
                assert_ne!(now, before);
                state.reload_sidebar(cx);
                assert_eq!(now, state.sidebar);
            }
        });
    }

    #[gpui_kit::test]
    fn an_action_on_one_chat_shows_what_a_full_read_would(cx: &mut TestAppContext) {
        // The requests answer from the network thread.
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.set_meta("me_user_id", "me").unwrap();
        store.set_meta("me_display_name", "Me").unwrap();
        let ids = ["new", "tie-a", "tie-b", "tie-c", "old", "never"];
        store
            .upsert_chats(&[
                listed_chat("new", Some(9), true),
                listed_chat("tie-c", Some(5), false),
                listed_chat("tie-a", Some(5), true),
                listed_chat("tie-b", Some(5), false),
                listed_chat("old", Some(1), false),
                listed_chat("never", None, false),
                ChatRecord {
                    kind: "oneOnOne".into(),
                    members: vec![member("me")],
                    ..listed_chat("bot", Some(4), false)
                },
            ])
            .unwrap();
        let messages: Vec<_> = (1..=3)
            .map(|minute| store::MessageRecord {
                conversation_id: "tie-b".into(),
                message_id: format!("m{minute}"),
                sender_id: Some("ann".into()),
                created_at: listed_chat("", Some(minute), false)
                    .last_message_at
                    .unwrap(),
                body_html: "<p>Hi</p>".into(),
                links_json: "[]".into(),
                attachments_json: "[]".into(),
                reactions_json: "[]".into(),
                mentions_json: "[]".into(),
                ..Default::default()
            })
            .collect();
        store.upsert_messages(&messages).unwrap();
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            let app = chatsvc::ChatApp {
                app_id: "polls".into(),
                name: "Polls".into(),
                bot_ids: vec!["28:polls".into()],
                icon_url: None,
                short_description: None,
                accent_color: None,
                web_application_resource: None,
                valid_domains: Vec::new(),
                tabs: Vec::new(),
                commands: Vec::new(),
            };
            state.bot_apps.insert("bot".into(), vec![app]);
            state.reload_sidebar(cx);
            assert_eq!(state.chat_record("bot").unwrap().title, "Polls");
            for id in ids.into_iter().chain(["bot"]) {
                let before = state.chat_record(id).unwrap();
                state.set_chat_muted(id, true, cx);
                assert!(state.chat_record(id).unwrap().muted);
                assert_as_after_a_full_read(state, cx);

                state.mark_chat_unread(id, cx);
                let can_be_unread = before.last_message_at.is_some();
                assert_eq!(state.chat_record(id).unwrap().unread, can_be_unread);
                assert_eq!(
                    state.directory.unread_counts.contains_key(id),
                    can_be_unread
                );
                assert_as_after_a_full_read(state, cx);

                state.rename_chat(id, "Renamed", cx);
                assert_as_after_a_full_read(state, cx);

                state.hide_chat(id, cx);
                assert!(state.chat_record(id).is_none());
                assert!(!state.directory.unread_counts.contains_key(id));
                assert_as_after_a_full_read(state, cx);

                state.restore_chat_locally(&before, cx);
                assert!(state.chat_record(id).is_some());
                assert_as_after_a_full_read(state, cx);
            }
        });
    }

    #[gpui_kit::test]
    fn an_action_reads_only_its_own_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[listed_chat("a", Some(2), false)])
            .unwrap();
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store.clone(), mode));
        app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            store
                .upsert_chats(&[listed_chat("synced", Some(3), false)])
                .unwrap();
            state.set_chat_muted("a", true, cx);
            assert!(state.chat_record("a").unwrap().muted);
            assert!(state.chat_record("synced").is_none());
        });
    }

    #[gpui_kit::test]
    fn a_load_that_began_before_an_action_does_not_undo_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        // The action comes before, during and after the read in the background.
        for steps in 0..6 {
            let store = Arc::new(Store::open_in_memory().unwrap());
            store
                .upsert_chats(&[
                    listed_chat("a", Some(2), false),
                    listed_chat("b", Some(1), false),
                ])
                .unwrap();
            let app = cx.new(|_| AppState::new(store, mode));
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.reload_sidebar_after_sync(cx);
            });
            for _ in 0..steps {
                cx.executor().tick();
            }
            app.update(cx, |state, cx| {
                state.set_chat_muted("a", true, cx);
                state.hide_chat("b", cx);
            });
            cx.run_until_parked();
            cx.update(|cx| {
                let state = app.read(cx);
                assert!(state.chat_record("a").unwrap().muted, "after {steps} steps");
                assert!(state.chat_record("b").is_none(), "after {steps} steps");
            });
        }
    }

    #[gpui_kit::test]
    fn hiding_the_open_chat_opens_the_next_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[
                listed_chat("a", Some(3), false),
                listed_chat("b", Some(2), false),
                listed_chat("c", Some(1), false),
            ])
            .unwrap();
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            state.selection = Some(Selection::Chat("b".into()));
            state.hide_chat("b", cx);
            assert_eq!(state.selection, Some(Selection::Chat("c".into())));
        });
    }

    fn picture() -> teams_core::GroupPicture {
        let mut bytes = Vec::new();
        image::RgbImage::new(300, 200)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        teams_core::prepare_group_picture(&bytes).unwrap()
    }

    #[test]
    fn a_chat_with_someone_from_another_organization_is_external() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mut state = AppState::new(store, Mode::default());
        let member = |user_id: &str| store::MemberRecord {
            user_id: Some(user_id.into()),
            display_name: user_id.into(),
        };
        state.sidebar.chats = vec![
            ChatRecord {
                members: vec![member("me"), member("ann")],
                ..chat("mixed", "meeting")
            },
            ChatRecord {
                members: vec![member("me"), member("bob")],
                ..chat("own", "group")
            },
        ];
        state
            .directory
            .external
            .insert("ann".into(), Some("Other Corp".into()));
        assert!(state.chat_has_external_member("mixed"));
        assert!(!state.chat_has_external_member("own"));
        assert!(!state.chat_has_external_member("unknown"));
    }

    #[gpui_kit::test]
    fn a_demo_group_chat_shows_the_picture_chosen_for_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store
            .upsert_chats(&[chat("group", "group"), chat("direct", "oneOnOne")])
            .unwrap();
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), mode)));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.set_chat_picture("group", picture(), cx);
                state.set_chat_picture("direct", picture(), cx);
            })
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let state = app.read(cx);
            let url = state
                .chat_record("group")
                .and_then(|chat| chat.picture_url)
                .expect("the group has its picture");
            assert!(chatsvc::is_ams_object_url(&url));
            assert!(matches!(
                state.directory.avatar(&teams_core::chat_picture_key(&url)),
                Some(AvatarState::Ready(_))
            ));
            assert_eq!(state.chat_record("direct").unwrap().picture_url, None);
        });
        cx.update(|cx| app.update(cx, |state, cx| state.remove_chat_picture("group", cx)));
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(app.read(cx).chat_record("group").unwrap().picture_url, None);
        });
    }

    #[test]
    fn personal_live_mode_hides_work_only_chat_menu_actions() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let personal = AppState::new(
            store.clone(),
            Mode {
                context: crate::account_context::TeamsContext::Personal,
                ..Mode::default()
            },
        );
        assert!(!personal.supports_full_chat_menu());

        let demo_personal = AppState::new(
            store.clone(),
            Mode {
                demo: true,
                context: crate::account_context::TeamsContext::Personal,
                ..Mode::default()
            },
        );
        assert!(!demo_personal.supports_full_chat_menu());

        let demo_work = AppState::new(
            store.clone(),
            Mode {
                demo: true,
                ..Mode::default()
            },
        );
        assert!(demo_work.supports_full_chat_menu());

        let work = AppState::new(store, Mode::default());
        assert!(work.supports_full_chat_menu());
    }
}

/// Why the app did not open an agent's draft_new_chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftRefused {
    ReadOnly,
    /// The user has New chat open: their own draft stays as it is.
    NewChatOpen,
    /// A 1:1 with that person exists already, by chat id.
    ChatExists(String),
}

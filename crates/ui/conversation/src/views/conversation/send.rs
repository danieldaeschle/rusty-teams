use std::collections::BTreeSet;

use super::*;

use super::super::chat_pop_out;
use super::super::composer::{EditPreview, KeptAttachments, MAX_REPLIES, Outgoing, ReplyPreview};
use crate::app_state::Selection;
use crate::local_previews::draft_preview;
use crate::notice::short_error;
use crate::outbox::{
    Delivered, client_message_id, deliver, deliver_again, deliver_personal, new_outbox_id,
    outbox_record, outgoing_of, refresh_personal_conversation,
};
use crate::outgoing::OutgoingImage;
use crate::pending_rows::pending_row;
use crate::remote_image::RemoteImage;
use crate::rows::{Delivery, MessageRow, Row, reply_excerpt};
use crate::runtime;
use crate::sidebar_model::ChannelKind;
use crate::stored_outgoing::encode;
use chrono::{DateTime, Utc};
use store::{MessageRecord, OutboxState, OutboxTarget};

pub(super) enum NewChatResult {
    Sent {
        requested: String,
        chat_id: String,
        kept_target_draft: bool,
    },
    Failed {
        created: Option<String>,
        error: String,
    },
}

/// A new chat that was left. No chat can hold any of it, so it waits until New chat opens again.
#[derive(Default)]
pub(super) struct KeptNewChat {
    pub(super) recipients: Vec<super::super::new_chat::Pick>,
    pub(super) group_name: String,
    /// First messages whose chat could not be created, and why.
    pub(super) failed: Vec<(Outgoing, String)>,
    /// What is in the box.
    pub(super) text: Option<Outgoing>,
    /// The first message that is still on its way, with the key of its row.
    pub(super) sending: Option<(String, Outgoing)>,
}

/// The people of a new chat in any order, and its group name.
pub(super) type NewChatFor = (BTreeSet<String>, String);

pub(super) fn new_chat_for(
    people: &[super::super::new_chat::Pick],
    group_name: &str,
) -> NewChatFor {
    let ids = people.iter().map(|pick| pick.user_id.clone());
    (ids.collect(), group_name.to_owned())
}

impl KeptNewChat {
    /// What is known about a person can change, the id stays.
    fn is_for(&self, people: &[super::super::new_chat::Pick], group_name: &str) -> bool {
        let ids = self.recipients.iter().map(|pick| &pick.user_id);
        ids.eq(people.iter().map(|pick| &pick.user_id)) && self.group_name == group_name
    }

    /// A message that is only on its way opens no new chat: it may well arrive.
    fn is_waiting(&self) -> bool {
        !self.failed.is_empty() || self.text.is_some() || self.sending.is_none()
    }
}

/// The edits of one message that are on their way. They go out one after the other.
#[derive(Default)]
pub(super) struct SavingEdits {
    pub(super) running: usize,
    /// More than one was on its way at a time.
    overlapped: bool,
    /// What Teams has.
    saved: Option<MessageRecord>,
    /// The text of the last edit, which the chat shows until all have ended.
    newest: Option<MessageRecord>,
    turn: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl SavingEdits {
    fn start(&mut self, shown: Option<MessageRecord>) {
        self.overlapped |= self.running > 0;
        self.running += 1;
        self.newest = shown.or(self.newest.take());
    }

    /// Notes the result of an edit: the message with it, or nothing when Teams refused it. Returns
    /// whether it was the last one, and the message to store when that is not there already.
    fn finish(&mut self, saved: Option<MessageRecord>) -> (bool, Option<MessageRecord>) {
        let refused = saved.is_none();
        self.running -= 1;
        self.saved = saved.or(self.saved.take());
        let last = self.running == 0;
        let now_shown = match last {
            false => self.newest.as_ref(),
            true => (self.saved.as_ref()).filter(|_| refused || self.overlapped),
        };
        // Alone, an agent's edit has changed nothing here that would have to go back.
        (last, now_shown.filter(|_| self.newest.is_some()).cloned())
    }
}

impl ConversationView {
    /// Call before the screen of the new chat is cleared.
    pub(super) fn keep_new_chat(&mut self, cx: &mut Context<Self>) {
        self.put_away_failed_of_others(cx);
        let discarded = self
            .app
            .update(cx, |state, _| std::mem::take(&mut state.new_chat_discarded));
        if !discarded && let Some(kept) = self.new_chat_to_keep(cx) {
            self.kept_new_chats.push(kept);
        }
        self.tell_new_chat_kept(cx);
    }

    fn new_chat_to_keep(&mut self, cx: &App) -> Option<KeptNewChat> {
        if !self.draft_active {
            return None;
        }
        let sending = self.pending.iter().find(|row| is_first_on_its_way(row));
        let sending = sending.and_then(|row| {
            let outgoing = self.pending_outgoing.get(&row.key)?;
            Some((row.key.clone(), outgoing.clone()))
        });
        // A chat that exists already keeps its text itself.
        let in_chat = self.current.is_some() || self.draft_created.is_some();
        let text = self.composer.read(cx).unsent(cx).filter(|_| !in_chat);
        let draft = self.draft.read(cx);
        let kept = KeptNewChat {
            recipients: draft.chips().to_vec(),
            group_name: draft.group_name(cx),
            text: text.map(|mut outgoing| {
                // Leaving the box deletes what it had uploaded.
                outgoing.files.clear();
                outgoing
            }),
            sending,
            failed: self.take_failed_first_messages(),
        };
        let has_message = !kept.failed.is_empty() || kept.text.is_some() || kept.sending.is_some();
        let has_people = !kept.recipients.is_empty() || !kept.group_name.is_empty();
        (has_message || has_people && !in_chat).then_some(kept)
    }

    fn take_failed_first_messages(&mut self) -> Vec<(Outgoing, String)> {
        let mut failed = Vec::new();
        self.pending.retain(|row| match &row.delivery {
            Delivery::Failed(error) if row.key.starts_with(PENDING_KEY_PREFIX) => {
                let outgoing = self.pending_outgoing.remove(&row.key);
                failed.extend(outgoing.map(|outgoing| (outgoing, error.clone())));
                false
            }
            _ => true,
        });
        failed
    }

    /// Call before other people than those of a failed first message get a chat: it waits as a new
    /// chat of its own. Until then it stays on screen, so that it can be sent again without the
    /// person it failed for. A window of its own has no place for a second new chat.
    pub(super) fn put_away_failed_of_others(&mut self, cx: &mut Context<Self>) {
        let group_name = &self.failed_for.group_name;
        let chips = self.draft.read(cx).chips();
        if self.pinned || !self.draft_active || self.failed_for.is_for(chips, group_name) {
            return;
        }
        let failed = self.take_failed_first_messages();
        if failed.is_empty() {
            return;
        }
        let written_for = std::mem::take(&mut self.failed_for);
        self.kept_new_chats.push(KeptNewChat {
            failed,
            ..written_for
        });
        self.draft_error = None;
        self.rebuild(false, cx);
        self.tell_new_chat_kept(cx);
    }

    /// The new chat that opens next: the one that was left last.
    fn next_kept_new_chat(&self) -> Option<usize> {
        self.kept_new_chats
            .iter()
            .rposition(KeptNewChat::is_waiting)
    }

    fn tell_new_chat_kept(&self, cx: &mut Context<Self>) {
        let kept = self.next_kept_new_chat().is_some();
        // The list shows the new chat of the main window only.
        if self.pinned || self.app.read(cx).new_chat_kept == kept {
            return;
        }
        self.app.update(cx, |state, cx| {
            state.new_chat_kept = kept;
            cx.emit(crate::app_state::AppEvent::Sidebar);
            cx.notify();
        });
    }

    /// The row in the chat list was discarded: it stands for the new chat that would open next.
    pub(super) fn drop_discarded_new_chat(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let row_gone = !self.pinned && !state.new_chat_kept && !state.new_chat_discarded;
        if row_gone && let Some(next) = self.next_kept_new_chat() {
            self.kept_new_chats.remove(next);
            self.tell_new_chat_kept(cx);
        }
    }

    /// Shows the new chat that was left last, unless another one is on screen.
    pub(super) fn show_kept_new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.draft.read(cx);
        let blank = draft.chips().is_empty()
            && draft.group_name(cx).is_empty()
            && self.pending.is_empty()
            && self.composer.read(cx).is_empty(cx);
        let Some(next) = self.next_kept_new_chat().filter(|_| blank) else {
            return;
        };
        let kept = self.kept_new_chats.remove(next);
        self.failed_for = KeptNewChat {
            recipients: kept.recipients.clone(),
            group_name: kept.group_name.clone(),
            ..Default::default()
        };
        self.draft.update(cx, |draft, cx| {
            draft.set_group_name(&kept.group_name, window, cx);
            draft.set_chips(kept.recipients, cx);
        });
        if let Some(text) = kept.text {
            self.composer
                .update(cx, |composer, cx| composer.restore(&text, window, cx));
        }
        for (outgoing, error) in kept.failed {
            let key = self.next_pending_key();
            self.push_pending(key, Utc::now(), &outgoing, None, cx);
            if let Some(row) = self.pending.last_mut() {
                row.delivery = Delivery::Failed(error);
            }
            self.draft_error = Some(crate::i18n::tr("conversation.notice.create_failed"));
        }
        // The same key, so that its result finds it here.
        if let Some((key, outgoing)) = kept.sending {
            self.push_pending(key, Utc::now(), &outgoing, None, cx);
        }
        self.rebuild(true, cx);
        self.tell_new_chat_kept(cx);
    }

    pub(super) fn submit_main(
        &mut self,
        mut outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft_active {
            return self.send_new_chat(outgoing, window, cx);
        }
        let in_feed = self.in_feed();
        if in_feed && outgoing.edit.is_none() {
            outgoing.subject = self.take_subject(window, cx);
        }
        if in_feed {
            if outgoing.edit.is_some() {
                self.close_edited_post(cx);
            } else {
                self.close_new_post(cx);
            }
        }
        match &outgoing.edit {
            Some(edit) if edit.scheduled.is_some() => {
                self.send_scheduled_edit(outgoing, window, cx)
            }
            Some(_) => {
                self.send_edit(outgoing, None, window, cx);
            }
            None => self.send(outgoing, window, cx),
        }
    }
    pub(super) fn read_kept_unread(&self, cx: &mut Context<Self>) {
        if self.recap_only {
            return;
        }
        if let Some(chat_id) = self.conversation_id() {
            self.app
                .update(cx, |state, cx| state.read_kept_unread(&chat_id, cx));
        }
    }
    pub(super) fn typing_root(&self) -> Option<String> {
        match self.current.as_ref().map(|current| &current.mode) {
            Some(ViewMode::Thread(root_id)) => Some(root_id.clone()),
            _ => None,
        }
    }
    pub(super) fn send_typing(&self, cx: &App) {
        self.send_typing_in(self.typing_root(), cx);
    }
    pub(super) fn send_typing_in(&self, thread_root_id: Option<String>, cx: &App) {
        let state = self.app.read(cx);
        if state.mode.demo || state.mode.read_only || self.draft_active {
            return;
        }
        let (Some(engine), Some(conversation_id)) = (state.engine.clone(), self.conversation_id())
        else {
            return;
        };
        let log = state.diagnostics.clone();
        drop(runtime::spawn(async move {
            let sent = engine
                .send_typing(&conversation_id, thread_root_id.as_deref())
                .await;
            if let Err(error) = sent
                && cfg!(debug_assertions)
            {
                log.record(format!("typing indicator not sent: {error}"));
            }
        }));
    }
    pub(super) fn stop_typing(&mut self, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, _| composer.stop_typing());
    }
    pub(super) fn reply_target(
        &self,
        message_id: &str,
        cx: &App,
    ) -> Option<(MessageRecord, ReplyPreview)> {
        let conversation_id = self.conversation_id()?;
        let record = self
            .app
            .read(cx)
            .store
            .messages_by_id(&conversation_id, &[message_id.to_owned()])
            .ok()
            .and_then(|mut found| found.remove(message_id))
            .filter(|record| !record.deleted)?;
        let preview = ReplyPreview {
            message_id: record.message_id.clone(),
            author: record
                .sender_name
                .clone()
                .unwrap_or_else(|| crate::i18n::tr("common.unknown")),
            excerpt: reply_excerpt(&record),
        };
        Some((record, preview))
    }
    pub(super) fn begin_reply(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((record, preview)) = self.reply_target(message_id, cx) else {
            return;
        };
        if self.in_feed() {
            let root_id = record
                .reply_to_id
                .clone()
                .unwrap_or_else(|| record.message_id.clone());
            self.open_reply_editor(root_id, Some(preview), window, cx);
            return;
        }
        let added = self.composer.update(cx, |composer, cx| {
            if composer.is_editing() {
                composer.leave_edit(window, cx);
            }
            let added = composer.add_reply(preview, cx);
            composer.focus(window, cx);
            added
        });
        self.note_added_reply(added, cx);
    }
    pub(super) fn note_added_reply(&mut self, added: bool, cx: &mut Context<Self>) {
        if !added {
            self.notice = Some(crate::i18n::tr_with(
                "conversation.too_many_quotes",
                &[("count", &MAX_REPLIES.to_string())],
            ));
            cx.notify();
        }
    }
    /// Right-click reply: on a message already quoted it drops that quote and keeps the text, any other
    /// message it quotes as well. During an edit the composer shows the edit, not a quote, so a
    /// right-click always ends the edit (the draft from before it comes back) and quotes the message.
    pub(super) fn toggle_reply(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composer = if self.in_feed() {
            self.reply_composer().cloned()
        } else {
            Some(self.composer.clone())
        };
        let drops_quote = composer.as_ref().is_some_and(|composer| {
            let composer = composer.read(cx);
            right_click_drops_quote(composer.quotes(message_id), composer.is_editing())
        });
        match composer {
            Some(composer) if drops_quote => {
                composer.update(cx, |composer, cx| {
                    composer.retain_replies(|id| id != message_id, cx)
                });
            }
            _ => self.begin_reply(message_id, window, cx),
        }
    }
    /// Escape in the chat composer drops the quotes and keeps the text, as in Teams. It comes last: the composer's own
    /// popups, an edit, forward selection and the view's Escape (feed reply box, new post, thread view) take it
    /// first. While an IME is composing, Escape belongs to the IME (it cancels the candidate) and the quote stays.
    pub(super) fn drop_reply_on_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.in_feed() {
            return false;
        }
        let composer = self.composer.clone();
        let quoted = {
            let composer = composer.read(cx);
            composer.has_replies() && !composer.is_editing() && composer.has_focus(window, cx)
        };
        quoted
            && composer.update(cx, |composer, cx| {
                let composing = composer.is_composing(window, cx);
                if !composing {
                    composer.retain_replies(|_| false, cx);
                }
                !composing
            })
    }
    pub(super) fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_outgoing.clear();
    }
    pub(super) fn outbox_route(
        &self,
        reply_root: Option<String>,
    ) -> (OutboxTarget, Option<String>) {
        if let Some(root_id) = reply_root {
            return (OutboxTarget::Thread, Some(root_id));
        }
        match self.current.as_ref().map(|current| &current.mode) {
            Some(ViewMode::Thread(root_id)) => (OutboxTarget::Thread, Some(root_id.clone())),
            Some(ViewMode::ThreadList) => (OutboxTarget::Post, None),
            _ => (OutboxTarget::Flat, None),
        }
    }
    /// Keeps only the failed first messages of an open new chat: they are stored nowhere else.
    fn clear_stored_pending(&mut self) {
        let drafting = self.draft_active;
        self.pending.retain(|row| {
            let failed = matches!(row.delivery, Delivery::Failed(_));
            drafting && failed && row.key.starts_with(PENDING_KEY_PREFIX)
        });
        let pending = &self.pending;
        self.pending_outgoing
            .retain(|key, _| pending.iter().any(|row| row.key == *key));
    }
    pub(super) fn reload_pending(&mut self, cx: &App) {
        self.clear_stored_pending();
        let state = self.app.read(cx);
        if state.mode.demo || state.mode.read_only {
            return;
        }
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let conversation_id = current.selection.conversation_id().to_owned();
        let Ok(records) = state.store.outbox_for_conversation(&conversation_id) else {
            return;
        };
        let my_user_id = state.store.meta(META_USER_ID).ok().flatten();
        let mut pending = Vec::new();
        for record in records {
            if !shown_in_view(&current.mode, &record) {
                continue;
            }
            let Some(outgoing) = outgoing_of(&record) else {
                continue;
            };
            let delivery = match record.state {
                OutboxState::Sending => Delivery::Sending,
                OutboxState::Failed => Delivery::Failed(record.last_error.unwrap_or_default()),
            };
            let mut row = pending_row(
                record.id.clone(),
                conversation_id.clone(),
                my_user_id.clone(),
                record.created_at,
                &outgoing,
                delivery,
            );
            row.reply_root = record.thread_root_id.clone();
            pending.push((row, record.id, outgoing));
        }
        for (row, id, outgoing) in pending {
            self.pending.push(row);
            self.pending_outgoing.insert(id, outgoing);
        }
    }
    pub(super) fn discard_outbox_row(&self, id: &str, cx: &mut Context<Self>) {
        self.app.update(cx, |state, cx| {
            let conversation_id = state.store.outbox_conversation(id).ok().flatten();
            state.store.delete_outbox(id).ok();
            match conversation_id {
                Some(chat_id) => state.outbox_changed(chat_id, cx),
                None => state.refresh_local_previews(cx),
            }
        });
    }
    pub(super) fn delete_pending(&mut self, key: &str, cx: &mut Context<Self>) {
        self.pending.retain(|row| row.key != key);
        self.pending_outgoing.remove(key);
        self.discard_outbox_row(key, cx);
        self.rebuild(false, cx);
    }
    pub(super) fn send(&mut self, outgoing: Outgoing, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_detached(cx);
        self.send_as(new_outbox_id(), outgoing, None, window, cx);
    }
    pub(super) fn send_in_thread(
        &mut self,
        root_id: String,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.send_as(new_outbox_id(), outgoing, Some(root_id), window, cx);
    }
    pub(super) fn send_as(
        &mut self,
        id: String,
        outgoing: Outgoing,
        reply_root: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let (mode, engine, store, personal_ready) = (
            state.mode,
            state.engine.clone(),
            state.store.clone(),
            state.personal_session.is_some(),
        );
        let Some(current) = self.current.as_ref() else {
            return;
        };
        if outgoing.exceeds_message_size_limit() {
            self.discard_outbox_row(&id, cx);
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.message_too_large"),
                &outgoing,
                reply_root.as_deref(),
                window,
                cx,
            );
            return;
        }
        if mode.read_only || mode.demo {
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.read_only_nothing_sent"),
                &outgoing,
                reply_root.as_deref(),
                window,
                cx,
            );
            return;
        }
        if engine.is_none() && !personal_ready {
            self.discard_outbox_row(&id, cx);
            self.restore_unsent(
                &crate::i18n::tr("conversation.notice.not_connected_nothing_sent"),
                &outgoing,
                reply_root.as_deref(),
                window,
                cx,
            );
            return;
        }
        let conversation_id = current.selection.conversation_id().to_owned();
        let (target, thread_root_id) = self.outbox_route(reply_root.clone());
        let created_at = Utc::now();
        let tried_before = store.outbox_conversation(&id).ok().flatten().is_some();
        self.push_pending(
            id.clone(),
            created_at,
            &outgoing,
            thread_root_id.clone(),
            cx,
        );
        self.app
            .update(cx, |state, _| state.begin_outbox_compose(id.clone()));
        if let Some(record) = outbox_record(
            &id,
            &conversation_id,
            target,
            thread_root_id.as_deref(),
            &outgoing,
            created_at,
        ) {
            store.put_outbox(&record).ok();
        }
        self.read_kept_unread(cx);
        self.notice = None;
        self.rebuild(false, cx);
        if self.in_feed() {
            if thread_root_id.is_none() {
                if self.feed_newest_first(cx) {
                    self.scroller
                        .update(cx, |scroller, cx| scroller.scroll_to_item(0, cx));
                } else {
                    self.scroller
                        .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
                }
            }
        } else {
            self.scroller
                .update(cx, |scroller, cx| scroller.scroll_to_end(cx));
        }

        // Personal path (ADR 0031): no Graph Engine — immediate personal write + finish_send.
        let Some(engine) = engine else {
            let session = self
                .app
                .read(cx)
                .personal_session
                .clone()
                .expect("personal_ready checked above");
            let store = store.clone();
            let outgoing_for_send = outgoing.clone();
            let refresh_session = session.clone();
            let refresh_store = store.clone();
            let refresh_conversation = conversation_id.clone();
            let receiver = runtime::spawn(async move {
                deliver_personal(
                    &session,
                    &store,
                    &conversation_id,
                    target,
                    &outgoing_for_send,
                )
                .await
            });
            let (app, conversation) = (self.app.clone(), refresh_conversation.clone());
            cx.spawn_in(window, async move |this, cx| {
                let result = receiver.await;
                let accepted = matches!(result, Ok(Ok(_)));
                settle_send(&this, &app, &id, conversation, result, cx);
                if !accepted {
                    return;
                }
                // Peer replies: refresh after Sending is cleared.
                let session = refresh_session;
                let store = refresh_store;
                let conversation_id = refresh_conversation.clone();
                let refreshed = runtime::spawn(async move {
                    refresh_personal_conversation(&session, &store, &conversation_id).await
                })
                .await
                .unwrap_or(false);
                if refreshed {
                    this.update(cx, |this, cx| {
                        this.app.update(cx, |_, cx| {
                            cx.emit(AppEvent::Messages(refresh_conversation));
                        });
                        this.rebuild(false, cx);
                    })
                    .ok();
                }
            })
            .detach();
            return;
        };

        let (app, conversation) = (self.app.clone(), conversation_id.clone());
        let outbox_id = id.clone();
        let receiver = runtime::spawn(async move {
            let thread_root_id = thread_root_id.as_deref();
            if tried_before {
                deliver_again(
                    &engine,
                    &outbox_id,
                    &conversation_id,
                    target,
                    thread_root_id,
                    &outgoing,
                )
                .await
            } else {
                deliver(
                    &engine,
                    &outbox_id,
                    &conversation_id,
                    target,
                    thread_root_id,
                    &outgoing,
                )
                .await
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            settle_send(&this, &app, &id, conversation, result, cx);
        })
        .detach();
    }
    /// For a message that was prepared in a chat the user has left since then.
    pub(super) fn send_to_other_chat(
        &mut self,
        conversation_id: String,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.app.read(cx);
        let Some(engine) = state.engine.clone() else {
            return;
        };
        let (id, target) = (new_outbox_id(), OutboxTarget::Flat);
        let record = outbox_record(&id, &conversation_id, target, None, &outgoing, Utc::now());
        if let Some(record) = record {
            state.store.put_outbox(&record).ok();
        }
        self.app.update(cx, |state, cx| {
            state.read_kept_unread(&conversation_id, cx);
            state.begin_outbox_compose(id.clone())
        });
        let (app, conversation, outbox_id) =
            (self.app.clone(), conversation_id.clone(), id.clone());
        let receiver = runtime::spawn(async move {
            deliver(
                &engine,
                &outbox_id,
                &conversation_id,
                target,
                None,
                &outgoing,
            )
            .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            settle_send(&this, &app, &id, conversation, result, cx);
        })
        .detach();
    }
    pub(super) fn restore_unsent(
        &mut self,
        message: &str,
        outgoing: &Outgoing,
        reply_root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.notice = Some(message.to_owned());
        let inline = self.in_feed() && self.channel_kind(cx) == ChannelKind::Posts;
        if let (Some(root_id), true) = (reply_root, inline) {
            self.open_reply_editor(root_id.to_owned(), None, window, cx);
            if let Some(composer) = self.reply_composer().cloned() {
                composer.update(cx, |composer, cx| composer.restore(outgoing, window, cx));
            }
        } else {
            self.show_main_composer(cx);
            self.restore_subject(outgoing.subject.as_deref(), window, cx);
            self.composer
                .update(cx, |composer, cx| composer.restore(outgoing, window, cx));
        }
        cx.notify();
    }
    pub(super) fn next_pending_key(&mut self) -> String {
        self.pending_counter += 1;
        format!("{PENDING_KEY_PREFIX}{}", self.pending_counter)
    }
    pub(super) fn push_pending(
        &mut self,
        key: String,
        created_at: DateTime<Utc>,
        outgoing: &Outgoing,
        reply_root: Option<String>,
        cx: &App,
    ) {
        let my_user_id = self.my_user_id(cx);
        let conversation_id = self
            .current
            .as_ref()
            .map(|current| current.selection.conversation_id().to_owned())
            .unwrap_or_default();
        let mut row = pending_row(
            key.clone(),
            conversation_id,
            my_user_id,
            created_at,
            outgoing,
            Delivery::Sending,
        );
        row.reply_root = reply_root;
        self.pending.push(row);
        self.pending_outgoing.insert(key, outgoing.clone());
    }
    /// Why the first message cannot go out now.
    pub(super) fn new_chat_refused(&self, outgoing: &Outgoing, cx: &App) -> Option<&'static str> {
        let state = self.app.read(cx);
        let mode = state.mode;
        let sending = |row: &MessageRow| matches!(row.delivery, Delivery::Sending);
        let draft = self.draft.read(cx);
        let people = draft.chips();
        // A second request would create it twice.
        let being_created = (self.chats_being_created.values())
            .any(|chat| *chat == new_chat_for(people, &draft.group_name(cx)));
        if people.is_empty() {
            Some("conversation.notice.add_person")
        } else if outgoing.exceeds_message_size_limit() {
            Some("conversation.notice.message_too_large")
        } else if being_created || self.pending.iter().any(sending) {
            Some("conversation.notice.still_creating")
        } else if mode.read_only || mode.demo && outgoing.has_attachments() {
            Some("conversation.notice.read_only_nothing_sent")
        } else if !mode.demo && state.engine.is_none() {
            Some("conversation.notice.not_connected_nothing_sent")
        } else {
            None
        }
    }
    pub(super) fn send_new_chat(
        &mut self,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (recipients, topic) = {
            let draft = self.draft.read(cx);
            let topic = Some(draft.group_name(cx)).filter(|name| !name.is_empty());
            (draft.chips().to_vec(), topic)
        };
        if let Some(reason) = self.new_chat_refused(&outgoing, cx) {
            self.restore_unsent(&crate::i18n::tr(reason), &outgoing, None, window, cx);
            if recipients.is_empty() {
                self.draft
                    .update(cx, |draft, cx| draft.focus_query(window, cx));
            }
            return;
        }
        self.put_away_failed_of_others(cx);
        let state = self.app.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        if mode.demo {
            self.send_demo_new_chat(&outgoing, &recipients, topic.as_deref(), window, cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        let user_ids: Vec<String> = recipients.iter().map(|pick| pick.user_id.clone()).collect();
        let known_chat = self
            .draft_created
            .as_ref()
            .filter(|(created_for, _)| *created_for == user_ids)
            .map(|(_, chat_id)| chat_id.clone())
            .or_else(|| self.draft_target_chat(cx));
        self.clear_stored_pending();
        self.draft_error = None;
        self.notice = None;
        let key = self.next_pending_key();
        let created_at = Utc::now();
        self.push_pending(key.clone(), created_at, &outgoing, None, cx);
        self.rebuild(true, cx);
        let started = KeptNewChat {
            recipients,
            group_name: topic.clone().unwrap_or_default(),
            ..Default::default()
        };
        if known_chat.is_none() {
            let chat = new_chat_for(&started.recipients, &started.group_name);
            self.chats_being_created.insert(key.clone(), chat);
        }
        let message = outgoing.clone();
        let to_edit = outgoing.files_to_edit();
        let (app, store) = (self.app.clone(), self.app.read(cx).store.clone());
        let outbox_id = new_outbox_id();
        app.update(cx, |state, _| state.begin_outbox_compose(outbox_id.clone()));
        let row_id = outbox_id.clone();
        let receiver = runtime::spawn(async move {
            let chat_id = match known_chat {
                Some(chat_id) => chat_id,
                None => {
                    let created = match user_ids.as_slice() {
                        [user_id] => engine.create_one_on_one(user_id).await,
                        _ => engine.create_group(&user_ids, topic.as_deref()).await,
                    };
                    match created {
                        Ok(chat_id) => chat_id,
                        Err(error) => {
                            return NewChatResult::Failed {
                                created: None,
                                error: short_error(&error),
                            };
                        }
                    }
                }
            };
            let extras = teams_core::MessageExtras {
                client_message_id: client_message_id(&row_id),
                ..outgoing.extras()
            };
            // From here on the message is in the queue of its chat, like any other.
            if let Some(record) = outbox_record(
                &row_id,
                &chat_id,
                OutboxTarget::Flat,
                None,
                &outgoing,
                created_at,
            ) {
                store.put_outbox(&record).ok();
            }
            let sent = engine
                .send_message_with_rekey(
                    &chat_id,
                    &outgoing.html(),
                    None,
                    &outgoing.mentions,
                    &extras,
                )
                .await;
            let sent = match sent {
                Ok(sent) => sent,
                Err(error) => {
                    let error = short_error(&error);
                    store.mark_outbox_failed(&row_id, &error).ok();
                    // The failed send may have found that the chat has another id by now.
                    let queued = store.outbox_conversation(&row_id).ok().flatten();
                    return NewChatResult::Failed {
                        created: Some(queued.unwrap_or(chat_id)),
                        error,
                    };
                }
            };
            store.delete_outbox(&row_id).ok();
            if let Some(preview) = &outgoing.link_preview {
                let _ = engine
                    .attach_link_preview(
                        &sent.record.conversation_id,
                        &sent.record.message_id,
                        preview,
                    )
                    .await;
            }
            NewChatResult::Sent {
                requested: chat_id,
                chat_id: sent.record.conversation_id,
                kept_target_draft: sent.kept_target_draft,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await;
            app.update(cx, |state, cx| {
                state.end_outbox_compose(&outbox_id, false, cx);
                if let Ok(
                    NewChatResult::Failed {
                        created: Some(chat_id),
                        ..
                    }
                    | NewChatResult::Sent { chat_id, .. },
                ) = &result
                {
                    state.outbox_changed(chat_id.clone(), cx);
                }
                if let Ok(NewChatResult::Sent { chat_id, .. }) = &result {
                    state.give_edit_access(chat_id.clone(), to_edit, cx);
                }
            });
            this.update_in(cx, |this, window, cx| {
                this.finish_new_chat(&key, started, message, result, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Whether the first message of a new chat waits or failed: only this view has it.
    pub(super) fn has_draft_pending(&self) -> bool {
        self.draft_active
            && self
                .pending
                .iter()
                .any(|row| row.key.starts_with(PENDING_KEY_PREFIX))
    }
    pub(super) fn first_message_on_its_way(&self) -> bool {
        self.draft_active && self.pending.iter().any(is_first_on_its_way)
    }
    /// `started` says for whom `message` was sent.
    pub(super) fn finish_new_chat(
        &mut self,
        key: &str,
        started: KeptNewChat,
        message: Outgoing,
        result: Result<NewChatResult, tokio::sync::oneshot::error::RecvError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chats_being_created.remove(key);
        let outcome = result.unwrap_or(NewChatResult::Failed {
            created: None,
            error: "cancelled".to_owned(),
        });
        if !self.draft_active || !self.pending.iter().any(|row| row.key == key) {
            return self.finish_left_new_chat(key, started, message, outcome, cx);
        }
        let draft = self.draft.read(cx);
        if !self.pinned && !started.is_for(draft.chips(), &draft.group_name(cx)) {
            // Another new chat is being written here by now.
            self.pending.retain(|row| row.key != key);
            self.pending_outgoing.remove(key);
            self.rebuild(false, cx);
            return self.finish_left_new_chat(key, started, message, outcome, cx);
        }
        if let NewChatResult::Sent { chat_id, .. }
        | NewChatResult::Failed {
            created: Some(chat_id),
            ..
        } = &outcome
        {
            let people = started.recipients.iter().map(|pick| pick.user_id.clone());
            self.draft_created = Some((people.collect(), chat_id.clone()));
            self.pending.retain(|row| row.key != key);
            self.queue_failed_first_messages(chat_id, cx);
        }
        match outcome {
            NewChatResult::Sent {
                requested,
                chat_id,
                kept_target_draft,
            } => {
                // Completion can beat the core event. Protect the draft before selection changes.
                if requested != chat_id {
                    self.composer.update(cx, |composer, cx| {
                        composer.rekey_conversation(&requested, &chat_id, kept_target_draft, cx);
                        if kept_target_draft {
                            composer.keep_target_draft(&chat_id);
                        }
                    });
                }
                self.show_started_chat(chat_id, window, cx);
            }
            NewChatResult::Failed {
                created: Some(chat_id),
                error,
            } => {
                log::warn!("chat: first message not sent: {error}");
                self.show_failed_first_message(chat_id, window, cx);
            }
            NewChatResult::Failed {
                created: None,
                error,
            } => {
                log::warn!("chat: new chat not started: {error}");
                if let Some(row) = self.pending.iter_mut().find(|row| row.key == key) {
                    row.delivery = Delivery::Failed(error);
                }
                self.failed_for = started;
                self.draft_error = Some(crate::i18n::tr("conversation.notice.create_failed"));
                self.rebuild(false, cx);
            }
        }
    }

    /// The result of a first message whose new chat is not on screen any more.
    fn finish_left_new_chat(
        &mut self,
        key: &str,
        started: KeptNewChat,
        message: Outgoing,
        outcome: NewChatResult,
        cx: &mut Context<Self>,
    ) {
        let is_this = |kept: &KeptNewChat| matches!(&kept.sending, Some((sent, _)) if sent == key);
        let place = self.kept_new_chats.iter().position(is_this);
        let mut same = None;
        if let Some(place) = place {
            let kept = &mut self.kept_new_chats[place];
            kept.sending = None;
            same = (started.is_for(&kept.recipients, &kept.group_name)).then_some(place);
        }
        let notice = match outcome {
            NewChatResult::Failed {
                created: None,
                error,
            } => {
                log::warn!("chat: new chat not started: {error}");
                let failed = (message, error);
                match same {
                    Some(same) => self.kept_new_chats[same].failed.push(failed),
                    None => {
                        let place = place.unwrap_or(self.kept_new_chats.len());
                        let failed = vec![failed];
                        self.kept_new_chats
                            .insert(place, KeptNewChat { failed, ..started });
                    }
                }
                Some("conversation.notice.create_failed")
            }
            NewChatResult::Sent { ref chat_id, .. }
            | NewChatResult::Failed {
                created: Some(ref chat_id),
                ..
            } => {
                if let Some(same) = same {
                    let mut kept = self.kept_new_chats.remove(same);
                    self.hand_over_new_chat(chat_id, &mut kept, cx);
                    if kept.text.is_some() || !kept.failed.is_empty() {
                        // Without a name New chat finds the chat by its people.
                        kept.group_name.clear();
                        self.kept_new_chats.insert(same, kept);
                    }
                }
                self.app.update(cx, |state, cx| state.reload_sidebar(cx));
                matches!(outcome, NewChatResult::Failed { .. })
                    .then_some("conversation.notice.send_failed")
            }
        };
        self.tell_new_chat_kept(cx);
        if let Some(notice) = notice {
            self.app.update(cx, |state, cx| {
                state.raise_notice(crate::i18n::tr(notice), None, cx)
            });
        }
    }

    /// The chat exists now: what waited for it goes there, the text as its draft. What cannot be
    /// stored stays in `kept`.
    fn hand_over_new_chat(&self, chat_id: &str, kept: &mut KeptNewChat, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        kept.failed.retain(|(outgoing, error)| {
            !store_failed_first(&store, chat_id, outgoing, error, Utc::now())
        });
        let has_draft = !matches!(store.draft_saved_at(chat_id), Ok(None));
        let record = (kept.text.as_ref())
            .filter(|_| !has_draft)
            .and_then(|text| Some((draft_preview(text), encode(text)?)))
            .map(|(preview, stored)| store::DraftRecord {
                conversation_id: chat_id.to_owned(),
                payload: stored.payload,
                preview,
                images: stored.images,
                updated_at: Utc::now(),
            });
        if record.is_some_and(|record| store.save_draft(&record).is_ok()) {
            kept.text = None;
        }
        self.app.update(cx, |state, cx| {
            state.stored_drafts_changed(cx);
            state.outbox_changed(chat_id.to_owned(), cx);
        });
    }

    /// The chat exists now: first messages that failed before wait there, like any failed message.
    fn queue_failed_first_messages(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        let outgoing = &self.pending_outgoing;
        self.pending.retain(|row| {
            let first = row.key.starts_with(PENDING_KEY_PREFIX);
            match (&row.delivery, outgoing.get(&row.key)) {
                (Delivery::Failed(error), Some(outgoing)) if first => {
                    !store_failed_first(&store, chat_id, outgoing, error, row.created_at)
                }
                _ => true,
            }
        });
        self.app
            .update(cx, |state, cx| state.outbox_changed(chat_id.to_owned(), cx));
    }

    /// Goes from the new chat to the chat it became. A window of its own does that alone: the main
    /// one stays where it is.
    pub(super) fn show_started_chat(
        &mut self,
        chat_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat = Selection::Chat(chat_id.clone());
        self.app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            if !self.pinned {
                state.select(chat.clone(), cx);
            }
        });
        if self.pinned {
            self.carry_typed_into(chat_id, cx);
            self.end_draft(window, cx);
            self.open(chat.clone(), window, cx);
            // The text came along unsaved, and closing the window only saves what was typed since.
            self.composer
                .update(cx, |composer, cx| composer.store_all_text(cx));
            chat_pop_out::new_chat_became(&self.app, &chat, window, cx);
        }
    }

    /// What was typed since the first message was sent goes along into its chat.
    pub(super) fn carry_typed_into(&self, chat_id: String, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            if composer.has_live_content(cx) {
                composer.carry_images_into(chat_id);
            }
        });
    }

    /// The chat exists, and shows the message that didn't go out.
    pub(super) fn show_failed_first_message(
        &mut self,
        chat_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_started_chat(chat_id, window, cx);
        self.say_after_opening(crate::i18n::tr("message_row.send_failed"), cx);
    }

    pub(super) fn send_demo_new_chat(
        &mut self,
        outgoing: &Outgoing,
        recipients: &[super::super::new_chat::Pick],
        topic: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (store, chats) = {
            let state = self.app.read(cx);
            (state.store.clone(), state.sidebar.chats.clone())
        };
        let people: Vec<(String, String)> = recipients
            .iter()
            .map(|pick| (pick.user_id.clone(), pick.name.clone()))
            .collect();
        let (chat, message) = match self.draft_target_chat(cx) {
            Some(chat_id) => {
                let Some(chat) = chats.iter().find(|chat| chat.id == chat_id) else {
                    return;
                };
                crate::demo::send_in_chat(chat, &outgoing.text(), &outgoing.html(), Utc::now())
            }
            None => crate::demo::new_chat(
                &chats,
                &people,
                topic,
                &outgoing.text(),
                &outgoing.html(),
                Utc::now(),
            ),
        };
        let _ = store.upsert_chats(std::slice::from_ref(&chat));
        let _ = store.upsert_messages(std::slice::from_ref(&message));
        self.show_started_chat(chat.id, window, cx);
    }
    pub(super) fn begin_edit(
        &mut self,
        message_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.composer.read(cx).is_editing_message(message_id) {
            self.show_main_composer(cx);
            let post = self
                .own_record(message_id, cx)
                .filter(|record| self.in_feed() && record.reply_to_id.is_none());
            self.composer.update(cx, |composer, cx| {
                if let Some(post) = post {
                    composer.edit_as_post(post.subject.as_deref(), window, cx);
                }
                composer.focus(window, cx)
            });
            return;
        }
        let Some(record) = self.own_record(message_id, cx) else {
            return;
        };
        if self.bring_back_failed_edit(Some(message_id), window, cx) {
            return;
        }
        let in_chat = matches!(
            self.current.as_ref().map(|current| &current.selection),
            Some(Selection::Chat(_))
        );
        let post = !in_chat && self.in_feed() && record.reply_to_id.is_none();
        let preserved = teams_core::edit_preserved(&record);
        let pictures = preserved.pictures();
        let urls: Vec<String> = (pictures.iter())
            .map(|(picture, _)| picture.url.clone())
            .collect();
        let spans: Vec<_> = teams_core::message_spans(&record)
            .into_iter()
            .filter(|span| !matches!(span, teams_core::Span::Quote { .. }))
            .collect();
        let (draft, mut mentions, placed) =
            teams_core::Draft::from_sent_spans(&spans, &teams_core::mentions(&record), &urls);
        let images = (placed.iter())
            .filter_map(|url| pictures.iter().find(|(picture, _)| picture.url == *url))
            .map(|(picture, html)| {
                OutgoingImage::Remote(RemoteImage::sent(picture.clone(), html.clone()))
            })
            .collect();
        let files = self.composer.read(cx).files_of_edit(&preserved.files, cx);
        let edit = EditPreview {
            message_id: record.message_id.clone(),
            excerpt: reply_excerpt(&record),
            scheduled: None,
            post,
            kept: KeptAttachments {
                placed,
                files: !preserved.files.is_empty(),
                shown_files: (files.iter())
                    .map(|file| file.reference.attachment_id.clone())
                    .collect(),
                removed_files: Vec::new(),
            },
        };
        if in_chat {
            // A chat edit keeps its people, contacts and bots; an Everyone mention stays text as before.
            mentions.retain(|mention| {
                matches!(
                    mention.target,
                    graph::MentionTarget::User { .. }
                        | graph::MentionTarget::Contact { .. }
                        | graph::MentionTarget::Bot { .. }
                )
            });
        } else {
            // A channel offers no bots, so a bot mention there stays text as before.
            mentions.retain(|mention| !matches!(mention.target, graph::MentionTarget::Bot { .. }));
        }
        let draft = Outgoing {
            banner: None,
            draft,
            subject: record.subject.clone().filter(|_| post),
            mentions,
            replies: Vec::new(),
            edit: Some(edit),
            images,
            files,
            link_preview: None,
            importance: record.importance,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        };
        self.show_main_composer(cx);
        self.composer
            .update(cx, |composer, cx| composer.begin_edit(draft, window, cx));
    }
    /// An agent's edit as the composer would send it: same post subject and preserved parts as a manual edit.
    pub(super) fn agent_edit(
        &self,
        message_id: &str,
        text: &str,
        mentions: &[mcp::ProposalMention],
        cx: &App,
    ) -> Option<Outgoing> {
        let record = self.own_record(message_id, cx)?;
        let in_chat = matches!(
            self.current.as_ref().map(|current| &current.selection),
            Some(Selection::Chat(_))
        );
        let post = !in_chat && self.in_feed() && record.reply_to_id.is_none();
        Some(Outgoing {
            banner: None,
            draft: crate::emoji::draft_from_markdown(text, &self.app.read(cx).custom_emoji),
            subject: None,
            mentions: mentions
                .iter()
                .map(|mention| teams_core::MentionInput::user(&mention.user_id, &mention.name))
                .collect(),
            replies: Vec::new(),
            edit: Some(EditPreview {
                message_id: record.message_id.clone(),
                excerpt: reply_excerpt(&record),
                scheduled: None,
                post,
                kept: KeptAttachments::default(),
            }),
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        })
    }

    pub(super) fn edit_last_own(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft_active {
            return;
        }
        self.land_opening_rows(cx);
        // Landing the rows can run a jump into a thread; its move must not drop the edit.
        self.move_composer(window, cx);
        let key = self
            .rows
            .borrow()
            .iter()
            .flat_map(Row::messages)
            .filter(|message| {
                message.own
                    && !message.deleted
                    && message.voice_notes.is_empty()
                    && !message.key.starts_with(PENDING_KEY_PREFIX)
            })
            .max_by_key(|message| message.created_at)
            .map(|message| message.key.clone());
        if let Some(key) = key {
            self.begin_edit(&key, window, cx);
        }
    }

    /// An edit that was not sent goes back to the box. The draft of the chat is in the box again by
    /// now: it waits behind the edit, as when the edit began.
    pub(super) fn take_back_edit(
        &mut self,
        outgoing: Outgoing,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let number = self.keep_edit(&outgoing, false, cx);
        self.put_edit_in_box(outgoing, number, window, cx);
    }

    pub(super) fn put_edit_in_box(
        &mut self,
        outgoing: Outgoing,
        number: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_main_composer(cx);
        self.composer.update(cx, |composer, cx| match number {
            Some(number) => composer.resume_edit(number, outgoing, window, cx),
            None => composer.begin_edit(outgoing, window, cx),
        });
        cx.notify();
    }

    /// Keeps an edit that is on its way, or that goes back to the box.
    pub(super) fn keep_edit(
        &self,
        outgoing: &Outgoing,
        sending: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        let (conversation_id, root) = (self.conversation_id()?, self.typing_root());
        self.app.update(cx, |state, _| {
            (state.failed_edits).keep(&conversation_id, root, outgoing.clone(), sending)
        })
    }

    /// Shows an edit that Teams did not take, the one of `message_id` or any that was written here.
    /// False while the box is in use: it comes back when this place is opened with an empty box, or
    /// when its message is edited again.
    pub(super) fn show_failed_edit(
        &mut self,
        message_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let composer = self.composer.read(cx);
        let in_use = composer.is_editing()
            || message_id.is_none()
                && (!composer.is_empty(cx)
                    || composer.has_restored_subject()
                    || self.has_subject(cx));
        !(self.covered || self.recap_only || self.draft_active || in_use)
            && self.bring_back_failed_edit(message_id, window, cx)
    }

    fn bring_back_failed_edit(
        &mut self,
        message_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(conversation_id) = self.conversation_id() else {
            return false;
        };
        let root = self.typing_root();
        let failed = self.app.update(cx, |state, _| {
            state.take_up_failed_edit(&conversation_id, root.as_deref(), message_id)
        });
        let Some((number, outgoing)) = failed else {
            return false;
        };
        self.notice = Some(crate::i18n::tr("conversation.notice.edit_failed_restored"));
        self.put_edit_in_box(outgoing, Some(number), window, cx);
        true
    }

    pub(super) fn send_edit(
        &mut self,
        outgoing: Outgoing,
        proposal_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = outgoing.edit.clone() else {
            return;
        };
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let state = self.app.read(cx);
        let (mode, engine, store) = (state.mode, state.engine.clone(), state.store.clone());
        let subject = (edit.post && proposal_id.is_none())
            .then(|| outgoing.subject.clone().unwrap_or_default());
        let personal_session = state.personal_session.clone().filter(|_| !mode.read_only);
        let engine = engine.filter(|_| !mode.read_only);
        if !mode.demo && engine.is_none() && personal_session.is_none() {
            self.notice = Some(crate::i18n::tr("conversation.notice.read_only_edit"));
            if proposal_id.is_none() {
                self.take_back_edit(outgoing, window, cx);
            }
            cx.notify();
            return;
        }
        if self.saving_edits.contains_key(&edit.message_id) && proposal_id.is_some() {
            return;
        }
        if outgoing.exceeds_message_size_limit() {
            self.notice = Some(crate::i18n::tr("conversation.notice.message_too_large"));
            if proposal_id.is_none() {
                self.take_back_edit(outgoing, window, cx);
            }
            cx.notify();
            return;
        }
        let original = self.own_record(&edit.message_id, cx);
        let mut preserved = original
            .as_ref()
            .map(teams_core::edit_preserved)
            .unwrap_or_default();
        preserved.remove_pictures(&edit.kept.placed);
        preserved.remove_files(&edit.kept.removed_files);
        let mut added = outgoing.extras();
        added.importance = (original.as_ref())
            .filter(|record| proposal_id.is_none() && record.importance != outgoing.importance)
            .map(|_| outgoing.importance.graph_value());
        let text_html = outgoing.html();
        let edited = original.clone().map(|mut record| {
            // A new picture shows once Teams has it.
            record.body_html = preserved.wrap_body_html(&without_new_images(&text_html));
            record.edited_at = Some(Utc::now());
            record.subject = edited_subject(record.subject, subject.as_deref());
            if proposal_id.is_none() {
                record.importance = outgoing.importance;
                teams_core::remove_files(&mut record, &added.removed_files);
                teams_core::add_files(&mut record, &added.files);
            }
            record
        });
        // An agent's edit shows once it is saved.
        let shown = edited
            .clone()
            .filter(|_| proposal_id.is_none() || mode.demo);
        if let Some(record) = &shown {
            store_edited(&store, record);
        }
        let number = (proposal_id.is_none())
            .then(|| self.keep_edit(&outgoing, true, cx))
            .flatten();
        if mode.demo {
            if let Some(number) = number {
                self.app
                    .update(cx, |state, _| state.failed_edits.settle(number, false));
            }
            self.rebuild(false, cx);
            if let Some(proposal_id) = &proposal_id {
                crate::agent_api::resolve_reaction_proposal(
                    &self.store(cx),
                    &conversation_id,
                    &edit.message_id,
                    proposal_id,
                    mcp::ReactionOutcome::Accepted,
                    cx,
                );
            }
            return;
        }
        if proposal_id
            .as_ref()
            .is_some_and(|id| !crate::agent_api::begin_reaction_execution(&self.store(cx), id, cx))
        {
            return;
        }
        let message_id = edit.message_id.clone();
        let edits = self.saving_edits.entry(message_id.clone());
        let edits = edits.or_insert_with(|| {
            Rc::new(RefCell::new(SavingEdits {
                saved: original,
                ..Default::default()
            }))
        });
        edits.borrow_mut().start(shown);
        let (edits, turn) = (edits.clone(), edits.borrow().turn.clone());
        let (app, thread_root) = (self.app.clone(), self.typing_root());
        self.rebuild(false, cx);
        let mentions = outgoing.mentions.clone();
        let edited_conversation = conversation_id.clone();
        let agent_edit = proposal_id.is_some();
        let uploads: Vec<_> = (outgoing.files.iter())
            .filter_map(|file| file.uploaded.clone())
            .collect();
        let receiver = runtime::spawn(async move {
            let _turn = turn.lock().await;
            if let Some(engine) = engine {
                if agent_edit {
                    return engine
                        .edit_post_with(
                            &conversation_id,
                            &edit.message_id,
                            &text_html,
                            &mentions,
                            subject.as_deref(),
                            &Default::default(),
                        )
                        .await
                        .map_err(|error| short_error(&error));
                }
                // As for a new post, a file that stays closed to others does not stop the edit.
                let shared = engine
                    .share_edited_files(&conversation_id, &edit.message_id, &uploads)
                    .await;
                if let Err(error) = &shared {
                    log::warn!("new files not shared with the other teams of a post: {error}");
                }
                let edited = engine
                    .edit_post_with(
                        &conversation_id,
                        &edit.message_id,
                        &text_html,
                        &mentions,
                        subject.as_deref(),
                        &added,
                    )
                    .await;
                if edited.is_ok() && shared.is_err() {
                    engine.announce_files_not_shared();
                }
                edited.map_err(|error| short_error(&error))
            } else {
                let session = personal_session.expect("personal session");
                let messages = chatsvc::personal::messages(&session);
                let (text_html, mention_entries) =
                    teams_core::personal_mentions(&text_html, &mentions)
                        .map_err(|error| short_error(&error))?;
                let (personal_html, qtd_msgs) = personal_edit_html(&preserved, &text_html);
                chatsvc::personal::edit_html_with_quotes(
                    &messages,
                    &conversation_id,
                    &edit.message_id,
                    &personal_html,
                    qtd_msgs.as_deref(),
                    Some(&mention_entries),
                )
                .await
                .map(|_| None)
                .map_err(|error| error.to_string())
            }
        });
        let window_handle = window.window_handle();
        let agent_store = self.store(cx);
        cx.spawn(async move |this, cx| {
            let saved = receiver.await;
            if let Ok(Err(error)) = &saved {
                log::warn!("chat: edit not saved: {error}");
            }
            let saved = match saved {
                Ok(Ok(refreshed)) => Ok(refreshed.or(edited)),
                _ => Err(()),
            };
            let failed = saved.is_err();
            let (last, now_shown) = edits.borrow_mut().finish(saved.ok().flatten());
            if let Some(record) = now_shown {
                let found = store.messages_by_id(&edited_conversation, &[message_id.clone()]);
                let stored = found.ok().and_then(|mut found| found.remove(&message_id));
                if !stored.is_some_and(|stored| stored.deleted) {
                    store_edited(&store, &record);
                }
            }
            if let Some(proposal_id) = &proposal_id {
                cx.update(|cx| {
                    if failed {
                        crate::agent_api::release_reaction_execution(&agent_store, proposal_id, cx);
                        return;
                    }
                    crate::agent_api::resolve_reaction_proposal(
                        &agent_store,
                        &edited_conversation,
                        &message_id,
                        proposal_id,
                        mcp::ReactionOutcome::Accepted,
                        cx,
                    );
                });
            }
            if let Some(number) = number {
                app.update(cx, |state, _| state.failed_edits.settle(number, failed));
            }
            let in_sight = cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    if last {
                        this.saving_edits.remove(&message_id);
                    }
                    this.rebuild(false, cx);
                    let same_place = this.conversation_id().as_deref()
                        == Some(&*edited_conversation)
                        && this.typing_root() == thread_root;
                    let shown = failed
                        && !agent_edit
                        && same_place
                        && this.show_failed_edit(Some(&message_id), window, cx);
                    // A covered view would say it a second time.
                    if failed && !shown && (agent_edit || !this.covered) {
                        this.notice = Some(crate::i18n::tr("conversation.notice.edit_failed"));
                        cx.notify();
                    }
                    !this.covered
                })
                .unwrap_or(false)
            });
            if failed && !agent_edit && !in_sight.unwrap_or(false) {
                app.update(cx, |state, cx| {
                    let text = crate::i18n::tr("conversation.notice.edit_failed");
                    state.raise_notice(text, None, cx)
                });
            }
        })
        .detach();
    }

    pub(super) fn retry(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        // A message that cannot go out stays where it is: the box may hold another text.
        if self.draft_active
            && let Some(outgoing) = self.pending_outgoing.get(key)
            && let Some(reason) = self.new_chat_refused(outgoing, cx)
        {
            self.notice = Some(crate::i18n::tr(reason));
            cx.notify();
            return;
        }
        let Some(outgoing) = self.pending_outgoing.remove(key) else {
            return;
        };
        let reply_root = self
            .pending
            .iter()
            .find(|row| row.key == key)
            .and_then(|row| row.reply_root.clone());
        self.pending.retain(|row| row.key != key);
        if self.draft_active {
            self.send_new_chat(outgoing, window, cx);
        } else {
            self.send_as(key.to_owned(), outgoing, reply_root, window, cx);
        }
    }
    /// Whether an event about the outbox of this conversation builds the rows again.
    pub(super) fn shows_outbox_of(&self, conversation_id: &str) -> bool {
        let current = self.current.as_ref();
        !self.first_message_on_its_way()
            && current.is_some_and(|open| open.selection.conversation_id() == conversation_id)
    }
    pub(super) fn finish_send(
        &mut self,
        key: &str,
        result: Result<teams_core::Result<Delivered>, tokio::sync::oneshot::error::RecvError>,
        cx: &mut Context<Self>,
    ) {
        if matches!(result, Ok(Ok(Delivered::WithoutBanner))) {
            self.notice = Some(tr("conversation.notice.posted_without_banner"));
        }
        if let Ok(Ok(Delivered::Complete {
            message_id: Some(message_id),
        })) = &result
        {
            self.keep_sent_previews(key, message_id);
            crate::views::jumbo_emoji::hand_over_sent(key, message_id, cx);
        }
        let failure = match &result {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(short_error(error)),
            Err(error) => Some(short_error(error)),
        };
        let store = self.app.read(cx).store.clone();
        let outbox_chat = store.outbox_conversation(key).ok().flatten();
        match failure {
            None => {
                store.delete_outbox(key).ok();
                self.pending.retain(|row| row.key != key);
                self.pending_outgoing.remove(key);
            }
            Some(_) if send_left_queued(&result) => {}
            Some(error) => {
                // was in no log at all, only on screen
                log::warn!("chat: message not sent: {error}");
                store.mark_outbox_failed(key, &error).ok();
                if let Some(row) = self.pending.iter_mut().find(|row| row.key == key) {
                    row.delivery = Delivery::Failed(error.clone());
                    self.notice = Some(crate::i18n::tr_with(
                        "conversation.notice.not_sent",
                        &[("error", &error)],
                    ));
                }
            }
        }
        // The event about the outbox builds the rows of the open chat again.
        let event_rebuilds = outbox_chat
            .as_ref()
            .is_some_and(|chat_id| self.shows_outbox_of(chat_id));
        self.app.update(cx, |state, cx| {
            match outbox_chat {
                Some(chat_id) => state.outbox_changed(chat_id, cx),
                None => state.refresh_local_previews(cx),
            }
            state.end_outbox_compose(key, send_left_queued(&result), cx);
        });
        if !event_rebuilds {
            self.rebuild(false, cx);
        }
    }
    pub(super) fn keep_sent_previews(&mut self, pending_key: &str, message_id: &str) {
        let Some(row) = self.pending.iter().find(|row| row.key == pending_key) else {
            return;
        };
        if row.local_images.is_empty() {
            return;
        }
        self.sent_previews
            .push_back((message_id.to_owned(), row.local_images.clone()));
        if self.sent_previews.len() > SENT_PREVIEWS_KEPT {
            self.sent_previews.pop_front();
        }
    }
}

/// Stores a first message that failed in the chat that exists now.
fn store_failed_first(
    store: &store::Store,
    chat_id: &str,
    outgoing: &Outgoing,
    error: &str,
    created_at: DateTime<Utc>,
) -> bool {
    let id = new_outbox_id();
    let record = outbox_record(&id, chat_id, OutboxTarget::Flat, None, outgoing, created_at);
    record.is_some_and(|mut record| {
        record.state = OutboxState::Failed;
        record.last_error = Some(error.to_owned());
        store.put_outbox(&record).is_ok()
    })
}

fn is_first_on_its_way(row: &MessageRow) -> bool {
    matches!(row.delivery, Delivery::Sending) && row.key.starts_with(PENDING_KEY_PREFIX)
}

fn store_edited(store: &store::Store, record: &MessageRecord) {
    let _ = store.upsert_messages(std::slice::from_ref(record));
    if record.subject.is_none() {
        let _ = store.clear_message_subject(&record.conversation_id, &record.message_id);
    }
}

fn edited_subject(stored: Option<String>, edited: Option<&str>) -> Option<String> {
    match edited {
        Some(subject) => Some(subject.trim().to_owned()).filter(|subject| !subject.is_empty()),
        None => stored,
    }
}

fn without_new_images(html: &str) -> String {
    let mut rest = html;
    let mut kept = String::with_capacity(html.len());
    while let Some((before, after)) = rest.split_once("<img src=\"../hostedContents/") {
        kept.push_str(before);
        rest = after.split_once('>').map_or("", |(_, after)| after);
    }
    kept.push_str(rest);
    kept
}

fn personal_edit_html(
    preserved: &teams_core::EditPreserved,
    text_html: &str,
) -> (String, Option<String>) {
    let (mut html, quoted) =
        teams_core::chatsvc_kept_html(&preserved.kept, &preserved.quote_html, "8:live:");
    html.push_str(&preserved.with_media(text_html));
    (html, quoted)
}

/// Whether a right-click on `clicked` drops the composer's quote instead of quoting it: only when that very
/// message is quoted and no edit is in progress.
fn right_click_drops_quote(quoted: bool, editing: bool) -> bool {
    !editing && quoted
}

type SendResult = Result<teams_core::Result<Delivered>, tokio::sync::oneshot::error::RecvError>;

/// A withdrawn personal session fails the page fetch with its revoke detail. Leave the row
/// Sending so the next verified session resends it. Other LoginRequired errors, including a
/// work-account grant or sign-in failure, still fail the row.
fn send_left_queued(result: &SendResult) -> bool {
    matches!(
        result,
        Ok(Err(teams_core::Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(detail)
        )))) if detail == session::PERSONAL_SESSION_WITHDRAWN
    )
}

/// Hands the result to the conversation, or settles the outbox row itself when the conversation is
/// gone: on Linux closing into the tray drops the window, and a reply still on its way would
/// otherwise leave the row sending, shown again as unsent next to the delivered message.
fn settle_send(
    this: &WeakEntity<ConversationView>,
    app: &Entity<AppState>,
    id: &str,
    conversation_id: String,
    result: SendResult,
    cx: &mut AsyncWindowContext,
) {
    if !send_left_queued(&result) {
        let told = crate::agent_direct::delivery_result(&result);
        cx.update(|_, cx| {
            let store = app.read(cx).store.clone();
            crate::agent_api::settle_delivery(&store, id, told, cx)
        })
        .ok();
    }
    if matches!(result, Ok(Ok(_))) {
        app.update(cx, |state, cx| state.give_sent_edit_access(id, cx));
    }
    let mut result = Some(result);
    let handed = this.update(cx, |this, cx| {
        if let Some(result) = result.take() {
            this.finish_send(id, result, cx);
        }
    });
    let Some(result) = result.filter(|_| handed.is_err()) else {
        return;
    };
    settle_outbox_row(app, id, conversation_id, result, cx);
}

fn settle_outbox_row(
    app: &Entity<AppState>,
    id: &str,
    conversation_id: String,
    result: SendResult,
    cx: &mut impl AppContext,
) {
    app.update(cx, |state, cx| {
        let conversation_id = state
            .store
            .outbox_conversation(id)
            .ok()
            .flatten()
            .unwrap_or(conversation_id);
        let queued = send_left_queued(&result);
        match result {
            Ok(Ok(_)) => state.store.delete_outbox(id).ok(),
            _ if queued => None,
            Ok(Err(error)) => state
                .store
                .mark_outbox_failed(id, &short_error(&error))
                .ok(),
            Err(error) => state
                .store
                .mark_outbox_failed(id, &short_error(&error))
                .ok(),
        };
        state.outbox_changed(conversation_id, cx);
        state.end_outbox_compose(id, queued, cx);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use gpui_kit::{AppContext as _, TestAppContext};
    use store::{OutboxRecord, OutboxState, OutboxTarget, Store};

    use super::{
        Delivered, SavingEdits, personal_edit_html, right_click_drops_quote, settle_outbox_row,
    };
    use crate::app_state::{AppState, Mode};

    #[test]
    fn personal_reply_edits_keep_one_quote_locally_and_on_the_wire() {
        let inline = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"><strong itemprop="mri" itemid="8:live:ada">Ada</strong><p itemprop="preview">hi</p></blockquote>"#;
        let reference = r#"[{"content_type":"messageReference","id":"42","content":"{\"messageId\":\"42\",\"messagePreview\":\"hi\",\"messageSender\":{\"user\":{\"id\":\"ada\",\"displayName\":\"Ada\"}}}","quote":{"message_id":"42","preview":"hi","sender_name":"Ada"}}]"#;
        for (body, attachments) in [
            (inline, "[]"),
            (r#"<attachment id="42"></attachment>"#, reference),
        ] {
            let mut record = store::MessageRecord {
                body_html: format!("{body}old"),
                attachments_json: attachments.into(),
                ..Default::default()
            };
            let preserved = teams_core::edit_preserved(&record);
            record.body_html = preserved.wrap_body_html("changed");
            assert_eq!(
                teams_core::message_spans(&record)
                    .iter()
                    .filter(|span| matches!(span, teams_core::Span::Quote { .. }))
                    .count(),
                1
            );
            let (html, quoted) = personal_edit_html(&preserved, "changed");
            assert!(html.ends_with("</blockquote>changed"));
            assert!(html.contains("itemid=\"8:live:ada\""));
            assert!(!html.contains("<attachment"));
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&quoted.unwrap()).unwrap(),
                serde_json::json!([{"messageId":"42","sender":"8:live:ada","time":42}])
            );
        }
    }

    #[test]
    fn an_edited_personal_message_keeps_its_pictures_once() {
        let picture = r#"<img src="https://us-api.asm.skype.com/v1/objects/0-a/views/imgo">"#;
        let emoji = r#"<img itemtype="http://schema.skype.com/Emoji" src="https://x/smile.png">"#;
        let mut record = store::MessageRecord {
            body_html: format!("<p>before {emoji}</p><p>{picture}</p>"),
            ..Default::default()
        };
        for text in ["<p>after</p>", "<p>again</p>"] {
            let (html, quoted) = personal_edit_html(&teams_core::edit_preserved(&record), text);
            assert_eq!(quoted, None);
            record.body_html = html;
            assert!(record.body_html.starts_with(text));
            assert_eq!(record.body_html.matches("/views/imgo").count(), 1);
            assert!(!record.body_html.contains("smile.png"));
        }
        assert_eq!(
            personal_edit_html(&Default::default(), "<p>x</p>").0,
            "<p>x</p>"
        );
    }

    #[test]
    fn an_edited_personal_quote_reply_keeps_its_quote_and_pictures_once() {
        let quote = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="170"><strong itemprop="mri">Bob Sample</strong><p itemprop="preview">original</p></blockquote>"#;
        let picture =
            r#"<p><img src="https://us-api.asm.skype.com/v1/objects/0-a/views/imgo"></p>"#;
        let mut record = store::MessageRecord {
            body_html: format!("{quote}<p>before</p>{picture}"),
            ..Default::default()
        };
        for text in ["<p>after</p>", "<p>again</p>"] {
            let (html, quoted) = personal_edit_html(&teams_core::edit_preserved(&record), text);
            assert!(quoted.is_some());
            record.body_html = html;
            assert!(record.body_html.starts_with("<blockquote"));
            assert!(record.body_html.contains(r#"itemid="170""#));
            assert!(record.body_html.contains("original"));
            assert!(record.body_html.contains(text));
            assert!(!record.body_html.contains("before"));
            assert_eq!(record.body_html.matches("<blockquote").count(), 1);
            assert_eq!(record.body_html.matches("/views/imgo").count(), 1);
        }
    }

    #[test]
    fn an_edited_synced_personal_quote_reply_keeps_its_quote() {
        let record = store::MessageRecord {
            body_html: r#"<attachment id="170"></attachment><p>before</p>"#.into(),
            attachments_json: r#"[{"content_type":"messageReference","id":"170","content":"{\"messageId\":\"170\",\"messagePreview\":\"original\"}","quote":{"message_id":"170","preview":"original","sender_name":"Bob Sample"}}]"#.into(),
            ..Default::default()
        };
        let (html, quoted) =
            personal_edit_html(&teams_core::edit_preserved(&record), "<p>after</p>");
        assert!(quoted.is_some());
        assert!(html.starts_with("<blockquote"));
        assert!(html.contains(r#"itemid="170""#));
        assert!(html.contains("Bob Sample"));
        assert!(html.contains("original"));
        assert!(html.contains("<p>after</p>"));
        assert!(!html.contains("<attachment"));
    }

    #[test]
    fn an_edited_personal_message_keeps_its_video_clip_once() {
        let clip = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-clip/views/video";
        let video = format!(
            r#"<video src="{clip}" itemscope="" itemtype="http://schema.skype.com/AMSVideo"></video>"#
        );
        let mut record = store::MessageRecord {
            body_html: format!("<p>before</p><p>{video}</p>"),
            ..Default::default()
        };
        for text in ["<p>after</p>", "<p>again</p>"] {
            let (html, quoted) = personal_edit_html(&teams_core::edit_preserved(&record), text);
            assert_eq!(quoted, None);
            record.body_html = html;
            assert!(record.body_html.starts_with(text));
            assert_eq!(record.body_html.matches(clip).count(), 1);
            assert_eq!(record.body_html.matches("<video").count(), 1);
        }
    }

    #[test]
    fn edits_that_overlap_end_with_the_text_that_teams_has() {
        let text = |text: &str| {
            Some(store::MessageRecord {
                body_html: text.into(),
                ..Default::default()
            })
        };
        let run = |first: Option<&str>, second: Option<&str>| {
            let mut edits = SavingEdits {
                saved: text("before"),
                ..Default::default()
            };
            edits.start(text("first"));
            edits.start(text("second"));
            let body = |(last, shown): (bool, Option<store::MessageRecord>)| {
                (last, shown.map(|record| record.body_html))
            };
            // The read after the first one has put that into the store.
            let meanwhile = body(edits.finish(first.and_then(text)));
            assert_eq!(meanwhile, (false, Some("second".into())));
            body(edits.finish(second.and_then(text))).1.unwrap()
        };
        assert_eq!(run(None, None), "before");
        assert_eq!(run(Some("first, from Teams"), None), "first, from Teams");
        assert_eq!(run(None, Some("second")), "second");
        assert_eq!(run(Some("first, from Teams"), Some("second")), "second");
    }

    /// The conversation that sent it is gone: the reply still clears or fails the row, so it does
    /// not come back as unsent next to the delivered message.
    #[gpui_kit::test]
    fn a_reply_settles_the_outbox_row_without_its_conversation(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let row = |id: &str| OutboxRecord {
            id: id.to_owned(),
            conversation_id: "19:chat".to_owned(),
            target: OutboxTarget::Flat,
            thread_root_id: None,
            payload: "{}".to_owned(),
            images: Vec::new(),
            state: OutboxState::Sending,
            last_error: None,
            created_at: Utc::now(),
        };
        store.put_outbox(&row("sent")).unwrap();
        store.put_outbox(&row("refused")).unwrap();
        store.put_outbox(&row("withdrawn")).unwrap();
        store.put_outbox(&row("work-login")).unwrap();
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let delivered = Ok(Ok(Delivered::Complete { message_id: None }));
        settle_outbox_row(&app, "sent", "19:chat".to_owned(), delivered, cx);
        let refused = Ok(Err(teams_core::Error::Unsupported("refused")));
        settle_outbox_row(&app, "refused", "19:chat".to_owned(), refused, cx);
        let withdrawn = Ok(Err(teams_core::Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(
                "the personal session no longer matches the expected account".into(),
            ),
        ))));
        settle_outbox_row(&app, "withdrawn", "19:chat".to_owned(), withdrawn, cx);
        let work_login = Ok(Err(teams_core::Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(
                "the Teams web app is not granted https://graph.microsoft.com/User.Read".into(),
            ),
        ))));
        settle_outbox_row(&app, "work-login", "19:chat".to_owned(), work_login, cx);
        let left = store.outbox_for_conversation("19:chat").unwrap();
        assert_eq!(left.len(), 3);
        assert!(
            left.iter()
                .any(|row| { row.id == "refused" && row.state == OutboxState::Failed })
        );
        assert!(
            left.iter()
                .any(|row| { row.id == "work-login" && row.state == OutboxState::Failed })
        );
        assert!(
            left.iter()
                .any(|row| { row.id == "withdrawn" && row.state == OutboxState::Sending })
        );
    }

    #[test]
    fn right_click_drops_the_quote_of_a_quoted_message_but_not_during_an_edit() {
        assert!(right_click_drops_quote(true, false));
        assert!(!right_click_drops_quote(false, false));
        assert!(!right_click_drops_quote(true, true));
    }
}

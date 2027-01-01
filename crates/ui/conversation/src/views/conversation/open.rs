use super::*;

use super::super::channel_tabs::ChannelPane;
use super::super::jump_highlight::{JUMP_HIGHLIGHT_PERIOD, JumpHighlight};
use super::super::new_chat::{NewChatDraft, NewChatEvent, Pick, composer_placeholder};
use crate::app_state::{NewChatStart, Selection, selection_title};
use crate::chat_settings_actions::shown_receipt;
use crate::data::{existing_group, existing_one_on_one, is_one_on_one, others};
use crate::notice::short_error;
use crate::people::{local_names, stored_names};
use crate::read_state::{ReadTrigger, late_divider, plan_read, shown_unread};
use crate::rows::{
    Delivery, MessageRow, Receipt, Row, RowContext, StartInfo, assign_series, changed_indices,
    diff_keys, forward_sender_ids, last_sent_at, latest_day, open_day, place_local_rows,
};
use crate::runtime;
use crate::scheduled_rows::SCHEDULED_KEY_PREFIX;
use crate::sidebar_model::ChannelKind;
use crate::sidebar_model::{avatar_for, channel_unread};
use crate::views::app_hooks::{UserActive, UserInputHandle};
use app_ui_kit::copy_guard::{allow, block};
use chrono::{DateTime, Local, Utc};
use state::account_context::TeamsContext;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use store::MessageRecord;
use teams_core::{AdaptiveCard, JumpPlan, LinkPreview, WindowDirection, is_notes_chat};

/// How long an opened conversation may take to build its rows before the skeleton shows.
const SKELETON_AFTER: Duration = Duration::from_millis(150);

/// Idle only when the last sample was idle too, so the next active sample retries the read.
pub(crate) fn user_active(cx: &App) -> bool {
    cx.try_global::<UserInputHandle>()
        .is_none_or(|input| input.0.active_now())
        || cx
            .try_global::<UserActive>()
            .is_some_and(|active| *active.0.borrow())
}

impl ConversationView {
    pub(super) fn open(
        &mut self,
        selection: Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = Instant::now();
        self.new_messages.forget_all();
        if self
            .find_panel
            .as_ref()
            .is_some_and(|panel| panel.read(cx).selection() != &selection)
        {
            self.find_panel = None;
            self.find_subscription = None;
        }
        self.stop_typing(cx);
        self.stop_reply_typing(cx);
        self.leave_reply_editor(cx);
        let next_conversation_id = selection.conversation_id().to_owned();
        let next_thread_root = self.pinned_thread.clone();
        self.leave_composer_place(
            &next_conversation_id,
            next_thread_root.as_deref(),
            window,
            cx,
        );
        self.leave_thread_pane(cx);
        self.close_new_post(cx);
        self.feed_stash = None;
        self.feed_at_top = true;
        self.restore_subject(None, window, cx);
        self.toolbar_hovered = None;
        self.reset_copilot();
        crate::inline_video::stop(cx);
        self.toolbar_pinned = None;
        self.keyed_picker = None;
        self.toolbar_suppressed = None;
        self.context_menu = None;
        self.right_press.clear();
        self.agent_layouts.clear();
        self.agent_runs.borrow_mut().clear();
        self.reaction_proposals.borrow_mut().clear();
        let title = selection_title(&self.app.read(cx).sidebar, &selection);
        let mode = match selection {
            Selection::Chat(_) => self
                .pinned_thread
                .clone()
                .map_or(ViewMode::Flat, ViewMode::Thread),
            Selection::Channel(_) => self
                .pinned_thread
                .clone()
                .map_or(ViewMode::ThreadList, ViewMode::Thread),
        };
        let first_unread = self.first_unread_id(&selection, cx);
        let new_after = self.read_until(&selection, cx);
        self.current = Some(Current {
            loaded_limit: open_limit(&selection),
            selection,
            title,
            mode,
            pending_reply_jump: None,
            loaded_count: 0,
            oldest_shown: None,
            has_older: false,
            missing_thread: false,
            more_cached: false,
            loading_older: false,
            older_request_id: 0,
            older_failures: 0,
            older_retry_at: None,
            older_empty_rounds: 0,
            fetched: false,
            opened_at: Utc::now(),
            quiet_retries: 0,
            first_unread,
            new_after,
            threads_seen: HashMap::new(),
            sync: SyncProgress::default(),
            detached: None,
            window_request: None,
            opening: true,
            divider_read: false,
            changed_while_opening: false,
        });
        self.follow_copy_block(window, cx);
        let state = self.app.read(cx);
        self.opened_offline = state.engine.is_none() && !state.mode.demo;
        self.refresh_agent_runs(cx);
        self.refresh_reaction_pills(cx);
        self.say_what_agents_ask_after_opening(cx);
        self.sync_generation += 1;
        self.reset_channel_tabs(cx);
        self.reset_recap(cx);
        self.reload_pending(cx);
        self.notice = None;
        self.scheduled_failure = None;
        self.app.update(cx, |state, cx| state.refresh_scheduled(cx));
        // A channel parses up to 300 posts: build them off the UI thread. Until they land the
        // timeline stays empty, so nothing of the previous conversation shows or can be acted
        // on, and shows the skeleton only when the build is slow. `finish_open` runs once they
        // land.
        self.apply_rows(Vec::new(), true, cx);
        self.rebuild_in_background(cx);
        self.skeleton_if_slow(cx);
        self.end_unread_mark(cx);
        // The badge clears on the click. A fetch that follows counts as `Incoming`, as it does in
        // `start_fetch`, so the divider goes once it has placed the scroll position.
        let trigger = if self.fetch_follows(cx) {
            ReadTrigger::Incoming
        } else {
            ReadTrigger::Open
        };
        self.mark_read(trigger, cx);
        self.refresh_pin_previews(cx);
        self.pinned_posts_expanded = false;
        self.details_people_expanded = false;
        self.details_updates_expanded = false;
        if let Some(conversation_id) = self.pin_conversation_id() {
            self.app.update(cx, |state, cx| {
                state.refresh_pins(&conversation_id, cx);
                state.refresh_suggested_replies(&conversation_id, cx);
            });
        }
        self.composer.update(cx, |composer, cx| {
            composer.set_conversation_thread(
                &next_conversation_id,
                next_thread_root.as_deref(),
                window,
                cx,
            );
        });
        self.show_unfinished_post(cx);
        self.return_to_reply_editor(cx);
        if self.in_feed() {
            window.focus(&self.focus_handle, cx);
        } else if !self.draft_active {
            self.composer
                .update(cx, |composer, cx| composer.focus(window, cx));
        }
        self.show_failed_edit(None, window, cx);
        self.hovered_message = None;
        self.pointer_on = PointerOn::default();
        self.reopen_thread_pane(window, cx);
        self.app
            .read(cx)
            .diagnostics
            .record_if_slow("conversation open", started.elapsed());
    }
    /// A chat opened in a window of its own, in Saved or beside a call is read as usual, also when
    /// it was marked as unread before. The main window does this when it selects the chat.
    fn end_unread_mark(&self, cx: &mut Context<Self>) {
        if !self.pinned || self.pinned_thread.is_some() || self.recap_only || self.draft_active {
            return;
        }
        if let Some(chat_id) = self.conversation_id() {
            self.app
                .update(cx, |state, _| state.stop_keeping_unread(&chat_id));
        }
    }
    /// Teams can forbid copying out of a conversation. What is known holds at once; a chat is asked
    /// about each time it opens.
    fn follow_copy_block(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(selection) = self.current.as_ref().map(|open| open.selection.clone()) else {
            return;
        };
        let window = window.window_handle().window_id();
        let id = selection.conversation_id().to_owned();
        let blocked = teams_core::copy_blocked(&self.app.read(cx).store, &id);
        self.set_copy_block(blocked, window, cx);
        let Selection::Chat(chat_id) = selection else {
            return;
        };
        let state = self.app.read(cx);
        let personal = state.mode.context == TeamsContext::Personal;
        let one_on_one =
            (state.sidebar.chats.iter()).any(|chat| chat.id == chat_id && is_one_on_one(chat));
        let Some(engine) = state.engine.clone().filter(|_| !personal && !one_on_one) else {
            return;
        };
        let answer = runtime::spawn(async move { engine.refresh_copy_block(&chat_id).await });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(blocked)) = answer.await else {
                return;
            };
            this.update(cx, |view, cx| {
                let still_open = (view.current.as_ref())
                    .is_some_and(|open| open.selection.conversation_id() == id);
                if still_open {
                    view.set_copy_block(blocked, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_copy_block(&self, blocked: bool, window: WindowId, cx: &mut Context<Self>) {
        let view = cx.entity_id();
        if !blocked {
            return allow(view, cx);
        }
        let app = self.app.downgrade();
        let notice = move |cx: &mut App| {
            app.update(cx, |state, cx| {
                state.raise_notice(tr("message_menu.copy_blocked"), None, cx)
            })
            .ok();
        };
        block(view, window, notice, cx);
    }

    /// The part of `open` that needs the conversation's rows on screen.
    fn finish_open(&mut self, cx: &mut Context<Self>) {
        if self.in_pane {
            self.reveal_pending_reply(cx);
        }
        self.start_fetch(cx);
        if let Some((selection, message_id, root_id)) = self.saved_jump.take() {
            self.jump_to_target(&selection, &message_id, root_id.as_deref(), cx);
        } else if !self.pinned && self.pinned_thread.is_none() {
            // A pinned or meeting panel must not consume navigation meant for the main window.
            self.apply_pending_jump(cx);
        }
    }
    /// Shows the loading skeleton when the opened conversation's rows take longer than
    /// [`SKELETON_AFTER`], so fast opens do not flash it.
    fn skeleton_if_slow(&mut self, cx: &mut Context<Self>) {
        // Each open has its own generation, so the timer of an earlier open of the same
        // conversation does nothing.
        let generation = self.sync_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SKELETON_AFTER).await;
            this.update(cx, |view, cx| {
                if view.is_opening() && view.sync_generation == generation {
                    view.apply_rows(placeholder_rows(), true, cx);
                }
            })
            .ok();
        })
        .detach();
    }
    /// `start_fetch` has a source to fetch from.
    fn fetch_follows(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        state.engine.is_some() || state.mode.demo_sync.is_some()
    }
    /// Removes the "New" divider from the rows on screen without building them again.
    fn drop_divider(&mut self, cx: &mut Context<Self>) {
        if let Some(current) = self.current.as_mut() {
            current.first_unread = None;
        }
        let index = {
            let mut rows = self.rows.borrow_mut();
            let index = rows.iter_mut().position(|row| match row {
                Row::Message(message) => std::mem::take(&mut message.new_marker),
                _ => false,
            });
            assign_series(&mut rows);
            index
        };
        if let Some(index) = index {
            self.scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(index.saturating_sub(1)..index + 1, cx)
            });
        }
    }
    pub(super) fn is_opening(&self) -> bool {
        self.current.as_ref().is_some_and(|current| current.opening)
    }
    pub(super) fn enter_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.draft_active {
            self.shared.cancel_bulk_delete();
            self.stop_typing(cx);
            self.leave_reply_editor(cx);
            self.leave_thread_pane(cx);
            self.leave_composer_place("", None, window, cx);
            self.close_new_post(cx);
            self.restore_subject(None, window, cx);
            self.pane = ChannelPane::Posts;
            self.board.clear();
            self.close_storyline();
            self.draft_active = true;
            self.current = None;
            self.clear_pending();
            self.notice = None;
            self.draft_created = None;
            self.draft_error = None;
            self.toolbar_hovered = None;
            self.toolbar_pinned = None;
            self.keyed_picker = None;
            self.toolbar_suppressed = None;
            self.hovered_message = None;
            self.right_press.clear();
            self.pointer_on = PointerOn::default();
            self.sync_generation += 1;
            self.draft.update(cx, |draft, cx| draft.reset(window, cx));
            self.composer
                .update(cx, |composer, cx| composer.set_conversation("", window, cx));
            self.on_draft_changed(window, cx);
            self.rebuild(true, cx);
        }
        let start = if self.pinned {
            NewChatStart::default()
        } else {
            self.app
                .update(cx, |state, _| std::mem::take(&mut state.new_chat_start))
        };
        let plain = start.people.is_empty() && start.text.is_none();
        let earlier_link_text = self.link_text.take_if(|_| !plain);
        self.drop_link_text(earlier_link_text.as_deref(), window, cx);
        if !start.people.is_empty() {
            let chips = start
                .people
                .into_iter()
                .filter_map(|person| {
                    Some(Pick {
                        user_id: person.user_id?,
                        name: person.display_name,
                        mail: None,
                        aliases: Vec::new(),
                        organization: None,
                    })
                })
                .collect();
            self.draft.update(cx, |draft, cx| {
                draft.set_group_name(start.group_name.as_deref().unwrap_or_default(), window, cx);
                draft.set_chips(chips, cx);
            });
        }
        if let Some(text) = start.text {
            // Opens the chat with that person first: it has a compose text of its own.
            self.on_draft_changed(window, cx);
            self.drop_link_text(earlier_link_text.as_deref(), window, cx);
            self.composer.update(cx, |composer, cx| {
                if composer.is_empty(cx) {
                    composer.set_text(&text, window, cx);
                    self.link_text = composer.unsent(cx).map(|unsent| unsent.text().to_owned());
                }
                composer.focus(window, cx);
            });
            cx.notify();
            return;
        }
        if plain {
            self.show_started_new_chat(window, cx);
            self.show_unsent_new_chat(window, cx);
        }
        self.draft
            .update(cx, |draft, cx| draft.focus_query(window, cx));
        cx.notify();
    }
    /// Empties the box if it still holds the text of an earlier link.
    fn drop_link_text(&self, text: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| {
            let unsent = composer.unsent(cx);
            if unsent.is_some_and(|unsent| Some(unsent.text().as_str()) == text) {
                composer.set_text("", window, cx);
            }
        });
    }
    pub(super) fn leave_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_unsent_new_chat(cx);
        self.keep_started_new_chat(cx);
        self.end_draft(window, cx);
    }

    /// Without the keep steps of `leave_draft`: they are for New chat of the main window.
    pub(super) fn end_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.draft_active = false;
        self.draft_created = None;
        self.draft_error = None;
        self.clear_pending();
        self.draft.update(cx, |draft, cx| draft.reset(window, cx));
    }
    pub(super) fn on_draft_event(
        &mut self,
        _: &Entity<NewChatDraft>,
        event: &NewChatEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            NewChatEvent::Changed => self.on_draft_changed(window, cx),
            NewChatEvent::FocusComposer => self
                .composer
                .update(cx, |composer, cx| composer.focus(window, cx)),
            // The window has its own way to close, and the new chat of the main one is another.
            NewChatEvent::Close if self.pinned => {}
            NewChatEvent::Close => self.app.update(cx, |state, cx| state.close_new_chat(cx)),
        }
    }
    pub(super) fn draft_target_chat(&self, cx: &App) -> Option<String> {
        let draft = self.draft.read(cx);
        let chips = draft.chips();
        let state = self.app.read(cx);
        let [chip] = chips else {
            let user_ids: Vec<&str> = chips.iter().map(|chip| chip.user_id.as_str()).collect();
            return (!chips.is_empty() && draft.group_name(cx).trim().is_empty())
                .then(|| {
                    existing_group(&state.sidebar.chats, state.directory.me.as_ref(), &user_ids)
                })
                .flatten()
                .map(|chat| chat.id.clone());
        };
        existing_one_on_one(
            &state.sidebar.chats,
            state.directory.me.as_ref(),
            &chip.user_id,
        )
        .map(|chat| chat.id.clone())
    }
    pub(super) fn on_draft_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.draft_active {
            return;
        }
        let target = self.draft_target_chat(cx);
        if target != self.conversation_id() {
            match target {
                Some(chat_id) => {
                    self.composer
                        .update(cx, |composer, cx| composer.follow_recipients(&chat_id, cx));
                    self.open(Selection::Chat(chat_id), window, cx)
                }
                None => {
                    self.composer.update(cx, |composer, cx| {
                        composer.follow_recipients("", cx);
                        composer.set_conversation("", window, cx);
                    });
                    self.shared.cancel_bulk_delete();
                    self.current = None;
                    self.sync_generation += 1;
                    self.rebuild(true, cx);
                }
            }
        }
        let draft = self.draft.read(cx);
        let (chips, group_name) = (draft.chips().to_vec(), draft.group_name(cx));
        let placeholder = move || composer_placeholder(&chips, &group_name);
        self.composer.update(cx, |composer, cx| {
            composer.set_placeholder(placeholder, window, cx)
        });
        cx.notify();
    }
    pub(super) fn remeasure_images(&mut self, keys: &[String], cx: &mut Context<Self>) {
        let indices: Vec<usize> = self
            .rows
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.messages().any(|message| {
                    message.images.iter().any(|image| keys.contains(&image.url))
                        || message.files.iter().any(|file| {
                            file.kind == teams_core::FileKind::Loop && keys.contains(&file.open_url)
                        })
                        || message
                            .link_preview
                            .as_ref()
                            .and_then(LinkPreview::image)
                            .is_some_and(|image| keys.contains(&image.url))
                        || app_ui_kit::render::blocks::emoji_urls(&message.blocks)
                            .iter()
                            .any(|url| keys.contains(url))
                        || message
                            .adaptive_cards
                            .iter()
                            .flat_map(AdaptiveCard::image_urls)
                            .any(|url| keys.iter().any(|key| key == url))
                })
            })
            .map(|(index, _)| index)
            .collect();
        self.scroller.update(cx, |scroller, cx| {
            for index in indices {
                scroller.remeasure_items(index..index + 1, cx);
            }
        });
        cx.notify();
    }
    pub(super) fn refresh_cards(&mut self, conversation_id: &str, cx: &mut Context<Self>) {
        let is_current = self
            .current
            .as_ref()
            .is_some_and(|current| current.selection.conversation_id() == conversation_id);
        if !is_current {
            return;
        }
        self.rebuild(false, cx);
        let indices: Vec<usize> = self
            .rows
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.messages()
                    .any(|message| !message.adaptive_cards.is_empty())
            })
            .map(|(index, _)| index)
            .collect();
        self.scroller.update(cx, |scroller, cx| {
            for index in indices {
                scroller.remeasure_items(index..index + 1, cx);
            }
        });
        cx.notify();
    }
    /// Opens `selection` in a pinned conversation view and jumps to the saved message. A draft of
    /// a chat or a post has no message to jump to.
    pub(crate) fn show_saved_message(
        &mut self,
        selection: Selection,
        message_id: &str,
        root_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = (!root_id.is_empty()).then_some(root_id);
        let switching = self
            .current
            .as_ref()
            .is_none_or(|current| current.selection != selection);
        if !switching {
            self.read_kept_unread(cx);
        }
        if message_id.is_empty() {
            self.saved_jump = None;
            if switching {
                self.open(selection, window, cx);
            } else {
                self.select_pane(ChannelPane::Posts, cx);
                self.channel_details_open = false;
                if self.mode_thread_root().is_some() {
                    self.back_to_threads(cx);
                } else {
                    self.show_unfinished_post(cx);
                }
            }
            return;
        }
        if switching || self.is_opening() {
            self.saved_jump = Some((
                selection.clone(),
                message_id.to_owned(),
                root.map(str::to_owned),
            ));
            if switching {
                self.open(selection, window, cx);
            }
            return;
        }
        self.select_pane(ChannelPane::Posts, cx);
        self.channel_details_open = false;
        self.jump_to_target(&selection, message_id, root, cx);
    }

    pub(super) fn apply_pending_jump(&mut self, cx: &mut Context<Self>) {
        // A jump needs the rows; `finish_open` applies it once they land.
        if self.is_opening() {
            return;
        }
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let Some(jump) = self.app.update(cx, |state, _| {
            state
                .pending_jump
                .take_if(|jump| jump.selection == current.selection)
        }) else {
            return;
        };
        self.jump_to_target(
            &jump.selection,
            &jump.message_id,
            jump.root_message_id.as_deref(),
            cx,
        );
    }

    fn jump_to_target(
        &mut self,
        selection: &Selection,
        message_id: &str,
        root_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let conversation_id = selection.conversation_id();
        if let (Selection::Channel(_), Some(root_id)) = (selection, root_id)
            && !root_id.is_empty()
            && root_id != message_id
        {
            self.jump_to_post(
                conversation_id,
                root_id,
                Some(message_id.to_owned()),
                true,
                cx,
            );
        } else {
            self.jump_to_message(conversation_id, message_id, cx);
        }
    }
    pub(super) fn jump_to_message(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.jump_to_post(conversation_id, message_id, None, true, cx);
    }
    pub(super) fn jump_to_post(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        reply_id: Option<String>,
        refresh_replies: bool,
        cx: &mut Context<Self>,
    ) {
        let opened_by_user = self.opened_by_user.take().filter(|id| id == message_id);
        if self.pinned_thread.is_some() {
            self.reveal_row(message_id.to_owned(), message_id.to_owned(), cx);
            return;
        }
        let store = self.app.read(cx).store.clone();
        let mut ids = vec![message_id.to_owned()];
        ids.extend(reply_id.iter().cloned());
        let record = store
            .messages_by_id(conversation_id, &ids)
            .ok()
            .and_then(|mut found| {
                found.remove(message_id).or_else(|| {
                    // A cached reply can open its thread offline even without the root post.
                    found
                        .remove(reply_id.as_ref()?)
                        .filter(|reply| reply.reply_to_id.as_deref() == Some(message_id))
                })
            });
        if self.chat_id().as_deref() == Some(conversation_id) {
            let created_at = record.as_ref().map(|record| record.created_at);
            match self.jump_plan_for(conversation_id, created_at, cx) {
                JumpPlan::LoadWindow => {
                    self.open_detached(conversation_id.to_owned(), message_id.to_owned(), cx);
                    return;
                }
                plan => {
                    if let Some(current) = self.current.as_mut() {
                        current.window_request = None;
                        if plan == JumpPlan::LeaveWindow {
                            current.detached = None;
                        }
                    }
                }
            }
        }
        let Some(record) = record else {
            self.open_unloaded_post(message_id, cx);
            if let Some(current) = self.current.as_mut()
                && matches!(&current.mode, ViewMode::Thread(root) if root == message_id)
            {
                current.pending_reply_jump = reply_id;
            }
            if self.loading_post.is_some() {
                self.opened_by_user = opened_by_user;
            }
            return;
        };
        let messages_from_target = store
            .messages_back_to(conversation_id, message_id, JUMP_SCAN_LIMIT)
            .unwrap_or_default();
        let shows = |key: &str| self.rows.borrow().iter().any(|row| row.key() == key);
        // A reply that was sent to the chat as well stands there itself.
        // It may be further up than the rows that are loaded now. A deleted one is in the thread only.
        let stands_in_chat = self.in_chat()
            && (shows(message_id)
                || !record.deleted
                    && store
                        .shared_reply_ids(conversation_id)
                        .is_ok_and(|shared| shared.contains(message_id)));
        let row_key = record
            .reply_to_id
            .clone()
            .filter(|_| !stands_in_chat)
            .unwrap_or_else(|| message_id.to_owned());
        // A thread of a Threads channel shows in the pane, beside the posts.
        let in_chat_thread = self.in_chat()
            && self.pinned_thread.is_none()
            && row_key != message_id
            && shows(&row_key);
        if in_chat_thread {
            self.jump_into_pane(row_key, message_id.to_owned(), refresh_replies, cx);
            if opened_by_user.is_some() {
                self.focus_opened_thread_soon(cx);
            }
            return;
        }
        let in_pane = self.pinned_thread.is_none()
            && !self.pinned
            && self
                .current
                .as_ref()
                .is_some_and(|current| matches!(current.selection, Selection::Channel(_)))
            && self.channel_kind(cx) == ChannelKind::Threads;
        if in_pane {
            self.loading_post = None;
            self.select_pane(ChannelPane::Posts, cx);
            self.enter_feed_mode();
            self.move_composer_soon(cx);
            self.stop_typing(cx);
            self.reload_pending(cx);
            self.rebuild(true, cx);
            let target_id = reply_id.unwrap_or_else(|| message_id.to_owned());
            self.jump_into_pane(row_key, target_id, refresh_replies, cx);
            if opened_by_user.is_some() {
                self.focus_opened_thread_soon(cx);
            }
            return;
        }
        let Some(current) = self.current.as_mut() else {
            return;
        };
        current.loaded_limit = current
            .loaded_limit
            .max(messages_from_target + JUMP_CONTEXT_MESSAGES);
        current.first_unread = None;
        let in_channel = matches!(current.selection, Selection::Channel(_));
        if in_channel {
            // A superseded post load must not move us back to the root on completion.
            self.loading_post = None;
            self.select_pane(ChannelPane::Posts, cx);
            self.enter_feed_mode();
            self.stop_typing(cx);
            self.enter_thread_mode(row_key.clone(), cx);
            if opened_by_user.is_some() {
                self.focus_opened_thread_soon(cx);
            }
        }
        self.reload_pending(cx);
        self.rebuild(true, cx);
        if in_channel {
            if refresh_replies {
                self.refresh_thread(row_key.clone(), cx);
            }
            let target_id = reply_id.as_deref().unwrap_or(message_id);
            if self.rows.borrow().iter().any(|row| row.key() == target_id) {
                self.reveal_row(target_id.to_owned(), target_id.to_owned(), cx);
                return;
            }
            if reply_id.is_some()
                && refresh_replies
                && !self.is_deleted(target_id, cx)
                && let Some(current) = self.current.as_mut()
            {
                current.pending_reply_jump = reply_id;
                return;
            }
        }
        self.reveal_row(row_key, message_id.to_owned(), cx);
    }
    pub(super) fn open_unloaded_post(&mut self, message_id: &str, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let (Some(engine), Some(current)) = (state.engine.clone(), self.current.as_ref()) else {
            return;
        };
        if !matches!(current.selection, Selection::Channel(_))
            || state.mode.demo
            || self.fetched_jump.as_deref() == Some(message_id)
        {
            return;
        }
        self.fetched_jump = Some(message_id.to_owned());
        let conversation_id = current.selection.conversation_id().to_owned();
        let (task_conversation_id, task_message_id) =
            (conversation_id.clone(), message_id.to_owned());
        let receiver = runtime::spawn(async move {
            engine
                .open_post(&task_conversation_id, &task_message_id)
                .await
        });
        let message_id = message_id.to_owned();
        self.show_loading_post(message_id.clone(), cx);
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                this.finish_loading_post(&conversation_id, &message_id, result, cx)
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn show_loading_post(&mut self, message_id: String, cx: &mut Context<Self>) {
        self.select_pane(ChannelPane::Posts, cx);
        self.enter_feed_mode();
        self.stop_typing(cx);
        self.enter_thread_mode(message_id.clone(), cx);
        self.loading_post = Some(message_id);
        self.rebuild(true, cx);
    }
    pub(super) fn finish_loading_post(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        result: Result<
            teams_core::Result<Option<teams_core::OpenedPost>>,
            tokio::sync::oneshot::error::RecvError,
        >,
        cx: &mut Context<Self>,
    ) {
        if self.loading_post.as_deref() != Some(message_id) {
            return;
        }
        self.loading_post = None;
        let opened_by_user = self.opened_by_user.take();
        if self.conversation_id().as_deref() != Some(conversation_id) {
            return;
        }
        let still_waiting = self
            .current
            .as_ref()
            .is_some_and(|current| current.mode == ViewMode::Thread(message_id.to_owned()));
        match result {
            Ok(Ok(Some(post))) if still_waiting => {
                let reply_id = self
                    .current
                    .as_mut()
                    .and_then(|current| current.pending_reply_jump.take());
                self.opened_by_user = opened_by_user;
                self.jump_to_post(
                    conversation_id,
                    message_id,
                    reply_id,
                    !post.replies_loaded,
                    cx,
                )
            }
            Ok(Ok(Some(_))) => self.rebuild(true, cx),
            failure => {
                match &failure {
                    Ok(Err(error)) => {
                        self.notice = Some(crate::i18n::tr_with(
                            "conversation.notice.load_post_failed",
                            &[("error", &short_error(error))],
                        ))
                    }
                    // The post came back empty, e.g. deleted: say so, as a chat jump does.
                    Ok(Ok(None)) => {
                        self.notice = Some(crate::i18n::tr("conversation.notice.message_not_found"))
                    }
                    _ => {}
                }
                if still_waiting {
                    self.back_to_threads(cx);
                } else {
                    cx.notify();
                }
            }
        }
    }
    pub(super) fn reveal_row(
        &mut self,
        row_key: String,
        message_key: String,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .rows
            .borrow()
            .iter()
            .position(|row| row.key() == row_key);
        if let Some(index) = index {
            self.scroller
                .update(cx, |scroller, cx| scroller.scroll_to_item(index, cx));
            self.highlight(message_key, cx);
        } else if self.is_deleted(&message_key, cx) {
            self.notice = Some(crate::i18n::tr("conversation.notice.message_not_found"));
            cx.notify();
        }
    }
    pub(super) fn is_deleted(&self, message_id: &str, cx: &App) -> bool {
        self.conversation_id().is_some_and(|conversation_id| {
            (self.app.read(cx).store)
                .messages_by_id(&conversation_id, &[message_id.to_owned()])
                .is_ok_and(|found| found.get(message_id).is_some_and(|record| record.deleted))
        })
    }
    pub(super) fn highlight(&mut self, key: String, cx: &mut Context<Self>) {
        self.highlight = Some(JumpHighlight::new(
            key,
            self.highlight.as_ref(),
            Instant::now(),
        ));
        cx.notify();
        // A new jump drops the timer of the one before.
        self.highlight_end = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(JUMP_HIGHLIGHT_PERIOD).await;
            this.update(cx, |this, cx| {
                this.highlight = None;
                cx.notify();
            })
            .ok();
        }));
    }
    #[cfg(test)]
    pub(super) fn highlighted_key(&self) -> Option<&str> {
        let highlight = self.highlight.as_ref()?;
        Some(highlight.message_key.as_str())
    }
    /// What [`Self::open`] could not read without a session. Runs before anything marks the
    /// conversation read, so the unread line still finds its place.
    pub(super) fn load_after_connect(&mut self, cx: &mut Context<Self>) {
        if !self.opened_offline || self.app.read(cx).engine.is_none() {
            return;
        }
        self.opened_offline = false;
        let Some(selection) = self.current.as_ref().map(|c| c.selection.clone()) else {
            return;
        };
        let first_unread = self.first_unread_id(&selection, cx);
        let new_after = self.read_until(&selection, cx);
        if let Some(current) = self.current.as_mut() {
            current.first_unread = first_unread;
            current.new_after = new_after;
        }
        self.reset_recap(cx);
        let conversation_id = selection.conversation_id().to_owned();
        self.app.update(cx, |state, cx| {
            state.refresh_pins(&conversation_id, cx);
            state.refresh_suggested_replies(&conversation_id, cx);
            state.refresh_partner_absence(&conversation_id, cx);
            state.refresh_language_stamps(&conversation_id, cx);
        });
        if let Some(root_id) = self.mode_thread_root() {
            self.refresh_thread(root_id, cx);
        }
        self.rebuild_in_background(cx);
    }
    pub(super) fn read_until(&self, selection: &Selection, cx: &App) -> Option<DateTime<Utc>> {
        let state = self.app.read(cx);
        match selection {
            Selection::Channel(id) if state.mode.demo => crate::demo::channel_read_until(id),
            Selection::Channel(id) => state.engine.as_ref()?.channel_read_until(id),
            Selection::Chat(id) if state.mode.demo => crate::demo::chat_read_until(id),
            Selection::Chat(id) => state.engine.as_ref()?.chat_read_until(id),
        }
    }
    pub(super) fn first_unread_id(&self, selection: &Selection, cx: &App) -> Option<String> {
        // A thread of a Threads channel has its own "New" line above the first reply that was not
        // read. The pane is built before it knows that it is one, so this goes by the thread.
        if let (Selection::Channel(channel_id), Some(root_id)) = (selection, &self.pinned_thread) {
            return self.first_unread_reply(channel_id, root_id, selection, cx);
        }
        let Selection::Chat(chat_id) = selection else {
            return None;
        };
        let state = self.app.read(cx);
        if state.mode.demo {
            return crate::demo::first_unread(chat_id);
        }
        state.engine.as_ref()?.first_unread_message_id(chat_id)
    }
    /// The first reply of a thread of a Threads channel that somebody else wrote after what was
    /// read of the thread (its unread mark, else the newest reply seen, else the channel's read
    /// time). The same point as the "New" chip of its footer, but not the same rule: the chip
    /// also lets a reply of mine that came later count as having read the ones before it, and
    /// leaves out a reply that went to the channel as well, and the line does neither.
    fn first_unread_reply(
        &self,
        channel_id: &str,
        root_id: &str,
        selection: &Selection,
        cx: &App,
    ) -> Option<String> {
        let state = self.app.read(cx);
        if crate::sidebar_model::channel_kind_of(&state.sidebar, channel_id) != ChannelKind::Threads
        {
            return None;
        }
        let stored = state.thread_state(channel_id, root_id);
        // A reply marked unread in Teams, also one of my own, puts the line above itself.
        let marked = stored
            .as_ref()
            .and_then(|stored| stored.unread_after)
            .is_some_and(|mark| mark > 0);
        let read_until =
            crate::rows::thread_read_until(stored.as_ref(), self.read_until(selection, cx))?;
        let me = self.my_user_id(cx);
        let replies = state.store.thread_messages(channel_id, root_id).ok()?;
        replies
            .into_iter()
            .find(|reply| {
                reply.message_id != root_id
                    && !reply.deleted
                    && reply.call_event_json.is_none()
                    && reply.created_at > read_until
                    && (marked || !(reply.sender_id.is_some() && reply.sender_id == me))
            })
            .map(|reply| reply.message_id)
    }
    pub(super) fn my_user_id(&self, cx: &App) -> Option<String> {
        let app = self.app.read(cx);
        app.directory
            .me
            .as_ref()
            .map(|me| me.user_id.clone())
            .or_else(|| app.store.meta(META_USER_ID).ok().flatten())
    }
    pub(super) fn row_context(&self, cx: &App) -> RowContext {
        let now = Local::now();
        let app = self.app.read(cx);
        let names = local_names(app);
        let card_overrides = self
            .current
            .as_ref()
            .map(|current| app.cards.overrides_for(current.selection.conversation_id()))
            .unwrap_or_default();
        let translation = self
            .current
            .as_ref()
            .map(|current| {
                app.translation
                    .context_for(current.selection.conversation_id())
            })
            .unwrap_or_default();
        RowContext {
            offset: app_base::format::Zone::Local,
            today: now.date_naive(),
            my_user_id: app
                .directory
                .me
                .as_ref()
                .map(|me| me.user_id.clone())
                .or_else(|| app.store.meta(META_USER_ID).ok().flatten()),
            names,
            pending_reactions: self.pending_reactions.clone(),
            card_overrides,
            translation,
            skin_tone: teams_core::skin_tone(&app.store),
            meeting: self.meeting_info(app),
            retention_until: self.current.as_ref().and_then(|current| {
                let conversation_id = current.selection.conversation_id();
                app.store.retention_until(conversation_id).ok().flatten()
            }),
            restorable: (self.current.as_ref())
                .map(|current| {
                    let conversation_id = current.selection.conversation_id();
                    app.restorable_deletes.in_conversation(conversation_id)
                })
                .unwrap_or_default(),
        }
    }
    pub(super) fn start_info(&self, cx: &App) -> Option<StartInfo> {
        let current = self.current.as_ref()?;
        let app = self.app.read(cx);
        let (user_id, member_name, notes) = match &current.selection {
            Selection::Chat(chat_id)
                if app.sidebar.chats.iter().any(|chat| {
                    &chat.id == chat_id && chat.kind.eq_ignore_ascii_case("meeting")
                }) =>
            {
                return None;
            }
            Selection::Chat(chat_id) => {
                let member = app
                    .sidebar
                    .chats
                    .iter()
                    .find(|chat| &chat.id == chat_id)
                    .filter(|chat| is_one_on_one(chat))
                    .and_then(|chat| others(chat, app.directory.me.as_ref()).into_iter().next());
                let (user_id, name) = member.unzip();
                (user_id.flatten(), name, is_notes_chat(chat_id))
            }
            Selection::Channel(_) => (None, None, false),
        };
        let group_avatar = match &current.selection {
            Selection::Chat(chat_id) => (app.sidebar.chats.iter())
                .find(|chat| &chat.id == chat_id && !is_one_on_one(chat))
                .map(|chat| avatar_for(chat, app.directory.me.as_ref())),
            _ => None,
        };
        Some(StartInfo {
            title: current.title.clone(),
            group_avatar,
            user_id,
            avatar_name: member_name
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| current.title.clone()),
            notes,
        })
    }
    pub(super) fn notes_space(&self) -> Option<StartInfo> {
        match self.rows.borrow().as_slice() {
            [Row::Start(start)] if start.notes => Some(start.clone()),
            _ => None,
        }
    }
    pub(super) fn watch_feed_scroll(&mut self, cx: &mut Context<Self>) {
        let scroller_id = self.scroller.entity_id();
        if self
            .scroller_watch
            .as_ref()
            .is_some_and(|(watched, _)| *watched == scroller_id)
        {
            return;
        }
        let subscription = cx.observe(&self.scroller, |this, _, cx| {
            this.transcript_changed = true;
            if this.feed_newest_first(cx) || this.suggestions_follow_scroll(cx) {
                cx.notify();
            }
        });
        self.scroller_watch = Some((scroller_id, subscription));
    }
    pub(super) fn rebuild(&mut self, reset: bool, cx: &mut Context<Self>) {
        let started = std::time::Instant::now();
        self.rebuild_generation += 1;
        match self.rebuild_plan(reset, cx) {
            Some(plan) => {
                let loaded = load_records(&self.app.read(cx).store, &plan);
                let context = self.complete_context(&loaded.records, cx);
                let built = build_rows(&plan, &loaded, &context);
                self.finish_rebuild(plan, loaded, context, built, reset, cx);
            }
            None => self.rebuild_without_conversation(cx),
        }
        self.app
            .read(cx)
            .diagnostics
            .record_if_slow("conversation rebuild", started.elapsed());
    }
    /// Builds the rows again now. While the conversation opens, the build goes on and one more
    /// follows it.
    pub(super) fn rebuild_unless_opening(&mut self, cx: &mut Context<Self>) {
        match self.current.as_mut() {
            Some(current) if current.opening => current.changed_while_opening = true,
            _ => self.rebuild(false, cx),
        }
    }
    /// [`Self::rebuild_unless_opening`] off the UI thread.
    pub(super) fn refresh_rows(&mut self, cx: &mut Context<Self>) {
        match self.current.as_mut() {
            Some(current) if current.opening => current.changed_while_opening = true,
            _ => self.rebuild_in_background(cx),
        }
    }
    pub(super) fn rebuild_in_background(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.rebuild_plan(false, cx) else {
            return self.rebuild(false, cx);
        };
        self.rebuild_generation += 1;
        let generation = self.rebuild_generation;
        let store = self.app.read(cx).store.clone();
        let date_style = app_base::format::current_date_style();
        cx.spawn(async move |this, cx| {
            let (plan, loaded) = cx
                .background_spawn(async move {
                    let loaded = load_records(&store, &plan);
                    (plan, loaded)
                })
                .await;
            let Ok(Some(context)) = this.update(cx, |view, cx| {
                view.rebuild_still_current(generation, &plan)
                    .then(|| view.complete_context(&loaded.records, cx))
            }) else {
                return;
            };
            let (plan, loaded, context, built) = cx
                .background_spawn(async move {
                    // The regional format is per thread: without it the times fall back to 24 h.
                    app_base::format::set_date_style(date_style);
                    let built = build_rows(&plan, &loaded, &context);
                    (plan, loaded, context, built)
                })
                .await;
            this.update(cx, |view, cx| {
                if view.rebuild_still_current(generation, &plan) {
                    let started = std::time::Instant::now();
                    view.finish_rebuild(plan, loaded, context, built, false, cx);
                    view.app
                        .read(cx)
                        .diagnostics
                        .record_if_slow("conversation rebuild apply", started.elapsed());
                }
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn rebuild_still_current(&self, generation: u64, plan: &RebuildPlan) -> bool {
        generation == self.rebuild_generation
            && self.current.as_ref().is_some_and(|current| {
                current.selection.conversation_id() == plan.conversation_id
                    && current.mode == plan.mode
            })
    }
    pub(super) fn rebuild_without_conversation(&mut self, cx: &mut Context<Self>) {
        let mut rows: Vec<Row> = self
            .pending
            .iter()
            .cloned()
            .map(|row| Row::Message(Box::new(row)))
            .collect();
        assign_series(&mut rows);
        self.apply_rows(rows, true, cx);
    }
    pub(super) fn rebuild_plan(&self, reset: bool, cx: &App) -> Option<RebuildPlan> {
        let current = self.current.as_ref()?;
        let limit = if reset || current.opening {
            current.loaded_limit
        } else {
            current
                .loaded_limit
                .max(current.loaded_count + GROWTH_HEADROOM)
        };
        let thread_root = match &current.mode {
            ViewMode::Thread(root_id) => Some(root_id.clone()),
            ViewMode::Flat | ViewMode::ThreadList => None,
        };
        // An opening conversation fetches as soon as these rows land (`finish_open`), so an
        // empty cache builds the placeholders now instead of an empty timeline in between.
        let syncing_messages = current.sync.messages || current.opening && self.fetch_follows(cx);
        Some(RebuildPlan {
            conversation_id: current.selection.conversation_id().to_owned(),
            is_chat: matches!(current.selection, Selection::Chat(_)),
            mode: current.mode.clone(),
            limit,
            loaded_limit: current.loaded_limit,
            oldest_shown: current.oldest_shown.filter(|_| {
                let in_list = thread_root.is_none() && current.detached.is_none();
                in_list && !reset && !current.opening
            }),
            loading_post: thread_root.is_some() && thread_root == self.loading_post
                || self.pinned_thread.is_some() && syncing_messages,
            thread_root,
            window: current.detached.as_ref().map(|detached| {
                (
                    detached.oldest,
                    detached.newest,
                    detached.older_cursor.is_some(),
                    detached.newer_cursor.is_some(),
                )
            }),
            syncing_messages,
            can_load_older: self.app.read(cx).engine.is_some()
                || self.app.read(cx).personal_session.is_some(),
            missing_thread: current.missing_thread,
            start: self.start_info(cx),
            channel_post_order: self.channel_post_order(cx),
            channel_kind: self.channel_kind(cx),
            unsent_reply_roots: if current.mode == ViewMode::ThreadList {
                let scheduled = self.scheduled_rows(None, cx);
                let unsent = self.pending.iter().chain(&scheduled);
                unsent.filter_map(|row| row.reply_root.clone()).collect()
            } else {
                HashSet::new()
            },
        })
    }
    pub(super) fn complete_context(&self, records: &[MessageRecord], cx: &App) -> RowContext {
        let mut context = self.row_context(cx);
        let unnamed_ids: HashSet<String> = records
            .iter()
            .flat_map(teams_core::reactions)
            .filter(|reaction| reaction.user_name.is_none())
            .filter_map(|reaction| reaction.user_id)
            .chain(forward_sender_ids(records))
            .filter(|user_id| !context.names.contains_key(user_id))
            .collect();
        if !unnamed_ids.is_empty() {
            let unnamed_ids: Vec<String> = unnamed_ids.into_iter().collect();
            // `context.names` already holds every name the sidebar knows, so only the cache is left.
            for (user_id, name) in stored_names(&self.app.read(cx).store, &unnamed_ids) {
                context.names.entry(user_id).or_insert(name);
            }
        }
        for record in records {
            if let (Some(user_id), Some(name)) = (&record.sender_id, &record.sender_name) {
                context
                    .names
                    .entry(user_id.clone())
                    .or_insert_with(|| name.clone());
            }
        }
        context
    }
    pub(super) fn finish_rebuild(
        &mut self,
        plan: RebuildPlan,
        loaded: LoadedRecords,
        context: RowContext,
        built: BuiltRows,
        reset: bool,
        cx: &mut Context<Self>,
    ) {
        let records = loaded.records;
        let current = self.current.as_mut().expect("checked by the plan");
        let opening = std::mem::take(&mut current.opening);
        let divider_read = std::mem::take(&mut current.divider_read);
        let changed_while_opening = std::mem::take(&mut current.changed_while_opening);
        let reset = reset || opening;
        let syncing_messages = plan.syncing_messages || current.sync.messages;
        let first_unread = current.first_unread.clone();
        let new_after = current.new_after;
        let opened_at = current.opened_at;
        if plan.thread_root.is_none() && plan.window.is_none() {
            current.loaded_limit = plan.loaded_limit.max(loaded.paged);
            let oldest = loaded.oldest_paged;
            current.oldest_shown = [plan.oldest_shown, oldest].into_iter().flatten().min();
        } else if plan.thread_root.is_none() {
            current.loaded_limit = plan.limit;
        }
        if plan.thread_root.is_none() {
            current.loaded_count = loaded.paged;
        }
        current.has_older = built.has_older;
        self.last_feed_shape = (plan.channel_kind, plan.channel_post_order);
        current.more_cached = loaded.more_cached;
        let in_feed = current.mode == ViewMode::ThreadList;
        let appear_scope = format!("{}/{:?}", plan.conversation_id, current.mode);
        let appear_live =
            !built.placeholders && !in_feed && plan.window.is_none() && !syncing_messages;
        let mut rows = built.rows;
        let local: Vec<MessageRow> = if plan.window.is_some() {
            Vec::new()
        } else {
            self.pending
                .iter()
                .cloned()
                .chain(self.scheduled_rows(context.my_user_id.as_deref(), cx))
                .collect()
        };
        if in_feed {
            place_local_rows(&mut rows, local, plan.channel_post_order, plan.channel_kind);
        } else {
            // Without the history nobody knows yet whether today already has its line.
            let opens_days = !built.placeholders && !local.is_empty();
            let mut last_day = opens_days.then(|| latest_day(&rows, &context)).flatten();
            for mut row in local {
                if opens_days && !matches!(row.delivery, Delivery::Scheduled(_)) {
                    open_day(&mut last_day, &mut row, &context);
                }
                rows.push(Row::Message(Box::new(row)));
            }
        }
        let (mut receipts, receipt_labels) = self.receipts(&records, cx);
        if self.track_receipt_fades(&mut receipts) {
            self.schedule_fade_end(cx);
        }
        for row in rows.iter_mut() {
            if let Row::Message(message) = row
                && message.own
            {
                message.receipt = receipts.get(&message.key).copied().unwrap_or_default();
                message.receipt_label = receipt_labels.get(&message.key).cloned();
                if let Some((_, previews)) = self
                    .sent_previews
                    .iter()
                    .find(|(key, _)| key == &message.key)
                {
                    message.sent_previews = previews.clone();
                }
            }
        }
        if let Some(read_until) = new_after.filter(|_| in_feed) {
            for row in rows.iter_mut() {
                if let Row::Post(post) = row {
                    post.mark_new_after(read_until);
                }
            }
        }
        if in_feed && self.channel_kind(cx) == ChannelKind::Threads {
            self.mark_new_thread_posts(&mut rows, new_after, cx);
        }
        if let Some(read_until) = new_after.filter(|_| plan.is_chat) {
            // A message I sent on another device can arrive only after the chat was opened.
            let sent_at = last_sent_at(&rows, opened_at);
            self.mark_new_threads(
                &mut rows,
                sent_at.map_or(read_until, |at| at.max(read_until)),
            );
        }
        if let Some(unread_id) = &first_unread {
            let shown: Vec<_> = rows
                .iter()
                .filter_map(|row| match row {
                    // The first unread one is never one of these either.
                    Row::Message(row) if row.call.is_some() || row.deleted => None,
                    Row::Message(row) => Some((row.key.clone(), row.created_at, row.own)),
                    _ => None,
                })
                .collect();
            let hidden_at = records
                .iter()
                .find(|record| {
                    &record.message_id == unread_id
                        && (record.reply_to_id.is_some() || record.deleted)
                })
                .filter(|_| rows.iter().all(|row| row.key() != unread_id))
                .map(|record| record.created_at);
            let shown = shown.iter().map(|(key, at, own)| (key.as_str(), *at, *own));
            let unread_id = shown_unread(shown, unread_id, hidden_at, opened_at);
            for row in rows.iter_mut() {
                if let Row::Message(message) = row
                    && message.key == unread_id
                {
                    message.new_marker = true;
                }
            }
        }
        assign_series(&mut rows);
        self.track_appearing(&rows, &appear_scope, appear_live, reset);
        self.apply_rows(rows, reset, cx);
        if self.is_detached() {
            self.scroller
                .update(cx, |scroller, _| scroller.stop_following());
        }
        if opening {
            if divider_read {
                self.drop_divider(cx);
            }
            self.finish_open(cx);
            if changed_while_opening {
                self.rebuild_in_background(cx);
            }
        }
    }
    /// Builds the rows of an opening conversation now, for an action that needs them.
    pub(super) fn land_opening_rows(&mut self, cx: &mut Context<Self>) {
        if self.is_opening() {
            self.rebuild(true, cx);
        }
    }
    pub(super) fn apply_rows(
        &mut self,
        mut new_rows: Vec<Row>,
        reset: bool,
        cx: &mut Context<Self>,
    ) {
        for row in &mut new_rows {
            if let Row::Message(message) = row
                && message.delivery == Delivery::Delivered
                && self.saving_edits.contains(&message.key)
            {
                message.delivery = Delivery::Sending;
            }
        }
        let old_rows = std::mem::replace(&mut *self.rows.borrow_mut(), new_rows);
        self.drop_stale_reaction_details();
        let new_len = self.rows.borrow().len();
        let newest_on_top = self.feed_newest_first(cx);
        let older_anchor = self.older_anchor.take().and_then(|key| {
            let top_was_loader = matches!(old_rows.first(), Some(Row::LoadOlder));
            let index = self.rows.borrow().iter().position(|row| row.key() == key)?;
            (top_was_loader && !newest_on_top).then_some(index)
        });
        // Older posts can also arrive on their own, behind a channel's small first page.
        let older_anchor = older_anchor.or_else(|| {
            let scroller = self.scroller.read(cx);
            let on_loader = matches!(old_rows.first(), Some(Row::LoadOlder))
                && scroller.top_item() == 0
                && !scroller.is_following_tail();
            if reset || newest_on_top || !on_loader {
                return None;
            }
            // Not the first post of before: a reply moves its post to the end of a feed.
            let known: HashSet<&str> = old_rows.iter().map(Row::key).collect();
            let rows = self.rows.borrow();
            let mut messages = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| matches!(row, Row::Message(_) | Row::Post(_)));
            let (first_index, _) = messages.clone().next()?;
            let (index, _) = messages.find(|(_, row)| known.contains(row.key()))?;
            (index > first_index).then_some(index)
        });
        if reset {
            let marker_index = self
                .rows
                .borrow()
                .iter()
                .position(|row| matches!(row, Row::Message(message) if message.new_marker));
            self.feed_at_top = true;
            self.scroller.update(cx, |scroller, cx| {
                scroller.reset(new_len, cx);
                if newest_on_top {
                    // A short feed fits the viewport. Tail mode would re-engage
                    // on layout and chase the older-page loader down the list.
                    scroller.stop_following();
                    scroller.scroll_to_item(0, cx);
                    return;
                }
                match marker_index {
                    Some(index) if !scroller.scroll_to_item(index, cx) => {
                        scroller.scroll_to_end(cx)
                    }
                    Some(_) => {}
                    None => scroller.scroll_to_end(cx),
                }
            });
            cx.notify();
            return;
        }
        let (splice, changed) = {
            let new_rows = self.rows.borrow();
            let old_keys: Vec<String> = old_rows.iter().map(|row| row.key().to_owned()).collect();
            let new_keys: Vec<String> = new_rows.iter().map(|row| row.key().to_owned()).collect();
            (
                diff_keys(&old_keys, &new_keys),
                changed_indices(&old_rows, &new_rows),
            )
        };
        let top_changed = splice
            .as_ref()
            .is_some_and(|splice| splice.range.start == 0);
        let keep_top = newest_on_top && (old_rows.is_empty() || (self.feed_at_top && top_changed));
        self.scroller.update(cx, |scroller, cx| {
            if let Some(splice) = splice
                && !scroller.splice(splice.range, splice.count, cx)
            {
                scroller.reset(new_len, cx);
                if newest_on_top {
                    scroller.stop_following();
                }
            }
            if keep_top {
                scroller.scroll_to_item(0, cx);
            } else if let Some(index) = older_anchor {
                scroller.scroll_to_item(index, cx);
            }
            for index in changed {
                scroller.remeasure_items(index..index + 1, cx);
            }
        });
        cx.notify();
    }
    pub(super) fn start_fetch(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let (engine, demo_sync) = (state.engine.clone(), state.mode.demo_sync);
        if engine.is_none() && demo_sync.is_none() {
            return;
        }
        let Some(current) = self.current.as_mut() else {
            return;
        };
        // An opening conversation fetches once its rows land (`finish_open`).
        if current.fetched || current.opening {
            return;
        }
        current.fetched = true;
        let is_chat = matches!(current.selection, Selection::Chat(_));
        let newest_cached = self
            .rows
            .borrow()
            .iter()
            .flat_map(Row::messages)
            .filter(|message| {
                !message.key.starts_with(PENDING_KEY_PREFIX)
                    && !message.key.starts_with(SCHEDULED_KEY_PREFIX)
                    && !self
                        .pending
                        .iter()
                        .any(|pending| pending.key == message.key)
            })
            .map(|message| message.created_at)
            .max();
        let current = self.current.as_mut().expect("checked above");
        if current.sync.failed {
            self.notice = None;
        }
        current.sync = SyncProgress {
            messages: true,
            receipts: is_chat,
            empty_cache: newest_cached.is_none(),
            newest_cached,
            started_at: Utc::now(),
            ..SyncProgress::default()
        };
        self.sync_generation += 1;
        let generation = self.sync_generation;
        let conversation_id = current.selection.conversation_id().to_owned();
        match (engine, demo_sync) {
            (Some(engine), _) => {
                let pinned_thread = self.pinned_thread.clone();
                let log = self.app.read(cx).diagnostics.clone();
                let receiver = runtime::spawn(async move {
                    if let Some(root) = pinned_thread {
                        engine.open_channel_thread(&conversation_id, &root).await
                    } else {
                        engine.fetch_newer_for_view(&conversation_id).await?;
                        // On its own, so the view does not count as loading meanwhile.
                        runtime::handle().spawn(async move {
                            if let Err(error) = engine.fill_channel(&conversation_id).await {
                                log.record(format!(
                                    "channel: older posts not filled up: {}",
                                    short_error(&error)
                                ));
                            }
                        });
                        Ok(())
                    }
                });
                cx.spawn(async move |this, cx| {
                    let result = receiver.await;
                    this.update(cx, |this, cx| this.finish_fetch(generation, result, cx))
                        .ok();
                })
                .detach();
            }
            (None, Some(delay)) => self.simulate_sync(generation, delay, cx),
            (None, None) => {}
        }
        self.schedule_progress(generation, cx);
        self.rebuild_in_background(cx);
        self.mark_read(ReadTrigger::Incoming, cx);
        self.refresh_receipts(generation, cx);
    }
    pub(super) fn simulate_sync(
        &mut self,
        generation: u64,
        delay: Duration,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if let Some(sync) = this.sync_of(generation) {
                    sync.receipts = false;
                }
                this.finish_fetch(generation, Ok(Ok(())), cx)
            })
            .ok();
        })
        .detach();
    }
    fn current_for_sync(&mut self, generation: u64) -> Option<&mut Current> {
        if generation != self.sync_generation {
            return None;
        }
        self.current.as_mut()
    }
    pub(super) fn sync_of(&mut self, generation: u64) -> Option<&mut SyncProgress> {
        self.current_for_sync(generation)
            .map(|current| &mut current.sync)
    }
    pub(super) fn schedule_progress(&mut self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let stages = [
                (PROGRESS_DELAY, Duration::ZERO),
                (SLOW_AFTER, PROGRESS_DELAY),
            ];
            for (stage, (at, previous)) in stages.into_iter().enumerate() {
                cx.background_executor().timer(at - previous).await;
                let running = this
                    .update(cx, |this, cx| this.advance_progress(generation, stage, cx))
                    .unwrap_or(false);
                if !running {
                    return;
                }
            }
        })
        .detach();
    }
    pub(super) fn advance_progress(
        &mut self,
        generation: u64,
        stage: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(sync) = self.sync_of(generation) else {
            return false;
        };
        if !sync.running() || !sync.empty_cache {
            return false;
        }
        match stage {
            0 => sync.shown_at = Some(Instant::now()),
            _ => sync.slow = true,
        }
        cx.notify();
        true
    }
    pub(super) fn finish_fetch(
        &mut self,
        generation: u64,
        result: Result<teams_core::Result<()>, tokio::sync::oneshot::error::RecvError>,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.current_for_sync(generation) else {
            return;
        };
        current.sync.messages = false;
        match result {
            Ok(Ok(_)) => {
                current.missing_thread = false;
                current.quiet_retries = 0;
                let (newest_cached, started_at) =
                    (current.sync.newest_cached, current.sync.started_at);
                self.mark_fetched_new(newest_cached, started_at, cx);
            }
            Ok(Err(error)) if current.sync.empty_cache && current.missing_one_on_one(&error) => {
                current.quiet_retries = 0;
                current.sync.receipts = false;
                self.settle_missing_thread();
            }
            Ok(Err(error)) if Self::denies_access(&error) => self.fail_access(generation),
            Ok(Err(error)) => self.fail_sync(generation, short_error(&error), cx),
            Err(error) => self.fail_sync(generation, short_error(&error), cx),
        }
        self.rebuild_in_background(cx);
        self.settle_progress(generation, cx);
    }

    fn settle_missing_thread(&mut self) {
        if let Some(current) = self.current.as_mut() {
            current.missing_thread = true;
            current.older_empty_rounds = 0;
            current.older_failures = 0;
            current.older_retry_at = None;
        }
        self.clear_older_notice();
    }

    fn clear_older_notice(&mut self) {
        if self.older_failed_notice.is_some() && self.notice == self.older_failed_notice {
            self.notice = None;
        }
        self.older_failed_notice = None;
    }

    pub(super) fn fail_sync(&mut self, generation: u64, error: String, cx: &mut Context<Self>) {
        let quiet_retry = self.current.as_mut().and_then(|current| {
            let delay = QUIET_RETRY_DELAYS.get(current.quiet_retries).copied()?;
            current.quiet_retries += 1;
            Some(delay)
        });
        if let Some(delay) = quiet_retry {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update(cx, |this, cx| {
                    if this.sync_generation == generation {
                        this.retry_fetch(cx);
                    }
                })
                .ok();
            })
            .detach();
            return;
        }
        if let Some(sync) = self.sync_of(generation) {
            sync.failed = true;
            sync.receipts = false;
        }
        self.notice = Some(crate::i18n::tr_with(
            "conversation.notice.refresh_failed",
            &[("error", &error.to_string())],
        ));
    }
    pub(super) fn denies_access(error: &teams_core::Error) -> bool {
        matches!(error, teams_core::Error::Graph(graph::Error::NotAMember))
    }
    pub(super) fn fail_access(&mut self, generation: u64) {
        if let Some(sync) = self.sync_of(generation) {
            sync.failed = true;
            sync.receipts = false;
        }
        self.notice = Some(crate::i18n::tr("conversation.notice.no_access"));
    }
    pub(super) fn mark_fetched_new(
        &mut self,
        newest_cached: Option<DateTime<Utc>>,
        started_at: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        let Some(newest_cached) = newest_cached else {
            return;
        };
        let Some(my_user_id) = self.my_user_id(cx) else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        let Some(opened_at) = self.current.as_ref().map(|current| current.opened_at) else {
            return;
        };
        let sending = self.pending.iter().any(|row| row.created_at >= opened_at);
        let Some(current) = self.current.as_mut() else {
            return;
        };
        if current.first_unread.is_some() || sending || current.mode != ViewMode::Flat {
            return;
        }
        let limit = current
            .loaded_limit
            .max(current.loaded_count + GROWTH_HEADROOM);
        let records = store
            .messages(current.selection.conversation_id(), None, limit)
            .unwrap_or_default();
        current.first_unread = late_divider(
            records.iter().map(|record| {
                (
                    record.message_id.as_str(),
                    record.created_at,
                    record.sender_id.as_ref() == Some(&my_user_id),
                )
            }),
            newest_cached,
            started_at,
        )
        .map(str::to_owned);
    }
    pub(super) fn settle_progress(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(sync) = self.sync_of(generation) else {
            return;
        };
        if sync.running() {
            return;
        }
        let remaining = sync
            .shown_at
            .map(|shown_at| PROGRESS_MIN_VISIBLE.saturating_sub(shown_at.elapsed()))
            .unwrap_or_default();
        if remaining.is_zero() {
            sync.shown_at = None;
            sync.slow = false;
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(remaining).await;
            this.update(cx, |this, cx| {
                if let Some(sync) = this.sync_of(generation) {
                    sync.shown_at = None;
                    sync.slow = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn retry_fetch(&mut self, cx: &mut Context<Self>) {
        if let Some(current) = self.current.as_mut() {
            current.fetched = false;
        }
        self.start_fetch(cx);
    }
    pub(super) fn receipts(
        &self,
        records: &[MessageRecord],
        cx: &App,
    ) -> (HashMap<String, Receipt>, HashMap<String, String>) {
        let settings = self.app.read(cx).account_chat_settings();
        let (mut receipts, mut labels) = self.raw_receipts(records, cx);
        for receipt in receipts.values_mut() {
            *receipt = shown_receipt(&settings, *receipt);
        }
        labels.retain(|key, _| {
            receipts
                .get(key)
                .is_some_and(|receipt| *receipt != Receipt::Hidden)
        });
        (receipts, labels)
    }
    pub(super) fn raw_receipts(
        &self,
        records: &[MessageRecord],
        cx: &App,
    ) -> (HashMap<String, Receipt>, HashMap<String, String>) {
        let state = self.app.read(cx);
        if state.mode.demo {
            let read_ids = crate::demo::read_message_ids(records);
            let receipts: HashMap<String, Receipt> = records
                .iter()
                .map(|record| {
                    let receipt = if read_ids.contains(&record.message_id) {
                        Receipt::Read
                    } else {
                        Receipt::Sent
                    };
                    (record.message_id.clone(), receipt)
                })
                .collect();
            let labels = receipts
                .iter()
                .map(|(key, receipt)| {
                    let label = if *receipt == Receipt::Read {
                        crate::i18n::tr("conversation.notice.seen")
                    } else {
                        crate::i18n::tr("conversation.notice.sent")
                    };
                    (key.clone(), label)
                })
                .collect();
            return (receipts, labels);
        }
        let Some(engine) = state.engine.as_ref() else {
            return (HashMap::new(), HashMap::new());
        };
        let my_user_id = state.directory.me.as_ref().map(|me| me.user_id.as_str());
        let mut receipts = HashMap::new();
        let mut labels = HashMap::new();
        // `receipt_label` is the Sent/Seen line under the author's own message.
        // Someone else's message has no receipt row, so those records are skipped.
        for record in records {
            if let Some(me) = my_user_id
                && !record
                    .sender_id
                    .as_deref()
                    .is_some_and(|sender| sender.eq_ignore_ascii_case(me))
            {
                continue;
            }
            let receipt_state = engine.receipt_state_for(record);
            if let Some(label) = crate::rows::receipt_label(&receipt_state) {
                labels.insert(record.message_id.clone(), label);
            }
            let receipt = state.status_icons.receipt(&receipt_state);
            receipts.insert(record.message_id.clone(), receipt);
        }
        (receipts, labels)
    }
    pub(super) fn track_receipt_fades(&mut self, receipts: &mut HashMap<String, Receipt>) -> bool {
        let Some(current) = self.current.as_ref() else {
            return false;
        };
        let settled = !current.sync.receipts;
        let conversation_id = current.selection.conversation_id().to_owned();
        self.receipt_fade
            .apply(&conversation_id, settled, receipts, Instant::now())
    }
    pub(super) fn track_appearing(&mut self, rows: &[Row], scope: &str, live: bool, reset: bool) {
        let sending: HashSet<&str> = self.pending.iter().map(|row| row.key.as_str()).collect();
        let candidates: Vec<appear_tracker::Candidate> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Message(message) => Some(appear_tracker::Candidate {
                    key: &message.key,
                    own: message.own,
                    origin: if sending.contains(message.key.as_str()) {
                        appear_tracker::Origin::Sending
                    } else if message.key.starts_with(SCHEDULED_KEY_PREFIX) {
                        appear_tracker::Origin::Scheduled
                    } else {
                        appear_tracker::Origin::Server
                    },
                }),
                _ => None,
            })
            .collect();
        self.appear_tracker
            .apply(scope, live, reset, &candidates, Instant::now());
    }
    pub(super) fn schedule_fade_end(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(receipt_fade::RECEIPT_FADE)
                .await;
            this.update(cx, |this, cx| this.rebuild(false, cx)).ok();
        })
        .detach();
    }
    pub(super) fn refresh_receipts(&mut self, generation: u64, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let (Some(engine), Some(Selection::Chat(chat_id))) = (
            state.engine.clone(),
            self.current.as_ref().map(|c| c.selection.clone()),
        ) else {
            return;
        };
        let receiver = runtime::spawn(async move { engine.refresh_receipts(&chat_id).await });
        cx.spawn(async move |this, cx| {
            receiver.await.ok();
            this.update(cx, |this, cx| {
                let Some(sync) = this.sync_of(generation) else {
                    return;
                };
                sync.receipts = false;
                this.rebuild_in_background(cx);
                this.settle_progress(generation, cx);
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn mark_read(&mut self, trigger: ReadTrigger, cx: &mut Context<Self>) {
        // A view of one thread (the pane, or a window of its own) reads that thread, as the web
        // client does when it shows one. Not by `in_pane`: the pane is built, and opened, before
        // it is marked as one.
        if !self.draft_active
            && !self.recap_only
            && let Some(root_id) = self.pinned_thread.clone()
        {
            return self.mark_thread_read(&root_id, trigger, cx);
        }
        // Viewing one meeting must not mark the whole channel read.
        if self.draft_active || self.pinned_thread.is_some() || self.recap_only {
            return;
        }
        // Somebody new learns nothing before the account accepts the chat.
        if self.chat_request(cx).is_some() {
            return;
        }
        let state = self.app.read(cx);
        let Some(selection) = self.current.as_ref().map(|c| c.selection.clone()) else {
            return;
        };
        // Personal Teams Free has no engine, but the unread badge is still ours to clear.
        let connected =
            state.engine.is_some() || state.personal_session.is_some() || state.mode.demo;
        if !connected || state.mode.read_only {
            return;
        }
        let unread = match &selection {
            Selection::Chat(chat_id) => {
                state
                    .sidebar
                    .chats
                    .iter()
                    .any(|chat| &chat.id == chat_id && chat.unread)
                    && !state.keeps_unread(chat_id)
            }
            Selection::Channel(channel_id) => channel_unread(&state.sidebar, channel_id),
        };
        let Some(plan) = plan_read(
            self.window_active,
            self.covered,
            user_active(cx),
            unread,
            trigger,
        ) else {
            return;
        };
        self.app.update(cx, |state, cx| match &selection {
            Selection::Chat(chat_id) => {
                state.ack_urgent_messages(chat_id, cx);
                state.mark_chat_read(chat_id, cx)
            }
            Selection::Channel(channel_id) => state.mark_channel_read(channel_id, cx),
        });
        if plan.clear_divider
            && let Some(current) = self.current.as_mut()
        {
            if current.opening {
                current.divider_read = true;
            } else if current.first_unread.is_some() {
                self.drop_divider(cx);
            }
        }
    }
    /// The thread in the pane is shown: Teams is told what its own client tells, when that
    /// changes anything. Only in a Threads channel, not in a chat thread (nothing is captured of
    /// those), and not in a pane that is out of sight or in a window that is not in front.
    fn mark_thread_read(&mut self, root_id: &str, trigger: ReadTrigger, cx: &mut Context<Self>) {
        let Some(Selection::Channel(channel_id)) = self
            .current
            .as_ref()
            .map(|current| current.selection.clone())
        else {
            return;
        };
        if self.channel_kind(cx) != ChannelKind::Threads {
            return;
        }
        let state = self.app.read(cx);
        if state.mode.read_only || !(state.engine.is_some() || state.mode.demo) {
            return;
        }
        let Some(newest) = state.newest_thread_reply_id(&channel_id, root_id) else {
            return;
        };
        let needed = state::thread_read::thread_read_needed(
            state.thread_state(&channel_id, root_id).as_ref(),
            newest,
        );
        if plan_read(
            self.window_active,
            self.covered,
            user_active(cx),
            needed,
            trigger,
        )
        .is_none()
        {
            return;
        }
        // The "New" line of the thread stays where it is, as Teams' line does, until the thread
        // is shown again: a redraw or a new reply must not take it away.
        self.app.update(cx, |state, cx| {
            state.mark_thread_read(&channel_id, root_id, newest, cx)
        });
    }
    pub(super) fn request_older(&mut self, cx: &mut Context<Self>) {
        if self.is_detached() {
            return self.request_window_page(WindowDirection::Backward, cx);
        }
        let (engine, personal_session, store) = {
            let state = self.app.read(cx);
            (
                state.engine.clone(),
                state.personal_session.clone(),
                state.store.clone(),
            )
        };
        let Some(current) = self.current.as_mut() else {
            return;
        };
        if current.loading_older || !current.has_older {
            return;
        }
        if current.more_cached {
            current.loaded_limit = current.loaded_count + OLDER_CACHED_ROWS;
            self.anchor_older(cx);
            return self.rebuild(false, cx);
        }
        if current.older_empty_rounds >= MAX_EMPTY_OLDER_ROUNDS
            || current
                .older_retry_at
                .is_some_and(|retry_at| Instant::now() < retry_at)
        {
            return;
        }
        if engine.is_none() && personal_session.is_none() {
            return;
        }
        current.loading_older = true;
        static NEXT_OLDER_REQUEST: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let request_id = NEXT_OLDER_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        current.older_request_id = request_id;
        let conversation_id = current.selection.conversation_id().to_owned();
        let task_id = conversation_id.clone();
        let receiver = if let Some(engine) = engine {
            runtime::spawn(async move { engine.load_older(&task_id).await })
        } else {
            let session = personal_session.unwrap();
            runtime::spawn(async move {
                state::personal_sync::load_older_personal(session, store, task_id).await
            })
        };
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                this.finish_older(&conversation_id, request_id, result, cx)
            })
            .ok();
        })
        .detach();
    }
    pub(super) fn finish_older(
        &mut self,
        conversation_id: &str,
        request_id: u64,
        result: Result<
            teams_core::Result<Vec<MessageRecord>>,
            tokio::sync::oneshot::error::RecvError,
        >,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        if current.selection.conversation_id() != conversation_id
            || current.older_request_id != request_id
        {
            return;
        }
        current.loading_older = false;
        match result {
            Ok(Ok(records)) => {
                current.missing_thread = false;
                current.older_failures = 0;
                current.older_retry_at = None;
                if records.is_empty() {
                    current.older_empty_rounds += 1;
                    let rounds = current.older_empty_rounds;
                    self.app
                        .read(cx)
                        .diagnostics
                        .record("chat: no older messages");
                    // Only hidden events so far: go on while the loader row is in view, not in one
                    // burst and not for ever; a scroll resumes (`resume_older`).
                    if rounds < MAX_EMPTY_OLDER_ROUNDS && self.loader_in_view(cx) {
                        self.schedule_older(OLDER_EMPTY_PAGE_GAP, cx);
                    }
                } else {
                    current.older_empty_rounds = 0;
                    self.app
                        .read(cx)
                        .diagnostics
                        .record(format!("chat: older page, {} messages", records.len()));
                    let grown = current.loaded_count + records.len();
                    // While the chat opens again nothing is counted yet.
                    current.loaded_limit = if current.opening {
                        current.loaded_limit.max(grown)
                    } else {
                        grown
                    };
                    self.anchor_older(cx);
                }
                self.clear_older_notice();
            }
            Ok(Err(error)) if current.missing_one_on_one(&error) => self.settle_missing_thread(),
            // The initial fetch may have settled the empty chat while this page was in flight.
            _ if current.missing_thread && current.loaded_count == 0 => {}
            Ok(Err(error)) => self.fail_older(short_error(&error), cx),
            Err(error) => self.fail_older(short_error(&error), cx),
        }
        self.rebuild(false, cx);
    }

    /// Asks for the next older page after `delay` if the same chat is still open.
    fn schedule_older(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let retry_at = Instant::now() + delay;
        current.older_retry_at = Some(retry_at);
        let conversation_id = current.selection.conversation_id().to_owned();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                if this.is_detached() {
                    return;
                }
                let Some(current) = this.current.as_mut() else {
                    return;
                };
                if current.selection.conversation_id() == conversation_id
                    && current.older_retry_at == Some(retry_at)
                {
                    current.older_retry_at = None;
                    // After an empty page only while the loader row shows: rendering it asks again.
                    if current.older_empty_rounds == 0 || this.loader_in_view(cx) {
                        this.request_older(cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Keeps the loader row and tries again later.
    fn fail_older(&mut self, error: String, cx: &mut Context<Self>) {
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let delay = older_retry_delay(current.older_failures);
        current.older_failures += 1;
        self.app
            .read(cx)
            .diagnostics
            .record(format!("chat: older page failed: {error}"));
        if current.older_failures == 1 {
            let notice = format!("{}: {error}", tr("conversation.older_failed"));
            self.older_failed_notice = Some(notice.clone());
            self.notice = Some(notice);
        }
        self.schedule_older(delay, cx);
    }

    /// Resumes paging over empty pages that stopped after `MAX_EMPTY_OLDER_ROUNDS`.
    pub(super) fn resume_older(&mut self, cx: &mut Context<Self>) {
        if let Some(current) = self.current.as_mut()
            && current.older_empty_rounds >= MAX_EMPTY_OLDER_ROUNDS
        {
            current.older_empty_rounds = 0;
            cx.notify();
        }
    }

    fn loader_in_view(&self, cx: &App) -> bool {
        self.scroller.read(cx).top_item() == 0
            && matches!(self.rows.borrow().first(), Some(Row::LoadOlder))
    }

    /// Keeps the first message in place when older rows arrive while the loader row is on top.
    fn anchor_older(&mut self, cx: &App) {
        if self.scroller.read(cx).top_item() > 0 {
            return;
        }
        self.older_anchor = self
            .rows
            .borrow()
            .iter()
            .find(|row| matches!(row, Row::Message(_) | Row::Post(_)))
            .map(|row| row.key().to_owned());
    }
}

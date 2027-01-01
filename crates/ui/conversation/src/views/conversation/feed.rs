use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    message_scroller::MessageScrollerState,
    v_flex,
};
use gpui_kit::*;

use crate::app_state::Selection;
use crate::chat_settings_actions::ChannelPostOrder;
use crate::sidebar_model::{ChannelKind, channel_kind_of};

use super::channel_lock::lock_notice;
use super::{ConversationView, ViewMode};
use crate::i18n::tr;
use crate::notice::short_error;
use crate::rows::Row;
use crate::runtime;
use crate::views::channel_tabs::ChannelPane;
use crate::views::composer::{Composer, ComposerEvent, ReplyPreview};
use crate::views::post_card::{PostAction, post_in_channel_card};

const FEED_CARD_TOP: f32 = 12.;

/// The conversation and the root message of a post.
pub(super) type PostKey = (String, String);

/// Each post has its own, so text and files begun below one never move to another.
pub(super) struct ReplyEditor {
    pub(super) composer: Entity<Composer>,
    _subscription: Subscription,
}

pub(super) struct FeedStash {
    scroller: Entity<MessageScrollerState>,
    rows: Rc<RefCell<Vec<Row>>>,
    near_top: bool,
}

pub(super) fn subject_input(
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(crate::i18n::tr(crate::views::composer::SUBJECT_PLACEHOLDER))
    })
}

impl ConversationView {
    pub(super) fn in_feed(&self) -> bool {
        !self.draft_active
            && self
                .current
                .as_ref()
                .is_some_and(|current| current.mode == ViewMode::ThreadList)
    }

    pub(super) fn channel_kind(&self, cx: &App) -> ChannelKind {
        match self.current.as_ref().map(|current| &current.selection) {
            Some(Selection::Channel(channel_id)) => {
                channel_kind_of(&self.app.read(cx).sidebar, channel_id)
            }
            _ => ChannelKind::Posts,
        }
    }

    pub(super) fn feed_shape(&self, cx: &App) -> (ChannelKind, ChannelPostOrder) {
        (self.channel_kind(cx), self.channel_post_order(cx))
    }

    /// Cards and bubbles are different rows, and the order moves the composer and the loader: a
    /// feed built for another layout or order is built again from the start.
    pub(super) fn rebuild_for_feed_shape(&mut self, cx: &mut Context<Self>) {
        if self.feed_shape(cx) == self.last_feed_shape {
            self.rebuild_in_background(cx);
            return;
        }
        self.feed_stash = None;
        if self.in_feed() {
            self.rebuild(true, cx);
        } else {
            self.rebuild_in_background(cx);
        }
    }

    /// A Threads channel reads like a chat, the newest at the bottom, whatever the setting says.
    pub(super) fn channel_post_order(&self, cx: &App) -> ChannelPostOrder {
        match self.channel_kind(cx) {
            ChannelKind::Threads => ChannelPostOrder::OldestFirst,
            ChannelKind::Posts => self.app.read(cx).channel_post_order,
        }
    }

    pub(super) fn feed_newest_first(&self, cx: &App) -> bool {
        self.in_feed() && self.channel_post_order(cx) == ChannelPostOrder::NewestFirst
    }

    pub fn start_channel_post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_feed() {
            self.open_new_post(window, cx);
        }
    }

    pub(super) fn open_new_post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mark_new_post_open(cx);
        self.composer.update(cx, |composer, cx| {
            composer.sync_subject_placeholder(window, cx);
            composer.focus(window, cx)
        });
    }

    pub(super) fn open_new_announcement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Teams has no announcements in a Threads channel.
        if self.chat_composer(cx) {
            return;
        }
        self.mark_new_post_open(cx);
        self.composer
            .update(cx, |composer, cx| composer.begin_announcement(window, cx));
    }

    /// A Threads channel has no post card: its composer is the chat composer, with a subject line
    /// under the format bar, and no announcement.
    pub(super) fn chat_composer(&self, cx: &App) -> bool {
        self.in_feed() && self.channel_kind(cx) == ChannelKind::Threads
    }

    /// Gives the composer its subject line in a Threads channel and takes it away elsewhere.
    pub(super) fn sync_chat_subject(&mut self, cx: &mut Context<Self>) {
        let chat = self.chat_composer(cx);
        let subject = chat.then(|| self.subject.clone());
        self.composer.update(cx, |composer, cx| {
            if chat {
                // A card that was open when the channel became a Threads channel goes away.
                composer.set_post_layout(None, cx);
            }
            composer.set_chat_subject(subject, cx)
        });
        if chat && self.new_post_open {
            self.new_post_open = false;
        }
    }

    fn mark_new_post_open(&mut self, cx: &mut Context<Self>) {
        if self.chat_composer(cx) {
            // No card to open: a post layout left by a draft would turn it into one.
            self.composer
                .update(cx, |composer, cx| composer.set_post_layout(None, cx));
            self.sync_chat_subject(cx);
            cx.notify();
            return;
        }
        self.new_post_open = true;
        let subject = self.subject.clone();
        self.composer.update(cx, |composer, cx| {
            composer.set_post_layout(Some(subject), cx)
        });
        cx.notify();
    }

    pub(super) fn restore_new_post(
        &mut self,
        subject: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.in_feed() {
            return;
        }
        self.restore_subject(subject.as_deref(), window, cx);
        self.mark_new_post_open(cx);
        self.composer.update(cx, |composer, cx| {
            composer.sync_subject_placeholder(window, cx)
        });
    }

    pub(super) fn close_new_post(&mut self, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.set_post_layout(None, cx));
        if self.new_post_open {
            self.new_post_open = false;
            cx.notify();
        }
    }

    /// Closes the card after an edit, once the draft that waited behind it is back. An announcement
    /// keeps the card, which holds its headline.
    pub(super) fn close_edited_post(&mut self, cx: &mut Context<Self>) {
        if !self.composer.read(cx).has_announcement() {
            self.close_new_post(cx);
        }
    }

    pub(super) fn take_subject(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let subject = self.subject.read(cx).value().trim().to_owned();
        self.subject
            .update(cx, |input, cx| input.set_value("", window, cx));
        (!subject.is_empty()).then_some(subject)
    }

    pub(super) fn restore_subject(
        &mut self,
        subject: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subject = subject.unwrap_or_default().to_owned();
        self.subject
            .update(cx, |input, cx| input.set_value(subject, window, cx));
        self.composer.update(cx, |composer, cx| {
            composer.sync_subject_placeholder(window, cx)
        });
    }

    pub(super) fn has_subject(&self, cx: &App) -> bool {
        !self.subject.read(cx).value().trim().is_empty()
    }

    pub(super) fn on_subject_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { .. } => self
                .composer
                .update(cx, |composer, cx| composer.focus(window, cx)),
            InputEvent::Change => self.composer.update(cx, |composer, cx| {
                #[cfg(target_os = "macos")]
                composer.apply_macos_subject_typing_aid(window, cx);
                composer.schedule_draft_save(cx);
                composer.keep_failed_edit(cx);
            }),
            _ => {}
        }
    }

    fn new_reply_editor(
        &mut self,
        (conversation_id, _): &PostKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ReplyEditor {
        let composer = cx.new(|cx| {
            let mut composer = Composer::new(self.app.clone(), window, cx).inline();
            composer.set_message_look(crate::views::message_row::preview_row);
            composer.set_conversation(conversation_id, window, cx);
            composer.set_placeholder(|| tr("composer.reply_in_thread"), window, cx);
            composer
        });
        ReplyEditor {
            _subscription: cx.subscribe_in(&composer, window, Self::on_reply_event),
            composer,
        }
    }

    pub(super) fn reply_composer(&self) -> Option<&Entity<Composer>> {
        Some(&self.reply_editor.as_ref()?.1.composer)
    }

    pub(super) fn reply_root(&self) -> Option<&String> {
        let ((_, root_id), _) = self.reply_editor.as_ref()?;
        Some(root_id)
    }

    pub(super) fn has_kept_reply(&self, root_id: &str) -> bool {
        self.post_key(root_id)
            .is_some_and(|key| self.kept_replies.contains_key(&key))
    }

    fn post_key(&self, root_id: &str) -> Option<PostKey> {
        Some((self.conversation_id()?, root_id.to_owned()))
    }

    fn keep_reply_editor_in_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root_id) = self.reply_root().cloned() else {
            return;
        };
        if !self.in_feed() {
            return;
        }
        let view = cx.entity().downgrade();
        window.on_next_frame(move |_, cx| {
            view.update(cx, |this, cx| {
                let index = this
                    .rows
                    .borrow()
                    .iter()
                    .position(|row| row.key() == root_id);
                if let Some(index) = index {
                    this.scroller
                        .update(cx, |scroller, cx| scroller.reveal_item_bottom(index, cx));
                }
            })
            .ok();
        });
    }

    pub(super) fn open_reply_editor(
        &mut self,
        root_id: String,
        quote: Option<ReplyPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.channel_kind(cx) == ChannelKind::Threads {
            self.open_thread(root_id, window, cx);
            // The quote belongs to the thread, so it goes in the composer of the pane.
            if let Some(quote) = quote
                && let Some(pane) = self.thread_pane.as_ref().map(|pane| pane.view.clone())
            {
                pane.update(cx, |pane, cx| {
                    let added = pane.composer.update(cx, |composer, cx| {
                        if composer.is_editing() {
                            composer.leave_edit(window, cx);
                        }
                        composer.add_reply(quote, cx)
                    });
                    pane.note_added_reply(added, cx);
                });
            }
            return;
        }
        let Some(key) = self.post_key(&root_id) else {
            return;
        };
        let newly_opened = self.reply_root() != Some(&root_id);
        if newly_opened {
            self.close_reply_editor(cx);
            let editor = match self.kept_replies.remove(&key) {
                Some(kept) => kept,
                None => self.new_reply_editor(&key, window, cx),
            };
            self.reply_editor = Some((key, editor));
        }
        if let Some(composer) = self.reply_composer().cloned() {
            let added = composer.update(cx, |composer, cx| {
                let added = match quote {
                    Some(quote) => composer.add_reply(quote, cx),
                    None => {
                        if !newly_opened {
                            composer.retain_replies(|_| false, cx);
                        }
                        true
                    }
                };
                composer.focus(window, cx);
                added
            });
            self.note_added_reply(added, cx);
        }
        self.remeasure_post(root_id, cx);
    }

    /// Keeps what was begun, with its files, until the reply to this post is opened again.
    pub(super) fn close_reply_editor(&mut self, cx: &mut Context<Self>) {
        let Some((key, editor)) = self.reply_editor.take() else {
            return;
        };
        let root_id = key.1.clone();
        editor
            .composer
            .update(cx, |composer, _| composer.close_popup());
        if !editor.composer.read(cx).is_empty(cx) {
            self.kept_replies.insert(key, editor);
        }
        self.remeasure_post(root_id, cx);
    }

    /// After its reply is on its way. The user may have opened another post meanwhile, and what they
    /// wrote since then stays.
    pub(super) fn end_reply_editor(&mut self, composer: &Entity<Composer>, cx: &mut Context<Self>) {
        if self.reply_composer() == Some(composer) {
            self.close_reply_editor(cx);
        } else if composer.read(cx).is_empty(cx) {
            self.kept_replies
                .retain(|_, editor| editor.composer != *composer);
        }
    }

    /// Unlike a reply the user closed, this one shows again with its channel's posts.
    pub(super) fn leave_reply_editor(&mut self, cx: &mut Context<Self>) {
        if let Some(((conversation_id, root_id), _)) = &self.reply_editor {
            self.left_replies
                .insert(conversation_id.clone(), root_id.clone());
            self.close_reply_editor(cx);
        }
    }

    pub(super) fn return_to_reply_editor(&mut self, cx: &mut Context<Self>) {
        if !self.in_feed() {
            return;
        }
        let left = self
            .conversation_id()
            .and_then(|conversation_id| self.left_replies.remove_entry(&conversation_id));
        if let Some(key) = left
            && let Some(editor) = self.kept_replies.remove(&key)
        {
            let root_id = key.1.clone();
            self.reply_editor = Some((key, editor));
            self.remeasure_post(root_id, cx);
        }
    }

    pub(super) fn remeasure_post(&mut self, root_id: String, cx: &mut Context<Self>) {
        let index = self
            .rows
            .borrow()
            .iter()
            .position(|row| matches!(row, Row::Post(post) if post.root.key == root_id));
        if let Some(index) = index {
            self.scroller.update(cx, |scroller, cx| {
                scroller.remeasure_items(index..index + 1, cx)
            });
        }
        cx.notify();
    }

    fn on_reply_event(
        &mut self,
        composer: &Entity<Composer>,
        event: &ComposerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A kept reply still changes when its upload ends: nobody is typing in this chat then.
        if self.reply_composer() != Some(composer) {
            return;
        }
        self.report_composer_activity(event, cx);
        match event {
            ComposerEvent::Submit(outgoing) => {
                let Some(root_id) = self.reply_root().cloned() else {
                    return;
                };
                self.close_reply_editor(cx);
                self.send_in_thread(root_id, (**outgoing).clone(), window, cx);
            }
            ComposerEvent::Typing => {
                let root_id = self.reply_root().cloned();
                self.send_typing_in(root_id, cx);
            }
            ComposerEvent::Edited => self.keep_reply_editor_in_view(window, cx),
            ComposerEvent::Schedule { outgoing, send_at } => {
                let Some(root_id) = self.reply_root().cloned() else {
                    return;
                };
                self.schedule_in_thread(
                    root_id,
                    (**outgoing).clone(),
                    *send_at,
                    composer.clone(),
                    window,
                    cx,
                );
            }
            ComposerEvent::EditLast
            | ComposerEvent::FocusMessages
            | ComposerEvent::ClosePost
            | ComposerEvent::RestorePost(_)
            | ComposerEvent::ShowParticipants => {}
        }
    }

    pub(super) fn stop_reply_typing(&mut self, cx: &mut Context<Self>) {
        let Some(composer) = self.reply_composer().cloned() else {
            return;
        };
        composer.update(cx, |composer, _| composer.stop_typing());
    }

    pub(super) fn show_main_composer(&mut self, cx: &mut Context<Self>) {
        if self.in_feed() {
            self.mark_new_post_open(cx);
        }
    }

    pub(super) fn render_new_post(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.in_feed() || self.pane != ChannelPane::Posts {
            return None;
        }
        let proposal_card = self
            .render_proposal_card(false, window, cx)
            .map(|card| div().w_full().pt(px(FEED_CARD_TOP)).child(card));
        if self.chat_composer(cx) {
            return Some(
                v_flex()
                    .w_full()
                    .flex_none()
                    .children(proposal_card)
                    .child(div().w_full().pt(px(12.)).child(self.composer_or_lock(cx)))
                    .into_any_element(),
            );
        }
        if let Some(lock) = self.write_lock(cx) {
            return Some(
                v_flex()
                    .w_full()
                    .flex_none()
                    .children(proposal_card)
                    .child(div().px(px(20.)).py(px(12.)).child(lock_notice(lock)))
                    .into_any_element(),
            );
        }
        if !self.new_post_open {
            let view = cx.entity().downgrade();
            let announce_view = view.clone();
            let open: PostAction = Box::new(move |window, cx| {
                view.update(cx, |this, cx| this.open_new_post(window, cx))
                    .ok();
            });
            let announce: PostAction = Box::new(move |window, cx| {
                announce_view
                    .update(cx, |this, cx| this.open_new_announcement(window, cx))
                    .ok();
            });
            return Some(
                v_flex()
                    .w_full()
                    .flex_none()
                    .children(proposal_card)
                    .child(div().w_full().flex_none().px(px(20.)).py(px(12.)).child(
                        post_in_channel_card(&self.app.read(cx).directory, open, announce),
                    ))
                    .into_any_element(),
            );
        }
        let composer = self.composer.read(cx);
        let editing = composer.is_editing() && !composer.is_editing_post();
        let cancel = editing.then(|| {
            h_flex()
                .w_full()
                .px(px(20.))
                .pb(px(12.))
                .justify_end()
                .child(
                    Button::new("cancel-new-post")
                        .ghost()
                        .compact()
                        .label(tr("common.cancel"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.cancel_new_post(window, cx)),
                        ),
                )
        });
        Some(
            v_flex()
                .w_full()
                .flex_none()
                .children(proposal_card)
                .child(div().w_full().pt(px(12.)).child(self.composer.clone()))
                .children(cancel)
                .into_any_element(),
        )
    }

    pub(super) fn cancel_new_post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let editing = self.composer.read(cx).is_editing();
        if editing {
            self.composer
                .update(cx, |composer, cx| composer.cancel_edit(window, cx));
            self.close_edited_post(cx);
        } else {
            self.close_new_post(cx);
        }
    }

    pub(super) fn on_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.escape_access_panel(window, cx) {
            return true;
        }
        if self.escape_new_folder(window, cx) {
            return true;
        }
        if self.reply_editor.is_some() {
            self.close_reply_editor(cx);
            return true;
        }
        if self.in_pane {
            cx.emit(super::thread_pane::PaneEvent::Close);
            return true;
        }
        if self.new_post_open && self.in_feed() {
            self.cancel_new_post(window, cx);
            return true;
        }
        if self.thread_pane.is_some() {
            self.close_thread_pane(Some(window), cx);
            return true;
        }
        if matches!(
            self.current.as_ref().map(|current| &current.mode),
            Some(ViewMode::Thread(_))
        ) && !self.draft_active
            && self.pinned_thread.is_none()
        {
            self.back_to_threads(cx);
            return true;
        }
        false
    }

    pub(super) fn enter_thread_mode(&mut self, root_id: String, cx: &mut Context<Self>) {
        self.leave_reply_editor(cx);
        let Some(current) = self.current.as_mut() else {
            return;
        };
        if current.mode == ViewMode::ThreadList {
            let stash = FeedStash {
                scroller: self.scroller.clone(),
                rows: self.rows.clone(),
                near_top: self.feed_at_top,
            };
            self.feed_stash = Some(stash);
            self.scroller = cx.new(|cx| MessageScrollerState::new(0, cx));
            self.rows = Rc::new(RefCell::new(Vec::new()));
        }
        current.mode = ViewMode::Thread(root_id);
        current.pending_reply_jump = None;
        self.drop_find_of_other_post(cx);
        self.move_composer_soon(cx);
    }

    /// Takes the composer to the thread or feed on screen, so text typed for one place is never
    /// sent to another. Each place gets its own draft back.
    pub(super) fn move_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft_active {
            return;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let root = self.typing_root();
        if self
            .composer
            .read(cx)
            .is_in(&conversation_id, root.as_deref())
        {
            return;
        }
        self.leave_composer_place(&conversation_id, root.as_deref(), window, cx);
        self.close_new_post(cx);
        self.restore_subject(None, window, cx);
        self.composer.update(cx, |composer, cx| {
            composer.set_conversation_thread(&conversation_id, root.as_deref(), window, cx)
        });
        self.show_unfinished_post(cx);
        self.show_failed_edit(None, window, cx);
    }

    /// An unfinished post must not hide behind the closed card.
    pub(super) fn show_unfinished_post(&mut self, cx: &mut Context<Self>) {
        if self.in_feed() && self.composer.read(cx).has_live_content(cx) {
            self.mark_new_post_open(cx);
        }
    }

    /// Saves the draft of the place the box is leaving. The subject belongs to that draft, also
    /// when Escape closed the card, so this runs before the subject is cleared.
    pub(super) fn leave_composer_place(
        &mut self,
        next_conversation_id: &str,
        next_thread_root: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Back can leave a channel before the event that shows its post draft arrives.
        let restored = self
            .composer
            .update(cx, |composer, _| composer.take_restored_subject());
        if let Some(subject) = &restored {
            self.restore_subject(subject.as_deref(), window, cx);
        }
        let is_post = restored.is_some() || self.has_subject(cx);
        let subject = is_post.then(|| self.subject.clone());
        self.composer.update(cx, |composer, cx| {
            if subject.is_some() {
                composer.set_post_layout(subject, cx);
            }
            composer.leave_conversation(next_conversation_id, next_thread_root, cx)
        });
    }

    /// `move_composer` for callers without a window, such as a jump from a notification. It
    /// runs before the next input event.
    pub(super) fn move_composer_soon(&self, cx: &mut Context<Self>) {
        let (view, window) = (cx.entity().downgrade(), self.window_handle);
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    view.update(cx, |this, cx| this.move_composer(window, cx))
                        .ok();
                })
                .ok();
        });
    }

    pub(super) fn enter_feed_mode(&mut self) -> bool {
        let Some(current) = self.current.as_mut() else {
            return false;
        };
        current.mode = ViewMode::ThreadList;
        current.pending_reply_jump = None;
        match self.feed_stash.take() {
            Some(stash) => {
                self.scroller = stash.scroller;
                self.rows = stash.rows;
                self.feed_at_top = stash.near_top;
                true
            }
            None => false,
        }
    }

    pub(super) fn open_thread(
        &mut self,
        root_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_typing(cx);
        self.stop_reply_typing(cx);
        if self.in_chat() || self.in_feed() && self.channel_kind(cx) == ChannelKind::Threads {
            // The thread opens beside the posts, in a view with a composer of its own. An edit
            // still open in the channel composer must not be sent by mistake meanwhile.
            self.composer.update(cx, |composer, cx| {
                if composer.is_editing() {
                    composer.leave_edit(window, cx);
                }
            });
            self.open_thread_pane(root_id, false, window, cx);
            return;
        }
        self.enter_thread_mode(root_id.clone(), cx);
        self.move_composer(window, cx);
        self.reload_pending(cx);
        self.rebuild(true, cx);
        self.refresh_thread(root_id, cx);
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
    }

    /// Root post of the channel conversation on screen.
    pub fn open_thread_root(&self) -> Option<String> {
        self.pane_root()
            .map(str::to_owned)
            .or_else(|| self.mode_thread_root())
    }

    /// The thread that fills the whole view, not the one in the pane.
    pub(super) fn mode_thread_root(&self) -> Option<String> {
        match &self.current.as_ref()?.mode {
            ViewMode::Thread(root_id) => Some(root_id.clone()),
            ViewMode::Flat | ViewMode::ThreadList => None,
        }
    }

    /// Reopens a thread of the last run. The channel stays on its posts when the thread is gone.
    pub fn restore_thread(
        &mut self,
        channel_id: &str,
        root_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.in_feed() || self.conversation_id().as_deref() != Some(channel_id) {
            return;
        }
        let ids = [root_id.to_owned()];
        let cached = self.app.read(cx).store.messages_by_id(channel_id, &ids);
        if !cached.is_ok_and(|found| found.contains_key(root_id)) {
            return;
        }
        self.open_thread(root_id.to_owned(), window, cx);
    }

    /// Shows the posts of the open channel, or one of its threads, for Back and Forward.
    pub fn show_thread(
        &mut self,
        channel_id: &str,
        root_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.open_thread_root();
        if self.conversation_id().as_deref() != Some(channel_id) || open.as_deref() == root_id {
            return;
        }
        if open.is_some() {
            if self.pane_root().is_some() {
                // Going on to another thread keeps the pane's place; going back to the posts closes it.
                if root_id.is_some() {
                    self.leave_thread_pane(cx);
                } else {
                    self.close_thread_pane(Some(window), cx);
                }
            } else {
                self.back_to_threads(cx);
            }
        }
        // A thread opened offline may have only replies cached: any message of it will do.
        let Some(root_id) = root_id else { return };
        let cached = self.app.read(cx).store.thread_messages(channel_id, root_id);
        if self.in_feed() && cached.is_ok_and(|messages| !messages.is_empty()) {
            self.open_thread(root_id.to_owned(), window, cx);
        }
    }

    pub(super) fn back_to_threads(&mut self, cx: &mut Context<Self>) {
        self.stop_typing(cx);
        let restored = self.enter_feed_mode();
        self.drop_find_of_other_post(cx);
        self.move_composer_soon(cx);
        self.reload_pending(cx);
        self.rebuild(!restored, cx);
        self.return_to_reply_editor(cx);
    }

    pub(super) fn refresh_thread(&mut self, root_id: String, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        if state.mode.demo || state.mode.read_only {
            return;
        }
        let (Some(engine), Some(conversation_id)) = (state.engine.clone(), self.conversation_id())
        else {
            return;
        };
        let receiver = {
            let (conversation_id, root_id) = (conversation_id.clone(), root_id.clone());
            runtime::spawn(async move { engine.refresh_thread(&conversation_id, &root_id).await })
        };
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                this.finish_thread_refresh(&conversation_id, &root_id, result, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_thread_refresh(
        &mut self,
        conversation_id: &str,
        root_id: &str,
        result: Result<
            teams_core::Result<teams_core::Delta>,
            tokio::sync::oneshot::error::RecvError,
        >,
        cx: &mut Context<Self>,
    ) {
        let still_open = self.current.as_ref().is_some_and(|current| {
            current.selection.conversation_id() == conversation_id
                && current.mode == ViewMode::Thread(root_id.to_owned())
        });
        if !still_open {
            return;
        }
        let failure = match result {
            Ok(Ok(_)) => None,
            Ok(Err(error)) => Some(short_error(&error)),
            Err(error) => Some(short_error(&error)),
        };
        if let Some(failure) = failure {
            self.notice = Some(crate::i18n::tr_with(
                "conversation.notice.load_replies_failed",
                &[("error", &failure)],
            ));
        }
        self.rebuild(false, cx);
        if let Some(reply_id) = self.current.as_mut().and_then(|current| {
            // Overlapping refreshes may finish before the selected reply arrives.
            current.pending_reply_jump.take_if(|id| {
                self.rows
                    .borrow()
                    .iter()
                    .any(|row| row.key() == id.as_str())
            })
        }) {
            self.reveal_row(reply_id.clone(), reply_id, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::{MessageRecord, Store};

    use super::ConversationView;
    use crate::app_state::{AppState, MessageJump, Selection};

    #[gpui_kit::test]
    fn channel_search_reveals_the_reply_when_the_thread_arrives(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let channel = "19:reviews@thread.tacv2";
        let root = MessageRecord {
            conversation_id: channel.into(),
            message_id: "root".into(),
            body_html: "<p>Review</p>".into(),
            created_at: chrono::Utc::now(),
            ..Default::default()
        };
        let reply = |id: &str| MessageRecord {
            message_id: id.into(),
            reply_to_id: Some(root.message_id.clone()),
            body_html: "<p>Reply</p>".into(),
            created_at: root.created_at + chrono::Duration::minutes(1),
            ..root.clone()
        };
        let (app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Default::default());
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (app, view)
        });
        cx.run_until_parked();
        let jump = |id: &str| MessageJump {
            selection: Selection::Channel(channel.into()),
            message_id: id.into(),
            root_message_id: Some("root".into()),
        };

        // Offline, the reply may be the only cached message in its thread.
        store.upsert_messages(&[reply("cached")]).unwrap();
        app.update(cx, |state, cx| state.jump_to(jump("cached"), cx));
        view.update(cx, |view, cx| {
            assert_eq!(view.open_thread_root().as_deref(), Some("root"));
            assert_eq!(view.highlighted_key(), Some("cached"));
            view.back_to_threads(cx);
        });

        // A search pick while the post is loading must survive the post's completion.
        view.update(cx, |view, cx| view.show_loading_post("root".into(), cx));
        app.update(cx, |state, cx| state.jump_to(jump("first"), cx));
        store
            .upsert_messages(&[root.clone(), reply("first")])
            .unwrap();
        view.update(cx, |view, cx| {
            let post = teams_core::OpenedPost {
                record: root.clone(),
                replies_loaded: true,
            };
            view.finish_loading_post(channel, "root", Ok(Ok(Some(post))), cx);
            assert_eq!(view.highlighted_key(), Some("first"));
            view.back_to_threads(cx);
        });

        // A post the user left while it was loading must not get the keyboard later.
        view.update(cx, |view, cx| {
            view.opened_by_user = Some("root".into());
            view.show_loading_post("root".into(), cx);
            view.back_to_threads(cx);
            let post = teams_core::OpenedPost {
                record: root.clone(),
                replies_loaded: true,
            };
            view.finish_loading_post(channel, "root", Ok(Ok(Some(post))), cx);
            assert_eq!(view.opened_by_user, None);
        });

        // Once the root is cached, the missing reply arrives in the thread refresh instead.
        app.update(cx, |state, cx| state.jump_to(jump("second"), cx));
        view.update(cx, |view, cx| {
            assert_eq!(view.open_thread_root().as_deref(), Some("root"));
            view.finish_thread_refresh(
                channel,
                "root",
                Ok(Err(teams_core::Error::Io(std::io::Error::other("offline")))),
                cx,
            );
            view.finish_thread_refresh(channel, "root", Ok(Ok(teams_core::Delta::default())), cx);
            store.upsert_messages(&[reply("second")]).unwrap();
            view.finish_thread_refresh(channel, "root", Ok(Ok(teams_core::Delta::default())), cx);
            assert_eq!(view.highlighted_key(), Some("second"));
        });

        // A newer pick supersedes the missing reply even in the same thread.
        app.update(cx, |state, cx| state.jump_to(jump("late"), cx));
        app.update(cx, |state, cx| state.jump_to(jump("first"), cx));
        view.update(cx, |view, cx| {
            store.upsert_messages(&[reply("late")]).unwrap();
            view.finish_thread_refresh(channel, "root", Ok(Ok(teams_core::Delta::default())), cx);
            assert_eq!(view.highlighted_key(), Some("first"));
        });
    }

    #[gpui_kit::test]
    fn picking_the_open_channel_again_leaves_the_post(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let channel = "19:reviews@thread.tacv2";
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: channel.into(),
                message_id: "root".into(),
                body_html: "<p>Review</p>".into(),
                created_at: chrono::Utc::now(),
                ..Default::default()
            }])
            .unwrap();
        let (app, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Default::default());
                state.selection = Some(Selection::Channel(channel.into()));
                state
            });
            let shared = app.clone();
            let (_, view) = gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(shared, window, cx))
            })
            .unwrap();
            (app, view)
        });
        cx.run_until_parked();
        let open_post = |cx: &mut TestAppContext| {
            app.update(cx, |state, cx| {
                state.jump_to(
                    MessageJump {
                        selection: Selection::Channel(channel.into()),
                        message_id: "root".into(),
                        root_message_id: Some("root".into()),
                    },
                    cx,
                )
            });
            cx.run_until_parked();
            view.read_with(cx, |view, _| {
                assert_eq!(view.open_thread_root().as_deref(), Some("root"));
            });
        };

        open_post(cx);
        app.update(cx, |state, cx| {
            state.select_channel_from_sidebar(channel, cx)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.open_thread_root(), None));

        // A post that is still opening stays closed.
        app.update(cx, |state, cx| {
            state.jump_to(
                MessageJump {
                    selection: Selection::Channel(channel.into()),
                    message_id: "root".into(),
                    root_message_id: Some("root".into()),
                },
                cx,
            );
            state.select_channel_from_sidebar(channel, cx);
            assert!(state.pending_jump.is_none());
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| assert_eq!(view.open_thread_root(), None));

        // Picking another channel's row does not touch this post.
        open_post(cx);
        app.update(cx, |_, cx| {
            cx.emit(crate::app_state::AppEvent::ChannelPicked("19:other".into()))
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.open_thread_root().as_deref(), Some("root"));
        });
    }
}

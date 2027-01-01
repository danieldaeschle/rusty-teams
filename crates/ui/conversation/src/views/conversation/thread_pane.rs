//! The thread pane of a Threads channel: a second conversation view, pinned to one thread, beside the channel.

use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ConversationView;
use super::feed::PostKey;
use crate::app_state::Selection;
use crate::i18n::tr;
use crate::post_follow::follow_label;
use crate::rows::{Row, reply_excerpt};
use crate::sidebar_model::ChannelKind;
use crate::theme;
use crate::views::composer::Composer;
use crate::views::widgets::{icon, symbol};

pub const THREAD_PANE_SEND_TO_TAG: &str = "thread-pane/send-to";
pub const THREAD_PANE_FOLLOW_TAG: &str = "thread-pane/follow";
pub const THREAD_PANE_TAG: &str = "shell/islands/main/thread-pane";
pub(super) const PANE_HEADER_DIVIDER: &str = "shell/islands/main/thread-pane/header-divider";
pub const THREAD_PANE_HANDLE_TAG: &str = "shell/islands/main/thread-pane/handle";
pub const THREAD_PANE_WIDTH: f32 = 360.;
pub const THREAD_PANE_MIN_WIDTH: f32 = 280.;
/// Narrower than the pane plus this, the pane covers the posts instead of squeezing them.
pub(super) const MIN_TIMELINE_WIDTH: f32 = 360.;
/// The grip on the pane's left edge, wider than the line it draws.
const HANDLE_WIDTH: f32 = 8.;
const META_THREAD_PANE_WIDTH: &str = "ui.thread_pane_width";
/// The thread that was open in a channel, per channel, so the channel opens on it again.
fn open_thread_key(channel_id: &str) -> String {
    format!("ui.thread_pane.{channel_id}")
}

/// A drag of the pane's left edge in progress.
pub(super) struct PaneResize;

/// The width the pane may have when the posts and the pane share `row_width`: all of it but
/// the room the posts keep. There is no other limit, so a big window gives a wide pane.
pub(super) fn fit_pane_width(wanted: f32, row_width: f32) -> f32 {
    let widest = (row_width - MIN_TIMELINE_WIDTH).max(THREAD_PANE_MIN_WIDTH);
    wanted.round().clamp(THREAD_PANE_MIN_WIDTH, widest)
}

/// The width the user chose last time, or the default.
pub(super) fn stored_pane_width(store: &store::Store) -> f32 {
    store
        .meta(META_THREAD_PANE_WIDTH)
        .ok()
        .flatten()
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|width| width.is_finite())
        .map_or(THREAD_PANE_WIDTH, |width| width.max(THREAD_PANE_MIN_WIDTH))
}
const HEADER_HEIGHT: f32 = 48.;
const HEADER_PADDING: f32 = 16.;
const BUTTON_SIZE: f32 = 32.;
const SEND_TO_HEIGHT: f32 = 28.;
/// The padding of the button, so that its text starts where the plain text does.
const SEND_TO_INSET: f32 = 4.;

fn send_to_label(share: bool, in_channel: bool) -> &'static str {
    match (share, in_channel) {
        (true, true) => "conversation.thread_pane.send_to_both_channel",
        (true, false) => "conversation.thread_pane.send_to_both",
        (false, _) => "conversation.thread_pane.send_to",
    }
}

/// What the pane view tells the channel view that hosts it.
pub enum PaneEvent {
    Close,
}

impl EventEmitter<PaneEvent> for ConversationView {}

pub(super) struct ThreadPane {
    pub(super) root_id: String,
    pub(super) view: Entity<ConversationView>,
    _subscription: Subscription,
}

impl ConversationView {
    /// A view of one thread of a channel or chat, for the pane beside it.
    fn for_thread_pane(
        app: Entity<crate::app_state::AppState>,
        selection: Selection,
        root_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::build(app, Some(selection), Some(root_id), window, cx);
        view.in_pane = true;
        view.composer.update(cx, |composer, cx| {
            composer.set_placeholder(|| tr("composer.reply_in_thread"), window, cx)
        });
        view
    }

    /// Root post of the thread the pane shows.
    pub(super) fn pane_root(&self) -> Option<&str> {
        self.thread_pane.as_ref().map(|pane| pane.root_id.as_str())
    }

    /// `restoring`: the channel is only reopening on its last thread, which must not take the
    /// focus or close a panel the user has open.
    pub(super) fn open_thread_pane(
        &mut self,
        root_id: String,
        restoring: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(channel_id) = self.conversation_id() else {
            return;
        };
        if self.pane_root() == Some(root_id.as_str()) {
            if let Some(pane) = &self.thread_pane
                && !restoring
            {
                pane.view
                    .update(cx, |view, cx| view.focus_composer(window, cx));
            }
            return;
        }
        self.close_thread_pane(None, cx);
        // One pane at a time on the right.
        self.channel_details_open = false;
        self.find_panel = None;
        self.find_subscription = None;
        self.close_copilot();
        let focused = window.focused(cx);
        let key = (channel_id, root_id);
        let pane = match self.kept_panes.remove(&key) {
            Some(kept) => {
                kept.view
                    .update(cx, |view, cx| view.set_covered(self.covered, cx));
                kept
            }
            None => self.new_thread_pane(key, window, cx),
        };
        if !restoring {
            pane.view
                .update(cx, |view, cx| view.focus_composer(window, cx));
        } else if let Some(focused) = focused {
            // A new view focuses its composer.
            window.focus(&focused, cx);
        } else {
            window.blur(cx);
        }
        self.remember_open_thread(Some(&pane.root_id), cx);
        self.note_thread_seen(&pane.root_id, cx);
        self.thread_pane = Some(pane);
        cx.notify();
    }

    fn new_thread_pane(
        &self,
        (channel_id, root_id): PostKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ThreadPane {
        let app = self.app.clone();
        let selection = match self.in_chat() {
            true => Selection::Chat(channel_id),
            false => Selection::Channel(channel_id),
        };
        let view = cx.new(|cx| Self::for_thread_pane(app, selection, root_id.clone(), window, cx));
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &PaneEvent, window, cx| match event {
                PaneEvent::Close => this.close_thread_pane(Some(window), cx),
            },
        );
        ThreadPane {
            root_id,
            view,
            _subscription: subscription,
        }
    }

    /// The user is done with the thread: the channel will not open on it again.
    pub(super) fn close_thread_pane(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.leave_thread_pane(cx) {
            self.remember_open_thread(None, cx);
        }
        if let Some(window) = window {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Takes the pane away, as when another channel opens, and keeps what was typed in it,
    /// which comes back when the thread is opened again. The channel still opens on it.
    pub(super) fn leave_thread_pane(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(pane) = self.thread_pane.take() else {
            return false;
        };
        // What arrived while it was open was read in it.
        self.note_thread_seen(&pane.root_id, cx);
        pane.view.update(cx, |view, cx| {
            view.save_draft_now(cx);
            view.stop_typing(cx);
        });
        let composer = pane.view.read(cx).composer.clone();
        if composer.read(cx).has_unstored_content(cx)
            && let Some(channel_id) = self.conversation_id()
        {
            // Out of sight it must not count what arrives as read.
            pane.view.update(cx, |view, cx| view.set_covered(true, cx));
            self.kept_panes
                .insert((channel_id, pane.root_id.clone()), pane);
        }
        cx.notify();
        true
    }

    /// Takes "New" off a thread of a chat or a Threads channel, until the next reply. The rows can
    /// hold only a part of its replies, the pane shows all.
    fn note_thread_seen(&mut self, root_id: &str, cx: &App) {
        let in_threads_channel = self.channel_kind(cx) == ChannelKind::Threads;
        if !self.in_chat() && !in_threads_channel {
            return;
        }
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let chat_id = current.selection.conversation_id();
        let messages = self.app.read(cx).store.thread_messages(chat_id, root_id);
        if let Some(newest) = messages.ok().and_then(|messages| messages.last().cloned()) {
            let seen = current.threads_seen.entry(root_id.to_owned());
            seen.and_modify(|seen| *seen = newest.created_at.max(*seen))
                .or_insert(newest.created_at);
        }
        for row in self.rows.borrow_mut().iter_mut() {
            match row {
                Row::Message(message) if message.key == root_id => {
                    if let Some(thread) = message.thread.as_mut() {
                        thread.is_new = false;
                    }
                }
                Row::Post(post) if post.root.key == root_id => {
                    if let Some(summary) = post.summary.as_mut() {
                        summary.is_new = false;
                    }
                }
                _ => {}
            }
        }
    }

    /// "New" on the footer of a thread of a Threads channel: somebody else replied after what was
    /// read of the thread, or after its unread mark. Teams web shows nothing on the thread there;
    /// the chip is kept on purpose, in the look of a thread of a chat. A thread that is open, or
    /// was open since, is not new.
    pub(super) fn mark_new_thread_posts(
        &self,
        rows: &mut [Row],
        channel_read_until: Option<DateTime<Utc>>,
        cx: &App,
    ) {
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let channel_id = current.selection.conversation_id();
        let state = self.app.read(cx);
        for row in rows {
            let Row::Post(post) = row else {
                continue;
            };
            let key = post.root.key.as_str();
            if self.pane_root() == Some(key) {
                continue;
            }
            let Some(summary) = post.summary.as_mut() else {
                continue;
            };
            let stored = state.thread_state(channel_id, key);
            let seen_here = current.threads_seen.get(key).copied();
            // An unread mark of Teams (a reply marked unread, also one of my own) is the word of
            // the server: every reply after it is unread, whoever wrote it.
            if let Some(mark) = stored
                .as_ref()
                .and_then(|stored| stored.unread_after)
                .filter(|mark| *mark > 0)
                .and_then(DateTime::from_timestamp_millis)
            {
                let read_until = seen_here.map_or(mark, |seen| seen.max(mark));
                summary.is_new = summary.last_reply_at.is_some_and(|at| at > read_until);
                continue;
            }
            let read_until = crate::rows::thread_read_until(stored.as_ref(), channel_read_until)
                .into_iter()
                .chain(seen_here)
                .max();
            if let Some(read_until) = read_until {
                summary.mark_new_after(read_until);
            }
        }
    }

    pub(super) fn mark_new_threads(&self, rows: &mut [Row], read_until: DateTime<Utc>) {
        let seen = self.current.as_ref().map(|current| &current.threads_seen);
        for row in rows {
            if let Row::Message(message) = row
                && let Some(thread) = message.thread.as_mut()
                && self.pane_root() != Some(message.key.as_str())
            {
                let seen = seen.and_then(|seen| seen.get(&message.key)).copied();
                thread.mark_new_after(seen.map_or(read_until, |seen| seen.max(read_until)));
            }
        }
    }

    fn remember_open_thread(&self, root_id: Option<&str>, cx: &App) {
        let Some(channel_id) = self.conversation_id() else {
            return;
        };
        let store = &self.app.read(cx).store;
        if let Err(error) = store.set_meta(&open_thread_key(&channel_id), root_id.unwrap_or("")) {
            log::warn!("open thread not saved: {error}");
        }
    }

    /// A channel opens on the thread that was open in it last time, if it is still there.
    pub(super) fn reopen_thread_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pinned
            || self.pinned_thread.is_some()
            || self.in_pane
            || self.thread_pane.is_some()
            || !self.in_feed()
            || self.channel_details_open
            || self.find_panel.is_some()
            || self.copilot_open()
            || self.channel_kind(cx) != ChannelKind::Threads
        {
            return;
        }
        let Some(channel_id) = self.conversation_id() else {
            return;
        };
        let store = self.app.read(cx).store.clone();
        let Some(root_id) = store
            .meta(&open_thread_key(&channel_id))
            .ok()
            .flatten()
            .filter(|root_id| !root_id.is_empty())
        else {
            return;
        };
        let ids = [root_id.clone()];
        let cached = store.messages_by_id(&channel_id, &ids);
        if cached.is_ok_and(|found| found.contains_key(&root_id)) {
            self.open_thread_pane(root_id, true, window, cx);
        }
    }

    /// The pane to the right of the channel's posts, with the grip on its left edge.
    pub(super) fn render_thread_pane(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.thread_pane.as_ref()?;
        // A width chosen in a bigger window gives way when this one has less room.
        let room = self.header_width(window, cx);
        // Without room for both, the pane takes all of it: messages beside it would be cut off.
        let overlays = room < THREAD_PANE_MIN_WIDTH + MIN_TIMELINE_WIDTH;
        let width = if overlays {
            room
        } else {
            fit_pane_width(self.thread_pane_width, room)
        };
        let view = cx.weak_entity();
        let grip = div()
            .id("thread-pane-handle")
            .debug_selector(|| THREAD_PANE_HANDLE_TAG.into())
            .group("thread-pane-handle")
            .w(px(HANDLE_WIDTH))
            .h_full()
            .flex_none()
            .flex()
            .justify_center()
            .cursor(CursorStyle::ResizeLeftRight)
            .child(
                div()
                    .w(px(1.))
                    .h_full()
                    .bg(theme::border())
                    .group_hover("thread-pane-handle", |line| {
                        line.w(px(2.)).bg(theme::accent())
                    }),
            )
            .on_click(move |event, _, cx| {
                if event.click_count() == 2 {
                    view.update(cx, |this, cx| {
                        this.set_pane_width(THREAD_PANE_WIDTH, true, cx)
                    })
                    .ok();
                }
            })
            .on_drag(PaneResize, |_, _, _, cx| cx.new(|_| EmptyView));
        Some(
            h_flex()
                .h_full()
                .flex_none()
                .when(overlays, |pane| {
                    super::laid_over_the_chat(pane).bg(theme::surface())
                })
                .when(!overlays, |pane| pane.child(grip))
                .child(
                    div()
                        .debug_selector(|| THREAD_PANE_TAG.into())
                        .flex()
                        .w(px(width))
                        .min_w_0()
                        .h_full()
                        .child(super::hosted_conversation(pane.view.clone(), cx)),
                )
                .into_any_element(),
        )
    }

    /// The pane follows the pointer; the width is kept when the button comes up.
    pub(super) fn drag_thread_pane(
        &mut self,
        event: &DragMoveEvent<PaneResize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The button came up where the view could not see it, so the drag is over.
        if event.event.pressed_button != Some(MouseButton::Left) {
            cx.stop_active_drag(window);
            self.end_pane_drag(cx);
            return;
        }
        // The pane ends the row it shares with the posts.
        let from_start = event.bounds.from_start(event.event.position.x);
        let wanted = f32::from(event.bounds.size.width - from_start) - HANDLE_WIDTH / 2.;
        let width = fit_pane_width(wanted, f32::from(event.bounds.size.width));
        self.set_pane_width(width, false, cx);
        self.pane_dragging = true;
    }

    pub(super) fn end_pane_drag(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.pane_dragging) {
            self.save_pane_width(cx);
        }
    }

    fn set_pane_width(&mut self, width: f32, save: bool, cx: &mut Context<Self>) {
        if self.thread_pane_width != width {
            self.thread_pane_width = width;
            cx.notify();
        }
        if save {
            self.save_pane_width(cx);
        }
    }

    fn save_pane_width(&self, cx: &App) {
        let value = self.thread_pane_width.to_string();
        if let Err(error) = self
            .app
            .read(cx)
            .store
            .set_meta(META_THREAD_PANE_WIDTH, &value)
        {
            log::warn!("thread pane width not saved: {error}");
        }
    }

    /// The composer of the thread in the pane: where a reply to that thread is written.
    pub(super) fn pane_composer(&self, cx: &App) -> Option<Entity<Composer>> {
        let pane = self.thread_pane.as_ref()?;
        Some(pane.view.read(cx).composer.clone())
    }

    /// A jump to a post or reply of a Threads channel shows the thread in the pane. The pane
    /// needs the window, which a jump does not have, so it opens a moment later.
    pub(super) fn jump_into_pane(
        &mut self,
        root_id: String,
        target_id: String,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            cx.with_window(this.entity_id(), |window, cx| {
                this.update(cx, |this, cx| {
                    this.open_thread_pane(root_id.clone(), true, window, cx);
                    if let Some(pane) = this.thread_pane.as_ref().map(|pane| pane.view.clone()) {
                        pane.update(cx, |pane, cx| {
                            pane.reveal_in_pane(root_id, target_id, refresh, cx)
                        });
                    }
                })
                .ok();
            });
        });
    }

    /// The thread of a message the user opened gets the keyboard once it shows, unless the user
    /// went on to another field while it loaded.
    pub(super) fn focus_opened_thread_soon(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            cx.with_window(this.entity_id(), |window, cx| {
                this.update(cx, |this, cx| {
                    let in_the_box = this.composer.read(cx).has_focus(window, cx);
                    let in_messages = this.message_cursor.list.has_focus(window);
                    if in_the_box || in_messages || this.focus_handle.is_focused(window) {
                        let thread_box = this.pane_composer(cx);
                        thread_box
                            .unwrap_or_else(|| this.composer.clone())
                            .update(cx, |composer, cx| composer.focus(window, cx));
                    }
                })
                .ok();
            });
        });
    }

    /// Scrolls the thread to the post a jump is after, or waits for the replies that bring it.
    fn reveal_in_pane(
        &mut self,
        root_id: String,
        target_id: String,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        let there = self.rows.borrow().iter().any(|row| row.key() == target_id);
        if there || self.is_deleted(&target_id, cx) {
            self.reveal_row(target_id.clone(), target_id, cx);
        } else if let Some(current) = self.current.as_mut() {
            current.pending_reply_jump = Some(target_id);
        }
        if refresh {
            self.refresh_thread(root_id, cx);
        }
    }

    /// Scrolls to the reply a jump waits for, once the thread's stored rows are there. Offline
    /// nothing else would.
    pub(super) fn reveal_pending_reply(&mut self, cx: &mut Context<Self>) {
        let rows = self.rows.clone();
        let target = self.current.as_mut().and_then(|current| {
            current
                .pending_reply_jump
                .take_if(|id| rows.borrow().iter().any(|row| row.key() == id.as_str()))
        });
        if let Some(target) = target {
            self.reveal_row(target.clone(), target, cx);
        }
    }

    /// Whether the closed pane of this thread is kept, with a file in its composer.
    pub(super) fn keeps_pane(&self, root_id: &str) -> bool {
        self.conversation_id()
            .is_some_and(|channel| self.kept_panes.contains_key(&(channel, root_id.to_owned())))
    }

    /// Whether the thread has anything besides its first post, counting a reply that is sending.
    fn pane_has_replies(&self) -> bool {
        self.rows
            .borrow()
            .iter()
            .filter(|row| matches!(row, Row::Message(_)))
            .count()
            > 1
    }

    /// Teams titles the pane with the start of the first post; a post nobody answered yet is a new thread.
    fn pane_title(&self, cx: &App) -> String {
        if !self.pane_has_replies() {
            // Until the thread has loaded, an answered post must not read as a new thread.
            let loading = self
                .current
                .as_ref()
                .is_none_or(|current| current.opening || current.sync.messages);
            let posts = self
                .rows
                .borrow()
                .iter()
                .filter(|row| matches!(row, Row::Message(_)))
                .count();
            if loading || posts == 0 {
                return String::new();
            }
            return tr("conversation.thread_pane.new");
        }
        let (Some(channel_id), Some(root_id)) = (self.conversation_id(), &self.pinned_thread)
        else {
            return String::new();
        };
        let ids = [root_id.clone()];
        let found = self
            .app
            .read(cx)
            .store
            .messages_by_id(&channel_id, &ids)
            .unwrap_or_default();
        found
            .get(root_id)
            .map(|root| match root.subject.as_deref().map(str::trim) {
                Some(subject) if !subject.is_empty() => subject.to_owned(),
                _ => reply_excerpt(root),
            })
            .unwrap_or_default()
    }

    pub(super) fn render_pane_header(&self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(HEADER_PADDING))
            .gap(px(8.))
            .items_center()
            .justify_between()
            // "Threads > Title", as in Teams: only the title gives way when the pane is narrow.
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .items_center()
                    .text_size(theme::text_label())
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::text_muted())
                            .child(tr("conversation.thread_pane.threads")),
                    )
                    .child(icon(IconName::ChevronRight, 12., theme::text_faint()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(self.pane_title(cx)),
                    ),
            )
            .children(self.render_pane_follow(cx))
            .child(
                Button::new("thread-pane-close")
                    .icon(IconName::X)
                    .ghost()
                    .size(px(BUTTON_SIZE))
                    .rounded(px(8.))
                    .tooltip(tr("conversation.thread_pane.close"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Close))),
            )
            .into_any_element()
    }

    /// The follow button of the header: nothing in a chat.
    fn render_pane_follow(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let followed = self.pane_follow(cx)?;
        let glyph = if followed {
            "unfollow_thread"
        } else {
            "follow_thread"
        };
        let label = follow_label(followed);
        Some(
            Button::new("thread-pane-follow")
                .debug_selector(|| THREAD_PANE_FOLLOW_TAG.into())
                .icon(symbol(glyph, 16., theme::text()))
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(label)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_pane_follow(cx)))
                .into_any_element(),
        )
    }

    /// Whether a reply can go to the chat or channel as well: in a chat with threads and in a
    /// Threads channel. Not while a reply is edited or being scheduled: Teams sends neither with it.
    fn can_share_in_main(&self, cx: &App) -> bool {
        let composer = self.composer.read(cx);
        (self.chat_has_threads(cx) || self.channel_kind(cx) == ChannelKind::Threads)
            && !composer.is_editing()
            && !composer.is_scheduling()
    }

    /// Whether Teams offers threads in this chat.
    pub(super) fn chat_has_threads(&self, cx: &App) -> bool {
        let Some(chat_id) = self.chat_id() else {
            return false;
        };
        let mut chats = self.app.read(cx).sidebar.chats.iter();
        chats.any(|chat| chat.id == chat_id && chat.threaded == Some(true))
    }

    /// Where a reply from the pane goes: a choice in a chat with threads and in a Threads channel,
    /// else text.
    pub(super) fn render_pane_send_to(&self, cx: &App) -> Option<AnyElement> {
        self.in_pane.then(|| {
            let choice = self.can_share_in_main(cx).then(|| self.send_to_choice(cx));
            v_flex()
                .w_full()
                .h(px(SEND_TO_HEIGHT))
                .flex_none()
                .justify_end()
                .px(px(HEADER_PADDING))
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .map(|line| match choice {
                    Some(choice) => line.child(h_flex().ml(px(-SEND_TO_INSET)).child(choice)),
                    None => line.child(tr("conversation.thread_pane.send_to")),
                })
                .into_any_element()
        })
    }

    fn send_to_choice(&self, cx: &App) -> impl IntoElement {
        let shares = self.composer.read(cx).shares_in_main();
        let in_channel = self.channel_kind(cx) == ChannelKind::Threads;
        let composer = self.composer.downgrade();
        Button::new("thread-pane-send-to")
            .ghost()
            .xsmall()
            .label(tr(send_to_label(shares, in_channel)))
            .dropdown_caret(true)
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .debug_selector(|| THREAD_PANE_SEND_TO_TAG.into())
            .dropdown_menu(move |popup, _, _| {
                [false, true].into_iter().fold(popup, |popup, share| {
                    let composer = composer.clone();
                    popup.item(
                        PopupMenuItem::new(tr(send_to_label(share, in_channel)))
                            .checked(share == shares)
                            .on_click(move |_, _, cx| {
                                composer
                                    .update(cx, |composer, cx| {
                                        composer.set_share_in_main(share, cx)
                                    })
                                    .ok();
                            }),
                    )
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use gpui_kit::{AnyWindowHandle, App, AppContext as _, Entity, TestAppContext, WindowOptions};
    use store::{MessageRecord, Store};

    use super::super::unsent::any_unsent_message;
    use super::{ConversationView, PaneEvent, send_to_label};
    use crate::app_state::{AppEvent, AppState, Mode, Selection};
    use crate::i18n::tr;
    use crate::read_state::ReadTrigger;
    use crate::rows::Row;
    use crate::views::composer::ReplyPreview;
    use crate::views::conversation::ChannelKind;

    const CHANNEL: &str = "demo-channel-1-2";
    const OTHER_CHANNEL: &str = "demo-channel-1-1";
    const FRESH: &str = "fresh-post";

    struct Setup {
        store: Arc<Store>,
        app: Entity<AppState>,
        window: AnyWindowHandle,
        view: Entity<ConversationView>,
        /// A post with replies, and one nobody has answered.
        answered: String,
        fresh: String,
    }

    fn setup(cx: &mut TestAppContext) -> Setup {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: CHANNEL.into(),
                message_id: FRESH.into(),
                body_html: "<p>Nobody answered this</p>".into(),
                created_at: Utc::now(),
                ..Default::default()
            }])
            .unwrap();
        let posts = store.messages(CHANNEL, None, 100).unwrap();
        let answered = posts
            .iter()
            .find_map(|post| post.reply_to_id.clone())
            .expect("the demo Threads channel has replies");
        let (app, window, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store.clone(), mode);
                state.shown = true;
                state.sidebar.teams = state.store.sidebar().unwrap().teams;
                state.selection = Some(Selection::Channel(CHANNEL.into()));
                state
            });
            let shown = app.clone();
            let (window, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shown, window, cx))
                })
                .unwrap();
            (app, window, view)
        });
        cx.run_until_parked();
        Setup {
            store,
            app,
            window,
            view,
            answered,
            fresh: FRESH.into(),
        }
    }

    fn pane_of(
        view: &Entity<ConversationView>,
        cx: &mut TestAppContext,
    ) -> Entity<ConversationView> {
        view.read_with(cx, |view, _| {
            view.thread_pane.as_ref().unwrap().view.clone()
        })
    }

    fn text(composer: &Entity<crate::views::composer::Composer>, cx: &App) -> Option<String> {
        composer
            .read(cx)
            .unsent(cx)
            .map(|outgoing| outgoing.text().to_owned())
    }

    #[test]
    fn the_pane_width_keeps_to_its_limits_and_leaves_the_posts_room() {
        use super::{THREAD_PANE_MIN_WIDTH, fit_pane_width};
        assert_eq!(fit_pane_width(450.4, 1000.), 450.);
        assert_eq!(
            fit_pane_width(900., 1400.),
            900.,
            "a big window allows a wide pane"
        );
        assert_eq!(
            fit_pane_width(2000., 1400.),
            1040.,
            "up to what the posts leave"
        );
        assert_eq!(fit_pane_width(900., 800.), 440., "the posts keep 360");
        assert_eq!(fit_pane_width(10., 1000.), THREAD_PANE_MIN_WIDTH);
        assert_eq!(
            fit_pane_width(500., 400.),
            THREAD_PANE_MIN_WIDTH,
            "no room: the pane covers"
        );
    }

    #[gpui_kit::test]
    fn the_width_of_the_pane_is_kept_for_the_next_one(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                assert_eq!(view.thread_pane_width, super::THREAD_PANE_WIDTH);
                view.set_pane_width(480., true, cx);
                view.open_thread(root, window, cx);
            });
        })
        .unwrap();
        let stored = s
            .app
            .read_with(cx, |state, _| super::stored_pane_width(&state.store));
        assert_eq!(stored, 480.);
    }

    #[gpui_kit::test]
    fn a_reply_sent_to_the_channel_is_a_post_of_it_with_no_follow_of_its_own(
        cx: &mut TestAppContext,
    ) {
        // The demo has a reply of the postmortem thread that was also sent to the channel.
        let s = setup(cx);
        s.view.read_with(cx, |view, cx| {
            let keys: Vec<String> = view
                .rows
                .borrow()
                .iter()
                .map(|row| row.key().to_owned())
                .collect();
            assert!(keys.contains(&"i3r2".to_owned()), "{keys:?}");
            assert!(keys.contains(&"i3".to_owned()));
            assert!(
                !keys.contains(&"i3r1".to_owned()),
                "a reply that was not shared stays in its thread"
            );
            assert!(
                view.post_follow("i3", cx).is_some(),
                "the post can be followed"
            );
            // `i3r2` is in the rows (asserted above), so None is the guard and not a missing key.
            assert_eq!(
                view.post_follow("i3r2", cx),
                None,
                "a reply has no follow state of its own, following it would write to Teams"
            );
        });
    }

    #[gpui_kit::test]
    fn every_way_to_open_the_thread_of_a_shared_reply_opens_the_one_of_its_post(
        cx: &mut TestAppContext,
    ) {
        use crate::rows::Row;
        let s = setup(cx);
        s.view.read_with(cx, |view, _| {
            let rows = view.rows.borrow();
            let key_of = |id: &str| {
                rows.iter()
                    .find_map(|row| match row {
                        Row::Post(post) if post.root.key == id => {
                            Some(super::super::render_env::thread_key(&post.root))
                        }
                        _ => None,
                    })
                    .expect("a post of that message")
            };
            // The right-click menu and the toolbar take the thread from here.
            assert_eq!(key_of("i3r2"), "i3");
            assert_eq!(key_of("i3"), "i3");
        });
    }

    #[gpui_kit::test]
    fn the_shared_reply_names_its_thread_by_the_start_of_its_post(cx: &mut TestAppContext) {
        let s = setup(cx);
        s.view.read_with(cx, |view, _| {
            let rows = view.rows.borrow();
            let copy = rows
                .iter()
                .find_map(|row| match row {
                    crate::rows::Row::Post(post) if post.root.key == "i3r2" => Some(post),
                    _ => None,
                })
                .expect("the shared reply is a post");
            let said = copy.replied_in.as_ref().expect("it names its thread");
            assert_eq!(said.root_id, "i3");
            assert!(said.preview.starts_with("Customers report"));
        });
    }

    #[gpui_kit::test]
    fn a_thread_of_a_threads_channel_opens_beside_the_posts(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                assert_eq!(view.channel_kind(cx), ChannelKind::Threads);
                view.open_thread(root.clone(), window, cx);
                assert!(view.in_feed(), "the channel stays on its posts");
                assert_eq!(view.mode_thread_root(), None);
                assert_eq!(view.open_thread_root().as_deref(), Some(root.as_str()));
            });
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        pane.read_with(cx, |pane, _| {
            assert!(pane.in_pane);
            assert_eq!(pane.mode_thread_root().as_deref(), Some(root.as_str()));
        });
    }

    #[gpui_kit::test]
    fn a_thread_we_wrote_in_starts_followed_and_the_pane_menu_and_button_agree(
        cx: &mut TestAppContext,
    ) {
        // `i1` has a reply of ours and Teams (the demo) says nothing about its follow state.
        let s = setup(cx);
        let root = "i1".to_owned();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        s.view.read_with(cx, |view, cx| {
            assert_eq!(view.pane_follow(cx), None, "the channel view is not a pane");
            assert!(
                view.post_follow(&root, cx).is_some(),
                "its post can be followed"
            );
        });
        pane.read_with(cx, |pane, cx| {
            assert_eq!(
                pane.pane_follow(cx),
                Some(true),
                "we took part, so it counts as followed"
            );
        });
        pane.update(cx, |pane, cx| pane.toggle_pane_follow(cx));
        pane.read_with(cx, |pane, cx| {
            assert_eq!(pane.pane_follow(cx), Some(false));
            // The menu of the root message in the pane takes the same state, a reply has no item.
            assert_eq!(pane.post_follow(&root, cx), Some(false));
            assert_eq!(pane.post_follow("someone-elses-reply", cx), None);
        });
        pane.update(cx, |pane, cx| pane.toggle_pane_follow(cx));
        pane.read_with(cx, |pane, cx| assert_eq!(pane.pane_follow(cx), Some(true)));
    }

    #[gpui_kit::test]
    fn the_message_menu_in_the_pane_offers_follow_on_the_root_only(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = "i6".to_owned();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        let weak = pane.downgrade();
        pane.read_with(cx, |pane, cx| {
            let rows = pane.rows.borrow();
            let menu_of = |key: &str| {
                let message = rows
                    .iter()
                    .find_map(|row| match row {
                        Row::Message(message) if message.key == key => Some(message),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("{key} is in the pane"));
                pane.message_menu(message, Default::default(), None, weak.clone(), cx)
            };
            let root_menu = menu_of(&root);
            assert!(
                root_menu.toggle_follow.is_some(),
                "the root offers Follow thread"
            );
            assert!(!root_menu.followed, "we never wrote in i6");
            assert!(
                menu_of("i6r1").toggle_follow.is_none(),
                "a reply has no item"
            );
        });
    }

    #[gpui_kit::test]
    fn a_demo_thread_none_of_us_wrote_in_starts_unfollowed_and_can_be_followed(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread("i6".into(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        pane.read_with(cx, |pane, cx| assert_eq!(pane.pane_follow(cx), Some(false)));
        pane.update(cx, |pane, cx| pane.toggle_pane_follow(cx));
        pane.read_with(cx, |pane, cx| assert_eq!(pane.pane_follow(cx), Some(true)));
    }

    #[gpui_kit::test]
    fn a_channel_opens_on_the_thread_that_was_open_in_it(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        let (threads, posts) = (
            Selection::Channel(CHANNEL.into()),
            Selection::Channel(OTHER_CHANNEL.into()),
        );
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(root.clone(), window, cx);
                view.open(posts.clone(), window, cx);
                assert!(view.thread_pane.is_none(), "another channel has no pane");
                view.open(threads.clone(), window, cx);
                assert_eq!(view.pane_root(), Some(root.as_str()));

                // What the user closed stays closed.
                assert!(view.on_escape(window, cx));
                view.open(posts.clone(), window, cx);
                view.open(threads.clone(), window, cx);
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_open_thread_of_a_channel_is_kept_for_the_next_run(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root.clone(), window, cx));
        })
        .unwrap();
        // A view of a later run, with the same store, opens the channel on the thread.
        let app = s.app.clone();
        let (_, later) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        later.read_with(cx, |view, _| {
            assert_eq!(view.pane_root(), Some(root.as_str()));
        });
    }

    #[gpui_kit::test]
    fn a_thread_that_is_gone_does_not_reopen(cx: &mut TestAppContext) {
        let s = setup(cx);
        s.store
            .set_meta("ui.thread_pane.demo-channel-1-2", "no-such-post")
            .unwrap();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open(Selection::Channel(OTHER_CHANNEL.into()), window, cx);
                view.open(Selection::Channel(CHANNEL.into()), window, cx);
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    fn a_reply_of(s: &Setup) -> String {
        let replies = s.store.thread_messages(CHANNEL, &s.answered).unwrap();
        replies
            .into_iter()
            .find(|message| message.reply_to_id.is_some())
            .expect("the thread has a reply")
            .message_id
    }

    #[gpui_kit::test]
    fn a_quote_started_in_the_channel_lands_in_the_pane_composer(cx: &mut TestAppContext) {
        let s = setup(cx);
        let reply = a_reply_of(&s);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.begin_reply(&reply, window, cx);
                let pane = view.thread_pane.as_ref().expect("the reply opens the pane");
                let pane_composer = pane.view.read(cx).composer.clone();
                let channel_composer = view.composer.clone();
                for composer in [&pane_composer, &channel_composer] {
                    composer.update(cx, |composer, cx| composer.set_text("text", window, cx));
                }
                let quoted = |composer: &Entity<crate::views::composer::Composer>, cx: &App| {
                    composer.read(cx).unsent(cx).unwrap().replies.len()
                };
                assert_eq!(quoted(&pane_composer, cx), 1);
                assert_eq!(
                    quoted(&channel_composer, cx),
                    0,
                    "not a quote in a new post"
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_attached_in_a_thread_is_there_when_the_thread_opens_again(cx: &mut TestAppContext) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(s.answered.clone(), window, cx);
                let file = mcp::ProposalFile {
                    name: "plan.txt".into(),
                    path: None,
                    bytes: b"plan".to_vec().into(),
                };
                let attached = |view: &ConversationView, cx: &App| {
                    let composer = view.pane_composer(cx).unwrap();
                    composer.read(cx).has_unstored_content(cx)
                };
                view.pane_composer(cx)
                    .unwrap()
                    .update(cx, |composer, cx| composer.add_proposal_files(&[file], cx));
                assert!(attached(view, cx));
                view.open_thread(s.fresh.clone(), window, cx);
                assert!(!attached(view, cx), "not in the other thread");
                assert!(view.keeps_pane(&s.answered));
                view.open_thread(s.answered.clone(), window, cx);
                assert!(attached(view, cx));
                assert!(view.kept_panes.is_empty());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_edit_refused_after_its_thread_was_closed_waits_in_the_thread(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let s = setup(cx);
        let reply = a_reply_of(&s);
        for keeps_file in [false, true] {
            let app = cx.update_window(s.window, |_, window, cx| {
                s.view.update(cx, |view, cx| {
                    let app = view.app.clone();
                    view.open_thread(s.answered.clone(), window, cx);
                    let pane = view.pane_composer(cx).unwrap();
                    pane.update(cx, |composer, cx| {
                        if keeps_file {
                            let file = mcp::ProposalFile {
                                name: "plan.txt".into(),
                                path: None,
                                bytes: b"plan".to_vec().into(),
                            };
                            composer.add_proposal_files(&[file], cx);
                        }
                        composer.set_text("the new words", window, cx);
                        let mut edited = composer.unsent(cx).unwrap();
                        edited.files.clear();
                        edited.edit = Some(crate::views::composer::EditPreview {
                            message_id: reply.clone(),
                            excerpt: String::new(),
                            scheduled: None,
                            post: false,
                            kept: Default::default(),
                        });
                        composer.set_text("", window, cx);
                        composer.begin_edit(edited, window, cx);
                        composer.submit_current(window, cx);
                    });
                    app.update(cx, |state, _| {
                        state.notice = None;
                        state.mode.demo = false;
                        state.engine =
                            Some(crate::app_state::failing_test_engine(state.store.clone()));
                    });
                    app
                })
            });
            let app = app.unwrap();
            cx.update_window(s.window, |_, window, cx| {
                s.view
                    .update(cx, |view, cx| view.open_thread(s.fresh.clone(), window, cx));
                assert_eq!(s.view.read(cx).keeps_pane(&s.answered), keeps_file);
            })
            .unwrap();
            let said = tr("conversation.notice.edit_failed");
            crate::views::conversation::tests::wait_for(cx, "the refusal", |cx| {
                let notice = app.read(cx).notice.as_ref();
                notice.is_some_and(|notice| notice.text == said)
            });
            cx.update_window(s.window, |_, window, cx| {
                app.update(cx, |state, _| {
                    state.mode.demo = true;
                    state.engine = None;
                });
                s.view.update(cx, |view, cx| {
                    assert!(!view.pane_composer(cx).unwrap().read(cx).is_editing());
                    view.open_thread(s.answered.clone(), window, cx);
                });
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(s.window, |_, window, cx| {
                s.view.update(cx, |view, cx| {
                    let pane = view.thread_pane.as_ref().unwrap().view.clone();
                    pane.update(cx, |pane, cx| {
                        // A file the user attached is in the box: the edit waits until it is asked for.
                        assert_eq!(pane.composer.read(cx).is_editing(), !keeps_file);
                        if keeps_file {
                            assert!(pane.show_failed_edit(Some(&reply), window, cx));
                        }
                    });
                    view.pane_composer(cx).unwrap().update(cx, |composer, cx| {
                        assert!(composer.is_editing_message(&reply), "file: {keeps_file}");
                        assert!(!composer.is_empty(cx));
                        composer.cancel_edit(window, cx);
                    });
                });
            })
            .unwrap();
        }
    }

    #[gpui_kit::test]
    fn a_new_chat_takes_the_pane_away(cx: &mut TestAppContext) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(s.answered.clone(), window, cx);
                view.enter_draft(window, cx);
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_quote_from_the_channel_ends_an_edit_in_the_pane(cx: &mut TestAppContext) {
        let s = setup(cx);
        let reply = a_reply_of(&s);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(s.answered.clone(), window, cx);
                let pane = view.pane_composer(cx).unwrap();
                pane.update(cx, |composer, cx| {
                    composer.set_text("the sent words", window, cx);
                    let mut sent = composer.unsent(cx).unwrap();
                    sent.edit = Some(crate::views::composer::EditPreview {
                        message_id: reply.clone(),
                        excerpt: String::new(),
                        scheduled: None,
                        post: false,
                        kept: Default::default(),
                    });
                    composer.set_text("", window, cx);
                    composer.begin_edit(sent, window, cx);
                    assert!(composer.is_editing());
                });
                view.begin_reply(&reply, window, cx);
                assert!(!pane.read(cx).is_editing());
                assert_ne!(text(&pane, cx).as_deref(), Some("the sent words"));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_choice_of_a_threads_channel_goes_while_a_reply_is_edited(cx: &mut TestAppContext) {
        let s = setup(cx);
        let reply = a_reply_of(&s);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(s.answered.clone(), window, cx);
                let pane = view.pane_composer(cx).unwrap();
                pane.update(cx, |composer, cx| {
                    composer.set_text("the sent words", window, cx);
                    let mut sent = composer.unsent(cx).unwrap();
                    sent.edit = Some(crate::views::composer::EditPreview {
                        message_id: reply.clone(),
                        excerpt: String::new(),
                        scheduled: None,
                        post: false,
                        kept: Default::default(),
                    });
                    composer.set_text("", window, cx);
                    composer.set_share_in_main(true, cx);
                    assert!(composer.shares_in_main());
                    composer.begin_edit(sent, window, cx);
                    assert!(!composer.shares_in_main(), "an edit is never sent to both");
                });
            });
        })
        .unwrap();
        let pane = pane_of(&s.view, cx);
        pane.read_with(cx, |pane, cx| assert!(!pane.can_share_in_main(cx)));
    }

    #[gpui_kit::test]
    fn a_thread_that_comes_back_leaves_the_focus_where_it_was(cx: &mut TestAppContext) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                window.focus(&view.focus_handle, cx);
                view.open_thread_pane(s.answered.clone(), true, window, cx);
                assert!(view.focus_handle.is_focused(window));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_proposal_that_answers_a_reply_loads_into_the_pane(cx: &mut TestAppContext) {
        let s = setup(cx);
        let reply = a_reply_of(&s);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                let loaded = view.load_draft(
                    "an answer",
                    &[],
                    (Vec::new(), &[], None),
                    (Some(reply.as_str()), None, Default::default()),
                    window,
                    cx,
                );
                assert!(loaded);
                let pane = view.thread_pane.as_ref().expect("the pane opens");
                let pane_composer = pane.view.read(cx).composer.clone();
                assert_eq!(text(&pane_composer, cx).as_deref(), Some("an answer"));
                assert_eq!(text(&view.composer.clone(), cx), None, "not a new post");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_proposal_leaves_a_draft_of_the_thread_alone(cx: &mut TestAppContext) {
        let s = setup(cx);
        let reply = a_reply_of(&s);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(s.answered.clone(), window, cx);
                let pane = view
                    .thread_pane
                    .as_ref()
                    .unwrap()
                    .view
                    .read(cx)
                    .composer
                    .clone();
                pane.update(cx, |composer, cx| {
                    composer.set_text("my own words", window, cx)
                });
                let loaded = view.load_draft(
                    "an answer",
                    &[],
                    (Vec::new(), &[], None),
                    (Some(reply.as_str()), None, Default::default()),
                    window,
                    cx,
                );
                assert!(!loaded);
                assert_eq!(text(&pane, cx).as_deref(), Some("my own words"));
                let quotes = pane.read(cx).unsent(cx).unwrap().replies.len();
                assert_eq!(quotes, 0, "no quote either");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_proposal_tells_when_the_closed_thread_has_a_draft(cx: &mut TestAppContext) {
        let s = setup(cx);
        let reply = a_reply_of(&s);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(root.clone(), window, cx);
                let pane = view
                    .thread_pane
                    .as_ref()
                    .unwrap()
                    .view
                    .read(cx)
                    .composer
                    .clone();
                pane.update(cx, |composer, cx| {
                    composer.set_text("my own words", window, cx)
                });
                view.close_thread_pane(Some(window), cx);
                let loaded = view.load_draft(
                    "an answer",
                    &[],
                    (Vec::new(), &[], None),
                    (Some(reply.as_str()), None, Default::default()),
                    window,
                    cx,
                );
                assert!(!loaded);
                let raised = view
                    .app
                    .read(cx)
                    .notice
                    .as_ref()
                    .map(|notice| notice.text.clone());
                assert_eq!(raised, Some(tr("proposal.composer_busy")));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_jump_to_a_reply_shows_its_thread_in_the_pane(cx: &mut TestAppContext) {
        let s = setup(cx);
        let (root, reply) = (s.answered.clone(), a_reply_of(&s));
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(s.fresh.clone(), window, cx));
        })
        .unwrap();
        s.view.update(cx, |view, cx| {
            view.jump_to_post(CHANNEL, &root, Some(reply), false, cx);
        });
        cx.run_until_parked();
        s.view.read_with(cx, |view, _| {
            assert_eq!(view.mode_thread_root(), None, "no thread fills the view");
            assert_eq!(view.pane_root(), Some(root.as_str()));
            assert_eq!(view.open_thread_root().as_deref(), Some(root.as_str()));
        });
        let pane = pane_of(&s.view, cx);
        pane.read_with(cx, |pane, _| {
            let current = pane.current.as_ref().unwrap();
            assert_eq!(current.pending_reply_jump, None, "found offline too");
            assert!(pane.highlight.is_some());
        });
    }

    #[gpui_kit::test]
    fn an_answered_post_is_not_a_new_thread_while_it_loads(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(root, window, cx);
                let pane = view.thread_pane.as_ref().unwrap().view.clone();
                let title = pane.read(cx).pane_title(cx);
                assert_ne!(title, tr("conversation.thread_pane.new"));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn escape_closes_the_pane_because_a_threads_channel_has_no_post_card_to_cancel(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_new_post(window, cx);
                view.open_thread(root, window, cx);
                assert!(!view.new_post_open);
                assert!(view.on_escape(window, cx));
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn back_and_forward_keep_the_open_thread_in_step(cx: &mut TestAppContext) {
        let s = setup(cx);
        let (a, b) = (s.answered.clone(), s.fresh.clone());
        let saved = |s: &Setup| {
            s.store
                .meta("ui.thread_pane.demo-channel-1-2")
                .unwrap()
                .unwrap_or_default()
        };
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(a.clone(), window, cx);
                view.show_thread(CHANNEL, Some(&b), window, cx);
                assert_eq!(view.pane_root(), Some(b.as_str()));
                view.show_thread(CHANNEL, None, window, cx);
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
        assert_eq!(saved(&s), "", "back at the posts, nothing to reopen on");
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(a.clone(), window, cx);
                view.show_thread(CHANNEL, Some(&b), window, cx);
            });
        })
        .unwrap();
        assert_eq!(
            saved(&s),
            b,
            "the thread on screen is the one that comes back"
        );
    }

    #[gpui_kit::test]
    fn the_search_of_an_open_post_ends_with_the_post(cx: &mut TestAppContext) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                let searched = |view: &ConversationView, cx: &App| {
                    let panel = view.find_panel.as_ref()?.read(cx);
                    Some(panel.post().map(|post| post.root_id.clone()))
                };
                view.open_find(window, cx);
                assert_eq!(searched(view, cx), Some(None), "the whole channel");
                view.enter_thread_mode(s.answered.clone(), cx);
                assert_eq!(searched(view, cx), Some(None), "a hit opens its post");
                view.open_find(window, cx);
                assert_eq!(searched(view, cx), Some(Some(s.answered.clone())));
                view.enter_thread_mode(s.answered.clone(), cx);
                assert!(view.find_panel.is_some(), "a jump inside the post");
                view.back_to_threads(cx);
                assert!(view.find_panel.is_none());

                view.open_thread_pane(s.answered.clone(), false, window, cx);
                view.open_find(window, cx);
                assert!(view.thread_pane.is_none(), "the search takes its place");
                view.open_find(window, cx);
                assert_eq!(searched(view, cx), Some(Some(s.answered.clone())));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn reopening_a_channel_leaves_an_open_find_panel_and_the_focus_alone(cx: &mut TestAppContext) {
        let s = setup(cx);
        s.store
            .set_meta("ui.thread_pane.demo-channel-1-2", &s.answered)
            .unwrap();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_find(window, cx);
                assert!(view.find_panel.is_some());
                view.open(Selection::Channel(CHANNEL.into()), window, cx);
                assert!(view.find_panel.is_some(), "the find panel stays");
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_thread_of_a_posts_channel_still_fills_the_view(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open(Selection::Channel(OTHER_CHANNEL.into()), window, cx);
                assert_eq!(view.channel_kind(cx), ChannelKind::Posts);
                view.open_thread(root.clone(), window, cx);
                assert!(view.thread_pane.is_none());
                assert_eq!(view.mode_thread_root().as_deref(), Some(root.as_str()));
            });
        })
        .unwrap();
    }

    /// The thread has an unread mark and the replies are past what was seen.
    fn mark_unread(s: &Setup, cx: &mut TestAppContext) -> i64 {
        let newest = s
            .app
            .read_with(cx, |state, _| {
                state.newest_thread_reply_id(CHANNEL, &s.answered)
            })
            .expect("the demo thread has replies");
        s.store
            .upsert_thread_states(
                CHANNEL,
                &[store::ThreadStateRecord {
                    root_id: s.answered.clone(),
                    follow: Some(2),
                    seen_reply_id: Some(1),
                    unread_after: Some(1),
                }],
            )
            .unwrap();
        newest
    }

    fn stored_read(s: &Setup) -> (Option<i64>, Option<i64>) {
        let row = s.store.thread_state(CHANNEL, &s.answered).unwrap().unwrap();
        (row.seen_reply_id, row.unread_after)
    }

    #[gpui_kit::test]
    fn a_thread_shown_in_the_pane_is_stored_as_read_and_its_unread_mark_goes(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        let newest = mark_unread(&s, cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        pane.update(cx, |pane, cx| {
            pane.window_active = true;
            pane.mark_read(ReadTrigger::Open, cx);
        });
        cx.run_until_parked();
        assert_eq!(stored_read(&s), (Some(newest), None));
    }

    #[gpui_kit::test]
    fn a_pane_out_of_sight_or_in_a_window_behind_reads_nothing(cx: &mut TestAppContext) {
        let s = setup(cx);
        let newest = mark_unread(&s, cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        pane.update(cx, |pane, cx| {
            pane.window_active = true;
            pane.set_covered(true, cx);
            pane.mark_read(ReadTrigger::Open, cx);
        });
        cx.run_until_parked();
        assert_eq!(stored_read(&s), (Some(1), Some(1)), "covered");
        pane.update(cx, |pane, cx| {
            pane.set_covered(false, cx);
            pane.window_active = false;
            pane.mark_read(ReadTrigger::Open, cx);
        });
        cx.run_until_parked();
        assert_eq!(stored_read(&s), (Some(1), Some(1)), "window behind");
        pane.update(cx, |pane, cx| {
            pane.window_active = true;
            pane.mark_read(ReadTrigger::Open, cx);
        });
        cx.run_until_parked();
        assert_eq!(stored_read(&s), (Some(newest), None), "in front again");
    }

    #[gpui_kit::test]
    fn a_thread_that_fills_the_view_of_a_posts_channel_writes_no_thread_marker(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        mark_unread(&s, cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open(Selection::Channel(OTHER_CHANNEL.into()), window, cx);
                view.open_thread(root, window, cx);
                view.window_active = true;
                view.mark_read(ReadTrigger::Open, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(stored_read(&s), (Some(1), Some(1)));
    }

    /// Whether the footer of the thread shows "New".
    fn thread_is_new(s: &Setup, root: &str, cx: &mut TestAppContext) -> bool {
        s.view.read_with(cx, |view, _| {
            view.rows
                .borrow()
                .iter()
                .find_map(|row| match row {
                    Row::Post(post) if post.root.key == root => {
                        Some(post.summary.as_ref().expect("a summary").is_new)
                    }
                    _ => None,
                })
                .expect("the post")
        })
    }

    #[gpui_kit::test]
    fn a_thread_of_a_threads_channel_is_new_until_it_is_open(cx: &mut TestAppContext) {
        let s = setup(cx);
        // The demo: Mara answered the post of the user after its thread was last read.
        assert!(thread_is_new(&s, "i2", cx), "a reply of somebody else");
        assert!(
            !thread_is_new(&s, &s.answered, cx),
            "the user answered this one last"
        );
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread("i2".into(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        pane.update(cx, |pane, cx| {
            pane.window_active = true;
            pane.mark_read(ReadTrigger::Open, cx);
        });
        cx.run_until_parked();
        let seen = s
            .store
            .thread_state(CHANNEL, "i2")
            .unwrap()
            .unwrap()
            .seen_reply_id;
        assert!(seen > Some(crate::demo::at(1, 15, 2).timestamp_millis()));
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.close_thread_pane(Some(window), cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!thread_is_new(&s, "i2", cx), "it was read in the pane");
    }

    #[gpui_kit::test]
    fn the_chip_of_a_thread_goes_at_once_when_its_pane_opens_before_teams_has_the_read(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        assert!(thread_is_new(&s, "i2", cx));
        // Nothing is written in a read-only app, yet the thread was seen.
        s.app.update(cx, |state, _| state.mode.read_only = true);
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread("i2".into(), window, cx));
            s.view
                .update(cx, |view, cx| view.close_thread_pane(Some(window), cx));
        })
        .unwrap();
        cx.run_until_parked();
        assert!(!thread_is_new(&s, "i2", cx));
        assert_eq!(
            s.store
                .thread_state(CHANNEL, "i2")
                .unwrap()
                .unwrap()
                .seen_reply_id,
            Some(crate::demo::at(1, 15, 2).timestamp_millis()),
            "a read-only app writes nothing"
        );
    }

    #[gpui_kit::test]
    fn a_thread_of_a_posts_channel_shows_no_chip(cx: &mut TestAppContext) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open(Selection::Channel(OTHER_CHANNEL.into()), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        s.view.read_with(cx, |view, _| {
            assert!(view.rows.borrow().iter().all(|row| match row {
                Row::Post(post) => post.summary.as_ref().is_none_or(|summary| !summary.is_new),
                _ => true,
            }));
        });
    }

    /// The key of the message that the "New" line of the pane stands above.
    fn pane_new_line(pane: &Entity<ConversationView>, cx: &mut TestAppContext) -> Option<String> {
        pane.read_with(cx, |pane, _| {
            pane.rows.borrow().iter().find_map(|row| match row {
                Row::Message(message) if message.new_marker => Some(message.key.clone()),
                _ => None,
            })
        })
    }

    fn open_pane(s: &Setup, root: &str, cx: &mut TestAppContext) -> Entity<ConversationView> {
        let root = root.to_owned();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        pane_of(&s.view, cx)
    }

    #[gpui_kit::test]
    fn the_pane_puts_a_new_line_above_the_first_reply_that_was_not_read(cx: &mut TestAppContext) {
        let s = setup(cx);
        // The demo: Mara's reply to the post of the user came after the marker of its thread.
        let pane = open_pane(&s, "i2", cx);
        assert_eq!(pane_new_line(&pane, cx).as_deref(), Some("i2r1"));
    }

    #[gpui_kit::test]
    fn the_new_line_stays_through_every_read_and_is_gone_when_the_thread_is_shown_again(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        let pane = open_pane(&s, "i2", cx);
        assert_eq!(pane_new_line(&pane, cx).as_deref(), Some("i2r1"));
        for trigger in [
            ReadTrigger::Open,
            ReadTrigger::Incoming,
            ReadTrigger::Activation,
        ] {
            // Unread again before each read, as when replies keep coming.
            s.store
                .upsert_thread_states(
                    CHANNEL,
                    &[store::ThreadStateRecord {
                        root_id: "i2".into(),
                        follow: None,
                        seen_reply_id: Some(1),
                        unread_after: Some(1),
                    }],
                )
                .unwrap();
            pane.update(cx, |pane, cx| {
                pane.window_active = true;
                pane.mark_read(trigger, cx);
            });
            cx.run_until_parked();
            assert_eq!(
                pane_new_line(&pane, cx).as_deref(),
                Some("i2r1"),
                "{trigger:?}"
            );
        }
        // The thread was read: shown again, it has no line.
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.close_thread_pane(Some(window), cx));
        })
        .unwrap();
        let pane = open_pane(&s, "i2", cx);
        assert_eq!(pane_new_line(&pane, cx), None);
    }

    #[gpui_kit::test]
    fn a_thread_is_read_when_its_pane_opens_in_a_window_in_front(cx: &mut TestAppContext) {
        let s = setup(cx);
        cx.update_window(s.window, |_, window, _| window.activate_window())
            .unwrap();
        cx.run_until_parked();
        let pane = open_pane(&s, "i2", cx);
        let seen = s
            .store
            .thread_state(CHANNEL, "i2")
            .unwrap()
            .unwrap()
            .seen_reply_id;
        assert!(
            seen > Some(crate::demo::at(1, 15, 2).timestamp_millis()),
            "read while it opened, nobody called mark_read"
        );
        assert_eq!(
            pane_new_line(&pane, cx).as_deref(),
            Some("i2r1"),
            "and the line stays"
        );
    }

    #[gpui_kit::test]
    fn a_reply_of_my_own_marked_unread_in_teams_shows_the_chip_and_the_line(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        // The user answered "i1" last, so it has no chip by itself.
        assert!(!thread_is_new(&s, "i1", cx));
        let mine = crate::demo::at(1, 14, 31).timestamp_millis();
        s.store
            .upsert_thread_states(
                CHANNEL,
                &[store::ThreadStateRecord {
                    root_id: "i1".into(),
                    follow: Some(1),
                    seen_reply_id: Some(mine),
                    unread_after: Some(mine - 1),
                }],
            )
            .unwrap();
        s.app
            .update(cx, |_, cx| cx.emit(AppEvent::Messages(CHANNEL.into())));
        cx.run_until_parked();
        assert!(thread_is_new(&s, "i1", cx), "the mark is the server's word");
        let pane = open_pane(&s, "i1", cx);
        assert_eq!(pane_new_line(&pane, cx).as_deref(), Some("i1r3"));
    }

    #[gpui_kit::test]
    fn a_thread_that_was_read_has_no_new_line_and_neither_has_one_nobody_answered(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        let newest = s
            .app
            .read_with(cx, |state, _| state.newest_thread_reply_id(CHANNEL, "i2"))
            .unwrap();
        s.store.set_thread_read(CHANNEL, "i2", newest).unwrap();
        let pane = open_pane(&s, "i2", cx);
        assert_eq!(
            pane_new_line(&pane, cx),
            None,
            "read up to the newest reply"
        );
        let fresh = s.fresh.clone();
        let pane = open_pane(&s, &fresh, cx);
        assert_eq!(
            pane_new_line(&pane, cx),
            None,
            "no reply to put a line above"
        );
    }

    #[gpui_kit::test]
    fn a_post_nobody_answered_is_a_new_thread(cx: &mut TestAppContext) {
        let s = setup(cx);
        let (fresh, answered) = (s.fresh.clone(), s.answered.clone());
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(fresh, window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        let title = pane.read_with(cx, |pane, cx| pane.pane_title(cx));
        assert_eq!(title, tr("conversation.thread_pane.new"));

        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open_thread(answered.clone(), window, cx)
            });
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        let title = pane.read_with(cx, |pane, cx| pane.pane_title(cx));
        assert!(!title.is_empty());
        assert_ne!(title, tr("conversation.thread_pane.new"));
    }

    #[gpui_kit::test]
    fn the_pane_closes_with_escape_the_button_and_another_channel(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        let open = |cx: &mut TestAppContext| {
            let root = root.clone();
            cx.update_window(s.window, |_, window, cx| {
                s.view
                    .update(cx, |view, cx| view.open_thread(root, window, cx));
            })
            .unwrap();
        };
        open(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                assert!(view.on_escape(window, cx));
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();

        open(cx);
        let pane = pane_of(&s.view, cx);
        cx.update_window(s.window, |_, _, cx| {
            pane.update(cx, |_, cx| cx.emit(PaneEvent::Close));
        })
        .unwrap();
        cx.run_until_parked();
        s.view
            .read_with(cx, |view, _| assert!(view.thread_pane.is_none()));

        open(cx);
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.open(Selection::Channel(OTHER_CHANNEL.into()), window, cx);
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_pane_and_the_channel_details_do_not_share_the_right_side(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.toggle_details(cx);
                assert!(view.channel_details_open);
                view.open_thread(root, window, cx);
                assert!(!view.channel_details_open);
                assert!(view.thread_pane.is_some());
                view.toggle_details(cx);
                assert!(view.channel_details_open);
                assert!(view.thread_pane.is_none());
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_channel_and_each_thread_keep_their_own_unsent_text(cx: &mut TestAppContext) {
        let s = setup(cx);
        let (a, b) = (s.answered.clone(), s.fresh.clone());
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                view.set_composer_text("a post for the channel", window, cx);
                view.open_thread(a.clone(), window, cx);
            });
        })
        .unwrap();
        let first = pane_of(&s.view, cx);
        cx.update_window(s.window, |_, window, cx| {
            let composer = first.read(cx).composer.clone();
            composer.update(cx, |composer, cx| {
                composer.set_text("a reply to a", window, cx)
            });
            s.view
                .update(cx, |view, cx| view.open_thread(b.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();

        let second = pane_of(&s.view, cx);
        cx.update(|cx| {
            let composer = second.read(cx).composer.clone();
            assert_eq!(text(&composer, cx), None, "thread b starts empty");
            let channel = s.view.read(cx).composer.clone();
            assert_eq!(
                text(&channel, cx).as_deref(),
                Some("a post for the channel")
            );
        });

        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(a.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let again = pane_of(&s.view, cx);
        cx.update(|cx| {
            let composer = again.read(cx).composer.clone();
            assert_eq!(text(&composer, cx).as_deref(), Some("a reply to a"));
        });
    }

    #[gpui_kit::test]
    fn a_quote_stays_in_its_own_thread(cx: &mut TestAppContext) {
        let s = setup(cx);
        let (a, b) = (s.answered.clone(), s.fresh.clone());
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(a.clone(), window, cx));
        })
        .unwrap();
        let first = pane_of(&s.view, cx);
        cx.update_window(s.window, |_, window, cx| {
            let composer = first.read(cx).composer.clone();
            composer.update(cx, |composer, cx| {
                composer.set_text("a reply with a quote", window, cx);
                composer.add_reply(
                    ReplyPreview {
                        message_id: "quoted".into(),
                        author: "Someone".into(),
                        excerpt: "Something".into(),
                    },
                    cx,
                );
            });
            s.view
                .update(cx, |view, cx| view.open_thread(b.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let second = pane_of(&s.view, cx);
        cx.update_window(s.window, |_, window, cx| {
            let composer = second.read(cx).composer.clone();
            composer.update(cx, |composer, cx| composer.set_text("a reply", window, cx));
            let outgoing = composer.read(cx).unsent(cx).unwrap();
            assert!(
                outgoing.replies.is_empty(),
                "no quote from the other thread"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_failed_reply_goes_back_into_the_pane_not_the_channel(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root.clone(), window, cx));
        })
        .unwrap();
        let pane = pane_of(&s.view, cx);
        cx.update_window(s.window, |_, window, cx| {
            let composer = pane.read(cx).composer.clone();
            composer.update(cx, |composer, cx| {
                composer.set_text("it did not go", window, cx)
            });
            let outgoing = composer.read(cx).unsent(cx).unwrap();
            composer.update(cx, |composer, cx| composer.set_text("", window, cx));
            pane.update(cx, |pane, cx| {
                pane.restore_unsent("no network", &outgoing, Some(&root), window, cx)
            });
            assert_eq!(text(&composer, cx).as_deref(), Some("it did not go"));
            let channel = s.view.read(cx).composer.clone();
            assert_eq!(text(&channel, cx), None);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn send_to_is_a_choice_in_a_chat_with_threads_and_in_a_threads_channel_for_one_message(
        cx: &mut TestAppContext,
    ) {
        let s = setup(cx);
        let open = |selection: Selection, root: &str, cx: &mut TestAppContext| {
            s.app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.select(selection, cx)
            });
            cx.run_until_parked();
            cx.update_window(s.window, |_, window, cx| {
                s.view
                    .update(cx, |view, cx| view.open_thread(root.into(), window, cx));
            })
            .unwrap();
            pane_of(&s.view, cx)
        };
        // A Posts channel has no pane: its threads fill the view, and the line is the pane's.
        let channel = open(Selection::Channel(CHANNEL.into()), &s.answered, cx);
        channel.read_with(cx, |pane, cx| {
            assert_eq!(pane.channel_kind(cx), ChannelKind::Threads);
            assert!(pane.can_share_in_main(cx));
            assert_eq!(
                send_to_label(false, true),
                "conversation.thread_pane.send_to"
            );
            assert_eq!(
                send_to_label(true, true),
                "conversation.thread_pane.send_to_both_channel"
            );
        });
        let composer = channel.read_with(cx, |pane, _| pane.composer.clone());
        cx.update_window(s.window, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_text("for the channel", window, cx);
                composer.set_share_in_main(true, cx);
                assert!(composer.shares_in_main());
                assert!(composer.unsent(cx).unwrap().share_in_main);
            })
        })
        .unwrap();
        channel.read_with(cx, |pane, cx| assert!(pane.can_share_in_main(cx)));

        let pane = open(Selection::Chat("demo-chat-atlas".into()), "u2", cx);
        pane.read_with(cx, |pane, cx| assert!(pane.can_share_in_main(cx)));
        let set_threaded = |threaded, cx: &mut TestAppContext| {
            s.app.update(cx, |state, _| {
                for chat in &mut state.sidebar.chats {
                    chat.threaded = threaded;
                }
            })
        };
        set_threaded(Some(false), cx);
        pane.read_with(cx, |pane, cx| assert!(!pane.can_share_in_main(cx)));
        set_threaded(Some(true), cx);
        let composer = pane.read_with(cx, |pane, _| pane.composer.clone());
        cx.update_window(s.window, |_, window, cx| {
            composer.update(cx, |composer, cx| {
                composer.set_text("for everybody", window, cx);
                composer.set_share_in_main(true, cx);
                assert!(composer.unsent(cx).unwrap().share_in_main);
                composer.submit_current(window, cx);
                assert!(!composer.shares_in_main(), "the next one is for the thread");
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_new_reply_marks_its_thread_in_a_chat_until_the_thread_was_open(cx: &mut TestAppContext) {
        const CHAT: &str = "demo-chat-atlas";
        let s = setup(cx);
        let is_new = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            s.view.read_with(cx, |view, _| {
                let rows = view.rows.borrow();
                rows.iter()
                    .find_map(|row| match row {
                        Row::Message(message) if message.key == "u2" => message.thread.as_ref(),
                        _ => None,
                    })
                    .expect("the thread")
                    .is_new
            })
        };
        let reply = |minute, cx: &mut TestAppContext| {
            let mut record = s.app.read_with(cx, |state, _| {
                let found = state.store.messages_by_id(CHAT, &["u2-r3".to_owned()]);
                found.unwrap().remove("u2-r3").unwrap()
            });
            record.message_id = format!("late-{minute}");
            record.created_at += chrono::Duration::minutes(minute);
            s.app.update(cx, |state, _| {
                state.store.upsert_messages(&[record]).unwrap();
            });
            s.view.update(cx, |view, cx| view.rebuild(false, cx));
        };
        s.app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            state.select(Selection::Chat(CHAT.into()), cx)
        });
        assert!(is_new(cx), "Mara replied after I read the chat");
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread("u2".into(), window, cx));
        })
        .unwrap();
        assert!(!is_new(cx), "the thread is open");
        reply(60, cx);
        assert!(!is_new(cx), "the reply shows in the open thread");
        s.view
            .update(cx, |view, cx| view.close_thread_pane(None, cx));
        s.view.update(cx, |view, cx| view.rebuild(false, cx));
        assert!(!is_new(cx), "it was read there");
        reply(61, cx);
        assert!(is_new(cx), "this one came after the thread was closed");

        // A jump to an old message shows a part of the chat, here without the replies.
        cx.update_window(s.window, |_, window, cx| {
            s.view.update(cx, |view, cx| {
                for row in view.rows.borrow_mut().iter_mut() {
                    if let Row::Message(message) = row {
                        message.thread = None;
                    }
                }
                view.open_thread("u2".into(), window, cx);
                view.close_thread_pane(None, cx);
                view.rebuild(false, cx);
            });
        })
        .unwrap();
        assert!(!is_new(cx), "the pane showed all replies");
    }

    #[gpui_kit::test]
    fn the_new_line_goes_to_the_next_message_when_the_first_unread_is_in_a_thread(
        cx: &mut TestAppContext,
    ) {
        const CHAT: &str = "demo-chat-atlas";
        let s = setup(cx);
        s.app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            state.select(Selection::Chat(CHAT.into()), cx)
        });
        cx.run_until_parked();
        s.view.update(cx, |view, cx| {
            let current = view.current.as_mut().unwrap();
            current.first_unread = Some("u2-r3".into());
            // The demo day has messages that are still to come in the morning.
            current.opened_at = Utc::now() + chrono::Duration::days(1);
            view.rebuild(false, cx);
        });
        cx.run_until_parked();
        s.view.read_with(cx, |view, _| {
            let rows = view.rows.borrow();
            let marked: Vec<&str> = rows
                .iter()
                .filter(|row| matches!(row, Row::Message(message) if message.new_marker))
                .map(Row::key)
                .collect();
            assert_eq!(marked, ["u3"]);
        });
    }

    #[gpui_kit::test]
    fn a_message_somebody_deleted_leaves_the_chat_and_a_jump_to_it_says_so(
        cx: &mut TestAppContext,
    ) {
        const CHAT: &str = "demo-chat-atlas";
        let s = setup(cx);
        s.app.update(cx, |state, cx| {
            state.reload_sidebar(cx);
            state.select(Selection::Chat(CHAT.into()), cx)
        });
        cx.run_until_parked();
        s.view.update(cx, |view, cx| {
            let store = view.app.read(cx).store.clone();
            let mut gone = store.messages_by_id(CHAT, &["u3".to_owned()]).unwrap();
            let mut gone = gone.remove("u3").unwrap();
            gone.deleted = true;
            store.upsert_messages(&[gone]).unwrap();
            let current = view.current.as_mut().unwrap();
            current.first_unread = Some("u3".into());
            current.opened_at = Utc::now() + chrono::Duration::days(1);
            view.rebuild(false, cx);
            let marks = |row: &Row| matches!(row, Row::Message(message) if message.new_marker);
            assert!(view.rows.borrow().iter().all(|row| row.key() != "u3"));
            assert_eq!(
                view.rows.borrow().iter().filter(|row| marks(row)).count(),
                1
            );
            assert_eq!(view.notice, None);
            view.jump_to_message(CHAT, "u3", cx);
            assert!(view.notice.is_some());
        });
    }

    #[gpui_kit::test]
    fn an_unsent_reply_in_the_pane_holds_back_a_restart(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root, window, cx));
        })
        .unwrap();
        let pane = pane_of(&s.view, cx);
        cx.update_window(s.window, |_, window, cx| {
            assert!(!any_unsent_message(cx));
            let composer = pane.read(cx).composer.clone();
            composer.update(cx, |composer, cx| {
                composer.set_text("half a reply", window, cx)
            });
            assert!(any_unsent_message(cx));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_new_reply_shows_in_the_pane_and_under_the_post(cx: &mut TestAppContext) {
        let s = setup(cx);
        let root = s.answered.clone();
        cx.update_window(s.window, |_, window, cx| {
            s.view
                .update(cx, |view, cx| view.open_thread(root.clone(), window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let pane = pane_of(&s.view, cx);
        let counts = |cx: &mut TestAppContext| {
            let in_pane = pane.read_with(cx, |pane, _| {
                pane.rows
                    .borrow()
                    .iter()
                    .filter(|row| matches!(row, Row::Message(_)))
                    .count()
            });
            let under_post = s.view.read_with(cx, |view, _| {
                view.rows.borrow().iter().find_map(|row| match row {
                    Row::Post(post) if post.root.key == root => {
                        post.summary.as_ref().map(|summary| summary.reply_count)
                    }
                    _ => None,
                })
            });
            (in_pane, under_post.expect("the post shows its summary"))
        };
        let (in_pane, under_post) = counts(cx);
        assert_eq!(in_pane, under_post + 1, "the post and its replies");

        let first = s.store.thread_messages(CHANNEL, &root).unwrap();
        let first = first.last().unwrap();
        s.store
            .upsert_messages(&[MessageRecord {
                message_id: "one-more-reply".into(),
                created_at: first.created_at + chrono::Duration::seconds(30),
                body_html: "<p>One more</p>".into(),
                ..first.clone()
            }])
            .unwrap();
        s.app
            .update(cx, |_, cx| cx.emit(AppEvent::Messages(CHANNEL.into())));
        cx.run_until_parked();
        let (in_pane_now, under_post_now) = counts(cx);
        assert_eq!(in_pane_now, in_pane + 1);
        assert_eq!(under_post_now, under_post + 1);
    }
}

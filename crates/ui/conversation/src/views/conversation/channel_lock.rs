//! A channel or chat nobody, or not this user, can write in: Teams says why in place of the composer.
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{ChannelLock, ChatWriting};

use super::ConversationView;
use crate::app_state::Selection;
use crate::i18n::tr;
use crate::theme;

pub(super) const CHANNEL_LOCK_TAG: &str = "channel-lock-notice";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WriteLock {
    Channel { lock: ChannelLock, reply: bool },
    ChatOff,
    ChatDuringMeeting,
    ChatNotMember,
}

impl WriteLock {
    pub(super) fn text(self) -> String {
        let (lock, reply) = match self {
            WriteLock::Channel { lock, reply } => (lock, reply),
            WriteLock::ChatOff => return tr("conversation.locked_chat_off"),
            WriteLock::ChatDuringMeeting => return tr("conversation.locked_chat_during_meeting"),
            WriteLock::ChatNotMember => return tr("conversation.locked_chat_not_member"),
        };
        tr(match (lock, reply) {
            (ChannelLock::TeamArchived, _) => "conversation.locked_team_archived",
            (ChannelLock::ChannelArchived, _) => "conversation.locked_channel_archived",
            (ChannelLock::Muted, false) => "conversation.locked_muted_post",
            (ChannelLock::Muted, true) => "conversation.locked_muted_reply",
            (ChannelLock::Moderated, false) => "conversation.locked_moderated_post",
            (ChannelLock::Moderated, true) => "conversation.locked_moderated_reply",
        })
    }
}

pub(super) fn lock_notice(lock: WriteLock) -> impl IntoElement {
    h_flex()
        .debug_selector(|| CHANNEL_LOCK_TAG.into())
        .w_full()
        .p(px(12.))
        .rounded(px(10.))
        .bg(theme::surface())
        .text_size(theme::text_label())
        .text_color(theme::text_soft())
        .child(div().flex_1().min_w_0().child(lock.text()))
}

impl ConversationView {
    /// What keeps the composer on screen from writing: a new post, or a reply in an open thread.
    pub(super) fn write_lock(&self, cx: &App) -> Option<WriteLock> {
        if self.composer.read(cx).is_editing() {
            return None;
        }
        self.chat_lock(cx)
            .or_else(|| self.channel_lock(!self.in_feed(), cx))
    }

    fn chat_lock(&self, cx: &App) -> Option<WriteLock> {
        if self.draft_active {
            return None;
        }
        let Selection::Chat(chat_id) = &self.current.as_ref()?.selection else {
            return None;
        };
        let state = self.app.read(cx);
        let chat = state
            .sidebar
            .chats
            .iter()
            .find(|chat| chat.id == *chat_id)?;
        match chat.writing? {
            ChatWriting::Open => None,
            ChatWriting::Off => Some(WriteLock::ChatOff),
            ChatWriting::NotMember => Some(WriteLock::ChatNotMember),
            ChatWriting::DuringMeeting => state
                .running_meeting(chat_id)
                .is_none()
                .then_some(WriteLock::ChatDuringMeeting),
        }
    }

    pub(super) fn channel_lock(&self, reply: bool, cx: &App) -> Option<WriteLock> {
        if self.draft_active {
            return None;
        }
        let Selection::Channel(channel_id) = &self.current.as_ref()?.selection else {
            return None;
        };
        let access = self.app.read(cx).channel_access(channel_id);
        let lock = if reply {
            access.reply_lock
        } else {
            access.post_lock
        };
        lock.map(|lock| WriteLock::Channel { lock, reply })
    }

    pub(super) fn composer_or_lock(&self, cx: &App) -> AnyElement {
        match self.write_lock(cx) {
            Some(lock) => div()
                .px(px(20.))
                .when(self.in_pane, |notice| notice.px(px(12.)))
                .pb(px(12.))
                .child(lock_notice(lock))
                .into_any_element(),
            None => self.composer.clone().into_any_element(),
        }
    }
}

//! What a screen reader hears about the rows of the chat list and the app bar.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::*;
use store::{ChannelNotificationLevel, ChannelRecord, MessageImportance};

use super::{is_private_channel, is_shared_channel, preview_text, proposal_label};
use crate::data::PresenceKind;
use crate::i18n::tr;
use crate::local_previews::LocalPreview;
use crate::notice::truncated;
use crate::sidebar_model::{ChatItem, MentionBadge};
use crate::views::widgets::Unread;

/// The list reads as a tree: sections, then chats and teams, then the channels of a team.
/// Counted from 0: the Windows accessibility adapter adds 1.
pub(super) const SECTION_LEVEL: usize = 0;
pub(super) const ROW_LEVEL: usize = 1;
pub(super) const CHANNEL_LEVEL: usize = 2;
const LAST_LINE_LIMIT: usize = 120;
/// Only the Windows accessibility adapter passes on whether an element is expanded.
const EXPANDED_IS_REPORTED: bool = cfg!(target_os = "windows");

/// Whether the rows below a row are shown.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Fold {
    Open,
    Closed,
    /// A filter or the open channel shows them, so the row can't close.
    HeldOpen,
}

impl Fold {
    pub fn new(open: bool, held_open: bool) -> Self {
        match (open, held_open) {
            (_, true) => Self::HeldOpen,
            (true, false) => Self::Open,
            (false, false) => Self::Closed,
        }
    }

    pub fn is_open(self) -> bool {
        self != Self::Closed
    }

    fn change(self) -> Option<AccessibleAction> {
        match self {
            Self::Open => Some(AccessibleAction::Collapse),
            Self::Closed => Some(AccessibleAction::Expand),
            Self::HeldOpen => None,
        }
    }
}

pub(super) trait SpokenRow: StatefulInteractiveElement + Sized {
    fn tree_row(self, level: usize, label: String) -> Self {
        self.role(Role::TreeItem)
            .aria_level(level)
            .aria_label(label)
    }

    /// `act` runs for a click and for a screen reader's press. By default a press clicks the middle
    /// of the element, which hits something else when the row is scrolled out of view.
    fn on_press(self, act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        let act = Rc::new(act);
        let pressed = act.clone();
        self.on_click(move |event, window, cx| act(event, window, cx))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                pressed(&ClickEvent::default(), window, cx)
            })
    }

    /// Like `on_press`, for a row that opens and closes the rows below it.
    fn on_toggle(
        self,
        fold: Fold,
        act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let act = Rc::new(act);
        let toggled = act.clone();
        let row = self
            .aria_expanded(fold.is_open())
            .on_press(move |event, window, cx| act(event, window, cx));
        let Some(change) = fold.change() else {
            return row;
        };
        // A second request before the next frame asks for the same state again.
        let changed = Cell::new(false);
        row.on_a11y_action(change, move |_, window, cx| {
            if !changed.replace(true) {
                toggled(&ClickEvent::default(), window, cx)
            }
        })
    }
}

impl<E: StatefulInteractiveElement> SpokenRow for E {}

/// The parts that say something, with a short pause between them.
pub(in crate::views) fn joined(parts: impl IntoIterator<Item = String>) -> String {
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join(", ")
}

pub(in crate::views) fn counted(name: &str, count: u32) -> String {
    format!("{name}: {count}")
}

pub(in crate::views) fn unread_words(unread: Unread) -> String {
    let word = tr("sidebar.row_unread");
    match unread {
        Unread::None => String::new(),
        Unread::Silent | Unread::Dot => word,
        Unread::Count(count) => counted(&word, count),
    }
}

/// `compact`: the row shows no last line, so it is not read either.
pub(super) fn chat_label(
    item: &ChatItem,
    presence: Option<PresenceKind>,
    local_preview: Option<&LocalPreview>,
    proposal_agent: Option<&str>,
    compact: bool,
) -> String {
    let last_line = match proposal_agent {
        Some(agent) => proposal_label(agent),
        None if compact => String::new(),
        None => last_line(item, local_preview),
    };
    joined([
        item.title.clone(),
        presence.map(PresenceKind::label).unwrap_or_default(),
        unread_words(item.unread),
        muted_words(item.muted),
        importance_words(item.importance),
        last_line,
        item.time_label.clone(),
    ])
}

fn last_line(item: &ChatItem, local_preview: Option<&LocalPreview>) -> String {
    let line = match local_preview {
        Some(LocalPreview::Draft(text)) => format!("{} {text}", tr("sidebar.draft_prefix")),
        Some(LocalPreview::NotSent) => tr("sidebar.not_sent"),
        None => preview_text(&item.preview)
            .map(|(text, _)| text)
            .unwrap_or_default(),
    };
    truncated(&line, LAST_LINE_LIMIT)
}

fn muted_words(muted: bool) -> String {
    if muted {
        tr("sidebar.row_muted")
    } else {
        String::new()
    }
}

fn importance_words(importance: MessageImportance) -> String {
    match importance {
        MessageImportance::Normal => String::new(),
        MessageImportance::High => tr("state.delivery.important"),
        MessageImportance::Urgent => tr("state.delivery.urgent"),
    }
}

/// `team`: only for a row that shows the name of its team.
pub(super) fn channel_label(
    channel: &ChannelRecord,
    team: Option<&str>,
    unread: bool,
    badge: Option<MentionBadge>,
    notifications: ChannelNotificationLevel,
    live: bool,
    time: String,
) -> String {
    let unread = if unread { Unread::Dot } else { Unread::None };
    joined([
        channel.name.clone(),
        team.unwrap_or_default().to_owned(),
        privacy_words(channel),
        live_words(live),
        unread_words(unread),
        badge.map(mention_words).unwrap_or_default(),
        notification_words(notifications),
        time,
    ])
}

fn privacy_words(channel: &ChannelRecord) -> String {
    if is_private_channel(channel) {
        tr("calls.meeting.private")
    } else if is_shared_channel(channel) {
        tr("sidebar.shared_channel")
    } else {
        String::new()
    }
}

fn mention_words(badge: MentionBadge) -> String {
    match badge {
        MentionBadge::Count(count) => counted(&tr("sidebar.quick_view.mentions"), count),
        MentionBadge::Channel => tr("settings.notifications.channel_mentions"),
        MentionBadge::Team => tr("settings.notifications.team_mentions"),
    }
}

fn notification_words(level: ChannelNotificationLevel) -> String {
    let level = match level {
        ChannelNotificationLevel::Feed => return String::new(),
        ChannelNotificationLevel::BannerAndFeed => tr("sidebar.notify_banner_activity"),
        ChannelNotificationLevel::Off => tr("sidebar.notify_off"),
    };
    format!("{}: {level}", tr("sidebar.notifications"))
}

pub(super) fn live_words(live: bool) -> String {
    if live {
        tr("state.call.title_meeting_started")
    } else {
        String::new()
    }
}

/// A section or a team, with what its header shows about the rows it hides.
pub(super) fn group_label(
    name: &str,
    open: bool,
    unread: Unread,
    badge: Option<MentionBadge>,
    live: bool,
) -> String {
    joined([
        name.to_owned(),
        live_words(live),
        unread_words(unread),
        badge.map(mention_words).unwrap_or_default(),
        open_words(open, EXPANDED_IS_REPORTED),
    ])
}

fn open_words(open: bool, reported: bool) -> String {
    match (reported, open) {
        (true, _) => String::new(),
        (false, true) => tr("sidebar.expanded"),
        (false, false) => tr("sidebar.collapsed"),
    }
}

#[cfg(test)]
mod tests {
    use store::{ChannelNotificationLevel, ChannelRecord, MessageImportance};

    use super::{channel_label, chat_label, open_words};
    use crate::data::PresenceKind;
    use crate::i18n::locale_test_lock;
    use crate::local_previews::LocalPreview;
    use crate::sidebar_model::{AvatarSpec, ChatItem, MentionBadge, Preview};
    use crate::views::widgets::Unread;

    fn chat() -> ChatItem {
        ChatItem {
            id: "chat".into(),
            title: "Mara Lindqvist".into(),
            time_label: "13:38".into(),
            preview: Preview::Text {
                prefix: None,
                text: "See you soon".into(),
            },
            unread: Unread::None,
            importance: MessageImportance::Normal,
            muted: false,
            is_group: false,
            member_count: 2,
            avatar: AvatarSpec::Meeting,
            presence_user: None,
            folder_id: None,
            team_id: None,
            reorderable: false,
        }
    }

    fn group() -> ChatItem {
        ChatItem {
            title: "Release planning".into(),
            preview: Preview::Text {
                prefix: Some("Lea".into()),
                text: "Tag the release".into(),
            },
            is_group: true,
            ..chat()
        }
    }

    #[test]
    fn a_chat_row_reads_what_it_shows() {
        let _english = locale_test_lock();
        let with = |change: fn(&mut ChatItem)| {
            let mut item = chat();
            change(&mut item);
            item
        };
        let draft = LocalPreview::Draft("Almost done".into());
        let not_sent = LocalPreview::NotSent;
        let cases = [
            (chat(), None, None, "Mara Lindqvist, See you soon, 13:38"),
            (
                chat(),
                Some(PresenceKind::Available),
                None,
                "Mara Lindqvist, Available, See you soon, 13:38",
            ),
            (
                chat(),
                Some(PresenceKind::Unknown),
                None,
                "Mara Lindqvist, See you soon, 13:38",
            ),
            (
                group(),
                None,
                None,
                "Release planning, Lea: Tag the release, 13:38",
            ),
            (
                with(|item| item.unread = Unread::Dot),
                None,
                None,
                "Mara Lindqvist, Unread, See you soon, 13:38",
            ),
            (
                with(|item| {
                    item.unread = Unread::Count(120);
                    item.importance = MessageImportance::Urgent;
                }),
                Some(PresenceKind::Busy),
                None,
                "Mara Lindqvist, Busy, Unread: 120, Urgent, See you soon, 13:38",
            ),
            (
                with(|item| {
                    item.unread = Unread::Count(3);
                    item.muted = true;
                }),
                None,
                None,
                "Mara Lindqvist, Unread: 3, Muted, See you soon, 13:38",
            ),
            (
                chat(),
                None,
                Some(&draft),
                "Mara Lindqvist, Draft: Almost done, 13:38",
            ),
            (
                chat(),
                None,
                Some(&not_sent),
                "Mara Lindqvist, Not sent, 13:38",
            ),
            (
                with(|item| item.preview = Preview::Deleted),
                None,
                None,
                "Mara Lindqvist, This message was deleted, 13:38",
            ),
            (
                with(|item| {
                    item.preview = Preview::Empty;
                    item.time_label = String::new();
                }),
                None,
                None,
                "Mara Lindqvist",
            ),
        ];
        for (item, presence, local, expected) in cases {
            assert_eq!(chat_label(&item, presence, local, None, false), expected);
        }
    }

    #[test]
    fn a_long_title_is_read_whole_and_a_long_last_line_is_cut() {
        let _english = locale_test_lock();
        let title = "Quarterly planning ".repeat(10).trim_end().to_owned();
        let item = ChatItem {
            title: title.clone(),
            preview: Preview::Text {
                prefix: None,
                text: "a".repeat(500),
            },
            ..chat()
        };
        assert_eq!(
            chat_label(&item, None, None, None, false),
            format!("{title}, {}..., 13:38", "a".repeat(120))
        );
    }

    #[test]
    fn a_compact_chat_row_keeps_its_last_line_to_itself_but_tells_a_proposal() {
        let _english = locale_test_lock();
        let draft = LocalPreview::Draft("Almost done".into());
        assert_eq!(
            chat_label(&chat(), None, Some(&draft), None, true),
            "Mara Lindqvist, 13:38"
        );
        for compact in [true, false] {
            assert_eq!(
                chat_label(&chat(), None, Some(&draft), Some("Claude"), compact),
                "Mara Lindqvist, Proposal from Claude, 13:38"
            );
        }
    }

    #[test]
    fn a_channel_reads_its_marks() {
        let _english = locale_test_lock();
        let channel = |membership: Option<&str>| ChannelRecord {
            id: "channel".into(),
            team_id: "team".into(),
            name: "Incidents".into(),
            membership_type: membership.map(str::to_owned),
            last_message_at: None,
            unread: false,
        };
        let quiet = ChannelNotificationLevel::Feed;
        assert_eq!(
            channel_label(
                &channel(None),
                None,
                false,
                None,
                quiet,
                false,
                String::new()
            ),
            "Incidents"
        );
        assert_eq!(
            channel_label(
                &channel(Some("shared")),
                Some("Platform"),
                true,
                Some(MentionBadge::Count(2)),
                ChannelNotificationLevel::Off,
                true,
                "12:10".into(),
            ),
            "Incidents, Platform, Shared channel, Meeting started, Unread, Mentions: 2, \
             Notifications: Off, 12:10"
        );
        assert_eq!(
            channel_label(
                &channel(Some("private")),
                None,
                true,
                Some(MentionBadge::Channel),
                quiet,
                false,
                String::new(),
            ),
            "Incidents, Private, Unread, Channel @mentions"
        );
    }

    /// Saying it twice would be noise where the platform already reports the state.
    #[test]
    fn open_and_closed_are_words_only_where_the_platform_does_not_tell() {
        let _english = locale_test_lock();
        assert_eq!(open_words(true, false), "Expanded");
        assert_eq!(open_words(false, false), "Collapsed");
        assert_eq!(open_words(true, true), "");
        assert_eq!(open_words(false, true), "");
    }
}

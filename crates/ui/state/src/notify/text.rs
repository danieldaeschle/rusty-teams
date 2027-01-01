use std::ops::Range;
use std::path::PathBuf;

use teams_core::PreviewEmoji;

use super::rules::{ChatKind, Preview};
use super::stack::ToastModel;
use crate::format;
use crate::importance::urgent_toast_title;

/// Blank room a picture is painted into, about as wide as it. No-break spaces stay on one line
/// and show nothing when the line limit cuts through them.
pub const PICTURE_ROOM: &str = "\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}\u{a0}";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastText {
    pub title: String,
    pub subtitle: String,
    pub preview: String,
    pub image_only: bool,
    /// The org emoji in `preview`, by their place in it.
    pub emoji: Vec<PreviewEmoji>,
    /// The names of mentioned people in `preview`.
    pub mentions: Vec<Range<usize>>,
}

/// The preview as the app's own card draws it: each picture is painted into its [`PICTURE_ROOM`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrawnPreview {
    pub text: String,
    pub images: Vec<(Range<usize>, PathBuf)>,
    pub mentions: Vec<Range<usize>>,
}

impl ToastText {
    /// `picture` gives the local file of an emoji's URL. Without one the emoji keeps its `:name:`.
    pub fn drawn_preview(&self, mut picture: impl FnMut(&str) -> Option<PathBuf>) -> DrawnPreview {
        let mut drawn = DrawnPreview::default();
        let mut mentions = self.mentions.iter().peekable();
        let mut copied_to = 0;
        for emoji in &self.emoji {
            let Some(path) = picture(&emoji.url) else {
                continue;
            };
            while let Some(range) = mentions.next_if(|range| range.end <= emoji.range.start) {
                drawn.mentions.push(moved(range, copied_to, &drawn.text));
            }
            drawn
                .text
                .push_str(&self.preview[copied_to..emoji.range.start]);
            // Rooms side by side would not wrap: give the line a place to break.
            if drawn.text.ends_with(PICTURE_ROOM) {
                drawn.text.push(' ');
            }
            let start = drawn.text.len();
            drawn.text.push_str(PICTURE_ROOM);
            drawn.images.push((start..drawn.text.len(), path));
            copied_to = emoji.range.end;
        }
        for range in mentions {
            drawn.mentions.push(moved(range, copied_to, &drawn.text));
        }
        drawn.text.push_str(&self.preview[copied_to..]);
        drawn
    }

    pub fn narration(&self) -> String {
        format!("{}, {}, {}", self.title, self.subtitle, self.preview)
    }
}

/// `range` of the preview in the drawn text, which holds everything before `copied_to` already.
fn moved(range: &Range<usize>, copied_to: usize, drawn: &str) -> Range<usize> {
    let at = |edge: usize| edge - copied_to + drawn.len();
    at(range.start)..at(range.end)
}

pub fn describe(model: &ToastModel, preview_on: bool) -> ToastText {
    let unknown_sender = app_base::ui_locale::tr("state.message.unknown_author");
    let sender = if model.sender_name.trim().is_empty() {
        unknown_sender.as_str()
    } else {
        model.sender_name.as_str()
    };
    let title = match &model.kind {
        _ if model.urgent => urgent_toast_title(sender),
        ChatKind::Group { .. } => model.chat_title.clone(),
        ChatKind::Direct | ChatKind::Channel { .. } => sender.to_owned(),
    };
    let subtitle = match &model.org {
        Some(org) => org.name.clone(),
        None if model.reminder => app_base::ui_locale::tr("state.reminder.toast_subtitle"),
        None if model.event.is_some() => app_base::ui_locale::tr("rail.calendar"),
        None => subtitle_of(&model.kind),
    };
    let body = match model.preview.text() {
        Some(text) if preview_on || (model.status_change && model.event.is_none()) => {
            text.to_owned()
        }
        None if preview_on => app_base::ui_locale::tr("state.notify.image"),
        _ if model.reminder => app_base::ui_locale::tr("state.reminder.toast_hidden"),
        _ if model.event.is_some() => String::new(),
        _ => app_base::ui_locale::tr("state.notify.new_message"),
    };
    let prefix = if preview_on && model.kind != ChatKind::Direct {
        format!("{}: ", format::first_name(sender))
    } else {
        String::new()
    };
    let emoji = if preview_on {
        model
            .preview
            .emoji()
            .iter()
            .map(|emoji| PreviewEmoji {
                range: emoji.range.start + prefix.len()..emoji.range.end + prefix.len(),
                url: emoji.url.clone(),
            })
            .collect()
    } else {
        Vec::new()
    };
    let mentions = if preview_on {
        (model.preview.mentions().iter())
            .map(|range| range.start + prefix.len()..range.end + prefix.len())
            .collect()
    } else {
        Vec::new()
    };
    ToastText {
        title,
        subtitle,
        preview: format!("{prefix}{body}"),
        image_only: preview_on && model.preview == Preview::Image,
        emoji,
        mentions,
    }
}

fn subtitle_of(kind: &ChatKind) -> String {
    match kind {
        ChatKind::Direct => app_base::ui_locale::tr("state.notify.direct"),
        ChatKind::Group { member_count } => app_base::ui_locale::tr_with(
            "state.notify.group_people",
            &[("count", &member_count.to_string())],
        ),
        ChatKind::Channel { team, channel } => format!("{team} > {channel}"),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::notify::stack::{Fade, ReplyState, ToastTimer};

    fn model(kind: ChatKind, preview: Preview) -> ToastModel {
        ToastModel {
            id: 1,
            conversation_id: "c".into(),
            message_id: "m".into(),
            message_at: None,
            kind,
            chat_title: "Retro-Team".into(),
            sender_id: None,
            sender_name: "Priya Nair".into(),
            preview,
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(Instant::now(), false),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: Default::default(),
            reply_origin: None,
            answering: None,
            reaction: Default::default(),
            hovered: false,
            time: "14:30".into(),
            queued: false,
            dismissed: false,
            fade: Fade::shown(Instant::now()),
            agent: None,
            status_change: false,
            event: None,
            reminder: false,
            urgent: false,
            os_sound: false,
            org: None,
            source: None,
            watched_by: None,
        }
    }

    #[test]
    fn direct_shows_sender_and_plain_preview() {
        let text = describe(
            &model(ChatKind::Direct, Preview::Text("Hello".into())),
            true,
        );
        assert_eq!(text.title, "Priya Nair");
        assert_eq!(text.subtitle, "Direct");
        assert_eq!(text.preview, "Hello");
    }

    #[test]
    fn a_reminder_says_so_and_hides_the_text_when_previews_are_off() {
        let mut reminder = model(ChatKind::Direct, Preview::Text("Numbers?".into()));
        reminder.reminder = true;
        let shown = describe(&reminder, true);
        assert_eq!(shown.subtitle, "Reminder");
        assert_eq!(shown.preview, "Numbers?");
        assert_ne!(describe(&reminder, false).preview, "Numbers?");
    }

    #[test]
    fn urgent_names_the_sender_like_teams() {
        let mut urgent = model(
            ChatKind::Group { member_count: 5 },
            Preview::Text("Server down".into()),
        );
        urgent.urgent = true;
        let text = describe(&urgent, true);
        assert_eq!(text.title, "Priya Nair sent an urgent message");
        assert_eq!(text.subtitle, "Group, 5 people");
        assert_eq!(text.preview, "Priya: Server down");
    }

    #[test]
    fn group_shows_chat_title_and_prefixes_sender() {
        let text = describe(
            &model(
                ChatKind::Group { member_count: 5 },
                Preview::Text("Hi".into()),
            ),
            true,
        );
        assert_eq!(text.title, "Retro-Team");
        assert_eq!(text.subtitle, "Group, 5 people");
        assert_eq!(text.preview, "Priya: Hi");
    }

    #[test]
    fn channel_shows_path_and_prefixes_sender() {
        let kind = ChatKind::Channel {
            team: "Platform".into(),
            channel: "Releases".into(),
        };
        let text = describe(&model(kind, Preview::Text("Go".into())), true);
        assert_eq!(text.title, "Priya Nair");
        assert_eq!(text.subtitle, "Platform > Releases");
        assert_eq!(text.preview, "Priya: Go");
    }

    #[test]
    fn preview_off_hides_content_but_keeps_name() {
        let text = describe(
            &model(ChatKind::Direct, Preview::Text("geheim".into())),
            false,
        );
        assert_eq!(text.preview, "New message");
        assert!(!text.narration().contains("geheim"));
    }

    fn emoji_preview() -> Preview {
        Preview::EmojiText(teams_core::TextPreview {
            mentions: vec![0..2, 17..18],
            text: "ok :ship: :party:!".into(),
            emoji: vec![
                PreviewEmoji {
                    range: 3..9,
                    url: "ship".into(),
                },
                PreviewEmoji {
                    range: 10..17,
                    url: "party".into(),
                },
            ],
        })
    }

    #[test]
    fn org_emoji_give_way_to_their_picture_behind_the_sender_prefix() {
        let text = describe(
            &model(ChatKind::Group { member_count: 5 }, emoji_preview()),
            true,
        );
        assert_eq!(text.preview, "Priya: ok :ship: :party:!");
        let drawn = text.drawn_preview(|url| Some(PathBuf::from(url)));
        assert_eq!(
            drawn.text,
            format!("Priya: ok {PICTURE_ROOM} {PICTURE_ROOM}!")
        );
        let pictures: Vec<_> = drawn
            .images
            .iter()
            .map(|(range, path)| (&drawn.text[range.clone()], path.to_str().unwrap()))
            .collect();
        assert_eq!(pictures, [(PICTURE_ROOM, "ship"), (PICTURE_ROOM, "party")]);
        let mentions: Vec<_> = (drawn.mentions.iter())
            .map(|range| &drawn.text[range.clone()])
            .collect();
        assert_eq!(mentions, ["ok", "!"]);
    }

    #[test]
    fn pictures_side_by_side_can_wrap() {
        let mut text = describe(&model(ChatKind::Direct, emoji_preview()), true);
        text.preview = "ok :ship::party:!".into();
        text.emoji[1].range = 9..16;
        let drawn = text.drawn_preview(|url| Some(PathBuf::from(url)));
        assert_eq!(drawn.text, format!("ok {PICTURE_ROOM} {PICTURE_ROOM}!"));
        assert_eq!(&drawn.text[drawn.images[1].0.clone()], PICTURE_ROOM);
    }

    #[test]
    fn an_org_emoji_without_its_picture_keeps_its_name() {
        let text = describe(&model(ChatKind::Direct, emoji_preview()), true);
        let drawn = text.drawn_preview(|url| (url == "party").then(|| PathBuf::from(url)));
        assert_eq!(drawn.text, format!("ok :ship: {PICTURE_ROOM}!"));
        assert_eq!(drawn.images.len(), 1);
    }

    #[test]
    fn preview_off_hides_org_emoji_too() {
        let text = describe(&model(ChatKind::Direct, emoji_preview()), false);
        assert_eq!(text.preview, "New message");
        assert!(text.emoji.is_empty());
    }

    #[test]
    fn image_only_is_flagged() {
        let text = describe(&model(ChatKind::Direct, Preview::Image), true);
        assert_eq!(text.preview, "Image");
        assert!(text.image_only);
    }
}

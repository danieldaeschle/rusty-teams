use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use app_base::format::Zone;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use gpui_kit::Image;
use store::{MessageImportance, MessageRecord};
use teams_core::roster_event::{RosterEvent, roster_event};
use teams_core::{
    AdaptiveCard, AnnouncementBanner, BotNotes, CallEvent, CallPhase, CrossPostMark, Draft,
    EmailDetails, FileCard, ForwardHeader, ForwardInfo, ImageRef, JumboEmoji, LinkPreview,
    MentionInput, PolicyMark, ReactionInfo, Span, VoiceNote, adaptive_cards_from_attachments,
    attachments, call_event, card_texts, files, files_from_attachments, forwarded_texts, forwards,
    images, is_forwarded, jumbo_emoji, link_preview_with_attachments, linked_message_spans_with,
    meeting_link_in_html, message_spans, quotes, reactions, readable_text, rename_quoted_senders,
    translated_spans, voice_notes,
};

pub use crate::call_rows::{
    CallCard, CallIcon, CallNotice, CallParticipant, MeetingInfo, MeetingSlot, RecapCard,
    RecordingCard,
};
use crate::call_rows::{CallClock, CallNames, CallSource, CallTimeline, call_card, roster_card};
use crate::card_state::CardOverride;
use crate::chat_settings_actions::ChannelPostOrder;
use crate::format;
use crate::notify::incoming::mentions_me;
use crate::reaction_model::{Reactor, UNKNOWN_REACTOR};
use crate::render::blocks::{Inline, strip_image_placeholders};
use crate::render::{Block, layout_blocks, layout_message_blocks, mark_mentions_of_me};
use crate::sidebar_model::{AvatarSpec, ChannelKind};
use crate::translation::{TranslationContext, TranslationLine};

const POST_VISIBLE_REPLIES: usize = 3;

pub const LOAD_OLDER_KEY: &str = "load-older";
pub const LOAD_NEWER_KEY: &str = "load-newer";
pub fn unknown_author() -> String {
    app_base::ui_locale::tr("state.message.unknown_author")
}
const TEAMS_EMOTICON_SIZE: &str = "50";
const SERIES_GAP_MINUTES: i64 = 5;
const CORNER_RADIUS: f32 = 14.;
const CORNER_SERIES: f32 = 4.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionChip {
    pub reaction_type: String,
    pub label: String,
    pub click_glyph: String,
    pub count: usize,
    pub mine: bool,
    pub reactors: Vec<Reactor>,
}

impl ReactionChip {
    pub fn glyph(&self) -> String {
        reaction_glyph(&self.reaction_type)
    }

    pub fn custom_emoji_image(&self) -> Option<ImageRef> {
        custom_emoji_image(&self.reaction_type)
    }
}

/// Text for places without images: the org emoji's name instead of its raw key.
pub fn reaction_text(reaction_type: &str) -> String {
    match chatsvc::custom_emoji(reaction_type) {
        Some(emoji) => format!(":{}:", emoji.name),
        None => reaction_glyph(reaction_type),
    }
}

pub fn custom_emoji_image(reaction_type: &str) -> Option<ImageRef> {
    let Some(emoji) = chatsvc::custom_emoji(reaction_type) else {
        return teams_emoticon_image(reaction_type);
    };
    Some(ImageRef {
        id: emoji.object_id.to_owned(),
        url: emoji.image_url(),
        width: None,
        height: None,
        alt: Some(emoji.name.to_owned()),
    })
}

fn teams_emoticon_image(reaction_type: &str) -> Option<ImageRef> {
    let glyph = reaction_glyph(reaction_type);
    if !(glyph.starts_with('(') && glyph.ends_with(')')) {
        return None;
    }
    let tag = app_ui_kit::emoticons::send_tag(&glyph)?;
    Some(ImageRef {
        id: format!("emoticon-{}", tag.id),
        url: tag.image_url.replace("{size}", TEAMS_EMOTICON_SIZE),
        width: None,
        height: None,
        alt: Some(tag.title),
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Series {
    pub has_prev: bool,
    pub has_next: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Corners {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

pub fn bubble_corners(own: bool, series: Series) -> Corners {
    let joined = |joined: bool| if joined { CORNER_SERIES } else { CORNER_RADIUS };
    if own {
        Corners {
            top_left: CORNER_RADIUS,
            top_right: joined(series.has_prev),
            bottom_right: joined(series.has_next),
            bottom_left: CORNER_RADIUS,
        }
    } else {
        Corners {
            top_left: joined(series.has_prev),
            top_right: CORNER_RADIUS,
            bottom_right: CORNER_RADIUS,
            bottom_left: joined(series.has_next),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Receipt {
    #[default]
    Hidden,
    Sent,
    Read,
    ReadLive,
}

pub fn receipt_label(state: &teams_core::ReceiptState) -> Option<String> {
    match state {
        teams_core::ReceiptState::Sent => Some(app_base::ui_locale::tr("state.receipt.sent")),
        teams_core::ReceiptState::Read {
            readers,
            total_others,
        } if *total_others > 1 => {
            if state.read_by_everyone() {
                Some(app_base::ui_locale::tr("state.receipt.seen_by_everyone"))
            } else {
                let names: Vec<&str> = readers.iter().map(|reader| reader.name.as_str()).collect();
                Some(app_base::ui_locale::tr_with(
                    "state.receipt.seen_by",
                    &[("names", &names.join(", "))],
                ))
            }
        }
        teams_core::ReceiptState::Read { .. } => {
            Some(app_base::ui_locale::tr("state.receipt.seen"))
        }
        teams_core::ReceiptState::Unknown => None,
    }
}

/// Who read an own message in a group chat, for its "Read by" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadBy {
    pub names: Vec<String>,
    pub total: usize,
}

/// `None` in a 1:1 chat, where the tick says it all, and while nobody has read the message.
pub fn read_by(state: teams_core::ReceiptState) -> Option<ReadBy> {
    match state {
        teams_core::ReceiptState::Read {
            readers,
            total_others,
        } if total_others > 1 => Some(ReadBy {
            names: readers.into_iter().map(|reader| reader.name).collect(),
            total: total_others,
        }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduledState {
    Waiting,
    DeliveryFailed,
    ChangeFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    Sending,
    Failed(String),
    Scheduled(ScheduledState),
}

/// An image of a message that is still being sent, shown from its local bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalImage {
    pub image: Arc<Image>,
    pub size: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageRow {
    pub key: String,
    pub conversation_id: String,
    pub author: String,
    pub sender_id: Option<String>,
    pub application_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub series: Series,
    pub time: String,
    pub day_header: Option<String>,
    /// The day beside the time, when this message starts a group. None today, and right below the line of the day.
    pub group_day: Option<String>,
    pub blocks: Vec<Block>,
    pub mentions_me: bool,
    pub jumbo: Option<Vec<JumboEmoji>>,
    pub edited: bool,
    pub deleted: bool,
    /// Deleted by the retention policy of the organization.
    pub expired: bool,
    pub reactions: Vec<ReactionChip>,
    pub images: Vec<ImageRef>,
    pub local_images: Vec<LocalImage>,
    pub sent_previews: Vec<LocalImage>,
    pub files: Vec<FileCard>,
    pub voice_notes: Vec<VoiceNote>,
    /// The replies below this message in a chat with threads.
    pub thread: Option<Box<ThreadSummary>>,
    /// The thread of a reply that was sent to the chat as well.
    pub replied_in: Option<Box<RepliedIn>>,
    pub link_preview: Option<LinkPreview>,
    pub meeting_link: Option<String>,
    pub adaptive_cards: Vec<AdaptiveCard>,
    pub subject: Option<String>,
    pub banner: Option<AnnouncementBanner>,
    pub importance: MessageImportance,
    pub new_marker: bool,
    pub reply_root: Option<String>,
    pub delivery: Delivery,
    pub own: bool,
    pub receipt: Receipt,
    pub receipt_label: Option<String>,
    pub forwarded: bool,
    /// What Teams shows beside the message of a bot.
    pub bot_notes: Option<BotNotes>,
    pub policy_mark: Option<PolicyMark>,
    /// Set for a post that is in several channels.
    pub cross_post: Option<CrossPostMark>,
    /// Somebody else's post that only its author and the moderators answer.
    pub replies_limited: bool,
    /// Only for a post that came by email.
    pub email: Option<EmailDetails>,
    pub translation: Option<TranslationLine>,
    pub call: Option<CallCard>,
}

impl MessageRow {
    /// Whose picture the row shows: the sender, or `28:<bot id>` for a message an app sent.
    pub fn avatar_id(&self) -> Option<String> {
        self.sender_id.clone().or_else(|| {
            let bot_id = self.application_id.as_deref()?;
            Some(if store::is_bot_id(bot_id) {
                bot_id.to_owned()
            } else {
                format!("{}{bot_id}", store::BOT_MRI_PREFIX)
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartInfo {
    pub title: String,
    pub user_id: Option<String>,
    pub avatar_name: String,
    /// What the chat list shows for a chat with several people.
    pub group_avatar: Option<AvatarSpec>,
    pub notes: bool,
}

pub const START_KEY: &str = "conversation-start";

#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    LoadOlder,
    LoadNewer,
    Start(StartInfo),
    Skeleton(Skeleton),
    Message(Box<MessageRow>),
    Post(Box<PostRow>),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Skeleton {
    pub key: &'static str,
    pub own: bool,
    pub width_ratio: f32,
    pub lines: u8,
}

const SKELETON_PLACEHOLDERS: [Skeleton; 4] = [
    Skeleton {
        key: "skeleton-0",
        own: false,
        width_ratio: 0.42,
        lines: 1,
    },
    Skeleton {
        key: "skeleton-1",
        own: true,
        width_ratio: 0.3,
        lines: 1,
    },
    Skeleton {
        key: "skeleton-2",
        own: true,
        width_ratio: 0.48,
        lines: 2,
    },
    Skeleton {
        key: "skeleton-3",
        own: false,
        width_ratio: 0.26,
        lines: 1,
    },
];

pub fn placeholder_rows() -> Vec<Row> {
    SKELETON_PLACEHOLDERS
        .into_iter()
        .map(Row::Skeleton)
        .collect()
}

fn sender_key(row: &MessageRow) -> &str {
    row.sender_id.as_deref().unwrap_or(&row.author)
}

fn continues_series(previous: &MessageRow, next: &MessageRow) -> bool {
    previous.call.is_none()
        && next.call.is_none()
        && next.day_header.is_none()
        && !next.new_marker
        && next.replied_in.is_none()
        && sender_key(previous) == sender_key(next)
        && next.created_at - previous.created_at < Duration::minutes(SERIES_GAP_MINUTES)
        && next.created_at >= previous.created_at
}

pub fn assign_series(rows: &mut [Row]) {
    let mut previous: Option<usize> = None;
    for index in 0..rows.len() {
        let Row::Message(message) = &mut rows[index] else {
            previous = None;
            continue;
        };
        message.series = Series::default();
        if let Some(before) = previous {
            let joined = match (&rows[before], &rows[index]) {
                (Row::Message(a), Row::Message(b)) => continues_series(a, b),
                _ => false,
            };
            if joined {
                if let Row::Message(a) = &mut rows[before] {
                    a.series.has_next = true;
                }
                if let Row::Message(b) = &mut rows[index] {
                    b.series.has_prev = true;
                }
            }
        }
        previous = Some(index);
    }
}

/// A message being sent opens a new day itself. Otherwise the line would only come with the copy
/// from the server and push the chat up a second time.
/// `last_day` is the latest day above it, from `latest_day`, and is moved on for the next one.
pub fn open_day(last_day: &mut Option<NaiveDate>, sending: &mut MessageRow, context: &RowContext) {
    let day = day_of(sending, context);
    if last_day.is_none_or(|last_day| last_day < day) {
        sending.day_header = Some(format::day_label(day, context.today));
        *last_day = Some(day);
    }
}

pub fn latest_day(rows: &[Row], context: &RowContext) -> Option<NaiveDate> {
    let messages = rows.iter().flat_map(Row::messages);
    messages.map(|row| day_of(row, context)).max()
}

fn day_of(row: &MessageRow, context: &RowContext) -> NaiveDate {
    context.offset.at(row.created_at).date_naive()
}

impl Row {
    pub fn key(&self) -> &str {
        match self {
            Row::LoadOlder => LOAD_OLDER_KEY,
            Row::LoadNewer => LOAD_NEWER_KEY,
            Row::Start(_) => START_KEY,
            Row::Skeleton(skeleton) => skeleton.key,
            Row::Message(message) => &message.key,
            Row::Post(post) => &post.root.key,
        }
    }

    pub fn messages(&self) -> Box<dyn Iterator<Item = &MessageRow> + '_> {
        match self {
            Row::Message(message) => Box::new(std::iter::once(message.as_ref())),
            Row::Post(post) => Box::new(post.messages()),
            Row::LoadOlder | Row::LoadNewer | Row::Start(_) | Row::Skeleton(_) => {
                Box::new(std::iter::empty())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PostRow {
    pub root: MessageRow,
    pub replies: Vec<MessageRow>,
    pub hidden_reply_count: usize,
    pub hidden_repliers: Vec<String>,
    pub is_new: bool,
    /// Set in a Threads channel, where the replies stay collapsed behind it.
    pub summary: Option<ThreadSummary>,
    /// Set on a reply that was also sent to the channel: the thread it belongs to.
    pub replied_in: Option<RepliedIn>,
}

/// "Replied in thread: <what the post says>", above a reply that is also a post of the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepliedIn {
    pub root_id: String,
    /// The subject of the thread's post, else the start of its text; empty when it is not loaded.
    pub preview: String,
}

/// What a Threads channel shows under a post instead of its replies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadSummary {
    pub reply_count: usize,
    /// Each person once, in the order of their first reply.
    pub repliers: Vec<Replier>,
    pub last_reply_at: Option<DateTime<Utc>>,
    /// "3 replies".
    pub count_label: String,
    /// "Last reply 12:12"; none while there is no reply.
    pub last_reply_label: Option<String>,
    /// Somebody else replied since I last read the chat.
    pub is_new: bool,
    /// The latest reply of somebody else that stands only in the thread and that I did not answer.
    unanswered_at: Option<DateTime<Utc>>,
    /// When and what I wrote in my latest stored replies. A reply still sending is the same one
    /// once its stored copy has arrived, and then counts once.
    own_replies: Vec<(DateTime<Utc>, String)>,
}

impl ThreadSummary {
    /// For a thread of a chat, which is out of sight there: nothing else says that it has a new
    /// reply. In a channel "New" is for the post itself ([`PostRow::mark_new_after`]).
    pub fn mark_new_after(&mut self, read_until: DateTime<Utc>) {
        self.is_new = self.unanswered_at.is_some_and(|at| at > read_until);
    }

    /// A reply still on its way counts like a stored one, so the footer does not wait for it. Not
    /// when its stored copy is already in: the send ends a moment after the copy arrives.
    fn add_local_reply(&mut self, reply: &MessageRow) {
        let text = reply_text(&reply.blocks);
        let stored_already = !text.is_empty()
            && self.own_replies.iter().any(|(at, stored)| {
                *stored == text && (*at - reply.created_at).abs() <= STORED_COPY_WINDOW
            });
        if stored_already {
            return;
        }
        self.reply_count += 1;
        self.count_label = replies_label(self.reply_count, &[]);
        let known = self
            .repliers
            .iter()
            .any(|known| match (&known.sender_id, &reply.sender_id) {
                (Some(known), Some(sender)) => known == sender,
                _ => {
                    known.sender_id.is_none()
                        && reply.sender_id.is_none()
                        && known.name == reply.author
                }
            });
        if !known {
            self.repliers.push(Replier {
                sender_id: reply.sender_id.clone(),
                name: reply.author.clone(),
            });
        }
        if self
            .last_reply_at
            .is_some_and(|last| last > reply.created_at)
        {
            return;
        }
        self.last_reply_at = Some(reply.created_at);
        self.last_reply_label = Some(app_base::ui_locale::tr_with(
            "state.replies.last_reply",
            &[("time", &reply.time)],
        ));
    }
}

/// How far apart the clock of the server and mine may be for a stored reply to be the copy of a
/// pending one.
const STORED_COPY_WINDOW: Duration = Duration::minutes(2);
/// Only the newest replies of mine can be the copy of one still sending.
const OWN_REPLIES_KEPT: usize = 3;

fn reply_text(blocks: &[Block]) -> String {
    blocks
        .iter()
        .filter_map(Block::markdown)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replier {
    pub sender_id: Option<String>,
    pub name: String,
}

impl PostRow {
    pub fn local(root: MessageRow) -> Self {
        PostRow {
            root,
            replies: Vec::new(),
            hidden_reply_count: 0,
            hidden_repliers: Vec::new(),
            is_new: false,
            summary: None,
            replied_in: None,
        }
    }

    pub fn messages(&self) -> impl Iterator<Item = &MessageRow> {
        std::iter::once(&self.root).chain(&self.replies)
    }

    /// Teams marks a post "New" when someone else posted it after the channel's read horizon.
    pub fn mark_new_after(&mut self, read_until: DateTime<Utc>) {
        self.is_new = !self.root.own && self.root.created_at > read_until;
    }

    pub fn hidden_replies_label(&self) -> Option<String> {
        (self.hidden_reply_count > 0)
            .then(|| replies_label(self.hidden_reply_count, &self.hidden_repliers))
    }
}

fn first_name(name: &str) -> &str {
    name.split_whitespace().next().unwrap_or(name)
}

pub fn replies_label(count: usize, repliers: &[String]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for name in repliers.iter().map(|name| first_name(name)) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let people = match names.as_slice() {
        [] => {
            return app_base::ui_locale::tr_with(
                if count == 1 {
                    "state.replies.count_one"
                } else {
                    "state.replies.count_other"
                },
                &[("count", &count.to_string())],
            );
        }
        [only] => (*only).to_owned(),
        [first, second] => app_base::ui_locale::tr_with(
            "state.replies.two",
            &[("first", *first), ("second", *second)],
        ),
        [first, second, third] => app_base::ui_locale::tr_with(
            "state.replies.three",
            &[("first", *first), ("second", *second), ("third", *third)],
        ),
        [first, second, rest @ ..] => app_base::ui_locale::tr_with(
            "state.replies.many",
            &[
                ("first", *first),
                ("second", *second),
                ("count", &rest.len().to_string()),
            ],
        ),
    };
    app_base::ui_locale::tr_with(
        if count == 1 {
            "state.replies.from_one"
        } else {
            "state.replies.from_other"
        },
        &[("count", &count.to_string()), ("people", &people)],
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    pub root_id: String,
    pub reply_ids: Vec<String>,
}

pub fn clock_label(time: DateTime<Utc>, offset: impl Into<Zone>) -> String {
    app_base::format::clock_label(&offset.into().at(time))
}

pub fn reaction_label(reaction_type: &str) -> String {
    match reaction_type {
        "like" => "\u{1F44D}".to_owned(),
        "heart" => "\u{2764}".to_owned(),
        "laugh" => "\u{1F606}".to_owned(),
        "surprised" => "\u{1F62E}".to_owned(),
        "sad" => "\u{1F641}".to_owned(),
        "angry" => "\u{1F620}".to_owned(),
        other => other.to_owned(),
    }
}

pub fn reaction_glyph(reaction_type: &str) -> String {
    let label = reaction_label(reaction_type);
    let glyph = if label == reaction_type {
        chatsvc::reaction_glyph_for_key(reaction_type).unwrap_or(label)
    } else {
        label
    };
    glyph.trim_end_matches('\u{FE0F}').to_owned()
}

fn same_reaction(left: &str, right: &str) -> bool {
    crate::emoticons::without_tone(left) == crate::emoticons::without_tone(right)
}

/// Graph rejects the legacy names ("Unicode 'like' in the payload is not supported").
pub fn api_reaction(glyph: &str) -> String {
    match glyph {
        "\u{2764}" => "\u{2764}\u{FE0F}".to_owned(),
        other => other.to_owned(),
    }
}

/// The reaction type Teams uses for a glyph: the legacy name for the six classic ones.
pub fn reaction_type_for(glyph: &str) -> String {
    let bare = glyph.trim_end_matches('\u{FE0F}');
    ["like", "heart", "laugh", "surprised", "sad", "angry"]
        .into_iter()
        .find(|name| reaction_label(name) == bare)
        .map_or_else(|| bare.to_owned(), str::to_owned)
}

const MAX_TONE_VARIANTS: usize = 3;

pub type PendingReactions = HashMap<String, Vec<(String, bool)>>;

pub fn is_own_reaction(reaction: &ReactionInfo, wanted: &str, my_user_id: Option<&str>) -> bool {
    my_user_id.is_some()
        && reaction.user_id.as_deref() == my_user_id
        && same_reaction(&reaction_glyph(&reaction.reaction_type), wanted)
}

/// The glyph of the own reaction that matches `glyph` regardless of skin tone.
pub fn own_reaction_glyph(
    reactions: &[ReactionInfo],
    glyph: &str,
    my_user_id: Option<&str>,
) -> Option<String> {
    let wanted = reaction_glyph(glyph);
    reactions
        .iter()
        .find(|reaction| is_own_reaction(reaction, &wanted, my_user_id))
        .map(|reaction| reaction_glyph(&reaction.reaction_type))
}

pub fn has_own_reaction(reactions: &[ReactionInfo], glyph: &str, my_user_id: Option<&str>) -> bool {
    let wanted = reaction_glyph(glyph);
    reactions
        .iter()
        .any(|reaction| is_own_reaction(reaction, &wanted, my_user_id))
}

pub fn set_own_reaction(
    reactions: &mut Vec<ReactionInfo>,
    glyph: &str,
    my_user_id: Option<&str>,
    present: bool,
    now: DateTime<Utc>,
) {
    let wanted = reaction_glyph(glyph);
    if !present {
        reactions.retain(|reaction| !is_own_reaction(reaction, &wanted, my_user_id));
    } else if !has_own_reaction(reactions, glyph, my_user_id) {
        reactions.push(ReactionInfo {
            reaction_type: reaction_type_for(glyph),
            user_id: my_user_id.map(str::to_owned),
            user_name: Some("You".to_owned()),
            created_at: Some(now),
        });
    }
}

pub fn apply_pending_reactions(
    reactions: &mut Vec<ReactionInfo>,
    pending: Option<&Vec<(String, bool)>>,
    my_user_id: Option<&str>,
    now: DateTime<Utc>,
) {
    for (glyph, present) in pending.into_iter().flatten() {
        set_own_reaction(reactions, glyph, my_user_id, *present, now);
    }
}

pub fn reaction_chips(reactions: &[ReactionInfo], context: &RowContext) -> Vec<ReactionChip> {
    let my_user_id = context.my_user_id.as_deref();
    let mut chips: Vec<ReactionChip> = Vec::new();
    let mut variants: Vec<Vec<String>> = Vec::new();
    for reaction in reactions {
        let glyph = reaction_glyph(&reaction.reaction_type);
        let position = match chips
            .iter()
            .position(|chip| same_reaction(&chip.glyph(), &glyph))
        {
            Some(position) => position,
            None => {
                chips.push(ReactionChip {
                    reaction_type: reaction.reaction_type.clone(),
                    label: String::new(),
                    click_glyph: crate::emoticons::with_tone(&glyph, context.skin_tone),
                    count: 0,
                    mine: false,
                    reactors: Vec::new(),
                });
                variants.push(Vec::new());
                chips.len() - 1
            }
        };
        let label = glyph;
        let shown = &mut variants[position];
        if shown.len() < MAX_TONE_VARIANTS && !shown.contains(&label) {
            shown.push(label);
        }
        let chip = &mut chips[position];
        chip.count += 1;
        chip.mine |= my_user_id.is_some() && reaction.user_id.as_deref() == my_user_id;
        chip.reactors.push(Reactor {
            user_id: reaction.user_id.clone(),
            name: reactor_name(reaction, context),
            is_own: my_user_id.is_some() && reaction.user_id.as_deref() == my_user_id,
            created_at: reaction.created_at,
        });
    }
    for (chip, shown) in chips.iter_mut().zip(variants) {
        chip.label = shown.concat();
    }
    chips
}

fn reactor_name(reaction: &ReactionInfo, context: &RowContext) -> String {
    reaction
        .user_name
        .clone()
        .or_else(|| {
            reaction
                .user_id
                .as_ref()
                .and_then(|user_id| context.names.get(user_id).cloned())
        })
        .unwrap_or_else(|| UNKNOWN_REACTOR.to_owned())
}

const REPLY_EXCERPT_CHARS: usize = 90;

/// When the user last wrote something in `rows`, up to `until`. A call they started is an own row
/// too, but starting one reads nothing.
pub fn last_sent_at(rows: &[Row], until: DateTime<Utc>) -> Option<DateTime<Utc>> {
    rows.iter()
        .flat_map(Row::messages)
        .filter(|row| row.own && row.call.is_none() && row.created_at <= until)
        .map(|row| row.created_at)
        .max()
}

pub fn message_text(record: &MessageRecord) -> String {
    let own_spans: Vec<Span> = message_spans(record)
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    strip_image_placeholders(layout_blocks(&own_spans))
        .into_iter()
        .filter_map(|block| block.markdown())
        .chain(forwarded_texts(record))
        .collect::<Vec<_>>()
        .join("\n")
}

impl MessageRow {
    /// A rule of the organization blocked what somebody else wrote here.
    pub fn hides_content(&self) -> bool {
        !self.own && self.policy_mark.is_some_and(|mark| mark.blocked)
    }
}

/// A message for the clipboard: plain text with the addresses of its links, and HTML.
pub fn message_copy(record: &MessageRecord) -> (String, String) {
    let own_spans: Vec<Span> = message_spans(record)
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    let forwarded = forwarded_texts(record);
    let mut html = message_draft(record).to_html();
    for text in &forwarded {
        html.push_str(&teams_core::plain_text_to_html(text));
    }
    let text = strip_image_placeholders(layout_blocks(&own_spans))
        .into_iter()
        .filter_map(|block| block.copied_text())
        .chain(forwarded)
        .collect::<Vec<_>>()
        .join("\n");
    (text, html)
}

/// The message as the composer edits it, formatting kept.
pub fn message_draft(record: &MessageRecord) -> Draft {
    let own_spans: Vec<Span> = message_spans(record)
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    Draft::from_spans(&own_spans).trimmed()
}

/// `message_draft` with its user and bot mentions, each tied to its own place in the text.
pub fn message_draft_with_mentions(record: &MessageRecord) -> (Draft, Vec<MentionInput>) {
    let own_spans: Vec<Span> = message_spans(record)
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    Draft::from_spans_with_mentions(&own_spans, &teams_core::mentions(record))
}

pub fn reply_excerpt(record: &MessageRecord) -> String {
    let own_spans: Vec<Span> = message_spans(record)
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    let text = strip_image_placeholders(layout_blocks(&own_spans))
        .into_iter()
        .find_map(|block| block.first_line())
        .unwrap_or_default();
    let first_line = text.lines().map(str::trim).find(|line| !line.is_empty());
    let excerpt = match first_line {
        Some(line) => line.to_owned(),
        None if let Some(line) = forwarded_texts(record)
            .iter()
            .flat_map(|text| text.lines())
            .map(str::trim)
            .find(|line| !line.is_empty()) =>
        {
            line.to_owned()
        }
        None if !images(record).is_empty() => app_base::ui_locale::tr("state.reply_excerpt.image"),
        None if let Some(line) = card_texts(record)
            .iter()
            .flat_map(|text| text.lines())
            .next() =>
        {
            line.to_owned()
        }
        None => files(record).into_iter().next().map_or_else(
            || app_base::ui_locale::tr("state.reply_excerpt.message"),
            |card| card.name,
        ),
    };
    if excerpt.chars().count() > REPLY_EXCERPT_CHARS {
        let cut: String = excerpt.chars().take(REPLY_EXCERPT_CHARS).collect();
        format!("{}...", cut.trim_end())
    } else {
        excerpt
    }
}

pub struct RowContext {
    pub offset: Zone,
    pub today: NaiveDate,
    pub my_user_id: Option<String>,
    /// Only the people that `complete_context` collects: a new reader adds its ids there.
    pub names: HashMap<String, String>,
    pub pending_reactions: PendingReactions,
    pub card_overrides: HashMap<String, CardOverride>,
    pub translation: TranslationContext,
    pub skin_tone: u8,
    pub meeting: MeetingInfo,
    pub retention_until: Option<i64>,
    /// Own messages whose deletion can still be undone.
    pub restorable: HashSet<String>,
}

impl RowContext {
    fn is_expired(&self, record: &MessageRecord) -> bool {
        record.deleted
            && self
                .retention_until
                .is_some_and(|until| record.created_at.timestamp_millis() <= until)
    }
}

/// Without the deleted messages that Teams takes out of the list. One stays while its deletion can
/// be undone, while it has replies, or as the start of the thread that is open.
pub fn without_gone<'a>(
    records: &'a [MessageRecord],
    answered: &HashSet<String>,
    open_thread: Option<&str>,
    context: &RowContext,
) -> Cow<'a, [MessageRecord]> {
    if records.iter().all(|record| !record.deleted) {
        return Cow::Borrowed(records);
    }
    let stays = |record: &&MessageRecord| {
        let id = record.message_id.as_str();
        !record.deleted
            || record.call_event_json.is_some()
            || context.is_expired(record)
            || context.restorable.contains(id)
            || answered.contains(id)
            || open_thread == Some(id)
    };
    Cow::Owned(records.iter().filter(stays).cloned().collect())
}

fn visible_reactions(record: &MessageRecord, context: &RowContext) -> Vec<ReactionInfo> {
    let mut visible = reactions(record);
    apply_pending_reactions(
        &mut visible,
        context.pending_reactions.get(&record.message_id),
        context.my_user_id.as_deref(),
        Utc::now(),
    );
    visible
}

fn call_row(
    record: &MessageRecord,
    event: &CallEvent,
    context: &RowContext,
    timeline: &CallTimeline,
) -> MessageRow {
    let my_user_id = context.my_user_id.as_deref();
    let time = clock_label(record.created_at, context.offset);
    let names = CallNames {
        my_user_id,
        names: &context.names,
    };
    let author = event
        .initiator_name
        .clone()
        .or_else(|| {
            event
                .initiator_id
                .as_ref()
                .and_then(|user_id| context.names.get(user_id).cloned())
        })
        .unwrap_or_else(unknown_author);
    let card = call_card(
        CallSource {
            event,
            message_id: &record.message_id,
            created_at: record.created_at,
            time: &time,
        },
        &names,
        &CallClock {
            offset: context.offset,
            today: context.today,
            meeting: &context.meeting,
        },
        timeline,
    );
    event_row(
        record,
        context,
        EventAuthor {
            sender_id: event.initiator_id.clone(),
            name: author,
            own: event.initiated_by(my_user_id),
        },
        card,
        time,
    )
}

fn roster_row(record: &MessageRecord, event: &RosterEvent, context: &RowContext) -> MessageRow {
    let my_user_id = context.my_user_id.as_deref();
    let names = CallNames {
        my_user_id,
        names: &context.names,
    };
    let card = roster_card(
        event,
        record.created_at,
        &names,
        &CallClock {
            offset: context.offset,
            today: context.today,
            meeting: &context.meeting,
        },
    );
    let author = event
        .initiator_name
        .clone()
        .or_else(|| {
            event
                .initiator_id
                .as_ref()
                .and_then(|user_id| context.names.get(user_id).cloned())
        })
        .unwrap_or_else(unknown_author);
    let own = my_user_id.is_some() && event.initiator_id.as_deref() == my_user_id;
    event_row(
        record,
        context,
        EventAuthor {
            sender_id: event.initiator_id.clone(),
            name: author,
            own,
        },
        card,
        clock_label(record.created_at, context.offset),
    )
}

struct EventAuthor {
    sender_id: Option<String>,
    name: String,
    own: bool,
}

fn event_row(
    record: &MessageRecord,
    context: &RowContext,
    author: EventAuthor,
    card: CallCard,
    time: String,
) -> MessageRow {
    MessageRow {
        key: record.message_id.clone(),
        conversation_id: record.conversation_id.clone(),
        sender_id: author.sender_id,
        application_id: None,
        created_at: record.created_at,
        series: Series::default(),
        author: author.name,
        day_header: Some(format::day_label(
            context.offset.at(record.created_at).date_naive(),
            context.today,
        )),
        group_day: None,
        blocks: Vec::new(),
        mentions_me: false,
        jumbo: None,
        edited: false,
        deleted: false,
        expired: false,
        reactions: Vec::new(),
        images: Vec::new(),
        local_images: Vec::new(),
        sent_previews: Vec::new(),
        files: Vec::new(),
        voice_notes: Vec::new(),
        thread: None,
        replied_in: None,
        link_preview: None,
        meeting_link: None,
        adaptive_cards: Vec::new(),
        subject: None,
        banner: None,
        importance: MessageImportance::Normal,
        new_marker: false,
        reply_root: None,
        delivery: Delivery::Delivered,
        receipt: Receipt::Hidden,
        receipt_label: None,
        own: author.own,
        forwarded: false,
        bot_notes: None,
        policy_mark: None,
        cross_post: None,
        replies_limited: false,
        email: None,
        translation: None,
        call: Some(card),
        time,
    }
}

const QUOTE_LINES: usize = 5;

/// What the loaded messages say about the messages that replies quote, by message id.
#[derive(Default)]
struct QuotedMessages<'a> {
    texts: HashMap<String, String>,
    senders: HashMap<&'a str, &'a str>,
}

impl<'a> QuotedMessages<'a> {
    fn new(records: &'a [MessageRecord]) -> Self {
        QuotedMessages {
            texts: quoted_texts(records),
            senders: records
                .iter()
                .filter_map(|record| {
                    let name = record.sender_name.as_deref()?;
                    (!name.trim().is_empty()).then_some((record.message_id.as_str(), name))
                })
                .collect(),
        }
    }
}

pub fn quoted_texts(records: &[MessageRecord]) -> HashMap<String, String> {
    let wanted: std::collections::HashSet<String> = records
        .iter()
        .flat_map(quotes)
        .map(|quote| quote.message_id)
        .collect();
    records
        .iter()
        .filter(|record| !record.deleted && wanted.contains(&record.message_id))
        .map(|record| {
            let mut text = readable_text(record);
            if text.is_empty() {
                text = forwarded_texts(record).join("\n");
            }
            let lines: Vec<&str> = text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            let mut shown = lines
                .iter()
                .take(QUOTE_LINES)
                .copied()
                .collect::<Vec<_>>()
                .join("\n");
            if lines.len() > QUOTE_LINES {
                shown.push_str(" …");
            }
            (record.message_id.clone(), shown)
        })
        .collect()
}

fn forward_header(forward: &ForwardInfo, context: &RowContext) -> ForwardHeader {
    ForwardHeader {
        sender: forward
            .sender_id
            .as_ref()
            .and_then(|user_id| context.names.get(user_id).cloned()),
        time: forward
            .sent_at
            .map(|time| format::post_time_label(time, context.today, context.offset)),
        loading: Some(app_base::ui_locale::tr("state.forward.loading")),
        unavailable: Some(app_base::ui_locale::tr("state.forward.unavailable")),
    }
}

/// User ids a row needs a name for beyond its author: original senders of forwards.
pub fn forward_sender_ids(records: &[MessageRecord]) -> Vec<String> {
    let mut user_ids: Vec<String> = Vec::new();
    for user_id in records
        .iter()
        .flat_map(forwards)
        .filter_map(|forward| forward.sender_id)
    {
        if !user_ids.contains(&user_id) {
            user_ids.push(user_id);
        }
    }
    user_ids
}

/// The people that the lines about calls and members may have to name.
pub fn event_people(records: &[MessageRecord]) -> HashSet<String> {
    let mut user_ids = HashSet::new();
    for record in records {
        // Every field is listed, so that a new one with people in it is not forgotten.
        if let Some(CallEvent {
            phase: _,
            call_type: _,
            call_id: _,
            duration_seconds: _,
            initiator_id,
            initiator_name: _,
            participant_ids,
            participant_names: _,
            recording,
            huddle: _,
        }) = call_event(record)
        {
            user_ids.extend(initiator_id);
            user_ids.extend(participant_ids);
            user_ids.extend(recording.and_then(|recording| recording.organizer_id));
        }
        if let Some(RosterEvent {
            change: _,
            initiator_id,
            initiator_name: _,
            member_ids,
            member_names: _,
            unknown_members: _,
            history: _,
            topic: _,
            app_name: _,
        }) = roster_event(record)
        {
            user_ids.extend(initiator_id);
            user_ids.extend(member_ids);
        }
    }
    user_ids
}

pub fn message_row(record: &MessageRecord, context: &RowContext) -> MessageRow {
    message_row_with(record, context, &QuotedMessages::default())
}

fn message_row_with(
    record: &MessageRecord,
    context: &RowContext,
    quoted: &QuotedMessages,
) -> MessageRow {
    if let Some(event) = call_event(record) {
        let events = [Some(event.clone())];
        return call_row(record, &event, context, &CallTimeline::new(&events));
    }
    if let Some(event) = roster_event(record) {
        return roster_row(record, &event, context);
    }
    let record = &*teams_core::without_blocked_content(record, context.my_user_id.as_deref());
    let local = context.offset.at(record.created_at);
    let images = images(record);
    let own = context.my_user_id.is_some() && record.sender_id == context.my_user_id;
    let translation = context.translation.resolve(record, own);
    let forward_header = |forward: &ForwardInfo| forward_header(forward, context);
    let blocks = if record.deleted {
        vec![Block::Paragraph(Inline::plain(&app_base::ui_locale::tr(
            "sidebar.message_deleted",
        )))]
    } else {
        let mut spans = match &translation.translated_html {
            Some(html) => translated_spans(record, html, &forward_header),
            None => linked_message_spans_with(
                record,
                &|id| quoted.texts.get(id).cloned(),
                &forward_header,
            ),
        };
        rename_quoted_senders(&mut spans, |id| quoted.senders.get(id).copied());
        layout_message_blocks(&spans)
    };
    let mut blocks = if images.is_empty() {
        blocks
    } else {
        strip_image_placeholders(blocks)
    };
    let my_user_id = context.my_user_id.as_deref();
    let mentions_me = !own && !record.deleted && mentions_me(record, my_user_id);
    if let Some(me) = my_user_id.filter(|_| mentions_me) {
        mark_mentions_of_me(&mut blocks, me);
    }
    let parsed_attachments = attachments(record);
    let forwarded = is_forwarded(record);
    MessageRow {
        key: record.message_id.clone(),
        conversation_id: record.conversation_id.clone(),
        sender_id: record.sender_id.clone(),
        application_id: record.sender_application_id.clone(),
        created_at: record.created_at,
        series: Series::default(),
        author: record.sender_name.clone().unwrap_or_else(unknown_author),
        time: clock_label(record.created_at, context.offset),
        day_header: Some(format::day_label(local.date_naive(), context.today)),
        group_day: None,
        blocks,
        mentions_me,
        jumbo: (!record.deleted && !forwarded)
            .then(|| jumbo_emoji(&record.body_html))
            .flatten(),
        edited: record.edited_at.is_some() && !record.deleted,
        deleted: record.deleted,
        expired: context.is_expired(record),
        reactions: reaction_chips(&visible_reactions(record, context), context),
        images,
        local_images: Vec::new(),
        sent_previews: Vec::new(),
        files: files_from_attachments(&parsed_attachments),
        voice_notes: voice_notes(&parsed_attachments),
        thread: None,
        replied_in: None,
        link_preview: link_preview_with_attachments(record, &parsed_attachments),
        meeting_link: (!record.deleted)
            .then(|| meeting_link_in_html(&record.body_html))
            .flatten(),
        adaptive_cards: match context.card_overrides.get(&record.message_id) {
            Some(replaced) if replaced.basis == record.attachments_json => replaced.cards.clone(),
            _ => adaptive_cards_from_attachments(&parsed_attachments),
        },
        subject: record.subject.clone(),
        banner: AnnouncementBanner::from_attachments(&parsed_attachments),
        importance: if record.deleted {
            MessageImportance::Normal
        } else {
            record.importance
        },
        new_marker: false,
        reply_root: record.reply_to_id.clone(),
        delivery: Delivery::Delivered,
        receipt: Receipt::Hidden,
        receipt_label: None,
        own,
        forwarded,
        bot_notes: BotNotes::from_attachments(&parsed_attachments).filter(|_| !record.deleted),
        policy_mark: PolicyMark::from_attachments(&parsed_attachments)
            .filter(|mark| !record.deleted && mark.is_shown(own)),
        cross_post: CrossPostMark::from_attachments(&parsed_attachments)
            .filter(|mark| !record.deleted || mark.is_left_somewhere()),
        replies_limited: !own && teams_core::replies_are_limited(&parsed_attachments),
        email: EmailDetails::from_attachments(&parsed_attachments).filter(|_| !record.deleted),
        translation: translation.line,
        call: None,
    }
}

pub fn flat_rows(records: &[MessageRecord], context: &RowContext, has_older: bool) -> Vec<Row> {
    let mut rows = Vec::with_capacity(records.len() + 1);
    if has_older {
        rows.push(Row::LoadOlder);
    }
    let events: Vec<Option<CallEvent>> = records.iter().map(call_event).collect();
    let timeline = CallTimeline::with_records(&events, &records.iter().collect::<Vec<_>>());
    let mut previous_day: Option<NaiveDate> = None;
    let quoted = QuotedMessages::new(records);
    for (index, (record, event)) in records.iter().zip(&events).enumerate() {
        if timeline.hides(index) {
            continue;
        }
        let mut row = match event {
            Some(event) => call_row(record, event, context, &timeline),
            None => message_row_with(record, context, &quoted),
        };
        if let Some(call) = row.call.as_mut() {
            call.started &= timeline.is_live_start(index);
        }
        let day = context.offset.at(record.created_at).date_naive();
        if previous_day == Some(day) {
            row.day_header = None;
            row.group_day = format::group_day_label(day, context.today);
        }
        previous_day = Some(day);
        rows.push(Row::Message(Box::new(row)));
    }
    assign_series(&mut rows);
    rows
}

/// A chat: a reply in a thread is out of sight, and the message it answers carries a summary. A
/// reply whose message is not loaded stays in the chat, so that nothing gets lost. A reply that was
/// sent to the chat as well (`shared`, by message id) stands in both places.
pub fn chat_rows(
    records: &[MessageRecord],
    shared: &HashSet<String>,
    context: &RowContext,
    has_older: bool,
) -> Vec<Row> {
    if records.iter().all(|record| record.reply_to_id.is_none()) {
        return flat_rows(records, context, has_older);
    }
    let roots: HashSet<&str> = records
        .iter()
        .filter(|record| record.reply_to_id.is_none())
        .map(|record| record.message_id.as_str())
        .collect();
    let mut threads: HashMap<&str, Vec<&MessageRecord>> = HashMap::new();
    let mut shown = Vec::new();
    for record in records {
        match record
            .reply_to_id
            .as_deref()
            .filter(|root| roots.contains(root))
        {
            Some(root_id) => {
                threads.entry(root_id).or_default().push(record);
                if !record.deleted && shared.contains(&record.message_id) {
                    shown.push(record.clone());
                }
            }
            None => shown.push(record.clone()),
        }
    }
    let mut rows = flat_rows(&shown, context, has_older);
    for row in &mut rows {
        let Row::Message(message) = row else {
            continue;
        };
        if let Some(replies) = threads.remove(message.key.as_str()) {
            let unanswered_at = unanswered_at(&replies, shared, context);
            let summary = ThreadSummary {
                unanswered_at,
                ..thread_summary(replies, context)
            };
            message.thread = (summary.reply_count > 0).then(|| Box::new(summary));
        }
        message.replied_in = message
            .reply_root
            .as_deref()
            .filter(|_| shared.contains(&message.key))
            .map(|root_id| Box::new(replied_in(root_id, records, context)));
    }
    // The line "Replied in thread" stands under the name of the author, so it needs one.
    assign_series(&mut rows);
    rows
}

pub fn group_threads(records: &[MessageRecord]) -> Vec<Thread> {
    let mut threads: Vec<Thread> = Vec::new();
    let mut index_by_root: BTreeMap<&str, usize> = BTreeMap::new();
    for record in records.iter().filter(|record| record.reply_to_id.is_none()) {
        index_by_root.insert(record.message_id.as_str(), threads.len());
        threads.push(Thread {
            root_id: record.message_id.clone(),
            reply_ids: Vec::new(),
        });
    }
    for record in records {
        let Some(root_id) = record.reply_to_id.as_deref() else {
            continue;
        };
        if let Some(&index) = index_by_root.get(root_id) {
            threads[index].reply_ids.push(record.message_id.clone());
        }
    }
    threads
}

fn last_activity(thread: &Thread, by_id: &BTreeMap<&str, &MessageRecord>) -> DateTime<Utc> {
    thread
        .reply_ids
        .iter()
        .chain(std::iter::once(&thread.root_id))
        .filter_map(|id| by_id.get(id.as_str()))
        .map(|record| record.created_at)
        .max()
        .unwrap_or_default()
}

fn post_message_row(
    record: &MessageRecord,
    context: &RowContext,
    timeline: &CallTimeline,
) -> MessageRow {
    let mut row = match call_event(record) {
        Some(event) => call_row(record, &event, context, timeline),
        None => message_row(record, context),
    };
    row.day_header = None;
    row.time = format::post_time_label(record.created_at, context.today, context.offset);
    row
}

fn meeting_root_row(
    root: &MessageRecord,
    started: &CallEvent,
    ended: Option<(&MessageRecord, CallEvent)>,
    context: &RowContext,
    timeline: &CallTimeline,
) -> MessageRow {
    let Some((ended_record, ended_event)) = ended else {
        let mut row = post_message_row(root, context, timeline);
        if let Some(call) = row.call.as_mut() {
            call.started = !timeline.finished(&started.call_id);
        }
        return row;
    };
    let mut summary = CallEvent {
        initiator_id: started.initiator_id.clone(),
        initiator_name: started
            .initiator_name
            .clone()
            .or(ended_event.initiator_name.clone()),
        ..ended_event
    };
    summary.call_type = started.call_type;
    let mut row = call_row(ended_record, &summary, context, timeline);
    row.key = root.message_id.clone();
    row.created_at = root.created_at;
    row.reply_root = None;
    row.day_header = None;
    row.time = format::post_time_label(root.created_at, context.today, context.offset);
    row
}

fn distinct_names<'a>(records: impl Iterator<Item = &'a MessageRecord>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for record in records.filter(|record| record.call_event_json.is_none()) {
        let name = record.sender_name.clone().unwrap_or_else(unknown_author);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn post_row(
    root: MessageRow,
    mut replies: Vec<&MessageRecord>,
    context: &RowContext,
    timeline: &CallTimeline,
) -> PostRow {
    replies.sort_by_key(|reply| reply.created_at);
    let hidden = replies.len().saturating_sub(POST_VISIBLE_REPLIES);
    PostRow {
        root,
        hidden_reply_count: hidden,
        hidden_repliers: distinct_names(replies[..hidden].iter().copied()),
        replies: replies[hidden..]
            .iter()
            .map(|reply| post_message_row(reply, context, timeline))
            .collect(),
        is_new: false,
        summary: None,
        replied_in: None,
    }
}

/// What names a thread next to a reply of it: the subject of its post, else the start of its text.
fn thread_preview(root: &MessageRecord, context: &RowContext) -> String {
    const PREVIEW_CHARS: usize = 80;
    let row = message_row(root, context);
    let text = row
        .subject
        .clone()
        .filter(|subject| !subject.trim().is_empty())
        .unwrap_or_else(|| reply_text(&row.blocks));
    let line = text.lines().next().unwrap_or_default().trim();
    let mut preview: String = line.chars().take(PREVIEW_CHARS).collect();
    if line.chars().count() > PREVIEW_CHARS {
        preview.push('…');
    }
    preview
}

fn thread_summary_row(
    root: MessageRow,
    replies: Vec<&MessageRecord>,
    shared: &HashSet<String>,
    context: &RowContext,
    _timeline: &CallTimeline,
) -> PostRow {
    // The time of the latest reply of somebody else that I did not answer, for "New". A reply that
    // went to the channel as well shows as a post of its own, so it is not new in the thread.
    let unanswered_at = unanswered_at(&replies, shared, context);
    PostRow {
        summary: Some(ThreadSummary {
            unanswered_at,
            ..thread_summary(replies, context)
        }),
        ..PostRow::local(root)
    }
}

/// What a thread of a Threads channel counts as read until, for [`ThreadSummary::mark_new_after`]:
/// the unread mark of the thread when it has one (replies after it are unread), else the newest
/// reply seen, else what the channel was read until. The ids of a channel are times in ms.
pub fn thread_read_until(
    state: Option<&store::ThreadStateRecord>,
    channel_read_until: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    state
        .and_then(|state| state.unread_after.or(state.seen_reply_id))
        .filter(|id| *id > 0)
        .and_then(DateTime::from_timestamp_millis)
        .or(channel_read_until)
}

/// A reply of mine says that I saw the ones before it, and a shared one is read in the chat.
fn unanswered_at(
    replies: &[&MessageRecord],
    shared: &HashSet<String>,
    context: &RowContext,
) -> Option<DateTime<Utc>> {
    let mine = |reply: &&&MessageRecord| {
        reply.sender_id.is_some() && reply.sender_id.as_deref() == context.my_user_id.as_deref()
    };
    let answered_at = replies
        .iter()
        .filter(mine)
        .map(|reply| reply.created_at)
        .max();
    replies
        .iter()
        .filter(|reply| {
            !mine(reply)
                && !reply.deleted
                && reply.call_event_json.is_none()
                && !shared.contains(&reply.message_id)
        })
        .map(|reply| reply.created_at)
        .max()
        .filter(|at| answered_at.is_none_or(|answered_at| *at > answered_at))
}

fn thread_summary(mut replies: Vec<&MessageRecord>, context: &RowContext) -> ThreadSummary {
    // A call notice is not something a person wrote: it counts for nothing in the footer.
    replies.retain(|reply| reply.call_event_json.is_none());
    replies.sort_by_key(|reply| reply.created_at);
    let mut repliers: Vec<Replier> = Vec::new();
    for reply in &replies {
        let name = reply.sender_name.clone().unwrap_or_else(unknown_author);
        let known = repliers
            .iter()
            .any(|known| match (&known.sender_id, &reply.sender_id) {
                (Some(known), Some(sender)) => known == sender,
                _ => known.sender_id.is_none() && reply.sender_id.is_none() && known.name == name,
            });
        if !known {
            repliers.push(Replier {
                sender_id: reply.sender_id.clone(),
                name,
            });
        }
    }
    let last_reply_at = replies.last().map(|reply| reply.created_at);
    let reply_count = replies.len();
    let own_replies = replies
        .iter()
        .rev()
        .filter(|reply| {
            reply.sender_id.is_some() && reply.sender_id.as_deref() == context.my_user_id.as_deref()
        })
        .take(OWN_REPLIES_KEPT)
        .map(|reply| {
            (
                reply.created_at,
                reply_text(&message_row(reply, context).blocks),
            )
        })
        .collect();
    ThreadSummary {
        own_replies,
        is_new: false,
        unanswered_at: None,
        reply_count,
        repliers,
        last_reply_at,
        count_label: replies_label(reply_count, &[]),
        last_reply_label: last_reply_at.map(|time| {
            app_base::ui_locale::tr_with(
                "state.replies.last_reply",
                &[(
                    "time",
                    &format::post_time_label(time, context.today, context.offset),
                )],
            )
        }),
    }
}

/// Channel feed: Teams shows a Meet now meeting as its own post and keeps the other call notices
/// inside the thread; a saved recording stays visible as a reply.
fn shows_in_feed(record: &MessageRecord, event: Option<&CallEvent>) -> bool {
    if roster_event(record).is_some() || is_blank_system_record(record) {
        return false;
    }
    match event {
        None => true,
        Some(event) if record.reply_to_id.is_none() => event.phase == CallPhase::Started,
        Some(event) => event.phase == CallPhase::RecordingSaved,
    }
}

/// Whether a channel shows `record` as a post or under one.
pub fn shows_in_channel(record: &MessageRecord) -> bool {
    shows_in_feed(record, call_event(record).as_ref())
}

fn is_blank_system_record(record: &MessageRecord) -> bool {
    record.sender_id.is_none()
        && record.call_event_json.is_none()
        && record.body_html.trim().is_empty()
        && record
            .subject
            .as_deref()
            .is_none_or(|subject| subject.trim().is_empty())
        && record.attachments_json.trim() == "[]"
}

pub fn thread_list_rows(
    records: &[MessageRecord],
    context: &RowContext,
    has_older: bool,
    order: ChannelPostOrder,
) -> Vec<Row> {
    feed_rows(records, context, has_older, order, false, post_row)
}

fn replied_in(root_id: &str, records: &[MessageRecord], context: &RowContext) -> RepliedIn {
    RepliedIn {
        root_id: root_id.to_owned(),
        preview: records
            .iter()
            .find(|root| root.message_id == root_id)
            .map(|root| thread_preview(root, context))
            .unwrap_or_default(),
    }
}

/// A Threads channel: oldest at the top and the newest at the bottom, like a chat. A post keeps
/// its replies out of sight and carries a summary of them instead. A reply that was sent to the
/// channel as well (`shared`, by message id) is a post of its own too, where it was written; it
/// stays a reply of its thread, so the count and the pane do not change.
pub fn thread_channel_rows(
    records: &[MessageRecord],
    shared: &HashSet<String>,
    context: &RowContext,
    has_older: bool,
) -> Vec<Row> {
    let mut rows = feed_rows(
        records,
        context,
        has_older,
        ChannelPostOrder::OldestFirst,
        true,
        |root, replies, context, timeline| {
            thread_summary_row(root, replies, shared, context, timeline)
        },
    );
    if shared.is_empty() {
        return rows;
    }
    let timeline = CallTimeline::new(&[]);
    let mut shared_replies: Vec<&MessageRecord> = records
        .iter()
        .filter(|record| {
            record.reply_to_id.is_some()
                && !record.deleted
                && shared.contains(&record.message_id)
                && shows_in_feed(record, None)
        })
        .collect();
    shared_replies.sort_by_key(|record| record.created_at);
    for record in shared_replies {
        let mut post = thread_summary_row(
            post_message_row(record, context, &timeline),
            Vec::new(),
            shared,
            context,
            &timeline,
        );
        if let Some(root_id) = &record.reply_to_id {
            let replied = replied_in(root_id, records, context);
            post.root.replied_in = Some(Box::new(replied.clone()));
            post.replied_in = Some(replied);
        }
        // After every post written before it; the "load older" row at the top has no time.
        let position = rows
            .iter()
            .rposition(
                |row| matches!(row, Row::Post(other) if other.root.created_at <= record.created_at),
            )
            .map_or_else(
                || usize::from(matches!(rows.first(), Some(Row::LoadOlder))),
                |at| at + 1,
            );
        rows.insert(position, Row::Post(Box::new(post)));
    }
    rows
}

fn feed_rows(
    records: &[MessageRecord],
    context: &RowContext,
    has_older: bool,
    order: ChannelPostOrder,
    by_post_time: bool,
    build: impl Fn(MessageRow, Vec<&MessageRecord>, &RowContext, &CallTimeline) -> PostRow,
) -> Vec<Row> {
    let events: Vec<Option<CallEvent>> = records.iter().map(call_event).collect();
    let timeline = CallTimeline::new(&events);
    let ended: HashMap<&str, (&MessageRecord, &CallEvent)> = records
        .iter()
        .zip(&events)
        .filter_map(|(record, event)| {
            let event = event
                .as_ref()
                .filter(|event| event.phase == CallPhase::Ended)?;
            Some((event.call_id.as_str(), (record, event)))
        })
        .collect();
    let by_id: BTreeMap<&str, (&MessageRecord, Option<&CallEvent>)> = records
        .iter()
        .zip(&events)
        .filter(|(record, event)| shows_in_feed(record, event.as_ref()))
        .map(|(record, event)| (record.message_id.as_str(), (record, event.as_ref())))
        .collect();
    let records_by_id: BTreeMap<&str, &MessageRecord> = by_id
        .iter()
        .map(|(id, (record, _))| (*id, *record))
        .collect();
    let mut threads = group_threads(records);
    // Threads keeps a post where it was written, so a reply does not move it.
    let moment = |thread: &Thread| {
        if by_post_time {
            records_by_id
                .get(thread.root_id.as_str())
                .map_or_else(DateTime::default, |root| root.created_at)
        } else {
            last_activity(thread, &records_by_id)
        }
    };
    match order {
        ChannelPostOrder::NewestFirst => {
            threads.sort_by_key(|thread| std::cmp::Reverse(moment(thread)))
        }
        ChannelPostOrder::OldestFirst => threads.sort_by_key(moment),
    }
    let mut rows: Vec<Row> = threads
        .iter()
        .filter_map(|thread| {
            let (root, root_event) = by_id.get(thread.root_id.as_str())?;
            let root_row = match root_event {
                Some(started) => meeting_root_row(
                    root,
                    started,
                    ended
                        .get(started.call_id.as_str())
                        .map(|(record, event)| (*record, (*event).clone())),
                    context,
                    &timeline,
                ),
                None => post_message_row(root, context, &timeline),
            };
            let replies = thread
                .reply_ids
                .iter()
                .filter_map(|id| records_by_id.get(id.as_str()).copied())
                .collect();
            Some(Row::Post(Box::new(build(
                root_row, replies, context, &timeline,
            ))))
        })
        .collect();
    if has_older {
        match order {
            ChannelPostOrder::NewestFirst => {
                rows.push(Row::LoadOlder);
            }
            ChannelPostOrder::OldestFirst => {
                rows.insert(0, Row::LoadOlder);
            }
        }
    }
    rows
}

pub fn place_local_rows(
    rows: &mut Vec<Row>,
    local: Vec<MessageRow>,
    order: ChannelPostOrder,
    kind: ChannelKind,
) {
    let newest_first = order == ChannelPostOrder::NewestFirst;
    for message in local {
        let Some(root_id) = message.reply_root.clone() else {
            let mut post = PostRow::local(message);
            if kind == ChannelKind::Threads {
                post.summary = Some(ThreadSummary::default());
            }
            let row = Row::Post(Box::new(post));
            if newest_first {
                rows.insert(0, row);
            } else {
                rows.push(row);
            }
            continue;
        };
        let position = rows
            .iter()
            .position(|row| matches!(row, Row::Post(post) if post.root.key == root_id));
        if let Some(position) = position {
            if let Row::Post(post) = &mut rows[position]
                && let Some(summary) = &mut post.summary
            {
                // A Threads post stays where it was written. A reply that is scheduled or failed is
                // not a reply yet: the thread view shows it.
                if message.delivery == Delivery::Sending {
                    summary.add_local_reply(&message);
                }
                continue;
            }
            let mut row = rows.remove(position);
            if let Row::Post(post) = &mut row {
                post.replies.push(message);
            }
            if newest_first {
                rows.insert(0, row);
            } else {
                rows.push(row);
            }
        }
    }
}

pub fn thread_rows(records: &[MessageRecord], root_id: &str, context: &RowContext) -> Vec<Row> {
    let members: Vec<MessageRecord> = records
        .iter()
        .filter(|record| {
            record.message_id == root_id || record.reply_to_id.as_deref() == Some(root_id)
        })
        .cloned()
        .collect();
    flat_rows(&members, context, false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splice {
    pub range: Range<usize>,
    pub count: usize,
}

pub fn diff_keys(old: &[String], new: &[String]) -> Option<Splice> {
    if old == new {
        return None;
    }
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    Some(Splice {
        range: prefix..old.len() - suffix,
        count: new.len() - prefix - suffix,
    })
}

pub fn changed_indices(old: &[Row], new: &[Row]) -> Vec<usize> {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(left, right)| left.key() == right.key())
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(left, right)| left.key() == right.key())
        .count();
    let mut changed: Vec<usize> = (0..prefix)
        .filter(|&index| old[index] != new[index])
        .collect();
    changed.extend((0..suffix).filter_map(|offset| {
        let old_index = old.len() - 1 - offset;
        let new_index = new.len() - 1 - offset;
        (old[old_index] != new[new_index]).then_some(new_index)
    }));
    changed
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use chrono::TimeZone;
    use teams_core::CallType;

    use super::*;

    #[test]
    fn the_receipt_label_names_who_saw_a_group_message() {
        let reader = |name: &str| teams_core::ReceiptReader {
            name: name.into(),
            at: Utc::now(),
        };
        let read = |readers: Vec<teams_core::ReceiptReader>, total_others| {
            receipt_label(&teams_core::ReceiptState::Read {
                readers,
                total_others,
            })
        };
        assert_eq!(read(vec![reader("Bea")], 1).as_deref(), Some("Seen"));
        assert_eq!(
            read(vec![reader("Bea"), reader("Cy")], 2).as_deref(),
            Some("Seen by everyone")
        );
        assert_eq!(read(vec![reader("Bea")], 3).as_deref(), Some("Seen by Bea"));
        assert_eq!(
            receipt_label(&teams_core::ReceiptState::Sent).as_deref(),
            Some("Sent")
        );
        assert_eq!(receipt_label(&teams_core::ReceiptState::Unknown), None);
    }

    #[test]
    fn a_group_message_names_its_readers_and_a_direct_one_does_not() {
        let state = |total_others| teams_core::ReceiptState::Read {
            readers: vec![teams_core::ReceiptReader {
                name: "Bea".into(),
                at: Utc::now(),
            }],
            total_others,
        };
        let shown = read_by(state(3)).unwrap();
        assert_eq!((shown.names, shown.total), (vec!["Bea".to_owned()], 3));
        assert_eq!(read_by(state(1)), None);
        assert_eq!(read_by(teams_core::ReceiptState::Sent), None);
    }

    fn record(id: &str, reply_to: Option<&str>, hour: u32, day: u32) -> MessageRecord {
        MessageRecord {
            conversation_id: "c".into(),
            message_id: id.into(),
            reply_to_id: reply_to.map(str::to_owned),
            sender_id: Some("u".into()),
            sender_name: Some("Author".into()),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            created_at: Utc.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap(),
            edited_at: None,
            deleted: false,
            body_html: format!("<p>text {id}</p>"),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            subject: None,
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        }
    }

    #[test]
    fn an_app_message_takes_the_bot_avatar_key() {
        let person = message_row(&record("p", None, 9, 6), &context());
        assert_eq!(person.avatar_id().as_deref(), Some("u"));
        let mut from_app = record("a", None, 9, 6);
        from_app.sender_id = None;
        from_app.sender_application_id = Some("bot-guid".into());
        let app = message_row(&from_app, &context());
        assert_eq!(app.avatar_id().as_deref(), Some("28:bot-guid"));
        from_app.sender_application_id = Some("28:bot-guid".into());
        let prefixed = message_row(&from_app, &context());
        assert_eq!(prefixed.avatar_id().as_deref(), Some("28:bot-guid"));
        from_app.sender_application_id = None;
        assert_eq!(message_row(&from_app, &context()).avatar_id(), None);
    }

    fn assert_quote_names_the_loaded_bot(body_html: &str, attachments_json: &str) {
        let mut poll = record("1792149081221", None, 8, 6);
        poll.sender_id = None;
        poll.sender_name = Some("Polls".into());
        poll.sender_application_id = Some("bot-guid".into());
        poll.body_html = "<attachment id=\"card\"></attachment>".into();
        let mut answer = record("a1", None, 9, 6);
        answer.body_html = body_html.into();
        answer.attachments_json = attachments_json.into();
        let rows = flat_rows(&[poll, answer], &context(), false);
        let reply = rows
            .iter()
            .find_map(|row| match row {
                Row::Message(row) if row.key == "a1" => Some(row.blocks.clone()),
                _ => None,
            })
            .unwrap();
        let Some(Block::Reply { children, .. }) = reply.first() else {
            panic!("{reply:?}")
        };
        let text = format!("{children:?}");
        assert!(text.contains("Polls"), "{text}");
        assert!(!text.contains("Display Name"), "{text}");
    }

    #[test]
    fn a_reference_quote_names_the_sender_of_the_loaded_message() {
        assert_quote_names_the_loaded_bot(
            "<attachment id=\"1792149081221\"></attachment><p>please respond</p>",
            r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"id":"1792149081221","quote":{"message_id":"1792149081221","preview":"","sender_name":"Display Name"}}]"#,
        );
    }

    #[test]
    fn an_inline_quote_names_the_sender_of_the_loaded_message() {
        assert_quote_names_the_loaded_bot(
            r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="1792149081221"><strong itemprop="mri" itemid="28:bot-guid">Display Name</strong><span itemprop="time" itemid="1792149081221"></span><p itemprop="preview"></p></blockquote><p>please respond</p>"#,
            "[]",
        );
    }

    #[test]
    fn a_quote_keeps_its_own_sender_name_when_the_message_is_not_loaded() {
        let mut answer = record("a1", None, 9, 6);
        answer.body_html = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="q1"><strong itemprop="mri">Robin</strong><p itemprop="preview">old</p></blockquote><p>new</p>"#.into();
        let rows = flat_rows(&[record("other", None, 8, 6), answer], &context(), false);
        let text = format!("{rows:?}");
        assert!(text.contains("Robin"), "{text}");
    }

    #[test]
    fn a_quote_shows_the_lines_of_the_quoted_message_when_it_is_loaded() {
        let mut quoted = record("q1", None, 8, 6);
        quoted.body_html = "<p>first link</p><p>second link</p>".into();
        let mut answer = record("a1", None, 9, 6);
        answer.body_html = "<attachment id=\"q1\"></attachment><p>please again</p>".into();
        answer.attachments_json = r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"id":"q1","quote":{"message_id":"q1","preview":"first link second link","sender_name":"Robin"}}]"#.into();
        let rows = flat_rows(&[quoted, answer], &context(), false);
        let reply = rows
            .iter()
            .find_map(|row| match row {
                Row::Message(row) if row.key == "a1" => Some(row.blocks.clone()),
                _ => None,
            })
            .unwrap();
        let Some(Block::Reply { children, .. }) = reply.first() else {
            panic!("{reply:?}")
        };
        let text = format!("{children:?}");
        assert!(text.contains(r"first link\nsecond link"), "{text}");
    }

    fn own_reaction(reaction_type: &str) -> ReactionInfo {
        ReactionInfo {
            reaction_type: reaction_type.into(),
            user_id: Some("me".into()),
            user_name: None,
            created_at: None,
        }
    }

    #[test]
    fn setting_a_reaction_is_idempotent_and_only_touches_mine() {
        let now = Utc.with_ymd_and_hms(2026, 10, 1, 8, 0, 0).unwrap();
        let other = ReactionInfo {
            user_id: Some("them".into()),
            ..own_reaction("like")
        };
        let mut reactions = vec![other.clone()];
        set_own_reaction(&mut reactions, "\u{1F44D}", Some("me"), true, now);
        set_own_reaction(&mut reactions, "\u{1F44D}", Some("me"), true, now);
        assert_eq!(reactions.len(), 2);
        assert_eq!(reactions[1].reaction_type, "like");
        assert_eq!(reactions[1].user_id.as_deref(), Some("me"));
        set_own_reaction(&mut reactions, "\u{1F44D}", Some("me"), false, now);
        set_own_reaction(&mut reactions, "\u{1F44D}", Some("me"), false, now);
        assert_eq!(reactions, vec![other]);
    }

    #[test]
    fn setting_matches_legacy_names_and_variation_selectors() {
        let now = Utc.with_ymd_and_hms(2026, 10, 1, 8, 0, 0).unwrap();
        let mut reactions = vec![own_reaction("heart")];
        assert!(has_own_reaction(&reactions, "\u{2764}\u{FE0F}", Some("me")));
        set_own_reaction(&mut reactions, "\u{2764}\u{FE0F}", Some("me"), false, now);
        assert!(reactions.is_empty());
        set_own_reaction(&mut reactions, "\u{1F389}", Some("me"), true, now);
        assert_eq!(reactions[0].reaction_type, "\u{1F389}");
    }

    #[test]
    fn setting_without_a_known_user_never_matches() {
        let now = Utc.with_ymd_and_hms(2026, 10, 1, 8, 0, 0).unwrap();
        let mut reactions = Vec::new();
        set_own_reaction(&mut reactions, "\u{1F44D}", None, true, now);
        set_own_reaction(&mut reactions, "\u{1F44D}", None, true, now);
        assert_eq!(reactions.len(), 2);
    }

    #[test]
    fn pending_reactions_overlay_the_stored_ones() {
        let mut stored = record("a", None, 8, 6);
        stored.reactions_json = serde_json::to_string(&[own_reaction("like")]).unwrap();
        let mut context = context();
        context.my_user_id = Some("me".into());
        context.pending_reactions.insert(
            "a".into(),
            vec![("\u{1F44D}".into(), false), ("\u{1F389}".into(), true)],
        );
        let chips = message_row(&stored, &context).reactions;
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].reaction_type, "\u{1F389}");
        assert!(chips[0].mine);
    }

    #[test]
    fn org_emoji_shows_its_name_and_loads_its_image() {
        let key = "absolute-cinema;0-wcde-d3-5f5e4f463d6bb959b08614fd1d9680b8";
        assert_eq!(reaction_text(key), ":absolute-cinema:");
        assert_eq!(reaction_text("like"), "\u{1F44D}");
        let image = custom_emoji_image(key).expect("image");
        assert!(
            image
                .url
                .ends_with("/0-wcde-d3-5f5e4f463d6bb959b08614fd1d9680b8/views/imgt2_anim")
        );
        assert_eq!(custom_emoji_image("like"), None);
    }

    #[test]
    fn teams_only_emoticon_loads_its_cdn_image() {
        let image = custom_emoji_image("oreoyum").expect("image");
        assert!(
            image.url.ends_with("/oreoyum/default/50_f.png"),
            "{}",
            image.url
        );
        assert_eq!(
            custom_emoji_image("(oreoyum)").map(|image| image.url),
            Some(image.url)
        );
    }

    #[test]
    fn reaction_type_maps_classic_glyphs_to_names() {
        assert_eq!(reaction_type_for("\u{1F44D}"), "like");
        assert_eq!(reaction_type_for("\u{2764}\u{FE0F}"), "heart");
        assert_eq!(reaction_type_for("\u{1F389}"), "\u{1F389}");
        assert_eq!(reaction_glyph("like"), reaction_glyph("\u{1F44D}"));
        assert_eq!(reaction_glyph("heart"), reaction_glyph("\u{2764}\u{FE0F}"));
        assert_eq!(api_reaction(&reaction_glyph("heart")), "\u{2764}\u{FE0F}");
        assert_eq!(api_reaction(&reaction_glyph("like")), "\u{1F44D}");
    }

    #[test]
    fn heart_key_stays_bare_with_or_without_the_variation_selector() {
        assert_eq!(reaction_glyph("heart"), "\u{2764}");
        assert_eq!(reaction_glyph("\u{2764}\u{FE0F}"), "\u{2764}");
        assert_eq!(reaction_glyph("\u{2764}"), "\u{2764}");
        assert_eq!(reaction_type_for("\u{2764}"), "heart");
        assert_eq!(reaction_type_for("\u{2764}\u{FE0F}"), "heart");
    }

    #[test]
    fn heart_chip_label_draws_with_emoji_presentation() {
        let reaction = |kind: &str| ReactionInfo {
            reaction_type: kind.into(),
            user_id: None,
            user_name: None,
            created_at: None,
        };
        let chips = reaction_chips(
            &[reaction("heart"), reaction("\u{2764}\u{FE0F}")],
            &context(),
        );
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].label, "\u{2764}");
        assert_eq!(
            app_ui_kit::emoticons::emoji_presentation(&chips[0].label),
            "\u{2764}\u{FE0F}"
        );
    }

    #[test]
    fn forwarded_messages_are_detected_by_the_forward_blockquote() {
        let mut forwarded = record("f", None, 8, 6);
        forwarded.body_html =
            r#"<p>fyi</p><blockquote itemscope="" itemtype="http://schema.skype.com/Forward" itemid="1">text</blockquote>"#.into();
        assert!(message_row(&forwarded, &context()).forwarded);
        forwarded.body_html =
            r#"<blockquote itemtype="http://schema.skype.com/Reply">text</blockquote>"#.into();
        assert!(!message_row(&forwarded, &context()).forwarded);
        forwarded.body_html =
            r#"<blockquote itemtype="http://schema.skype.com/Forward">text</blockquote>"#.into();
        forwarded.deleted = true;
        assert!(!message_row(&forwarded, &context()).forwarded);
    }

    #[test]
    fn a_graph_forward_shows_the_original_sender_and_text_in_a_quote() {
        let mut forwarded = record("f", None, 8, 6);
        forwarded.body_html = r#"<attachment id="9"></attachment>"#.into();
        forwarded.attachments_json = serde_json::json!([{
            "content_type": "forwardedMessageReference",
            "name": null, "url": null, "text": null, "id": "9",
            "content": serde_json::json!({
                "originalMessageId": "9",
                "originalMessageContent": "<p>original words</p>",
                "originalSentDateTime": "2026-10-06T07:00:00.000+00:00",
                "originalMessageSender": {"user": {"id": "orig", "displayName": null}}
            }).to_string()
        }])
        .to_string();
        let mut context = context();
        context.names.insert("orig".into(), "Priya Nair".into());
        let row = message_row(&forwarded, &context);
        assert!(row.forwarded);
        assert!(row.jumbo.is_none());
        let [Block::Quote(children)] = row.blocks.as_slice() else {
            panic!("expected one forward quote, got {:?}", row.blocks);
        };
        let lines: Vec<String> = children.iter().filter_map(Block::markdown).collect();
        assert!(lines[0].contains("Priya Nair Yesterday 07:00"), "{lines:?}");
        assert!(
            lines.iter().any(|line| line.contains("original words")),
            "{lines:?}"
        );
        assert_eq!(reply_excerpt(&forwarded), "original words");
        assert_eq!(message_text(&forwarded), "original words");
    }

    #[test]
    fn editing_loads_the_message_formatted_without_its_reply_quote() {
        let mut edited = record("a", None, 8, 6);
        edited.body_html =
            "<blockquote itemtype=\"http://schema.skype.com/Reply\">old</blockquote>\
                            <p><b>Plan</b> for <a href=\"https://x.test\">today</a></p>\
                            <ol><li>one</li><li>two</li></ol>"
                .into();
        let draft = message_draft(&edited);
        assert_eq!(draft.text(), "Plan for today\n1. one\n2. two");
        assert_eq!(
            draft.to_html(),
            "<p><b>Plan</b> for <a href=\"https://x.test\">today</a></p><ol><li>one</li><li>two</li></ol>"
        );
    }

    #[test]
    fn reply_excerpt_uses_the_first_line_or_the_attachment() {
        let mut text = record("a", None, 8, 6);
        text.body_html = "<p>first line</p><p>second</p>".into();
        assert_eq!(reply_excerpt(&text), "first line");
        let mut quoted = record("q", None, 8, 6);
        quoted.body_html = r#"<blockquote itemtype="http://schema.skype.com/Reply">Jonas<br>old text</blockquote><p>my answer</p>"#.into();
        assert_eq!(reply_excerpt(&quoted), "my answer");
        let mut image = record("b", None, 8, 6);
        image.body_html = "<img src=\"u\">".into();
        assert_eq!(reply_excerpt(&image), "Image");
        let mut long = record("c", None, 8, 6);
        long.body_html = format!("<p>{}</p>", "x".repeat(200));
        assert!(reply_excerpt(&long).ends_with("..."));
        assert_eq!(
            reply_excerpt(&long).chars().count(),
            REPLY_EXCERPT_CHARS + 3
        );
    }

    fn context() -> RowContext {
        RowContext {
            offset: FixedOffset::east_opt(0).unwrap().into(),
            today: NaiveDate::from_ymd_opt(2026, 10, 7).unwrap(),
            my_user_id: None,
            names: HashMap::new(),
            pending_reactions: HashMap::new(),
            card_overrides: HashMap::new(),
            translation: TranslationContext::default(),
            skin_tone: 0,
            meeting: MeetingInfo::default(),
            retention_until: None,
            restorable: HashSet::new(),
        }
    }

    #[test]
    fn a_deleted_message_stays_only_while_it_can_be_undone_or_has_replies() {
        let gone = |id: &str, reply_to: Option<&str>| {
            let mut record = record(id, reply_to, 8, 6);
            record.deleted = true;
            record
        };
        let records = [
            record("a", None, 8, 6),
            gone("theirs", None),
            gone("mine", None),
            gone("answered", None),
            record("reply", Some("answered"), 8, 7),
            gone("root", None),
            gone("gone-reply", Some("root")),
        ];
        let context = RowContext {
            restorable: HashSet::from(["mine".to_owned()]),
            ..context()
        };
        let answered = HashSet::from(["answered".to_owned()]);
        let left = |open_thread| {
            without_gone(&records, &answered, open_thread, &context)
                .iter()
                .map(|record| record.message_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(left(None), ["a", "mine", "answered", "reply"]);
        assert_eq!(
            left(Some("root")),
            ["a", "mine", "answered", "reply", "root"]
        );
        assert!(matches!(
            without_gone(&records[..1], &answered, None, &context),
            Cow::Borrowed(_)
        ));
    }

    fn keys(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|row| row.key().to_owned()).collect()
    }

    #[test]
    fn a_message_that_mentions_me_is_marked() {
        let mentioning = |user: &str| {
            let mut record = record("a", None, 8, 6);
            record.body_html = r#"<p>Can you look, <at id="0">Dana</at>?</p>"#.into();
            record.mentions_json =
                serde_json::json!([{"id": 0, "name": "Dana", "user_id": user}]).to_string();
            record
        };
        let mut me = context();
        me.my_user_id = Some("me".into());
        assert!(message_row(&mentioning("me"), &me).mentions_me);
        assert!(message_row(&mentioning("8:orgid:ME"), &me).mentions_me);
        assert!(!message_row(&mentioning("ada"), &me).mentions_me);
        assert!(!message_row(&mentioning("me"), &context()).mentions_me);

        let mut contact = mentioning("me");
        contact.mentions_json = serde_json::json!(
            [{"id": 0, "name": "Dana", "user_id": "me", "shared_contact": true}]
        )
        .to_string();
        assert!(!message_row(&contact, &me).mentions_me, "my contact info");

        let mut own = mentioning("me");
        own.sender_id = Some("me".into());
        assert!(!message_row(&own, &me).mentions_me, "sent by me");
        let mut deleted = mentioning("me");
        deleted.deleted = true;
        assert!(!message_row(&deleted, &me).mentions_me, "deleted");

        let translated = message_row(&mentioning("me"), &translation_context(true));
        assert!(translated.translation.is_some());
        assert!(translated.mentions_me, "translated, without its <at>");
    }

    fn translation_context(shown: bool) -> RowContext {
        use crate::translation::CachedTranslation;
        let mut context = context();
        context.translation.enabled = true;
        context.translation.target = "en".into();
        context.translation.stamps.insert(
            "a".into(),
            "languages=fr:100;length:80;&detector=Bling".into(),
        );
        context.my_user_id = Some("me".into());
        if shown {
            context.translation.cached.insert(
                ("a".into(), 0),
                CachedTranslation {
                    html: "<p><strong>translated</strong> body</p>".into(),
                    source: Some("fr".into()),
                },
            );
            context.translation.shown.insert("a".into());
        }
        context
    }

    #[test]
    fn a_foreign_message_carries_the_offer_and_keeps_its_text() {
        let row = message_row(&record("a", None, 8, 6), &translation_context(false));
        assert!(matches!(
            row.translation,
            Some(TranslationLine::Offer { ref language_code, .. }) if language_code == "fr"
        ));
        assert_eq!(
            row.blocks,
            layout_blocks(&teams_core::linked_message_spans(&record("a", None, 8, 6)))
        );
    }

    #[test]
    fn a_shown_translation_replaces_the_body_and_the_original_comes_back() {
        let original = message_row(&record("a", None, 8, 6), &translation_context(false)).blocks;
        let translated = message_row(&record("a", None, 8, 6), &translation_context(true));
        assert_ne!(translated.blocks, original);
        assert_eq!(
            translated.translation,
            Some(TranslationLine::Translated {
                language: Some("French".into()),
                showing_original: false
            })
        );
        let mut hidden = translation_context(true);
        hidden.translation.shown.clear();
        let back = message_row(&record("a", None, 8, 6), &hidden);
        assert_eq!(back.blocks, original);
        assert_eq!(
            back.translation,
            Some(TranslationLine::Translated {
                language: Some("French".into()),
                showing_original: true
            })
        );
    }

    #[test]
    fn own_messages_get_no_offer() {
        let mut own = record("a", None, 8, 6);
        own.sender_id = Some("me".into());
        assert_eq!(
            message_row(&own, &translation_context(false)).translation,
            None
        );
    }

    #[test]
    fn a_message_being_sent_shows_the_same_day_line_as_its_server_copy() {
        let last_day_line = |rows: &[Row]| match rows.last() {
            Some(Row::Message(message)) => message.day_header.clone(),
            other => panic!("{other:?}"),
        };
        let (yesterday, today) = (record("a", None, 23, 6), record("b", None, 0, 7));
        for (before, sent) in [
            (vec![yesterday.clone()], today.clone()),
            (
                vec![yesterday.clone(), today.clone()],
                record("c", None, 9, 7),
            ),
            (vec![], today.clone()),
        ] {
            let mut sending = message_row(&sent, &context());
            sending.day_header = None;
            let mut rows = flat_rows(&before, &context(), false);
            open_day(&mut latest_day(&rows, &context()), &mut sending, &context());
            rows.push(Row::Message(Box::new(sending)));
            let delivered = [before, vec![sent]].concat();
            let delivered = flat_rows(&delivered, &context(), false);
            assert_eq!(last_day_line(&rows), last_day_line(&delivered));
        }
    }

    #[test]
    fn a_message_that_failed_yesterday_opens_no_day_below_the_ones_of_today() {
        let rows = flat_rows(&[record("a", None, 9, 7)], &context(), false);
        let mut failed = message_row(&record("b", None, 9, 6), &context());
        failed.day_header = None;
        open_day(&mut latest_day(&rows, &context()), &mut failed, &context());
        assert_eq!(failed.day_header, None);
    }

    #[test]
    fn a_failed_message_of_yesterday_in_between_opens_today_no_second_time() {
        let (today, failed) = (record("a", None, 9, 7), record("b", None, 9, 6));
        let mut rows = flat_rows(&[today], &context(), false);
        rows.push(Row::Message(Box::new(message_row(&failed, &context()))));
        let mut sending = message_row(&record("c", None, 10, 7), &context());
        sending.day_header = None;
        open_day(&mut latest_day(&rows, &context()), &mut sending, &context());
        assert_eq!(sending.day_header, None);
    }

    #[test]
    fn day_header_only_on_first_message_of_a_day() {
        let records = vec![
            record("a", None, 8, 6),
            record("b", None, 9, 6),
            record("c", None, 9, 7),
        ];
        let rows = flat_rows(&records, &context(), false);
        let headers: Vec<Option<String>> = rows
            .iter()
            .map(|row| match row {
                Row::Message(message) => message.day_header.clone(),
                Row::LoadOlder
                | Row::LoadNewer
                | Row::Start(_)
                | Row::Skeleton(_)
                | Row::Post(_) => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec![Some("Yesterday".into()), None, Some("Today".into())]
        );
    }

    #[test]
    fn a_later_message_of_a_past_day_carries_its_day() {
        let records = vec![
            record("a", None, 8, 6),
            record("b", None, 9, 6),
            record("c", None, 9, 7),
            record("d", None, 10, 7),
        ];
        let days: Vec<Option<String>> = flat_rows(&records, &context(), false)
            .iter()
            .flat_map(Row::messages)
            .map(|message| message.group_day.clone())
            .collect();
        assert_eq!(days, [None, Some("Yesterday".into()), None, None]);
    }

    #[test]
    fn load_older_row_only_when_more_exists() {
        let records = vec![record("a", None, 8, 6)];
        assert_eq!(
            keys(&flat_rows(&records, &context(), true))[0],
            LOAD_OLDER_KEY
        );
        assert_eq!(keys(&flat_rows(&records, &context(), false)), vec!["a"]);
    }

    #[test]
    fn threads_group_replies_by_root() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            record("x1", Some("r1"), 10, 6),
            record("x2", Some("r1"), 11, 6),
            record("orphan", Some("missing"), 12, 6),
        ];
        let threads = group_threads(&records);
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].reply_ids, vec!["x1", "x2"]);
        assert!(threads[1].reply_ids.is_empty());
    }

    fn post_of(row: &Row) -> &PostRow {
        let Row::Post(post) = row else {
            panic!("post expected")
        };
        post
    }

    fn reply_by(id: &str, root: &str, sender: &str, hour: u32) -> MessageRecord {
        let mut reply = record(id, Some(root), hour, 6);
        reply.sender_name = Some(sender.into());
        reply.sender_id = Some(format!("id-{sender}"));
        reply
    }

    #[test]
    fn feed_orders_posts_by_last_activity_newest_first() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            record("r3", None, 10, 6),
            record("x1", Some("r1"), 11, 6),
        ];
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        assert_eq!(keys(&rows), vec!["r1", "r3", "r2"]);
    }

    #[test]
    fn member_events_and_blank_system_posts_stay_out_of_the_channel_feed() {
        let mut joined = record("j1", None, 9, 6);
        joined.sender_id = None;
        joined.body_html = String::new();
        joined.call_event_json = Some(r#"{"roster":{"change":"Added","initiator_id":"a","initiator_name":null,"member_ids":["b"],"member_names":[null],"history":"All","topic":null}}"#.into());
        let mut blank = record("b1", None, 10, 6);
        blank.sender_id = None;
        blank.body_html = String::new();
        let records = vec![record("r1", None, 8, 6), joined, blank];
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        assert_eq!(keys(&rows), vec!["r1"]);
    }

    #[test]
    fn feed_puts_load_older_at_the_bottom() {
        let records = vec![record("r1", None, 8, 6), record("r2", None, 9, 6)];
        let rows = thread_list_rows(&records, &context(), true, ChannelPostOrder::NewestFirst);
        assert_eq!(keys(&rows), vec!["r2", "r1", LOAD_OLDER_KEY]);
    }

    #[test]
    fn post_shows_the_last_three_replies_oldest_first() {
        let mut records = vec![record("r1", None, 1, 6)];
        for hour in 2..=6 {
            records.push(reply_by(&format!("x{hour}"), "r1", "Ada Lovelace", hour));
        }
        records.reverse();
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        let post = post_of(&rows[0]);
        let shown: Vec<&str> = post
            .replies
            .iter()
            .map(|reply| reply.key.as_str())
            .collect();
        assert_eq!(shown, vec!["x4", "x5", "x6"]);
        assert_eq!(post.hidden_reply_count, 2);
        assert_eq!(post.hidden_repliers, vec!["Ada Lovelace"]);
    }

    fn summary_of(row: &Row) -> &ThreadSummary {
        post_of(row).summary.as_ref().expect("a thread summary")
    }

    #[test]
    fn a_threads_channel_keeps_the_replies_out_of_the_row_and_summarises_them() {
        let records = vec![
            record("r1", None, 8, 6),
            reply_by("x1", "r1", "Ada Lovelace", 9),
            reply_by("x2", "r1", "Ben Carter", 10),
            reply_by("x3", "r1", "Ada Lovelace", 11),
            reply_by("x4", "r1", "Cy Young", 12),
            reply_by("x5", "r1", "Dee Park", 13),
        ];
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        let post = post_of(&rows[0]);
        assert!(post.replies.is_empty());
        assert_eq!(post.hidden_reply_count, 0);
        let summary = summary_of(&rows[0]);
        assert_eq!(summary.reply_count, 5);
        let names: Vec<&str> = summary.repliers.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["Ada Lovelace", "Ben Carter", "Cy Young", "Dee Park"]
        );
        assert_eq!(
            summary.last_reply_at,
            Some(records.last().unwrap().created_at)
        );
    }

    fn post_keys(rows: &[Row]) -> Vec<&str> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Post(post) => Some(post.root.key.as_str()),
                _ => None,
            })
            .collect()
    }

    fn shared(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn a_reply_sent_to_the_channel_is_a_post_where_it_was_written_and_still_a_reply() {
        let records = vec![
            record("r1", None, 8, 6),
            reply_by("x1", "r1", "Ada", 9),
            record("r2", None, 10, 6),
            reply_by("x2", "r1", "Ben", 11),
        ];
        let rows = thread_channel_rows(&records, &shared(&["x2"]), &context(), false);
        assert_eq!(post_keys(&rows), ["r1", "r2", "x2"]);
        let Row::Post(root) = &rows[0] else {
            panic!("first row is the post");
        };
        assert_eq!(root.summary.as_ref().unwrap().reply_count, 2);
        let Row::Post(copy) = &rows[2] else {
            panic!("third row is the shared reply");
        };
        assert_eq!(copy.root.reply_root.as_deref(), Some("r1"));
        assert_eq!(copy.summary.as_ref().unwrap().reply_count, 0);
        assert!(copy.replies.is_empty());
    }

    fn copy_of<'a>(rows: &'a [Row], key: &str) -> &'a PostRow {
        rows.iter()
            .find_map(|row| match row {
                Row::Post(post) if post.root.key == key => Some(post.as_ref()),
                _ => None,
            })
            .expect("a post of that reply")
    }

    #[test]
    fn a_shared_reply_names_its_thread_by_the_subject_else_the_start_of_the_post() {
        let mut titled = record("r1", None, 8, 6);
        titled.subject = Some("Postmortem".into());
        let long = "word ".repeat(40);
        let mut plain = record("r2", None, 9, 6);
        plain.body_html = format!("<p>{long}</p><p>second line</p>");
        let records = vec![
            titled,
            plain,
            reply_by("x1", "r1", "Ada", 10),
            reply_by("x2", "r2", "Ben", 11),
            reply_by("x3", "gone", "Cy", 12),
        ];
        let rows = thread_channel_rows(&records, &shared(&["x1", "x2", "x3"]), &context(), false);
        let said = |key: &str| copy_of(&rows, key).replied_in.clone().unwrap();
        assert_eq!(said("x1").root_id, "r1");
        assert_eq!(said("x1").preview, "Postmortem");
        let read_out = copy_of(&rows, "x1").root.replied_in.as_deref();
        assert_eq!(read_out, Some(&said("x1")));
        let preview = said("x2").preview;
        assert!(preview.starts_with("word word"), "{preview}");
        assert!(
            preview.ends_with('…') && preview.chars().count() == 81,
            "{preview}"
        );
        assert!(!preview.contains("second line"));
        assert_eq!(
            said("x3").preview,
            "",
            "a post that is not loaded has no preview, the line still opens its thread"
        );
        assert!(copy_of(&rows, "r1").replied_in.is_none());
    }

    #[test]
    fn a_shared_reply_goes_between_the_posts_written_before_and_after_it() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 12, 6),
            reply_by("x1", "r1", "Ada", 10),
        ];
        let rows = thread_channel_rows(&records, &shared(&["x1"]), &context(), false);
        assert_eq!(post_keys(&rows), ["r1", "x1", "r2"]);
    }

    #[test]
    fn a_shared_reply_stays_below_the_load_older_row_and_a_reply_not_shared_adds_no_post() {
        let records = vec![
            record("r1", None, 8, 6),
            reply_by("x1", "r1", "Ada", 9),
            reply_by("x2", "r1", "Ben", 10),
        ];
        let rows = thread_channel_rows(&records, &shared(&["x1"]), &context(), true);
        assert!(matches!(rows[0], Row::LoadOlder));
        assert_eq!(post_keys(&rows), ["r1", "x1"]);
        let none = thread_channel_rows(&records, &shared(&[]), &context(), false);
        assert_eq!(post_keys(&none), ["r1"]);
    }

    #[test]
    fn a_blocked_message_shows_its_content_only_to_its_sender() {
        let marked = |blocked: bool| {
            let mark = teams_core::PolicyMark {
                rule: teams_core::PolicyRule::Organization,
                blocked,
                reported: false,
                has_case: false,
            };
            let mut message = record("m1", None, 9, 1);
            message.sender_id = Some("someone".into());
            message.body_html = "<p>card number</p>".into();
            message.subject = Some("Secret".into());
            message.attachments_json = serde_json::json!([
                {"content_type": "reference", "name": "list.xlsx", "url": "https://example.com/list.xlsx"},
                {"content_type": teams_core::POLICY_MARK_TYPE, "content": serde_json::to_string(&mark).unwrap()},
            ])
            .to_string();
            message
        };
        let reader = |me: &str| RowContext {
            my_user_id: Some(me.into()),
            ..context()
        };
        let received = message_row(&marked(true), &reader("me"));
        assert!(received.policy_mark.is_some_and(|mark| mark.blocked));
        assert!(received.blocks.is_empty(), "{:?}", received.blocks);
        assert!(received.files.is_empty() && received.subject.is_none());

        let sent = message_row(&marked(true), &reader("someone"));
        assert!(sent.policy_mark.is_some() && sent.files.len() == 1);
        assert!(!sent.blocks.is_empty());

        let flagged = message_row(&marked(false), &reader("me"));
        assert!(flagged.policy_mark.is_none() && !flagged.blocks.is_empty());
    }

    #[test]
    fn a_shared_reply_that_is_deleted_or_a_root_in_the_set_makes_no_post() {
        let mut gone = reply_by("x1", "r1", "Ada", 9);
        gone.deleted = true;
        let records = vec![record("r1", None, 8, 6), gone];
        let rows = thread_channel_rows(&records, &shared(&["x1", "r1"]), &context(), false);
        assert_eq!(post_keys(&rows), ["r1"]);
    }

    #[test]
    fn a_posts_channel_never_adds_a_post_for_a_shared_reply() {
        let records = vec![record("r1", None, 8, 6), reply_by("x1", "r1", "Ada", 9)];
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        assert_eq!(post_keys(&rows), ["r1"]);
    }

    #[test]
    fn a_call_notice_is_not_a_reply_in_the_summary() {
        let mut call = reply_by("x1", "r1", "Ada", 9);
        call.call_event_json = Some("{}".into());
        let records = vec![
            record("r1", None, 8, 6),
            call,
            reply_by("x2", "r1", "Ben", 10),
        ];
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        let summary = summary_of(&rows[0]);
        assert_eq!(summary.reply_count, 1);
        let names: Vec<&str> = summary.repliers.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Ben"]);
        assert_eq!(summary.last_reply_at, Some(records[2].created_at));
        let only_call = vec![record("r1", None, 8, 6), {
            let mut call = reply_by("x1", "r1", "Ada", 9);
            call.call_event_json = Some("{}".into());
            call
        }];
        let rows = thread_channel_rows(&only_call, &HashSet::new(), &context(), false);
        assert_eq!(summary_of(&rows[0]).reply_count, 0);
        assert_eq!(summary_of(&rows[0]).last_reply_at, None);
    }

    #[test]
    fn two_people_with_the_same_name_are_two_repliers() {
        let mut first = reply_by("x1", "r1", "Alex Kim", 9);
        first.sender_id = Some("alex-1".into());
        let mut second = reply_by("x2", "r1", "Alex Kim", 10);
        second.sender_id = Some("alex-2".into());
        let mut again = reply_by("x3", "r1", "Alex Kim", 11);
        again.sender_id = Some("alex-1".into());
        let records = vec![record("r1", None, 8, 6), first, second, again];
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        let ids: Vec<Option<&str>> = summary_of(&rows[0])
            .repliers
            .iter()
            .map(|r| r.sender_id.as_deref())
            .collect();
        assert_eq!(ids, [Some("alex-1"), Some("alex-2")]);
    }

    #[test]
    fn a_saved_recording_does_not_move_a_post_in_a_threads_channel() {
        let mut recording = reply_by("x1", "r1", "Ada", 12);
        recording.call_event_json =
            Some(call_event_of(CallPhase::RecordingSaved, "c1", "a", None, &[]).to_json());
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            recording,
        ];
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        assert_eq!(keys(&rows), ["r1", "r2"]);
        assert_eq!(summary_of(&rows[0]).reply_count, 0);
    }

    #[test]
    fn a_post_without_replies_has_an_empty_summary() {
        let rows = thread_channel_rows(
            &[record("r1", None, 8, 6)],
            &HashSet::new(),
            &context(),
            false,
        );
        let summary = summary_of(&rows[0]);
        assert_eq!(summary.reply_count, 0);
        assert!(summary.repliers.is_empty());
        assert_eq!(summary.last_reply_at, None);
        assert_eq!(summary.last_reply_label, None);
    }

    #[test]
    fn the_footer_names_the_count_and_the_time_of_the_last_reply() {
        let records = vec![
            record("r1", None, 8, 6),
            reply_by("x1", "r1", "Ada", 9),
            reply_by("x2", "r1", "Ben", 12),
        ];
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        let summary = summary_of(&rows[0]);
        assert_eq!(summary.count_label, "2 replies");
        assert_eq!(
            summary.last_reply_label.as_deref(),
            Some("Last reply Yesterday 12:00")
        );
    }

    #[test]
    fn a_threads_channel_lists_the_posts_by_their_own_time_and_a_reply_does_not_move_one() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            record("r3", None, 10, 6),
            reply_by("x1", "r1", "Ada", 11),
        ];
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), true);
        assert_eq!(keys(&rows), ["load-older", "r1", "r2", "r3"]);
        let rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        assert_eq!(keys(&rows), ["r1", "r2", "r3"]);
    }

    #[test]
    fn the_posts_layout_has_no_summary() {
        let records = vec![record("r1", None, 8, 6), reply_by("x1", "r1", "Ada", 9)];
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        assert_eq!(post_of(&rows[0]).summary, None);
    }

    #[test]
    fn post_without_hidden_replies_has_no_link() {
        let records = vec![
            record("r1", None, 1, 6),
            reply_by("x1", "r1", "Ada", 2),
            reply_by("x2", "r1", "Ben", 3),
            reply_by("x3", "r1", "Cy", 4),
        ];
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        assert_eq!(post_of(&rows[0]).hidden_replies_label(), None);
        assert_eq!(post_of(&rows[0]).replies.len(), 3);
    }

    fn label_for(repliers: &[&str]) -> String {
        let mut records = vec![record("r1", None, 1, 6)];
        for (index, name) in repliers.iter().enumerate() {
            records.push(reply_by(&format!("h{index}"), "r1", name, 2 + index as u32));
        }
        for index in 0..POST_VISIBLE_REPLIES {
            records.push(reply_by(
                &format!("v{index}"),
                "r1",
                "Shown",
                20 + index as u32,
            ));
        }
        let rows = thread_list_rows(&records, &context(), false, ChannelPostOrder::NewestFirst);
        post_of(&rows[0]).hidden_replies_label().unwrap()
    }

    #[test]
    fn replies_label_names_one_to_three_people() {
        assert_eq!(label_for(&["Anna Meier"]), "1 reply from Anna");
        assert_eq!(
            label_for(&["Anna Meier", "Anna Meier", "Ben Roth"]),
            "3 replies from Anna and Ben"
        );
        assert_eq!(
            label_for(&["Anna Meier", "Ben Roth", "Clara Voss", "Ben Roth"]),
            "4 replies from Anna, Ben and Clara"
        );
    }

    #[test]
    fn replies_label_counts_the_others_beyond_three_people() {
        assert_eq!(
            label_for(&["Anna Meier", "Ben Roth", "Clara Voss", "Dan Fox", "Eve Ray"]),
            "5 replies from Anna, Ben and 3 others"
        );
        assert_eq!(
            label_for(&["Anna Meier", "Ben Roth", "Clara Voss", "Dan Fox"]),
            "4 replies from Anna, Ben and 2 others"
        );
    }

    #[test]
    fn local_reply_lands_in_its_post_and_local_post_on_top() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            reply_by("x1", "r1", "Ada", 10),
        ];
        let mut rows = thread_list_rows(&records, &context(), true, ChannelPostOrder::NewestFirst);
        let mut pending_reply = message_row(&record("pending-1", Some("r2"), 12, 6), &context());
        pending_reply.reply_root = Some("r2".into());
        let pending_post = message_row(&record("pending-2", None, 12, 6), &context());
        place_local_rows(
            &mut rows,
            vec![pending_reply, pending_post],
            ChannelPostOrder::NewestFirst,
            ChannelKind::Posts,
        );
        assert_eq!(keys(&rows), vec!["pending-2", "r2", "r1", LOAD_OLDER_KEY]);
        let replies: Vec<&str> = post_of(&rows[1])
            .replies
            .iter()
            .map(|reply| reply.key.as_str())
            .collect();
        assert_eq!(replies, vec!["pending-1"]);
    }

    #[test]
    fn oldest_first_sorts_threads_by_ascending_activity_and_puts_loader_on_top() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            record("r3", None, 10, 6),
            record("x1", Some("r1"), 11, 6),
        ];
        let rows = thread_list_rows(&records, &context(), true, ChannelPostOrder::OldestFirst);
        assert_eq!(keys(&rows), vec![LOAD_OLDER_KEY, "r2", "r3", "r1"]);
    }

    #[test]
    fn a_thread_of_a_chat_is_new_after_a_reply_of_somebody_else_that_i_did_not_see() {
        let root = || record("a", None, 8, 6);
        let theirs = |id: &str, hour| reply_by(id, "a", "Ada", hour);
        let mine = |hour| {
            let mut reply = reply_by("mine", "a", "Me", hour);
            reply.sender_id = Some("me".into());
            reply
        };
        let read_until = record("read", None, 10, 6).created_at;
        let is_new = |replies: Vec<MessageRecord>, shared: &HashSet<String>| {
            let records: Vec<_> = std::iter::once(root()).chain(replies).collect();
            let context = RowContext {
                my_user_id: Some("me".into()),
                ..context()
            };
            let mut rows = chat_rows(&records, shared, &context, false);
            let Row::Message(message) = &mut rows[0] else {
                panic!("the first message");
            };
            let thread = message.thread.as_mut().expect("a thread");
            assert!(!thread.is_new, "nothing is new without a read time");
            thread.mark_new_after(read_until);
            thread.is_new
        };
        let none = HashSet::new();
        assert!(is_new(vec![theirs("x1", 11)], &none));
        assert!(!is_new(vec![theirs("x1", 10)], &none), "read already");
        assert!(!is_new(vec![mine(11)], &none), "my own reply");
        assert!(
            !is_new(vec![theirs("x1", 11), mine(12)], &none),
            "I answered it"
        );
        assert!(is_new(vec![mine(11), theirs("x1", 12)], &none));
        let shared = HashSet::from(["x1".to_owned()]);
        assert!(
            !is_new(vec![theirs("x1", 11)], &shared),
            "it stands in the chat"
        );
        let mut deleted = theirs("x1", 11);
        deleted.deleted = true;
        assert!(!is_new(vec![deleted], &none), "nothing left to read");
    }

    #[test]
    fn a_thread_of_a_threads_channel_is_new_after_a_reply_of_somebody_else_past_what_was_read() {
        let root = || record("a", None, 8, 6);
        let theirs = |id: &str, hour| reply_by(id, "a", "Ada", hour);
        let mine = |hour| {
            let mut reply = reply_by("mine", "a", "Me", hour);
            reply.sender_id = Some("me".into());
            reply
        };
        let read_until = record("read", None, 10, 6).created_at;
        let is_new = |replies: Vec<MessageRecord>, shared: &HashSet<String>| {
            let records: Vec<_> = std::iter::once(root()).chain(replies).collect();
            let context = RowContext {
                my_user_id: Some("me".into()),
                ..context()
            };
            let mut rows = thread_channel_rows(&records, shared, &context, false);
            let Row::Post(post) = rows
                .iter_mut()
                .find(|row| row.key() == "a")
                .expect("the post")
            else {
                panic!("a post");
            };
            let summary = post.summary.as_mut().expect("a summary");
            assert!(!summary.is_new, "nothing is new without a read time");
            summary.mark_new_after(read_until);
            summary.is_new
        };
        let none = HashSet::new();
        assert!(is_new(vec![theirs("x1", 11)], &none));
        assert!(!is_new(vec![theirs("x1", 10)], &none), "read already");
        assert!(!is_new(vec![mine(11)], &none), "my own reply");
        assert!(
            !is_new(vec![theirs("x1", 11), mine(12)], &none),
            "I answered it"
        );
        assert!(is_new(vec![mine(11), theirs("x1", 12)], &none));
        let shared = HashSet::from(["x1".to_owned()]);
        assert!(
            !is_new(vec![theirs("x1", 11)], &shared),
            "it stands in the channel as a post of its own"
        );
    }

    #[test]
    fn a_thread_counts_as_read_until_its_unread_mark_else_its_newest_reply_seen_else_the_channel() {
        let ms = |hour| record("t", None, 8, hour).created_at.timestamp_millis();
        let time = |hour| record("t", None, 8, hour).created_at;
        let state = |seen: Option<i64>, unread_after: Option<i64>| store::ThreadStateRecord {
            root_id: "a".to_owned(),
            follow: None,
            seen_reply_id: seen,
            unread_after,
        };
        let channel = Some(time(5));
        assert_eq!(
            thread_read_until(Some(&state(Some(ms(9)), Some(ms(7)))), channel),
            Some(time(7)),
            "replies after the unread mark are unread, whatever was seen"
        );
        assert_eq!(
            thread_read_until(Some(&state(Some(ms(9)), None)), channel),
            Some(time(9))
        );
        assert_eq!(
            thread_read_until(Some(&state(None, None)), channel),
            channel,
            "a row that says nothing of reading"
        );
        assert_eq!(thread_read_until(None, channel), channel);
        assert_eq!(thread_read_until(None, None), None);
        assert_eq!(
            thread_read_until(Some(&state(Some(0), Some(0))), channel),
            channel,
            "0 is no mark"
        );
    }

    #[test]
    fn a_chat_shows_a_thread_as_a_line_below_its_message() {
        let records = vec![
            record("a", None, 8, 6),
            reply_by("x1", "a", "Ada", 9),
            record("b", None, 10, 6),
            reply_by("x2", "a", "Bo", 11),
            reply_by("lost", "not-loaded", "Bo", 12),
        ];
        let rows = chat_rows(&records, &HashSet::new(), &context(), false);
        assert_eq!(keys(&rows), ["a", "b", "lost"]);
        let threads: Vec<Option<usize>> = rows
            .iter()
            .map(|row| match row {
                Row::Message(message) => message.thread.as_ref().map(|t| t.reply_count),
                _ => None,
            })
            .collect();
        assert_eq!(threads, [Some(2), None, None]);
        assert_eq!(
            keys(&thread_rows(&records, "a", &context())),
            ["a", "x1", "x2"]
        );
    }

    #[test]
    fn only_a_deleted_post_from_before_the_policy_says_so() {
        let deleted = |id: &str, hour| MessageRecord {
            deleted: true,
            ..record(id, None, 8, hour)
        };
        let policy = RowContext {
            retention_until: Some(record("p", None, 8, 7).created_at.timestamp_millis()),
            ..context()
        };
        assert!(message_row(&deleted("old", 6), &policy).expired);
        assert!(!message_row(&deleted("new", 8), &policy).expired);
        assert!(!message_row(&record("kept", None, 8, 6), &policy).expired);
        assert!(!message_row(&deleted("old", 6), &context()).expired);
    }

    #[test]
    fn a_reply_sent_to_the_chat_too_stands_in_both_places() {
        let records = vec![
            record("a", None, 8, 6),
            reply_by("x1", "a", "Ada", 9),
            reply_by("x2", "a", "Ada", 10),
            MessageRecord {
                deleted: true,
                ..reply_by("x3", "a", "Ada", 11)
            },
        ];
        let shared = shared(&["x2", "x3"]);
        let rows = chat_rows(&records, &shared, &context(), false);
        assert_eq!(keys(&rows), ["a", "x2"]);
        let messages: Vec<&MessageRow> = rows.iter().flat_map(Row::messages).collect();
        assert_eq!(messages[0].thread.as_ref().unwrap().reply_count, 3);
        assert!(messages[0].replied_in.is_none());
        assert_eq!(messages[1].replied_in.as_ref().unwrap().root_id, "a");
        assert!(!messages[1].series.has_prev, "it names its author");
    }

    #[test]
    fn oldest_first_places_local_posts_and_replies_at_the_bottom() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            reply_by("x1", "r1", "Ada", 10),
        ];
        let mut rows = thread_list_rows(&records, &context(), true, ChannelPostOrder::OldestFirst);
        let mut pending_reply = message_row(&record("pending-1", Some("r2"), 12, 6), &context());
        pending_reply.reply_root = Some("r2".into());
        let pending_post = message_row(&record("pending-2", None, 12, 6), &context());
        place_local_rows(
            &mut rows,
            vec![pending_reply, pending_post],
            ChannelPostOrder::OldestFirst,
            ChannelKind::Posts,
        );
        assert_eq!(keys(&rows), vec![LOAD_OLDER_KEY, "r1", "r2", "pending-2"]);
        let replies: Vec<&str> = post_of(&rows[2])
            .replies
            .iter()
            .map(|reply| reply.key.as_str())
            .collect();
        assert_eq!(replies, vec!["pending-1"]);
    }

    #[test]
    fn a_failed_local_reply_does_not_count_in_the_summary_of_a_threads_post() {
        let records = vec![record("r1", None, 8, 6), reply_by("x1", "r1", "Ada", 9)];
        let mut rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        let mut failed = message_row(&record("pending-1", Some("r1"), 12, 6), &context());
        failed.reply_root = Some("r1".into());
        failed.delivery = Delivery::Failed("no network".into());
        place_local_rows(
            &mut rows,
            vec![failed],
            ChannelPostOrder::OldestFirst,
            ChannelKind::Threads,
        );
        assert_eq!(summary_of(&rows[0]).reply_count, 1);
    }

    #[test]
    fn a_local_reply_counts_in_the_summary_of_a_threads_post_and_leaves_it_in_place() {
        let records = vec![
            record("r1", None, 8, 6),
            reply_by("x1", "r1", "Ada", 9),
            record("r2", None, 10, 6),
        ];
        let mut rows = thread_channel_rows(&records, &HashSet::new(), &context(), false);
        let mut pending = message_row(&record("pending-1", Some("r1"), 12, 6), &context());
        pending.reply_root = Some("r1".into());
        pending.delivery = Delivery::Sending;
        pending.author = "Me".into();
        pending.sender_id = Some("id-me".into());
        place_local_rows(
            &mut rows,
            vec![pending],
            ChannelPostOrder::OldestFirst,
            ChannelKind::Threads,
        );
        assert_eq!(keys(&rows), vec!["r1", "r2"]);
        let post = post_of(&rows[0]);
        assert!(post.replies.is_empty());
        let summary = summary_of(&rows[0]);
        assert_eq!(summary.reply_count, 2);
        assert_eq!(summary.count_label, "2 replies");
        assert_eq!(summary.repliers.len(), 2);
        assert_eq!(summary.repliers[1].name, "Me");
        assert_eq!(
            summary.last_reply_label.as_deref(),
            Some("Last reply 12:00")
        );
    }

    fn own_reply(id: &str, root: &str, text: &str, day: u32) -> MessageRecord {
        let mut reply = reply_by(id, root, "Me", 12);
        reply.sender_id = Some("id-me".into());
        reply.created_at = Utc.with_ymd_and_hms(2026, 10, day, 12, 0, 0).unwrap();
        reply.body_html = format!("<p>{text}</p>");
        reply
    }

    /// Built as the app builds it: from what was typed, not from the stored message.
    fn sending_reply(root: &str, text: &str) -> MessageRow {
        let outgoing = crate::outgoing::Outgoing {
            banner: None,
            draft: teams_core::Draft::plain(text),
            subject: None,
            mentions: Vec::new(),
            replies: Vec::new(),
            edit: None,
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        };
        let mut pending = crate::pending_rows::pending_row(
            "pending-1".into(),
            "c".into(),
            Some("id-me".into()),
            Utc.with_ymd_and_hms(2026, 10, 7, 12, 0, 5).unwrap(),
            &outgoing,
            Delivery::Sending,
        );
        pending.reply_root = Some(root.into());
        pending
    }

    fn count_with_sending(stored: MessageRecord, pending: MessageRow) -> usize {
        let mut me = context();
        me.my_user_id = Some("id-me".into());
        let records = vec![record("r1", None, 8, 6), stored];
        let mut rows = thread_channel_rows(&records, &HashSet::new(), &me, false);
        place_local_rows(
            &mut rows,
            vec![pending],
            ChannelPostOrder::OldestFirst,
            ChannelKind::Threads,
        );
        summary_of(&rows[0]).reply_count
    }

    #[test]
    fn a_sending_reply_and_its_stored_copy_count_once() {
        let stored = own_reply("x1", "r1", "agreed", 7);
        assert_eq!(count_with_sending(stored, sending_reply("r1", "agreed")), 1);
    }

    #[test]
    fn a_sending_reply_with_other_text_still_counts() {
        let stored = own_reply("x1", "r1", "agreed", 7);
        assert_eq!(
            count_with_sending(stored, sending_reply("r1", "another text")),
            2
        );
    }

    #[test]
    fn the_same_text_sent_again_counts_when_the_old_one_is_long_stored() {
        let stored = own_reply("x1", "r1", "ok", 6);
        assert_eq!(count_with_sending(stored, sending_reply("r1", "ok")), 2);
    }

    #[test]
    fn a_reply_without_text_is_never_taken_for_a_stored_copy() {
        let stored = own_reply("x1", "r1", "", 7);
        assert_eq!(count_with_sending(stored, sending_reply("r1", "")), 2);
    }

    #[test]
    fn a_local_post_in_a_threads_channel_has_an_empty_summary() {
        let mut rows = thread_channel_rows(
            &[record("r1", None, 8, 6)],
            &HashSet::new(),
            &context(),
            false,
        );
        let pending = message_row(&record("pending-1", None, 12, 6), &context());
        place_local_rows(
            &mut rows,
            vec![pending],
            ChannelPostOrder::OldestFirst,
            ChannelKind::Threads,
        );
        assert_eq!(keys(&rows), vec!["r1", "pending-1"]);
        assert_eq!(summary_of(&rows[1]).reply_count, 0);
    }

    #[test]
    fn local_reply_to_an_unloaded_post_is_not_shown() {
        let mut rows = thread_list_rows(
            &[record("r1", None, 8, 6)],
            &context(),
            false,
            ChannelPostOrder::NewestFirst,
        );
        let mut orphan = message_row(&record("pending-1", Some("gone"), 12, 6), &context());
        orphan.reply_root = Some("gone".into());
        place_local_rows(
            &mut rows,
            vec![orphan],
            ChannelPostOrder::NewestFirst,
            ChannelKind::Posts,
        );
        assert_eq!(keys(&rows), vec!["r1"]);
    }

    #[test]
    fn subject_reaches_the_post_root() {
        let mut with_subject = record("r1", None, 8, 6);
        with_subject.subject = Some("Release plan".into());
        let rows = thread_list_rows(
            &[with_subject, record("r2", None, 7, 6)],
            &context(),
            false,
            ChannelPostOrder::NewestFirst,
        );
        assert_eq!(
            post_of(&rows[0]).root.subject.as_deref(),
            Some("Release plan")
        );
        assert_eq!(post_of(&rows[1]).root.subject, None);
    }

    #[test]
    fn thread_view_has_root_then_replies() {
        let records = vec![
            record("r1", None, 8, 6),
            record("r2", None, 9, 6),
            record("x1", Some("r1"), 10, 6),
        ];
        assert_eq!(
            keys(&thread_rows(&records, "r1", &context())),
            vec!["r1", "x1"]
        );
    }

    #[test]
    fn reactions_are_counted_in_first_seen_order() {
        let reaction = |kind: &str| ReactionInfo {
            reaction_type: kind.into(),
            user_id: None,
            user_name: None,
            created_at: None,
        };
        let chips = reaction_chips(
            &[reaction("heart"), reaction("like"), reaction("heart")],
            &context(),
        );
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].count, 2);
        assert_eq!(chips[1].label, reaction_label("like"));
    }

    #[test]
    fn legacy_laugh_and_sad_use_the_teams_glyphs() {
        assert_eq!(reaction_label("laugh"), "\u{1F606}");
        assert_eq!(reaction_label("sad"), "\u{1F641}");
        assert_eq!(reaction_type_for("\u{1F606}"), "laugh");
        assert_eq!(reaction_type_for("\u{1F641}"), "sad");
    }

    #[test]
    fn legacy_and_emoji_reactions_share_a_chip() {
        let reaction = |kind: &str| ReactionInfo {
            reaction_type: kind.into(),
            user_id: None,
            user_name: Some("Lea".into()),
            created_at: None,
        };
        let chips = reaction_chips(&[reaction("like"), reaction("\u{1F44D}")], &context());
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].count, 2);
    }

    #[test]
    fn skin_tones_share_a_chip_showing_up_to_three_variants() {
        let reaction = |kind: &str| ReactionInfo {
            reaction_type: kind.into(),
            user_id: Some(kind.into()),
            user_name: Some("Lea".into()),
            created_at: None,
        };
        let kinds = ["yes-tone2", "👍🏿", "like", "👍🏻", "yes-tone2"];
        let mut context = context();
        context.skin_tone = 3;
        let chips = reaction_chips(&kinds.map(reaction), &context);
        assert_eq!(chips.len(), 1);
        assert_eq!(chips[0].count, 5);
        assert_eq!(chips[0].label, "👍🏼👍🏿👍");
        assert_eq!(chips[0].click_glyph, "👍🏽");
    }

    #[test]
    fn own_toned_reaction_matches_the_plain_glyph() {
        let mine = ReactionInfo {
            reaction_type: "👍🏼".into(),
            user_id: Some("me".into()),
            user_name: None,
            created_at: None,
        };
        let reactions = vec![mine];
        assert!(has_own_reaction(&reactions, "\u{1F44D}", Some("me")));
        assert_eq!(
            own_reaction_glyph(&reactions, "like", Some("me")).as_deref(),
            Some("👍🏼")
        );
        assert_eq!(reaction_glyph("yes-tone5"), "👍🏿");
    }

    #[test]
    fn optimistic_reactor_name_is_localized_without_changing_cached_data() {
        let _guard = app_base::ui_locale::locale_test_lock();
        app_base::ui_locale::apply_locale("fr");
        let mut context = context();
        context.my_user_id = Some("me".to_owned());
        let reaction = ReactionInfo {
            reaction_type: "like".into(),
            user_id: Some("me".into()),
            user_name: Some("You".into()),
            created_at: None,
        };
        let chips = reaction_chips(std::slice::from_ref(&reaction), &context);
        let reactor = &chips[0].reactors[0];
        assert_eq!(reactor.name, "You");
        assert_eq!(reactor.display_name(), "Vous");
        app_base::ui_locale::apply_locale("en");
        assert_eq!(reactor.display_name(), "You");
        assert_eq!(reaction.user_name.as_deref(), Some("You"));
    }

    #[test]
    fn reactor_name_falls_back_to_directory_then_unknown() {
        let reaction = |user: &str| ReactionInfo {
            reaction_type: "like".into(),
            user_id: Some(user.into()),
            user_name: None,
            created_at: None,
        };
        let mut context = context();
        context.names.insert("known".into(), "Priya Nair".into());
        let chips = reaction_chips(&[reaction("known"), reaction("other")], &context);
        assert_eq!(chips[0].reactors[0].name, "Priya Nair");
        assert_eq!(chips[0].reactors[1].name, "Unknown");
    }

    fn record_by(id: &str, sender: &str, hour: u32, minute: u32, day: u32) -> MessageRecord {
        let mut record = record(id, None, hour, day);
        record.sender_id = Some(sender.into());
        record.created_at = Utc
            .with_ymd_and_hms(2026, 10, day, hour, minute, 0)
            .unwrap();
        record
    }

    fn series_of(rows: &[Row]) -> Vec<(bool, bool)> {
        rows.iter()
            .filter_map(|row| match row {
                Row::Message(message) => Some((message.series.has_prev, message.series.has_next)),
                Row::LoadOlder
                | Row::LoadNewer
                | Row::Start(_)
                | Row::Skeleton(_)
                | Row::Post(_) => None,
            })
            .collect()
    }

    #[test]
    fn series_joins_same_sender_within_five_minutes() {
        let records = vec![
            record_by("a", "ada", 9, 0, 7),
            record_by("b", "ada", 9, 4, 7),
            record_by("c", "ada", 9, 20, 7),
            record_by("d", "bob", 9, 21, 7),
            record_by("e", "ada", 9, 22, 7),
        ];
        let rows = flat_rows(&records, &context(), false);
        assert_eq!(
            series_of(&rows),
            vec![
                (false, true),
                (true, false),
                (false, false),
                (false, false),
                (false, false)
            ]
        );
    }

    #[test]
    fn series_window_ends_exactly_at_the_gap_constant() {
        let gap = SERIES_GAP_MINUTES as u32;
        let records = vec![
            record_by("a", "ada", 9, 0, 7),
            record_by("b", "ada", 9, gap - 1, 7),
            record_by("c", "ada", 9, 2 * gap - 1 + gap, 7),
        ];
        let rows = flat_rows(&records, &context(), false);
        assert_eq!(
            series_of(&rows),
            vec![(false, true), (true, false), (false, false)]
        );
    }

    #[test]
    fn a_new_messages_marker_set_later_breaks_the_series() {
        let records = vec![
            record_by("a", "ada", 9, 0, 7),
            record_by("b", "ada", 9, 1, 7),
        ];
        let mut rows = flat_rows(&records, &context(), false);
        assert_eq!(series_of(&rows), vec![(false, true), (true, false)]);
        if let Some(Row::Message(message)) = rows.last_mut() {
            message.new_marker = true;
        }
        assign_series(&mut rows);
        assert_eq!(series_of(&rows), vec![(false, false), (false, false)]);
    }

    #[test]
    fn series_breaks_at_a_new_day() {
        let records = vec![
            record_by("a", "ada", 23, 58, 6),
            record_by("b", "ada", 0, 1, 7),
        ];
        let rows = flat_rows(&records, &context(), false);
        assert_eq!(series_of(&rows), vec![(false, false), (false, false)]);
    }

    fn corners(own: bool, has_prev: bool, has_next: bool) -> [f32; 4] {
        let corners = bubble_corners(own, Series { has_prev, has_next });
        [
            corners.top_left,
            corners.top_right,
            corners.bottom_right,
            corners.bottom_left,
        ]
    }

    #[test]
    fn corners_match_the_mockup_for_other_senders() {
        assert_eq!(corners(false, false, false), [14., 14., 14., 14.]);
        assert_eq!(corners(false, false, true), [14., 14., 14., 4.]);
        assert_eq!(corners(false, true, true), [4., 14., 14., 4.]);
        assert_eq!(corners(false, true, false), [4., 14., 14., 14.]);
    }

    #[test]
    fn corners_match_the_mockup_for_own_messages() {
        assert_eq!(corners(true, false, false), [14., 14., 14., 14.]);
        assert_eq!(corners(true, false, true), [14., 14., 4., 14.]);
        assert_eq!(corners(true, true, true), [14., 4., 4., 14.]);
        assert_eq!(corners(true, true, false), [14., 4., 14., 14.]);
    }

    #[test]
    fn own_reaction_is_marked() {
        let reaction = |user: &str| ReactionInfo {
            reaction_type: "like".into(),
            user_id: Some(user.into()),
            user_name: None,
            created_at: None,
        };
        let mut context = context();
        context.my_user_id = Some("me".into());
        let chips = reaction_chips(&[reaction("x"), reaction("me")], &context);
        assert!(chips[0].mine);
        assert!(!reaction_chips(&[reaction("x")], &context)[0].mine);
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn diff_detects_append_prepend_and_replace() {
        let base = strings(&["a", "b"]);
        assert_eq!(diff_keys(&base, &base), None);
        assert_eq!(
            diff_keys(&base, &strings(&["a", "b", "c"])),
            Some(Splice {
                range: 2..2,
                count: 1
            })
        );
        assert_eq!(
            diff_keys(&base, &strings(&["x", "a", "b"])),
            Some(Splice {
                range: 0..0,
                count: 1
            })
        );
        assert_eq!(
            diff_keys(
                &strings(&["load-older", "a"]),
                &strings(&["load-older", "x", "y", "a"])
            ),
            Some(Splice {
                range: 1..1,
                count: 2
            })
        );
        assert_eq!(
            diff_keys(&strings(&["load-older", "a"]), &strings(&["a"])),
            Some(Splice {
                range: 0..1,
                count: 0
            })
        );
        assert_eq!(
            diff_keys(&base, &strings(&["x"])),
            Some(Splice {
                range: 0..2,
                count: 1
            })
        );
    }

    #[test]
    fn changed_indices_find_edited_rows() {
        let old = flat_rows(
            &[record("a", None, 8, 6), record("b", None, 9, 6)],
            &context(),
            false,
        );
        let mut edited = record("b", None, 9, 6);
        edited.body_html = "<p>changed</p>".into();
        let new = flat_rows(&[record("a", None, 8, 6), edited], &context(), false);
        assert_eq!(changed_indices(&old, &new), vec![1]);
    }

    fn call_record(id: &str, hour: u32, event: CallEvent) -> MessageRecord {
        MessageRecord {
            sender_id: None,
            sender_name: None,
            body_html: String::new(),
            call_event_json: Some(event.to_json()),
            ..record(id, None, hour, 7)
        }
    }

    fn call_event_of(
        phase: CallPhase,
        call_id: &str,
        initiator: &str,
        seconds: Option<u64>,
        participants: &[&str],
    ) -> CallEvent {
        CallEvent {
            phase,
            call_type: CallType::Call,
            call_id: call_id.into(),
            duration_seconds: seconds,
            initiator_id: Some(initiator.into()),
            initiator_name: Some(format!("Name {initiator}")),
            participant_ids: participants.iter().map(|id| (*id).to_owned()).collect(),
            participant_names: Vec::new(),
            recording: None,
            huddle: false,
        }
    }

    fn call_context() -> RowContext {
        let mut context = context();
        context.my_user_id = Some("me".into());
        context
    }

    fn call_of(row: &Row) -> &CallCard {
        let Row::Message(message) = row else {
            panic!("not a message row")
        };
        message.call.as_ref().expect("call row")
    }

    #[test]
    fn started_call_is_hidden_when_the_same_call_ended() {
        let records = [
            call_record(
                "s1",
                9,
                call_event_of(CallPhase::Started, "one", "u", None, &[]),
            ),
            call_record(
                "e1",
                10,
                call_event_of(CallPhase::Ended, "one", "u", Some(723), &["u", "me"]),
            ),
            call_record(
                "s2",
                11,
                call_event_of(CallPhase::Started, "two", "u", None, &[]),
            ),
        ];
        let rows = flat_rows(&records, &call_context(), false);
        assert_eq!(keys(&rows), ["e1", "s2"]);
        assert_eq!(call_of(&rows[0]).title, "Call ended");
        assert_eq!(call_of(&rows[0]).detail, "12m 3s \u{b7} 10:00");
        assert_eq!(call_of(&rows[1]).title, "Call started");
        assert_eq!(call_of(&rows[1]).detail, "11:00");
        assert!(call_of(&rows[1]).started);
    }

    #[test]
    fn a_call_i_started_is_not_the_last_thing_i_wrote() {
        let mut mine = record("mine", None, 8, 6);
        mine.sender_id = Some("me".into());
        let written_at = mine.created_at;
        let later = record("theirs", None, 12, 6);
        let until = later.created_at;
        let ended = call_event_of(CallPhase::Ended, "one", "me", Some(60), &["u", "me"]);
        let records = [mine, call_record("call", 10, ended), later];
        let rows = flat_rows(&records, &call_context(), false);
        assert!(
            rows.iter()
                .flat_map(Row::messages)
                .any(|row| row.own && row.call.is_some())
        );
        assert_eq!(last_sent_at(&rows, until), Some(written_at));
    }

    #[test]
    fn only_the_newest_open_start_can_be_joined() {
        let records = [
            call_record(
                "old",
                9,
                call_event_of(CallPhase::Started, "lost", "u", None, &[]),
            ),
            call_record(
                "new",
                11,
                call_event_of(CallPhase::Started, "live", "u", None, &[]),
            ),
        ];
        let rows = flat_rows(&records, &call_context(), false);
        assert_eq!(keys(&rows), ["old", "new"]);
        assert!(!call_of(&rows[0]).started);
        assert!(call_of(&rows[1]).started);
    }

    #[test]
    fn missed_call_needs_an_incoming_call_with_fewer_than_two_participants() {
        let rows = flat_rows(
            &[
                call_record(
                    "incoming",
                    9,
                    call_event_of(CallPhase::Ended, "a", "u", Some(60), &["u"]),
                ),
                call_record(
                    "outgoing",
                    10,
                    call_event_of(CallPhase::Ended, "b", "me", Some(60), &["me"]),
                ),
                call_record(
                    "answered",
                    11,
                    call_event_of(CallPhase::Ended, "c", "u", Some(60), &["u", "me"]),
                ),
            ],
            &call_context(),
            false,
        );
        let missed = call_of(&rows[0]);
        assert!(missed.missed);
        assert_eq!(missed.title, "Missed call");
        assert_eq!(missed.detail, "09:00");
        assert_eq!(missed.icon, CallIcon::Missed);
        let outgoing = call_of(&rows[1]);
        assert!(!outgoing.missed);
        assert_eq!(outgoing.title, "Call ended");
        assert_eq!(outgoing.detail, "1m \u{b7} 10:00");
        assert!(!call_of(&rows[2]).missed);
    }

    #[test]
    fn call_side_follows_the_initiator() {
        let rows = flat_rows(
            &[
                call_record(
                    "mine",
                    9,
                    call_event_of(CallPhase::Ended, "a", "me", Some(5), &["me", "u"]),
                ),
                call_record(
                    "theirs",
                    10,
                    call_event_of(CallPhase::Ended, "b", "u", Some(5), &["me", "u"]),
                ),
            ],
            &call_context(),
            false,
        );
        let sides: Vec<(bool, Option<&str>)> = rows
            .iter()
            .map(|row| match row {
                Row::Message(message) => (message.own, message.sender_id.as_deref()),
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(sides, [(true, Some("me")), (false, Some("u"))]);
    }

    #[test]
    fn meeting_events_use_the_video_icon_and_meeting_titles() {
        let mut event = call_event_of(CallPhase::Ended, "m", "u", Some(3723), &["u", "me", "x"]);
        event.call_type = CallType::Meeting;
        let rows = flat_rows(&[call_record("m", 9, event)], &call_context(), false);
        let card = call_of(&rows[0]);
        assert_eq!(card.title, "Meeting ended");
        assert_eq!(card.icon, CallIcon::Video);
        assert_eq!(card.detail, "1h 2m 3s \u{b7} 09:00");
    }

    #[test]
    fn call_rows_never_join_a_series() {
        let mut records = vec![
            record_by("a", "u", 9, 0, 7),
            call_record(
                "c",
                9,
                call_event_of(CallPhase::Ended, "x", "u", Some(5), &["u", "me"]),
            ),
        ];
        records.push(record_by("b", "u", 9, 1, 7));
        let rows = flat_rows(&records, &call_context(), false);
        let series: Vec<Series> = rows
            .iter()
            .map(|row| match row {
                Row::Message(message) => message.series,
                _ => unreachable!(),
            })
            .collect();
        assert!(series.iter().all(|series| *series == Series::default()));
    }

    fn fixture_records(name: &str) -> Vec<MessageRecord> {
        let path = format!(
            "{}/../../core/tests/fixtures/call_events/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let thread: graph::Message =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        std::iter::once(&thread)
            .chain(&thread.replies)
            .filter_map(|message| teams_core::message_record("channel", message))
            .collect()
    }

    fn feed_post(row: &Row) -> &PostRow {
        let Row::Post(post) = row else {
            panic!("not a post")
        };
        post
    }

    #[test]
    fn posts_from_others_after_the_read_horizon_are_new() {
        let records = vec![
            record_by("old", "u", 9, 0, 7),
            record_by("fresh", "u", 11, 0, 7),
            record_by("mine", "me", 12, 0, 7),
        ];
        let read_until = Utc.with_ymd_and_hms(2026, 10, 7, 10, 0, 0).unwrap();
        let new: Vec<(String, bool)> = thread_list_rows(
            &records,
            &call_context(),
            false,
            ChannelPostOrder::NewestFirst,
        )
        .into_iter()
        .map(|row| {
            let Row::Post(mut post) = row else {
                panic!("not a post")
            };
            post.mark_new_after(read_until);
            (post.root.key.clone(), post.is_new)
        })
        .collect();
        assert!(new.contains(&("fresh".to_owned(), true)));
        assert!(new.contains(&("old".to_owned(), false)));
        assert!(new.contains(&("mine".to_owned(), false)));
    }

    #[test]
    fn meet_now_root_is_a_post_with_the_ended_meeting_card() {
        let records = fixture_records("channel_adhoc_meeting.json");
        assert_eq!(records.len(), 2);
        let rows = thread_list_rows(
            &records,
            &call_context(),
            false,
            ChannelPostOrder::NewestFirst,
        );
        assert_eq!(rows.len(), 1);
        let post = feed_post(&rows[0]);
        assert_eq!(post.root.key, records[0].message_id);
        assert!(post.replies.is_empty());
        assert_eq!(post.hidden_reply_count, 0);
        let card = post.root.call.as_ref().unwrap();
        assert_eq!(card.title, "Meeting ended");
        assert!(card.detail.starts_with("3h 19m 35s"));
        assert!(!card.started);
        assert_eq!(card.participants.len(), 3);
        assert_eq!(card.extra_participants, 0);
    }

    #[test]
    fn meet_now_root_without_an_end_can_be_joined() {
        let mut records = fixture_records("channel_adhoc_meeting.json");
        records.truncate(1);
        let rows = thread_list_rows(
            &records,
            &call_context(),
            false,
            ChannelPostOrder::NewestFirst,
        );
        let card = feed_post(&rows[0]).root.call.clone().unwrap();
        assert_eq!(card.title, "Meeting started");
        assert!(card.started);
    }

    #[test]
    fn scheduled_meeting_post_keeps_call_notices_in_the_thread() {
        let mut records = fixture_records("channel_scheduled_meeting.json");
        records.sort_by_key(|record| record.created_at);
        assert_eq!(records.len(), 3);
        let rows = thread_list_rows(
            &records,
            &call_context(),
            false,
            ChannelPostOrder::NewestFirst,
        );
        let post = feed_post(&rows[0]);
        assert!(post.root.call.is_none());
        assert!(post.replies.is_empty());
        let thread = thread_rows(&records, &records[0].message_id, &call_context());
        let titles: Vec<String> = thread
            .iter()
            .filter_map(|row| match row {
                Row::Message(message) => message.call.as_ref().map(|call| call.title.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(titles, ["Meeting started", "Meeting ended"]);
    }

    #[test]
    fn saved_recording_shows_in_the_channel_feed_as_a_reply() {
        let mut records = fixture_records("channel_adhoc_meeting.json");
        let root_id = records[0].message_id.clone();
        let page: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(format!(
                "{}/../../core/tests/fixtures/call_events/meeting_chat_recording.json",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap(),
        )
        .unwrap();
        for message in page["value"].as_array().unwrap() {
            let message: graph::Message = serde_json::from_value(message.clone()).unwrap();
            let mut record = teams_core::message_record("channel", &message).unwrap();
            record.reply_to_id = Some(root_id.clone());
            records.push(record);
        }
        let rows = thread_list_rows(
            &records,
            &call_context(),
            false,
            ChannelPostOrder::NewestFirst,
        );
        let post = feed_post(&rows[0]);
        assert_eq!(post.replies.len(), 1);
        assert_eq!(post.hidden_reply_count, 0);
        let saved = post.replies[0].call.as_ref().unwrap();
        assert_eq!(saved.icon, CallIcon::Saved);
        assert_eq!(saved.notice.text, "Recording has been saved to OneDrive.");
        let thread = thread_rows(&records, &root_id, &call_context());
        let calls = thread
            .iter()
            .filter(|row| matches!(row, Row::Message(message) if message.call.is_some()))
            .count();
        assert_eq!(calls, 7);
    }

    #[test]
    fn thread_lists_leave_call_events_out() {
        let records = [call_record(
            "c",
            9,
            call_event_of(CallPhase::Ended, "x", "u", Some(5), &["u", "me"]),
        )];
        assert!(
            thread_list_rows(
                &records,
                &call_context(),
                false,
                ChannelPostOrder::NewestFirst
            )
            .is_empty()
        );
    }
}

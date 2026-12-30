use std::ops::Range;

use chatsvc::substrate_search::{HighlightedText, SearchMessage, split_highlights};
use graph::Message;
use serde_json::Value;
use store::{ChatPreview, MessageRecord};

use crate::call_event::{CallEvent, CallPhase, call_event};
use crate::external_image::is_giphy_url;
use crate::forwarded::FORWARDED_CONTENT_TYPE;
use crate::roster_event::{RosterChange, RosterEvent, roster_event};
use crate::spans::{Span, html_to_spans};
use crate::stored::{AttachmentInfo, LOOP_CARD_TYPE, attachments};

const MAX_PREVIEW_CHARS: usize = 200;
const HIT_START: char = '\u{E000}';
const HIT_END: char = '\u{E001}';
const OTHER_TAGS: [&str; 29] = [
    "b",
    "strong",
    "i",
    "em",
    "s",
    "strike",
    "del",
    "sup",
    "sub",
    "u",
    "ins",
    "span",
    "font",
    "mark",
    "code",
    "a",
    "at",
    "br",
    "li",
    "emoji",
    "customemoji",
    "img",
    "input",
    "video",
    "thead",
    "tbody",
    "td",
    "th",
    "systemeventmessage",
];

pub const IMAGE_PREVIEW: &str = "Sent an image";
pub const GIF_PREVIEW: &str = "\u{1F4F7} GIF";
const QUOTED_IMAGE_PREVIEW: &str = "\u{1F4F7}";
const QUOTED_FILE_PREVIEW: &str = "\u{1F4C4}";
pub const VIDEO_PREVIEW: &str = "\u{1F3A5} Video";
pub const FILE_PREVIEW: &str = "Sent a file";
pub const CARD_PREVIEW: &str = "Sent a card";
pub const FORWARD_PREVIEW: &str = "Forwarded a message";
pub const AUDIO_PREVIEW: &str = "\u{1F399} Audio message";
pub const LOOP_PREVIEW: &str = "Loop component";
pub const RECORDING_STARTED_PREVIEW: &str = "Recording has started";
pub const RECORDING_STOPPED_PREVIEW: &str = "Recording has stopped";
pub const RECORDING_READY_PREVIEW: &str = "Recording is ready";
pub const TRANSCRIPT_PREVIEW: &str = "Transcript is available";
pub const USER_ADDED_PREVIEW: &str = "User added";
pub const USER_JOINED_PREVIEW: &str = "User joined";
pub const BOT_ADDED_PREVIEW: &str = "Bot added";
pub const MEETING_STARTED_PREVIEW: &str = "Meeting started";
pub const MEETING_ENDED_PREVIEW: &str = "Meeting ended";
const EVENT_PREVIEWS: [&str; 9] = [
    RECORDING_STARTED_PREVIEW,
    RECORDING_STOPPED_PREVIEW,
    RECORDING_READY_PREVIEW,
    TRANSCRIPT_PREVIEW,
    USER_ADDED_PREVIEW,
    USER_JOINED_PREVIEW,
    BOT_ADDED_PREVIEW,
    MEETING_STARTED_PREVIEW,
    MEETING_ENDED_PREVIEW,
];

const AUDIO_CARD_TYPE: &str = "application/vnd.microsoft.card.audio";
const FILE_CONTENT_TYPE: &str = "reference";
const RECORDING_TYPE: &str = "#microsoft.graph.callRecordingEventMessageDetail";
const TRANSCRIPT_TYPE: &str = "#microsoft.graph.callTranscriptEventMessageDetail";
const MEMBERS_ADDED_TYPE: &str = "#microsoft.graph.membersAddedEventMessageDetail";
const MEMBERS_JOINED_TYPE: &str = "#microsoft.graph.membersJoinedEventMessageDetail";
const APP_INSTALLED_TYPE: &str = "#microsoft.graph.teamsAppInstalledEventMessageDetail";

#[derive(Default)]
struct BodyParts {
    text: String,
    images: usize,
    gifs: usize,
    /// The org emoji and mentions, as they come.
    marks: Vec<(Range<usize>, PreviewMark)>,
    /// A reply quote goes to other people as Teams writes it: a standard emoji keeps its `:name:`.
    quoting: bool,
}

enum PreviewMark {
    Emoji { url: String },
    Mention,
}

/// An org emoji in a preview: where its `:name:` stands in the text, and its picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEmoji {
    pub range: Range<usize>,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextPreview {
    pub text: String,
    pub emoji: Vec<PreviewEmoji>,
    /// Where the names of mentioned people, channels and tags stand.
    pub mentions: Vec<Range<usize>>,
}

/// Text and highlights for a search result, falling back to `Preview` when the summary has no text.
pub fn search_message_preview(message: &SearchMessage) -> HighlightedText {
    if let Some(summary) = message.highlighted_summary.as_deref() {
        let highlighted = search_summary(summary);
        if highlighted
            .text
            .split("...")
            .any(|part| !part.trim().is_empty())
        {
            return highlighted;
        }
    }
    search_summary(&message.preview)
}

/// HTML-to-text for a Substrate summary, keeping `<c0>` highlights and `<ddd/>` gaps.
fn search_summary(summary: &str) -> HighlightedText {
    let segments: Vec<&str> = summary.split("<ddd/>").collect();
    let mut marked = String::new();
    for (index, segment) in segments.iter().enumerate() {
        let sanitized = segment
            .replace(HIT_START, "")
            .replace(HIT_END, "")
            .replace("<c0>", "\u{E000}")
            .replace("</c0>", "\u{E001}");
        let mut segment = sanitized.as_str();
        if index > 0
            && let Some(end) = leading_fragment_end(segment)
        {
            segment = &segment[end + 1..];
        }
        let leading_space = segment.chars().next().is_some_and(char::is_whitespace);
        let trailing_space = segment.chars().next_back().is_some_and(char::is_whitespace);
        let mut parts = BodyParts::default();
        collect(&html_to_spans(&escape_unknown_tags(segment)), &mut parts);
        let (text, _) = collapse_at_with_limit(&parts.text, &[], usize::MAX);
        let text = text.replace(HIT_START, "<c0>").replace(HIT_END, "</c0>");
        if index > 0 && leading_space && !text.is_empty() {
            marked.push(' ');
        }
        marked.push_str(&text);
        if index + 1 < segments.len() {
            if trailing_space && !text.is_empty() {
                marked.push(' ');
            }
            marked.push_str("<ddd/>");
        }
    }
    split_highlights(&marked)
}

fn leading_fragment_end(segment: &str) -> Option<usize> {
    let end = segment.find('>')?;
    if end == 0 || segment[..end].contains('<') {
        return None;
    }
    let quote = match segment.as_bytes()[end - 1] {
        b'"' => b'"',
        b'\'' => b'\'',
        _ => return None,
    };
    let prefix = &segment[..end];
    let assignment = prefix.contains("=\"") || prefix.contains("='");
    let odd_quotes = prefix.bytes().filter(|byte| *byte == quote).count() % 2 == 1;
    (assignment || odd_quotes).then_some(end)
}

fn escape_unknown_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut start = 0;
    for (index, _) in input.match_indices('<') {
        out.push_str(&input[start..index]);
        let after = &input[index + 1..];
        let after = after.strip_prefix('/').unwrap_or(after);
        let len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
            .count();
        let name = after[..len].to_ascii_lowercase();
        // Markers count as tags so a truncated marker at the end is dropped by the parser.
        let known = after[len..]
            .chars()
            .next()
            .is_none_or(|next| next.is_whitespace() || matches!(next, '>' | '/'))
            && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
            && (name == "c0"
                || name == "ddd"
                || crate::spans::BLOCK_ELEMENTS.contains(&name.as_str())
                || crate::spans::SKIPPED_ELEMENTS.contains(&name.as_str())
                || OTHER_TAGS.contains(&name.as_str()));
        if known {
            out.push('<');
        } else {
            out.push_str("&lt;");
        }
        start = index + 1;
    }
    out.push_str(&input[start..]);
    out
}

/// Plain text of a message body as the chat list shows it: emoji as glyphs, mentions by name, reply quotes and images dropped.
pub fn preview_text(html: &str) -> Option<String> {
    let mut parts = BodyParts::default();
    collect(&html_to_spans(html), &mut parts);
    collapse(&parts.text)
}

/// [`preview_text`] plus the pictures of its org emoji and its mentions, for places that can draw
/// them.
pub fn preview_with_emoji(html: &str) -> Option<TextPreview> {
    let mut parts = BodyParts::default();
    collect(&html_to_spans(html), &mut parts);
    let edges: Vec<usize> = parts
        .marks
        .iter()
        .flat_map(|(range, _)| [range.start, range.end])
        .collect();
    let (text, moved) = collapse_at(&parts.text, &edges);
    if text.is_empty() {
        return None;
    }
    let mut preview = TextPreview {
        text,
        ..TextPreview::default()
    };
    for ((_, mark), edges) in parts.marks.into_iter().zip(moved.chunks_exact(2)) {
        let range = edges[0]..edges[1];
        if range.end > preview.text.len() {
            continue;
        }
        match mark {
            PreviewMark::Emoji { url } => preview.emoji.push(PreviewEmoji { range, url }),
            PreviewMark::Mention => preview.mentions.push(range),
        }
    }
    Some(preview)
}

/// The preview line Teams writes into a reply quote: the text, a camera for images, a page for a file, else nothing.
/// A video clip parses as its thumbnail image, so it is checked first.
pub fn quote_preview(html: &str, attachments: &[AttachmentInfo]) -> String {
    if html.contains("<video") {
        return String::new();
    }
    let mut parts = BodyParts {
        quoting: true,
        ..BodyParts::default()
    };
    collect(&html_to_spans(html), &mut parts);
    if let Some(text) = collapse(&parts.text) {
        return text;
    }
    if parts.images > 0 || parts.gifs > 0 {
        return QUOTED_IMAGE_PREVIEW.to_owned();
    }
    if fixed_label(attachments) == Some(FILE_PREVIEW) {
        return QUOTED_FILE_PREVIEW.to_owned();
    }
    String::new()
}

pub fn is_event_preview(text: &str) -> bool {
    EVENT_PREVIEWS.contains(&text)
}

/// The chat list line for a message, with the Teams labels for bodies without text.
pub fn message_preview(html: &str, attachments: &[AttachmentInfo]) -> Option<String> {
    if crate::policy_mark::is_blocked(attachments) {
        return None;
    }
    if html.contains("<video") {
        return Some(VIDEO_PREVIEW.to_owned());
    }
    let mut parts = BodyParts::default();
    collect(&html_to_spans(html), &mut parts);
    if let Some(text) = collapse(&parts.text) {
        return Some(text);
    }
    if parts.gifs > 0 {
        return Some(GIF_PREVIEW.to_owned());
    }
    if parts.images > 0 {
        return Some(IMAGE_PREVIEW.to_owned());
    }
    attachment_label(attachments)
}

fn attachment_label(attachments: &[AttachmentInfo]) -> Option<String> {
    fixed_label(attachments).map(str::to_owned).or_else(|| {
        let mut cards = attachments.iter().filter(|attachment| attachment.is_card());
        cards
            .clone()
            .find_map(|card| collapse(&card.card_text()?))
            .or_else(|| cards.next().map(|_| CARD_PREVIEW.to_owned()))
    })
}

fn fixed_label(attachments: &[AttachmentInfo]) -> Option<&'static str> {
    let has_type = |wanted: &str| {
        attachments
            .iter()
            .any(|attachment| attachment.content_type.as_deref() == Some(wanted))
    };
    if has_type(FORWARDED_CONTENT_TYPE) {
        Some(FORWARD_PREVIEW)
    } else if has_type(FILE_CONTENT_TYPE) {
        Some(FILE_PREVIEW)
    } else if has_type(AUDIO_CARD_TYPE) {
        Some(AUDIO_PREVIEW)
    } else if has_type(LOOP_CARD_TYPE) {
        Some(LOOP_PREVIEW)
    } else {
        None
    }
}

fn collect(spans: &[Span], parts: &mut BodyParts) {
    for span in spans {
        match span {
            Span::Text(value) | Span::Code(value) => parts.text.push_str(value),
            Span::CodeBlock { code, .. } => {
                parts.text.push(' ');
                parts.text.push_str(code);
                parts.text.push(' ');
            }
            Span::Mention { name, .. } => {
                let start = parts.text.len();
                parts.text.push_str(name);
                let range = start..parts.text.len();
                parts.marks.push((range, PreviewMark::Mention));
            }
            Span::CustomEmoji {
                glyph: Some(glyph), ..
            } if !parts.quoting => parts.text.push_str(glyph),
            Span::CustomEmoji { name, url, .. } => {
                let start = parts.text.len();
                parts.text.push(':');
                parts.text.push_str(name);
                parts.text.push(':');
                let range = start..parts.text.len();
                let url = url.clone();
                parts.marks.push((range, PreviewMark::Emoji { url }));
            }
            Span::Quote { .. } => {}
            Span::Image { hosted_content_url } if is_giphy_url(hosted_content_url) => {
                parts.gifs += 1
            }
            Span::Image { .. } => parts.images += 1,
            Span::LineBreak | Span::Rule => parts.text.push(' '),
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Indent { children, .. }
            | Span::Link { children, .. } => collect(children, parts),
            Span::Heading { children, .. } | Span::BlockQuote(children) => {
                parts.text.push(' ');
                collect(children, parts);
                parts.text.push(' ');
            }
            Span::List { items, .. } => {
                for item in items {
                    parts.text.push(' ');
                    collect(item, parts);
                }
                parts.text.push(' ');
            }
            Span::Table { rows, .. } => {
                for cell in rows.iter().flatten() {
                    parts.text.push(' ');
                    collect(cell, parts);
                }
                parts.text.push(' ');
            }
        }
    }
}

fn collapse(text: &str) -> Option<String> {
    let (collapsed, _) = collapse_at(text, &[]);
    (!collapsed.is_empty()).then_some(collapsed)
}

/// `text` with each run of white space as one space, cut at the preview length, and where each of
/// `edges` (ascending, at character edges) lands in it. Edges past the cut are left out.
fn collapse_at(text: &str, edges: &[usize]) -> (String, Vec<usize>) {
    collapse_at_with_limit(text, edges, MAX_PREVIEW_CHARS)
}

fn collapse_at_with_limit(text: &str, edges: &[usize], max_chars: usize) -> (String, Vec<usize>) {
    let mut collapsed = String::new();
    let mut characters = 0;
    let mut after_space = false;
    let mut moved = Vec::with_capacity(edges.len());
    let mut pending = edges.iter().copied().peekable();
    let space_before =
        |collapsed: &String, after_space: bool| usize::from(after_space && !collapsed.is_empty());
    for (index, character) in text.char_indices() {
        while pending.next_if(|edge| *edge <= index).is_some() {
            moved.push(collapsed.len() + space_before(&collapsed, after_space));
        }
        if character.is_whitespace() {
            after_space = true;
            continue;
        }
        let needed = 1 + space_before(&collapsed, after_space);
        if characters + needed > max_chars {
            if characters < max_chars {
                collapsed.push(' ');
            }
            return (collapsed, moved);
        }
        if after_space && !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push(character);
        characters += needed;
        after_space = false;
    }
    moved.extend(pending.map(|_| collapsed.len() + space_before(&collapsed, after_space)));
    (collapsed, moved)
}

fn system_event_preview(detail: &Value) -> Option<&'static str> {
    match detail.get("@odata.type")?.as_str()? {
        RECORDING_TYPE => match detail.get("callRecordingStatus")?.as_str()? {
            "initial" => Some(RECORDING_STARTED_PREVIEW),
            "chunkFinished" => Some(RECORDING_STOPPED_PREVIEW),
            "success" => Some(RECORDING_READY_PREVIEW),
            _ => None,
        },
        TRANSCRIPT_TYPE => Some(TRANSCRIPT_PREVIEW),
        MEMBERS_JOINED_TYPE => Some(USER_JOINED_PREVIEW),
        MEMBERS_ADDED_TYPE => Some(
            RosterEvent::from_graph(detail, None)
                .map_or(USER_ADDED_PREVIEW, |roster| added_preview(&roster)),
        ),
        APP_INSTALLED_TYPE => Some(BOT_ADDED_PREVIEW),
        _ => CallEvent::from_graph(detail).and_then(|event| call_preview(&event)),
    }
}

fn call_preview(event: &CallEvent) -> Option<&'static str> {
    match event.phase {
        CallPhase::Started if event.huddle => Some(MEETING_STARTED_PREVIEW),
        CallPhase::Ended if event.huddle => Some(MEETING_ENDED_PREVIEW),
        CallPhase::RecordingStarted => Some(RECORDING_STARTED_PREVIEW),
        CallPhase::RecordingStopped => Some(RECORDING_STOPPED_PREVIEW),
        CallPhase::RecordingSaved => Some(RECORDING_READY_PREVIEW),
        CallPhase::TranscriptStarted => Some(TRANSCRIPT_PREVIEW),
        CallPhase::Started | CallPhase::Ended => None,
    }
}

/// Teams leaves call start and end out of the chat list line; recordings, transcripts and the
/// audio meetings of a group chat (huddles) stay in it.
pub(crate) fn keeps_previous_line(record: &MessageRecord) -> bool {
    call_event(record).is_some_and(|event| event.phase.is_call() && !event.huddle)
}

/// Teams keeps a chat in place when someone leaves it or it is renamed; only being added moves it.
pub(crate) fn moves_the_chat(record: &MessageRecord) -> bool {
    roster_event(record).is_none_or(|roster| puts_in_the_list(roster.change))
}

/// [`moves_the_chat`] for the last message the chat listing names.
pub(crate) fn listed_message_moves_the_chat(message: &Message) -> bool {
    message
        .event_detail
        .as_ref()
        .and_then(|detail| crate::roster_event::RosterEvent::from_graph(detail, None))
        .is_none_or(|roster| puts_in_the_list(roster.change))
}

fn puts_in_the_list(change: RosterChange) -> bool {
    matches!(change, RosterChange::Added | RosterChange::AppAdded)
}

/// The line of an "added" event: someone who added only themselves joined the chat. The chat
/// listing and the stored event both read it from the [`RosterEvent`], so they give the same line.
/// A member named without an id is someone else, as a guest can be.
fn added_preview(roster: &RosterEvent) -> &'static str {
    let joined = roster.unknown_members == 0
        && roster.initiator_id.as_deref().is_some_and(|initiator| {
            !roster.member_ids.is_empty() && roster.member_ids.iter().all(|id| id == initiator)
        });
    if joined {
        USER_JOINED_PREVIEW
    } else {
        USER_ADDED_PREVIEW
    }
}

pub(crate) struct OwnedPreview {
    pub text: Option<String>,
    pub sender_id: Option<String>,
    pub sender_name: Option<String>,
    pub deleted: bool,
    pub system: bool,
    pub call: bool,
}

impl OwnedPreview {
    pub(crate) fn from_graph(message: &Message) -> Self {
        let regular = message
            .message_type
            .as_deref()
            .is_none_or(|kind| kind == "message");
        let deleted = message.is_deleted();
        let detail = message.event_detail.as_ref().filter(|_| !regular);
        let call = detail
            .and_then(CallEvent::from_graph)
            .is_some_and(|event| event.phase.is_call() && !event.huddle);
        // The same body and attachments the stored message gets, so the list line matches the opened chat.
        let html = (regular && !deleted).then(|| crate::mapping::body_html(message));
        let text = if deleted {
            None
        } else if let Some(html) = &html {
            message_preview(html, &crate::mapping::attachment_infos(message))
        } else {
            detail.and_then(system_event_preview).map(str::to_owned)
        };
        let sender = message.from.as_ref().filter(|_| regular);
        OwnedPreview {
            text,
            sender_id: sender
                .and_then(|sender| sender.user_id())
                .map(str::to_owned),
            sender_name: sender
                .and_then(|sender| sender.display_name())
                .map(str::to_owned),
            deleted,
            system: !regular,
            call,
        }
    }

    /// Calls, departures, renames and other events without a line keep the stored list line: Teams
    /// leaves them out of it.
    pub(crate) fn keeps_stored_line(&self) -> bool {
        self.call || (self.system && self.text.is_none() && !self.deleted)
    }

    /// Any regular message the listing gives no line text for: a file or card whose attachments
    /// Graph left out, but also a body with nothing the line can show. The listing cannot tell these
    /// apart, so the line is unknown, not empty, and the chat's newest messages fill it. A message
    /// that really has no text then stores a known empty line after that one read.
    pub(crate) fn line_unreadable(&self) -> bool {
        !self.system && self.text.is_none() && !self.deleted
    }

    pub(crate) fn from_record(record: &MessageRecord) -> Self {
        let event = call_event(record);
        let roster = roster_event(record);
        let text = if record.deleted {
            None
        } else if let Some(event) = &event {
            call_preview(event).map(str::to_owned)
        } else if let Some(roster) = &roster {
            match roster.change {
                RosterChange::Added => Some(added_preview(roster).to_owned()),
                RosterChange::AppAdded => Some(BOT_ADDED_PREVIEW.to_owned()),
                _ => None,
            }
        } else {
            message_preview(&record.body_html, &attachments(record))
        };
        let sender = event.is_none() && roster.is_none();
        OwnedPreview {
            text,
            sender_id: record.sender_id.clone().filter(|_| sender),
            sender_name: record.sender_name.clone().filter(|_| sender),
            deleted: record.deleted,
            system: !sender,
            call: event.is_some_and(|event| event.phase.is_call() && !event.huddle),
        }
    }

    pub(crate) fn as_store(&self) -> ChatPreview<'_> {
        ChatPreview {
            text: self.text.as_deref(),
            sender_id: self.sender_id.as_deref(),
            sender_name: self.sender_name.as_deref(),
            deleted: self.deleted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attachment(content_type: &str) -> AttachmentInfo {
        serde_json::from_value(serde_json::json!({
            "content_type": content_type,
            "name": null,
            "url": null,
            "text": null,
        }))
        .unwrap()
    }

    fn graph_message(value: serde_json::Value) -> Message {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn only_being_added_moves_a_chat() {
        let roster = |change: &str| MessageRecord {
            call_event_json: Some(format!(
                r#"{{"roster":{{"change":"{change}","initiator_id":null,"initiator_name":null,"member_ids":["u"],"member_names":[null]}}}}"#
            )),
            ..MessageRecord::default()
        };
        assert!(moves_the_chat(&roster("Added")));
        assert!(!moves_the_chat(&roster("Left")));
        assert!(!moves_the_chat(&roster("Removed")));
        assert!(moves_the_chat(&MessageRecord::default()));
    }

    #[test]
    fn huddles_and_new_bots_are_lines_of_the_chat_list() {
        let line = |message_type: &str, content: &str| {
            let message = crate::native::graph_message(
                "19:a@thread.v2",
                &serde_json::json!({
                    "id": "1794474789021",
                    "messagetype": message_type,
                    "content": content,
                    "from": "https://x/contacts/8:orgid:ann",
                    "originalarrivaltime": "2026-11-12T09:13:09.021Z",
                }),
            )
            .unwrap();
            let listed = OwnedPreview::from_graph(&message);
            // The chat itself has no row for a new bot, so only the listing names it.
            if let Some(record) = crate::mapping::message_record("c", &message) {
                assert_eq!(listed.text, OwnedPreview::from_record(&record).text);
            }
            assert_eq!(listed.keeps_stored_line(), listed.text.is_none());
            listed.text
        };
        let call = |rest: &str| {
            line(
                "Event/Call",
                &format!("{rest}<partlist></partlist><callId>c</callId>"),
            )
        };
        let huddle = r#"<call conversationType="huddleGroupCall"/>"#;
        assert_eq!(call(huddle).as_deref(), Some(MEETING_STARTED_PREVIEW));
        let ended = format!("<ended/>{huddle}");
        assert_eq!(call(&ended).as_deref(), Some(MEETING_ENDED_PREVIEW));
        assert_eq!(call("<ended/>"), None);
        let bot = "<addmember><initiator>8:orgid:ann</initiator><target>28:b</target></addmember>";
        let added = line("ThreadActivity/AddMember", bot);
        assert_eq!(added.as_deref(), Some(BOT_ADDED_PREVIEW));
    }

    #[test]
    fn strips_tags_and_collapses_whitespace() {
        assert_eq!(
            preview_text("<p>Hello <b>big</b>\n  world</p><p>second</p>").as_deref(),
            Some("Hello big world second")
        );
    }

    #[test]
    fn search_summary_does_not_guess_a_leading_fragment_without_ddd() {
        let summary = r#"href="https://example.test/x">See docs"#;
        assert_eq!(search_summary(summary).text, summary);
    }

    #[test]
    fn search_summary_keeps_less_than_and_generic_text() {
        let highlighted = search_summary("a < b, <3, Vec<String>");
        assert_eq!(highlighted.text, "a < b, <3, Vec<String>");
        assert!(highlighted.hits.is_empty());
    }

    #[test]
    fn search_summary_needs_tag_boundary_after_known_tag_name() {
        let highlighted = search_summary("if (a<b) <c0>return</c0> 1");
        assert_eq!(highlighted.text, "if (a<b) return 1");
        assert_eq!(highlighted.hits, [9..15]);
    }

    #[test]
    fn search_summary_only_drops_leading_fragment_with_quote_evidence() {
        let quoted_text = search_summary(r#"<ddd/>echo "<c0>ok</c0>">out.txt"#);
        assert_eq!(quoted_text.text, "...echo \"ok\">out.txt");
        assert_eq!(quoted_text.hits, [9..11]);

        let odd_quote = search_summary(r#"<ddd/>.example/a.js">docs"#);
        assert_eq!(odd_quote.text, "...docs");
        assert!(odd_quote.hits.is_empty());

        let attribute = search_summary(r#"<ddd/> rel="noreferrer">docs"#);
        assert_eq!(attribute.text, "...docs");
        assert!(attribute.hits.is_empty());
    }

    #[test]
    fn image_only_bodies_are_empty() {
        assert_eq!(preview_text("<p><img src=\"x\"></p>"), None);
        assert_eq!(preview_text("   "), None);
    }

    #[test]
    fn long_text_is_cut_to_the_limit() {
        let long = "a ".repeat(400);
        assert_eq!(
            preview_text(&long).unwrap().chars().count(),
            MAX_PREVIEW_CHARS
        );
    }

    #[test]
    fn plain_text_bodies_keep_entities_decoded() {
        assert_eq!(preview_text("a &amp; b").as_deref(), Some("a & b"));
    }

    #[test]
    fn emoji_and_mentions_read_like_teams() {
        let html = r#"<p><at id="0">Robin Beck</at>&nbsp;kannst du?&nbsp;<emoji id="smile" alt="🙂" title="Smile"></emoji></p>"#;
        assert_eq!(
            preview_text(html).as_deref(),
            Some("Robin Beck kannst du? 🙂")
        );
    }

    #[test]
    fn standard_emoji_sent_as_custom_emoji_read_as_their_glyph() {
        let graph = r#"<p>All done <customemoji id="tortoise" alt="Tortoise" source="https://example.com/tortoise.png"></customemoji></p>"#;
        assert_eq!(preview_text(graph).as_deref(), Some("All done 🐢"));
        let teams = r#"<p>ok <img itemtype="http://schema.skype.com/CustomEmoji" itemid="yes-tone2" alt="Yes" src="https://example.com/yes.png"></p>"#;
        assert_eq!(preview_text(teams).as_deref(), Some("ok 👍🏼"));
        let untoned = teams.replace("yes-tone2", "yes");
        assert_eq!(preview_text(&untoned).as_deref(), Some("ok 👍"));
    }

    #[test]
    fn standard_emoji_without_a_glyph_of_their_own_keep_their_name() {
        // `stingray` is a second name of 🙂 in the table, but Teams draws a stingray.
        for id in ["stingray", "oreo"] {
            let html = format!(
                r#"<p>ok <customemoji id="{id}" alt="{id}" source="https://example.com/a.png"></customemoji></p>"#
            );
            assert_eq!(preview_text(&html), Some(format!("ok :{id}:")));
        }
    }

    #[test]
    fn a_standard_emoji_keeps_its_picture_in_the_chat() {
        let html = r#"<p>ok <customemoji id="tortoise" alt="Tortoise" source="https://example.com/tortoise.png"></customemoji></p>"#;
        let spans = html_to_spans(html);
        assert!(spans.iter().any(|span| matches!(
            span,
            Span::CustomEmoji { url, glyph: Some(glyph), .. }
                if url == "https://example.com/tortoise.png" && glyph == "🐢"
        )));
        assert!(preview_with_emoji(html).unwrap().emoji.is_empty());
    }

    #[test]
    fn org_emoji_keep_their_name_even_when_a_standard_emoji_shares_it() {
        let teams = r#"<p>ok <img itemtype="http://schema.skype.com/CustomEmoji" itemid="tortoise;0-demo-d2-abc" alt="tortoise" src="https://example.com/org.png"></p>"#;
        assert_eq!(preview_text(teams).as_deref(), Some("ok :tortoise:"));
        let graph = r#"<p>ok <customemoji id="MC13" alt="tortoise" source="https://example.com/org.png"></customemoji></p>"#;
        assert_eq!(preview_text(graph).as_deref(), Some("ok :tortoise:"));
    }

    fn pictured(html: &str) -> Vec<(String, String)> {
        let preview = preview_with_emoji(html).unwrap();
        assert_eq!(Some(&preview.text), preview_text(html).as_ref());
        preview
            .emoji
            .into_iter()
            .map(|emoji| (preview.text[emoji.range].to_owned(), emoji.url))
            .collect()
    }

    #[test]
    fn a_mention_carries_its_place_and_an_email_address_does_not() {
        let html = r#"<p>Hi  <at id="0">Jörg Example</at>,  write to max@example.com</p>"#;
        let preview = preview_with_emoji(html).unwrap();
        assert_eq!(preview.text, "Hi Jörg Example, write to max@example.com");
        let marked: Vec<&str> = (preview.mentions.iter())
            .map(|range| &preview.text[range.clone()])
            .collect();
        assert_eq!(marked, ["Jörg Example"]);
    }

    #[test]
    fn org_emoji_carry_their_place_and_picture() {
        let html = r#"<p>Grüße   an <customemoji id="MC13" alt="Team  Party" source="https://example.com/party.png"></customemoji></p><p> &nbsp;<customemoji id="MC14" alt="ship" source="https://example.com/ship.png"></customemoji>!</p>"#;
        assert_eq!(
            pictured(html),
            [
                (
                    ":Team Party:".into(),
                    "https://example.com/party.png".into()
                ),
                (":ship:".into(), "https://example.com/ship.png".into()),
            ]
        );
    }

    #[test]
    fn collapsing_cuts_at_the_preview_length_counting_spaces() {
        let long = "a".repeat(MAX_PREVIEW_CHARS - 1);
        for text in [
            format!("  x \n\t y  "),
            format!("{long}  b"),
            format!("{long}b c"),
            format!("{long}ü  ö"),
            "\u{a0} ".to_owned(),
        ] {
            let expected: String = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(MAX_PREVIEW_CHARS)
                .collect();
            assert_eq!(collapse_at(&text, &[]).0, expected, "{text:?}");
        }
    }

    #[test]
    fn an_org_emoji_cut_off_by_the_length_limit_has_no_picture() {
        let html = format!(
            r#"<p>{}<customemoji id="MC13" alt="ship" source="https://example.com/ship.png"></customemoji></p>"#,
            "a".repeat(MAX_PREVIEW_CHARS - 3)
        );
        assert!(pictured(&html).is_empty());
    }

    #[test]
    fn reply_quotes_are_left_out() {
        let html = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="1"><strong>Ada</strong><p>old</p></blockquote><p>new</p>"#;
        assert_eq!(preview_text(html).as_deref(), Some("new"));
    }

    #[test]
    fn image_only_message_says_sent_an_image() {
        let html = r#"<p><img src="https://graph.microsoft.com/v1.0/chats/19:x/messages/1/hostedContents/aWQ9/$value" alt="image" width="447" height="250" itemid="0-nde-d3-x"></p>"#;
        assert_eq!(message_preview(html, &[]).as_deref(), Some(IMAGE_PREVIEW));
    }

    #[test]
    fn quote_previews_follow_teams_labels() {
        let image = r#"<p><img src="https://graph.microsoft.com/v1.0/chats/19:x/messages/1/hostedContents/aWQ9/$value" alt="image"></p>"#;
        assert_eq!(quote_preview(image, &[]), "\u{1F4F7}");
        // Other people see the quote: a standard emoji stays as Teams wrote it.
        let emoji = r#"<p>ok <customemoji id="tortoise" alt="Tortoise" source="https://example.com/t.png"></customemoji></p>"#;
        assert_eq!(quote_preview(emoji, &[]), "ok :Tortoise:");
        assert_eq!(quote_preview("<p>see</p><img src=\"x\">", &[]), "see");
        let body = r#"<attachment id="a1"></attachment>"#;
        assert_eq!(
            quote_preview(body, &[attachment(FILE_CONTENT_TYPE)]),
            "\u{1F4C4}"
        );
        assert_eq!(
            quote_preview(body, &[attachment(FORWARDED_CONTENT_TYPE)]),
            ""
        );
        let clip = r#"<p><video src="https://eu-api.asm.skype.com/v1/objects/0-weu-d1-x/views/video"></video></p>"#;
        assert_eq!(quote_preview(clip, &[]), "");
    }

    #[test]
    fn text_with_an_image_keeps_only_the_text() {
        let html = r#"<p>this is from QA:</p><p><img src="https://graph.microsoft.com/v1.0/x/$value"></p><p>&nbsp;</p>"#;
        assert_eq!(
            message_preview(html, &[]).as_deref(),
            Some("this is from QA:")
        );
    }

    #[test]
    fn giphy_reads_as_gif() {
        let html = r#"<p>&nbsp;</p><img alt="Happy Birthday Reaction GIF by The Office (GIF Image)" height="250" width="300" src="https://media2.giphy.com/media/g5R9dok94mrIvplmZd/giphy.gif?cid=x&amp;ct=g"><p>&nbsp;</p>"#;
        assert_eq!(message_preview(html, &[]).as_deref(), Some(GIF_PREVIEW));
    }

    #[test]
    fn inline_video_reads_as_video() {
        let html = r#"<p>look</p><video src="https://x/v.mp4"></video>"#;
        assert_eq!(message_preview(html, &[]).as_deref(), Some(VIDEO_PREVIEW));
    }

    #[test]
    fn attachment_only_bodies_get_a_label() {
        let body = r#"<attachment id="1792149081221"></attachment>"#;
        let cases = [
            (FORWARDED_CONTENT_TYPE, FORWARD_PREVIEW),
            ("reference", FILE_PREVIEW),
            ("application/vnd.microsoft.card.adaptive", CARD_PREVIEW),
            ("application/vnd.microsoft.card.hero", CARD_PREVIEW),
            (AUDIO_CARD_TYPE, AUDIO_PREVIEW),
            (LOOP_CARD_TYPE, LOOP_PREVIEW),
        ];
        for (content_type, expected) in cases {
            assert_eq!(
                message_preview(body, &[attachment(content_type)]).as_deref(),
                Some(expected),
                "{content_type}"
            );
        }
        assert_eq!(message_preview(body, &[]), None);
    }

    #[test]
    fn a_card_with_text_shows_the_card_text() {
        let body = r#"<attachment id="1792149081221"></attachment>"#;
        let mut card = attachment("application/vnd.microsoft.card.adaptive");
        card.content = Some(
            serde_json::json!({
                "type": "AdaptiveCard",
                "body": [
                    {"type": "TextBlock", "text": "Ada Lovelace edited Engine Notes"},
                    {"type": "TextBlock", "text": "Page   updated"},
                ],
            })
            .to_string(),
        );
        assert_eq!(
            message_preview(body, &[card]).as_deref(),
            Some("Ada Lovelace edited Engine Notes Page updated")
        );
    }

    #[test]
    fn graph_attachment_only_bodies_leave_the_line_unknown() {
        let preview = |content: &str| {
            OwnedPreview::from_graph(&graph_message(serde_json::json!({
                "id": "1",
                "messageType": "message",
                "body": {"contentType": "html", "content": content},
            })))
        };
        let card = preview(r#"<attachment id="1792149081221"></attachment>"#);
        assert!(card.line_unreadable());
        assert!(!card.keeps_stored_line());
        assert_eq!(card.text, None);
        assert!(!preview("<p>hi</p>").line_unreadable());
    }

    #[test]
    fn a_graph_text_body_reads_like_the_stored_message() {
        let text_body = OwnedPreview::from_graph(&graph_message(serde_json::json!({
            "id": "1",
            "messageType": "message",
            "body": {"contentType": "text", "content": "a < b"},
        })));
        assert_eq!(text_body.text.as_deref(), Some("a < b"));
        assert!(!text_body.keeps_stored_line());
    }

    #[test]
    fn graph_events_without_a_line_keep_the_stored_one() {
        let event = |detail: serde_json::Value| {
            OwnedPreview::from_graph(&graph_message(serde_json::json!({
                "id": "1",
                "messageType": "systemEventMessage",
                "eventDetail": detail,
            })))
        };
        for detail in [
            serde_json::json!({"@odata.type": "#microsoft.graph.membersLeftEventMessageDetail", "members": [{"id": "u"}]}),
            serde_json::json!({"@odata.type": "#microsoft.graph.membersDeletedEventMessageDetail", "members": [{"id": "u"}]}),
            serde_json::json!({"@odata.type": "#microsoft.graph.chatRenamedEventMessageDetail", "chatDisplayName": "Daily"}),
            serde_json::json!({"@odata.type": RECORDING_TYPE, "callRecordingStatus": "failure"}),
        ] {
            let preview = event(detail);
            assert_eq!(preview.text, None);
            assert!(preview.keeps_stored_line());
        }
        let no_detail = OwnedPreview::from_graph(&graph_message(serde_json::json!({
            "id": "1",
            "messageType": "systemEventMessage",
        })));
        assert!(no_detail.keeps_stored_line());
        let ready = event(
            serde_json::json!({"@odata.type": RECORDING_TYPE, "callRecordingStatus": "success"}),
        );
        assert!(!ready.keeps_stored_line());
        let deleted = OwnedPreview::from_graph(&graph_message(serde_json::json!({
            "id": "1",
            "messageType": "message",
            "isDeleted": true,
        })));
        assert!(!deleted.keeps_stored_line());
    }

    #[test]
    fn a_file_with_text_shows_the_text() {
        let body = r#"Hi Philipp,<br>Kann's dir zeigen.<attachment id="0cf57a46"></attachment>"#;
        assert_eq!(
            message_preview(body, &[attachment("reference")]).as_deref(),
            Some("Hi Philipp, Kann's dir zeigen.")
        );
    }

    #[test]
    fn a_reply_shows_the_reply_text() {
        let body = "<attachment id=\"1792136042729\"></attachment>\nwas war mit dependabot?";
        assert_eq!(
            message_preview(body, &[attachment("messageReference")]).as_deref(),
            Some("was war mit dependabot?")
        );
    }

    #[test]
    fn graph_recording_and_transcript_events_have_teams_text() {
        let event = |detail: serde_json::Value| {
            OwnedPreview::from_graph(&graph_message(serde_json::json!({
                "id": "1",
                "messageType": "systemEventMessage",
                "body": {"contentType": "html", "content": "<systemEventMessage/>"},
                "from": {"user": {"id": "u1", "displayName": "Ada Lovelace"}},
                "eventDetail": detail,
            })))
        };
        let ready = event(serde_json::json!({
            "@odata.type": RECORDING_TYPE,
            "callId": "a64b5e71",
            "callRecordingDisplayName": "Call with Echo-20261015_120906-Meeting Recording.mp4",
            "callRecordingStatus": "success",
        }));
        assert_eq!(ready.text.as_deref(), Some(RECORDING_READY_PREVIEW));
        assert!(ready.system && !ready.call);
        assert_eq!(ready.sender_name, None);
        let started = event(serde_json::json!({
            "@odata.type": RECORDING_TYPE,
            "callRecordingStatus": "initial",
        }));
        assert_eq!(started.text.as_deref(), Some(RECORDING_STARTED_PREVIEW));
        let transcript = event(serde_json::json!({"@odata.type": TRANSCRIPT_TYPE}));
        assert_eq!(transcript.text.as_deref(), Some(TRANSCRIPT_PREVIEW));
    }

    #[test]
    fn graph_member_events_say_added_or_joined() {
        let added = |members: serde_json::Value| {
            OwnedPreview::from_graph(&graph_message(serde_json::json!({
                "id": "1",
                "messageType": "systemEventMessage",
                "eventDetail": {
                    "@odata.type": MEMBERS_ADDED_TYPE,
                    "members": members,
                    "initiator": {"user": {"id": "me"}},
                },
            })))
            .text
        };
        assert_eq!(
            added(serde_json::json!([{"id": "other"}])).as_deref(),
            Some(USER_ADDED_PREVIEW)
        );
        assert_eq!(
            added(serde_json::json!([{"id": "me"}])).as_deref(),
            Some(USER_JOINED_PREVIEW)
        );
    }

    #[test]
    fn a_stored_member_event_gets_the_line_the_chat_listing_gives_it() {
        let user = |id: &str| serde_json::json!({"user": {"id": id}});
        let (joined, added) = (USER_JOINED_PREVIEW, USER_ADDED_PREVIEW);
        for (members, initiator, expected) in [
            (serde_json::json!([{"id": "me"}]), user("me"), joined),
            (serde_json::json!([{"id": "other"}]), user("me"), added),
            (
                serde_json::json!([{"id": "me"}, {"id": "other"}]),
                user("me"),
                added,
            ),
            // A member without an id, as a guest can be, is someone else.
            (
                serde_json::json!([{"id": "me"}, {"displayName": "Guest"}]),
                user("me"),
                added,
            ),
            (
                serde_json::json!([{"id": "bot"}]),
                serde_json::json!({"application": {"id": "bot"}}),
                joined,
            ),
        ] {
            let message = graph_message(serde_json::json!({
                "id": "1",
                "messageType": "systemEventMessage",
                "createdDateTime": "2026-12-01T10:00:00Z",
                "eventDetail": {
                    "@odata.type": MEMBERS_ADDED_TYPE,
                    "members": members,
                    "initiator": initiator,
                },
            }));
            let roster = crate::roster_event::RosterEvent::from_graph(
                message.event_detail.as_ref().unwrap(),
                None,
            )
            .unwrap();
            let record = MessageRecord {
                call_event_json: Some(serde_json::json!({ "roster": roster }).to_string()),
                ..MessageRecord::default()
            };
            let line = OwnedPreview::from_record(&record).text;
            assert_eq!(line, OwnedPreview::from_graph(&message).text, "{members}");
            assert_eq!(line.as_deref(), Some(expected), "{members}");
        }
    }

    #[test]
    fn graph_call_events_are_marked_to_keep_the_previous_line() {
        let preview = OwnedPreview::from_graph(&graph_message(serde_json::json!({
            "id": "1",
            "messageType": "systemEventMessage",
            "eventDetail": {
                "@odata.type": "#microsoft.graph.callEndedEventMessageDetail",
                "callId": "c1",
                "callDuration": "PT30S",
                "callEventType": "call",
            },
        })));
        assert!(preview.call);
        assert_eq!(preview.text, None);
    }

    #[test]
    fn graph_deleted_flag_marks_the_preview_deleted() {
        let preview = OwnedPreview::from_graph(&graph_message(serde_json::json!({
            "id": "1",
            "messageType": "message",
            "isDeleted": true,
            "body": {"contentType": "html", "content": "secret"},
        })));
        assert!(preview.deleted);
        assert_eq!(preview.text, None);
    }

    #[test]
    fn graph_image_preview_says_sent_an_image() {
        let preview = OwnedPreview::from_graph(&graph_message(serde_json::json!({
            "id": "1",
            "messageType": "message",
            "body": {"contentType": "html", "content": "<p><img src=\"https://graph.microsoft.com/x/$value\"></p>"},
            "from": {"user": {"id": "u1", "displayName": "Lukas Berg"}},
        })));
        assert_eq!(preview.text.as_deref(), Some(IMAGE_PREVIEW));
        assert_eq!(preview.sender_name.as_deref(), Some("Lukas Berg"));
    }

    fn call_record(phase: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "19:chat".into(),
            message_id: "1".into(),
            sender_id: Some("u1".into()),
            sender_name: Some("Ada Lovelace".into()),
            call_event_json: Some(
                serde_json::json!({
                    "phase": phase,
                    "call_type": "Call",
                    "call_id": "c1",
                    "duration_seconds": null,
                    "initiator_id": null,
                    "initiator_name": null,
                    "participant_ids": [],
                })
                .to_string(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn stored_recordings_fill_the_line_and_calls_keep_the_previous_one() {
        let saved = call_record("RecordingSaved");
        assert!(!keeps_previous_line(&saved));
        let preview = OwnedPreview::from_record(&saved);
        assert_eq!(preview.text.as_deref(), Some(RECORDING_READY_PREVIEW));
        assert_eq!(preview.sender_name, None);
        assert!(!preview.call);
        let transcript = OwnedPreview::from_record(&call_record("TranscriptStarted"));
        assert_eq!(transcript.text.as_deref(), Some(TRANSCRIPT_PREVIEW));
        let ended = call_record("Ended");
        assert!(keeps_previous_line(&ended));
        assert!(OwnedPreview::from_record(&ended).call);
    }
}

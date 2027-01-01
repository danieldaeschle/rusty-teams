use std::collections::HashSet;
use std::sync::OnceLock;

use chrono::{DateTime, Utc};
use scraper::{ElementRef, Html};
use serde::{Deserialize, Serialize};
use store::{MessageRecord, UNRESOLVED_NAME_PREFIX, resolved_name};

use crate::adaptive_card::{AdaptiveCard, card_content_text};
use crate::ams_video::{thumbnail_video_url, video_thumbnail_url};
use crate::edited_media::{PlacedMedia, placed_media, with_media};
use crate::external_image::{external_image_url, is_giphy_url};
use crate::forwarded::{
    ForwardHeader, ForwardInfo, forwarded_texts, inline_forwards, no_forward_header,
};
use crate::markdown::escape_html;
use crate::mentions::MentionInput;
use crate::spans::{Span, html_to_spans};
use crate::voice_notes::VOICE_CARD_TYPE;

const EMOJI_ITEMTYPE: &str = "schema.skype.com/Emoji";
const REPLY_ITEMTYPE: &str = "schema.skype.com/Reply";
const LINK_UNFURL_APP_ID: &str = "4623DD0C-D55C-4C95-9290-AD31619B577A";
const LINK_UNFURL_CARD_PREFIX: &str = "app-preview-card";
pub(crate) const LOOP_CARD_TYPE: &str = "application/vnd.microsoft.card.fluidEmbedCard";
const LOOP_CARD_NAME: &str = "Loop component";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub content_type: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    pub text: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub quote: Option<QuoteInfo>,
    #[serde(default)]
    pub id: Option<String>,
    /// Raw content, kept only for quotes and cards so an edit can send them back unchanged.
    #[serde(default)]
    pub content: Option<String>,
    /// A forward whose original Graph did not return; it is not fetched again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unavailable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teams_app_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileKind {
    Word,
    Excel,
    PowerPoint,
    Pdf,
    Image,
    Video,
    Archive,
    Loop,
    Other,
}

impl FileKind {
    pub fn is_document(self) -> bool {
        matches!(
            self,
            FileKind::Word | FileKind::Excel | FileKind::PowerPoint | FileKind::Pdf
        )
    }

    pub fn from_name(name: &str) -> FileKind {
        let Some((_, extension)) = name.rsplit_once('.') else {
            return FileKind::Other;
        };
        match extension.to_ascii_lowercase().as_str() {
            "doc" | "docx" | "docm" | "dot" | "dotx" | "rtf" | "odt" => FileKind::Word,
            "xls" | "xlsx" | "xlsm" | "xlsb" | "csv" | "ods" => FileKind::Excel,
            "ppt" | "pptx" | "pptm" | "pps" | "ppsx" | "odp" => FileKind::PowerPoint,
            "pdf" => FileKind::Pdf,
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "svg" | "heic" | "tif" | "tiff" => {
                FileKind::Image
            }
            "mp4" | "mov" | "webm" | "mkv" | "avi" | "m4v" => FileKind::Video,
            "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" => FileKind::Archive,
            _ => FileKind::Other,
        }
    }
}

/// The highlighter language for a text or code file the viewer opens, by extension; `plaintext`
/// shows it without colours. `None` when no grammar matches; the viewer shows those as plain text.
pub fn preview_language(name: &str) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    crate::code_language(extension).map(|language| language.id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteInfo {
    pub message_id: String,
    pub preview: String,
    pub sender_name: Option<String>,
}

/// Image inside a message body. `key()` is the image cache key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub id: String,
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub alt: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Inline,
    Gif,
    Sticker,
}

impl ImageRef {
    pub fn key(&self) -> &str {
        &self.url
    }

    /// The same picture at full resolution, for the image viewer; `None` when the message already carries the only view there is.
    pub fn full_size(&self) -> Option<ImageRef> {
        let url = chatsvc::ams_full_size_url(&self.url)?;
        Some(ImageRef {
            id: format!("{}:full", self.id),
            url,
            width: None,
            height: None,
            alt: self.alt.clone(),
        })
    }

    /// The Teams video clip this image is the thumbnail of.
    pub fn video_url(&self) -> Option<String> {
        thumbnail_video_url(&self.url)
    }

    pub fn kind(&self) -> ImageKind {
        match external_image_url(&self.url) {
            None => ImageKind::Inline,
            Some(direct) if is_giphy_url(&direct) => ImageKind::Gif,
            Some(_) => ImageKind::Sticker,
        }
    }
}

impl AttachmentInfo {
    pub fn is_card(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|content_type| content_type.contains("card"))
    }

    pub fn is_link_unfurl_card(&self) -> bool {
        self.is_card()
            && (self
                .teams_app_id
                .as_deref()
                .is_some_and(|app_id| app_id.eq_ignore_ascii_case(LINK_UNFURL_APP_ID))
                || self
                    .id
                    .as_deref()
                    .is_some_and(|id| id.starts_with(LINK_UNFURL_CARD_PREFIX)))
    }

    pub fn adaptive_card(&self) -> Option<AdaptiveCard> {
        self.content
            .as_deref()
            .filter(|_| self.is_card())
            .and_then(AdaptiveCard::parse)
            .map(|mut card| {
                card.teams_app_id = self.teams_app_id.clone();
                card
            })
    }

    pub fn card_text(&self) -> Option<String> {
        let content = self.content.as_deref().filter(|_| self.is_card())?;
        card_content_text(content).or_else(|| self.text.clone())
    }

    pub fn file_kind(&self) -> FileKind {
        match self.name.as_deref().map(FileKind::from_name) {
            Some(FileKind::Other) | None if self.has_image_content_type() => FileKind::Image,
            Some(kind) => kind,
            None => FileKind::Other,
        }
    }

    fn has_image_content_type(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|content_type| content_type.starts_with("image/"))
    }

    pub fn is_file(&self) -> bool {
        self.content_type.as_deref() == Some("reference") && self.url.is_some()
    }

    fn loop_component_url(&self) -> Option<String> {
        if self.content_type.as_deref() != Some(LOOP_CARD_TYPE) {
            return None;
        }
        let from_content = self
            .content
            .as_deref()
            .and_then(|content| serde_json::from_str::<serde_json::Value>(content).ok())
            .and_then(|content| content.get("componentUrl")?.as_str().map(str::to_owned));
        from_content
            .or_else(|| self.url.clone())
            .filter(|url| !url.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionInfo {
    pub reaction_type: String,
    pub user_id: Option<String>,
    pub user_name: Option<String>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MentionInfo {
    pub user_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default)]
    pub target_id: Option<String>,
    #[serde(default)]
    pub group: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_kind: Option<GroupMentionKind>,
    /// Somebody's shared contact info. It names them, but is no mention of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shared_contact: bool,
}

impl MentionInfo {
    /// The person who is notified.
    pub fn mentioned_user(&self) -> Option<&str> {
        self.user_id.as_deref().filter(|_| !self.shared_contact)
    }

    /// Only an application mention has a target that is neither a user nor a group.
    pub(crate) fn bot_id(&self) -> Option<&str> {
        if self.group || self.user_id.is_some() {
            return None;
        }
        self.target_id
            .as_deref()
            .filter(|target_id| !target_id.contains(':'))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupMentionKind {
    Channel,
    Team,
    Tag,
    Chat,
}

impl GroupMentionKind {
    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "channel" => Some(Self::Channel),
            "team" => Some(Self::Team),
            "tag" => Some(Self::Tag),
            "chat" => Some(Self::Chat),
            _ => None,
        }
    }
}

impl MentionInfo {
    /// The composer token for this stored mention. `text` is the name as it appears after `@`.
    pub fn edit_input(&self, text: &str) -> Option<MentionInput> {
        if let Some(user_id) = self.user_id.as_deref() {
            return Some(match self.shared_contact {
                true => MentionInput::contact(user_id, text),
                false => MentionInput::user(user_id, text),
            });
        }
        let target = self.target_id.as_deref()?;
        match self.group_kind {
            Some(GroupMentionKind::Channel) => Some(MentionInput::channel(target, text)),
            Some(GroupMentionKind::Chat) => Some(MentionInput::everyone(target, text)),
            Some(GroupMentionKind::Team) => Some(MentionInput::team(target, text)),
            Some(GroupMentionKind::Tag) => Some(MentionInput::tag(target, text)),
            None => self
                .bot_id()
                .map(|bot_id| MentionInput::bot(bot_id, None, text)),
        }
    }
}

/// Files an edit adds, as the message has them once Teams took the edit.
pub fn add_files(record: &mut MessageRecord, files: &[graph::FileReference]) {
    if files.is_empty() {
        return;
    }
    let mut listed = attachments(record);
    for file in files {
        listed.push(AttachmentInfo {
            content_type: Some("reference".to_owned()),
            name: Some(file.name.clone()),
            url: Some(file.content_url.clone()),
            text: None,
            size: None,
            quote: None,
            id: Some(file.attachment_id.clone()),
            content: None,
            unavailable: false,
            teams_app_id: None,
        });
        record.body_html.push_str(&format!(
            r#"<attachment id="{}"></attachment>"#,
            escape_html(&file.attachment_id)
        ));
    }
    if let Ok(json) = serde_json::to_string(&listed) {
        record.attachments_json = json;
    }
}

/// Takes these files out of a stored message, before Teams answers.
pub fn remove_files(record: &mut MessageRecord, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    let mut listed = attachments(record);
    listed.retain(|attachment| {
        !(attachment.is_file() && attachment.id.as_ref().is_some_and(|id| ids.contains(id)))
    });
    if let Ok(json) = serde_json::to_string(&listed) {
        record.attachments_json = json;
    }
}

pub fn attachments(record: &MessageRecord) -> Vec<AttachmentInfo> {
    if matches!(record.attachments_json.trim(), "" | "[]") {
        return Vec::new();
    }
    let mut attachments: Vec<AttachmentInfo> =
        serde_json::from_str(&record.attachments_json).unwrap_or_default();
    if attachments.len() > 1 {
        let mut seen_ids = HashSet::new();
        attachments.retain(|attachment| {
            attachment
                .id
                .as_ref()
                .is_none_or(|id| seen_ids.insert(id.clone()))
        });
    }
    attachments
}

pub fn adaptive_cards(record: &MessageRecord) -> Vec<AdaptiveCard> {
    adaptive_cards_from_attachments(&attachments(record))
}

pub fn adaptive_cards_from_attachments(all: &[AttachmentInfo]) -> Vec<AdaptiveCard> {
    all.iter()
        .filter_map(AttachmentInfo::adaptive_card)
        .collect()
}

pub fn card_texts(record: &MessageRecord) -> Vec<String> {
    attachments(record)
        .iter()
        .filter_map(AttachmentInfo::card_text)
        .collect()
}

pub fn reactions(record: &MessageRecord) -> Vec<ReactionInfo> {
    if matches!(record.reactions_json.trim(), "" | "[]") {
        return Vec::new();
    }
    serde_json::from_str(&record.reactions_json).unwrap_or_default()
}

pub fn mentions(record: &MessageRecord) -> Vec<MentionInfo> {
    if matches!(record.mentions_json.trim(), "" | "[]") {
        return Vec::new();
    }
    let mut infos: Vec<MentionInfo> =
        serde_json::from_str(&record.mentions_json).unwrap_or_default();
    for (index, info) in infos.iter_mut().enumerate() {
        info.id = info.id.or(i64::try_from(index).ok());
        info.target_id = info.target_id.take().or_else(|| info.user_id.clone());
    }
    infos
}

/// An @Everyone of a group chat: Graph names the chat itself as the mentioned conversation. Only meaningful in chats, a channel mention looks the same in its channel.
pub fn mentions_whole_chat(record: &MessageRecord) -> bool {
    mentions(record).iter().any(|mention| {
        mention.group && mention.target_id.as_deref() == Some(record.conversation_id.as_str())
    })
}

pub fn quotes(record: &MessageRecord) -> Vec<QuoteInfo> {
    attachments(record)
        .into_iter()
        .filter_map(|attachment| attachment.quote)
        .map(|quote| QuoteInfo {
            sender_name: resolved_name(quote.sender_name),
            ..quote
        })
        .collect()
}

pub fn message_quote(record: &MessageRecord) -> Option<QuoteInfo> {
    quotes(record)
        .into_iter()
        .next()
        .or_else(|| inline_reply_quote(record))
}

pub(crate) fn is_reply_itemtype(itemtype: &str) -> bool {
    itemtype.split_whitespace().any(|token| {
        token == REPLY_ITEMTYPE
            || token == "http://schema.skype.com/Reply"
            || token == "https://schema.skype.com/Reply"
    })
}

fn is_reply_blockquote(element: &ElementRef<'_>) -> bool {
    element.value().name() == "blockquote"
        && element.attr("itemtype").is_some_and(is_reply_itemtype)
        && !element
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|ancestor| ancestor.value().name() == "blockquote")
}

fn inline_reply_quote(record: &MessageRecord) -> Option<QuoteInfo> {
    let fragment = Html::parse_fragment(&record.body_html);
    let blockquote = fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
        .find(is_reply_blockquote)?;
    let text_of = |property: &str| {
        blockquote
            .descendants()
            .filter_map(ElementRef::wrap)
            .find(|element| element.value().attr("itemprop") == Some(property))
            .map(|element| element.text().collect::<String>().trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    Some(QuoteInfo {
        message_id: blockquote.value().attr("itemid")?.to_owned(),
        preview: text_of("preview").unwrap_or_default(),
        sender_name: resolved_name(text_of("mri")),
    })
}

fn has_media_tag(html: &str) -> bool {
    // The HTML parser reads `<image` as `<img`.
    html.as_bytes().windows(6).any(|window| {
        window[..4].eq_ignore_ascii_case(b"<img")
            || window.eq_ignore_ascii_case(b"<image")
            || window.eq_ignore_ascii_case(b"<video")
    })
}

pub fn images(record: &MessageRecord) -> Vec<ImageRef> {
    if record.deleted {
        return Vec::new();
    }
    let html = if record
        .attachments_json
        .contains(crate::forwarded::FORWARDED_CONTENT_TYPE)
    {
        inline_forwards(record, record.body_html.clone(), &no_forward_header)
    } else {
        if !has_media_tag(&record.body_html) {
            return Vec::new();
        }
        record.body_html.clone()
    };
    if !has_media_tag(&html) {
        return Vec::new();
    }
    let fragment = Html::parse_fragment(&html);
    let mut found: Vec<ImageRef> = Vec::new();
    for element in fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
    {
        let value = element.value();
        let is_emoji = value.attr("itemtype").is_some_and(|itemtype| {
            itemtype.contains(EMOJI_ITEMTYPE) || itemtype == crate::emoticon_tags::CUSTOM_ITEMTYPE
        });
        let src = value.attr("src").filter(|src| !src.is_empty());
        let Some(url) = (match value.name() {
            "img" if !is_emoji => src.map(str::to_owned),
            "video" => src.and_then(video_thumbnail_url),
            _ => None,
        }) else {
            continue;
        };
        if found.iter().any(|image| image.url == url) {
            continue;
        }
        let style = value.attr("style").unwrap_or_default();
        found.push(ImageRef {
            id: image_id(found.len(), &url),
            url,
            width: dimension(value.attr("width"), style, "width"),
            height: dimension(value.attr("height"), style, "height"),
            alt: value
                .attr("alt")
                .map(str::trim)
                .filter(|alt| !alt.is_empty())
                .map(str::to_owned),
        });
    }
    found
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EditPreserved {
    pub media: Vec<PlacedMedia>,
    pub quote_html: String,
    pub files: Vec<graph::FileReference>,
    pub kept: Vec<graph::KeptAttachment>,
}

impl EditPreserved {
    /// The pictures and clips an edit keeps, each with its element for the edited text.
    pub fn pictures(&self) -> Vec<(ImageRef, String)> {
        (self.media.iter())
            .filter_map(|media| {
                let html = media.html.strip_prefix("<p>")?.strip_suffix("</p>")?;
                // What reads the text later takes the first `>` for the end of the tag.
                let html = match html
                    .strip_prefix("<img")
                    .and_then(|tag| tag.strip_suffix('>'))
                {
                    Some(tag) => {
                        format!("<img{}>", tag.replace('<', "&lt;").replace('>', "&gt;"))
                    }
                    None => html.to_owned(),
                };
                Some((media_picture(media)?, html))
            })
            .collect()
    }

    /// Takes out the pictures and clips with these URLs, as [`Self::pictures`] names them.
    /// A sync during the edit can give the same picture another URL.
    pub fn remove_pictures(&mut self, urls: &[String]) {
        if !urls.is_empty() {
            let gone: Vec<String> = urls.iter().map(|url| picture_identity(url)).collect();
            self.media.retain(|media| {
                media_picture(media)
                    .is_none_or(|picture| !gone.contains(&picture_identity(&picture.url)))
            });
        }
    }

    pub fn remove_files(&mut self, ids: &[String]) {
        self.files.retain(|file| !ids.contains(&file.attachment_id));
    }

    /// The edited text with the pictures and clips back at their lines.
    pub fn with_media(&self, text_html: &str) -> String {
        with_media(text_html, &self.media)
    }

    /// Keep the attachment markers the renderer and the next edit match against the stored metadata.
    pub fn wrap_body_html(&self, text_html: &str) -> String {
        let mut html = self.quote_html.clone();
        for attachment in &self.kept {
            html.push_str(&format!(
                r#"<attachment id="{}"></attachment>"#,
                escape_html(&attachment.id)
            ));
        }
        html.push_str(&self.with_media(text_html));
        for file in &self.files {
            html.push_str(&format!(
                r#"<attachment id="{}"></attachment>"#,
                escape_html(&file.attachment_id)
            ));
        }
        html
    }
}

fn restore_cached_sender_name(attachment: &mut AttachmentInfo) {
    let Some(name) = attachment
        .quote
        .as_ref()
        .and_then(|quote| quote.sender_name.as_deref())
    else {
        return;
    };
    let Some(content) = &mut attachment.content else {
        return;
    };
    let Ok(mut reference @ serde_json::Value::Object(_)) = serde_json::from_str(content) else {
        return;
    };
    let sender = &mut reference["messageSender"];
    let kind = if sender["application"].is_object() {
        "application"
    } else {
        "user"
    };
    if sender.is_null() {
        *sender = serde_json::json!({"user":{"displayName":name}});
    } else if sender[kind].is_object() && sender[kind]["displayName"].is_null() {
        sender[kind]["displayName"] = name.into();
    } else {
        return;
    }
    *content = reference.to_string();
}

/// The Teams object behind a picture, which its Graph link and each of its views share, or else
/// the URL.
fn picture_identity(url: &str) -> String {
    let url = chatsvc::hosted_content_image_url(url).unwrap_or_else(|| url.to_owned());
    if chatsvc::is_ams_image_url(&url)
        && let Some((_, object)) = url.split_once("/objects/")
        && let Some(id) = object.split('/').next().filter(|id| !id.is_empty())
    {
        return id.to_owned();
    }
    url
}

fn media_picture(media: &PlacedMedia) -> Option<ImageRef> {
    images(&MessageRecord {
        body_html: media.html.clone(),
        ..MessageRecord::default()
    })
    .into_iter()
    .next()
}

/// Inline replies, pictures, video clips and attachments outside the editable text.
pub fn edit_preserved(record: &MessageRecord) -> EditPreserved {
    let fragment = Html::parse_fragment(&record.body_html);
    let is_emoji = |element: ElementRef<'_>| {
        element.value().attr("itemtype").is_some_and(|itemtype| {
            itemtype.contains(EMOJI_ITEMTYPE) || itemtype == crate::emoticon_tags::CUSTOM_ITEMTYPE
        })
    };
    let mut preserved = EditPreserved {
        media: placed_media(
            &fragment,
            |element| is_reply_blockquote(&element),
            |element| {
                (!is_emoji(element))
                    .then(|| preserved_media(element))
                    .flatten()
            },
        ),
        ..EditPreserved::default()
    };
    let mut tag_ids: Vec<&str> = Vec::new();
    let mut inline_quotes = Vec::new();
    for element in fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
    {
        if element
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|ancestor| {
                is_reply_blockquote(&ancestor)
                    || (ancestor.value().name() == "video" && preserved_media(ancestor).is_some())
            })
        {
            continue;
        }
        let value = element.value();
        match value.name() {
            "blockquote" if is_reply_blockquote(&element) => {
                if let Some((_, quote, time)) = crate::native::inline_quotes(&element.html()).next()
                {
                    inline_quotes.push((quote, time));
                }
            }
            "attachment" => tag_ids.extend(value.attr("id")),
            _ => {}
        }
    }
    let stored = attachments(record);
    let attachment_id = |attachment: &AttachmentInfo| {
        attachment.id.clone().or_else(|| {
            attachment
                .quote
                .as_ref()
                .map(|quote| quote.message_id.clone())
        })
    };
    let mut unclaimed: Vec<&str> = tag_ids
        .iter()
        .copied()
        .filter(|id| {
            !stored.iter().any(|attachment| {
                !attachment.is_file() && attachment_id(attachment).as_deref() == Some(*id)
            })
        })
        .collect();
    let mut quote_ids = HashSet::new();
    let mut fallback_quotes = Vec::new();
    for mut attachment in stored {
        if attachment.is_file() {
            let id = match attachment_id(&attachment) {
                Some(id) if tag_ids.contains(&id.as_str()) => id,
                Some(_) => continue,
                None if unclaimed.is_empty() => continue,
                None => unclaimed.remove(0).to_owned(),
            };
            if let Some(content_url) = attachment.url {
                preserved.files.push(graph::FileReference {
                    attachment_id: id,
                    content_url,
                    name: attachment.name.unwrap_or_default(),
                });
            }
        } else if let Some(id) = attachment_id(&attachment) {
            let is_quote = attachment.content_type.as_deref() == Some("messageReference");
            if attachment.content.is_none() {
                if is_quote && let Some(quote) = attachment.quote {
                    fallback_quotes.push(quote);
                }
                continue;
            }
            let quote_id = attachment
                .quote
                .as_ref()
                .map_or(id.as_str(), |quote| &quote.message_id);
            if !is_quote && !tag_ids.contains(&id.as_str()) {
                continue;
            }
            if is_quote && !quote_ids.insert(quote_id.to_owned()) {
                continue;
            }
            if is_quote {
                restore_cached_sender_name(&mut attachment);
            }
            preserved.kept.push(graph::KeptAttachment {
                id,
                content_type: attachment.content_type,
                content: attachment.content,
                content_url: attachment.url,
                name: attachment.name,
                teams_app_id: attachment.teams_app_id,
            });
        }
    }
    for (quote, time) in inline_quotes {
        if quote_ids.insert(quote.message_id.clone()) {
            preserved.quote_html.push_str(
                &crate::teams_quote::render_quote(
                    &quote.message_id,
                    quote.sender_mri.as_deref(),
                    quote.sender_name.as_deref(),
                    time.or_else(|| quote.message_id.parse().ok()),
                    &quote.preview,
                )
                .html,
            );
        }
    }
    for quote in fallback_quotes {
        if quote_ids.insert(quote.message_id.clone()) {
            preserved.quote_html.push_str(
                &crate::teams_quote::render_quote(
                    &quote.message_id,
                    None,
                    quote.sender_name.as_deref(),
                    quote.message_id.parse().ok(),
                    &quote.preview,
                )
                .html,
            );
        }
    }
    preserved
}

/// One media element for the edit body. Video is written as an empty element so that a
/// following sibling, which HTML parsing may put inside it, is not dragged along.
fn preserved_media(element: ElementRef<'_>) -> Option<String> {
    let value = element.value();
    let src = value.attr("src")?.trim();
    if src.is_empty() {
        return None;
    }
    match value.name() {
        "img" => Some(format!("<p>{}</p>", element.html())),
        "video" => {
            let parsed = url::Url::parse(src).ok()?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return None;
            }
            let mut html = String::from("<p><video");
            for (name, value) in value.attrs() {
                if name.to_ascii_lowercase().starts_with("on") {
                    continue;
                }
                let value = if name.eq_ignore_ascii_case("src") {
                    src
                } else {
                    value
                };
                html.push_str(&format!(
                    " {}=\"{}\"",
                    name,
                    crate::markdown::escape_html(value)
                ));
            }
            html.push_str("></video></p>");
            Some(html)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCard {
    pub name: String,
    pub kind: FileKind,
    pub content_type: Option<String>,
    pub size: Option<u64>,
    pub open_url: String,
}

impl FileCard {
    pub fn preview(&self) -> Option<ImageRef> {
        if !(matches!(self.kind, FileKind::Image | FileKind::Video) || self.kind.is_document()) {
            return None;
        }
        let url = crate::call_event::sharepoint_thumbnail_url(&self.open_url).or_else(|| {
            (self.kind == FileKind::Image)
                .then(|| {
                    chatsvc::personal::personal_file_url(&self.open_url)
                        .and_then(|url| chatsvc::personal::personal_image_url(&url))
                        .or_else(|| {
                            chatsvc::personal::personal_content_download_url(&self.open_url)
                        })
                })
                .flatten()
        })?;
        Some(ImageRef {
            id: format!("file-preview-{}", self.open_url),
            url,
            width: None,
            height: None,
            alt: Some(self.name.clone()),
        })
    }
}

/// File attachments (`reference` type) with a name and a URL. `size` is rarely known; Graph does not send it for these.
pub fn files(record: &MessageRecord) -> Vec<FileCard> {
    files_from_attachments(&attachments(record))
}

pub fn files_from_attachments(all: &[AttachmentInfo]) -> Vec<FileCard> {
    all.iter()
        .filter(|attachment| attachment.is_file())
        .map(|attachment| {
            let raw_url = attachment.url.clone().unwrap_or_default();
            let open_url = attachment
                .id
                .as_deref()
                .and_then(|id| crate::native::with_personal_item_fragment(&raw_url, id))
                .unwrap_or(raw_url);
            FileCard {
                kind: attachment.file_kind(),
                name: attachment.name.clone().unwrap_or_default(),
                content_type: attachment.content_type.clone(),
                size: attachment.size,
                open_url,
            }
        })
        .chain(all.iter().filter_map(|attachment| {
            Some(FileCard {
                open_url: attachment.loop_component_url()?,
                kind: FileKind::Loop,
                name: attachment
                    .name
                    .clone()
                    .unwrap_or_else(|| LOOP_CARD_NAME.to_owned()),
                content_type: attachment.content_type.clone(),
                size: None,
            })
        }))
        .collect()
}

/// Text for the clipboard: body and card text, mentions as `@name`, no markup.
pub fn copy_text(record: &MessageRecord) -> String {
    let mut text = String::new();
    push_plain(&mut text, &message_spans(record));
    for extra_text in forwarded_texts(record)
        .into_iter()
        .chain(card_texts(record))
    {
        text.push('\n');
        text.push_str(&extra_text);
    }
    text.trim().to_owned()
}

pub fn readable_text(record: &MessageRecord) -> String {
    if let Some(event) = crate::call_event::call_event(record) {
        return event.plain_text();
    }
    let spans: Vec<Span> = message_spans(record)
        .into_iter()
        .filter(|span| !matches!(span, Span::Quote { .. }))
        .collect();
    let mut text = String::new();
    push_plain(&mut text, &spans);
    text.trim().to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionSummary {
    pub emoji: String,
    pub count: usize,
    pub mine: bool,
}

pub fn reaction_summaries(
    record: &MessageRecord,
    my_user_id: Option<&str>,
) -> Vec<ReactionSummary> {
    let mut summaries: Vec<ReactionSummary> = Vec::new();
    for reaction in reactions(record) {
        let emoji = base_reaction_emoji(&reaction.reaction_type);
        let position = match summaries.iter().position(|summary| summary.emoji == emoji) {
            Some(position) => position,
            None => {
                summaries.push(ReactionSummary {
                    emoji,
                    count: 0,
                    mine: false,
                });
                summaries.len() - 1
            }
        };
        let summary = &mut summaries[position];
        summary.count += 1;
        summary.mine |= my_user_id.is_some() && reaction.user_id.as_deref() == my_user_id;
    }
    summaries
}

fn base_reaction_emoji(reaction_type: &str) -> String {
    let legacy = match reaction_type {
        "like" => "\u{1F44D}",
        "heart" => "\u{2764}",
        "laugh" => "\u{1F606}",
        "surprised" => "\u{1F62E}",
        "sad" => "\u{1F641}",
        "angry" => "\u{1F620}",
        other => other,
    };
    legacy
        .chars()
        .filter(|character| {
            *character != '\u{FE0F}' && !('\u{1F3FB}'..='\u{1F3FF}').contains(character)
        })
        .collect()
}

pub(crate) fn push_plain(text: &mut String, spans: &[Span]) {
    for span in spans {
        match span {
            Span::Text(value) | Span::Code(value) => text.push_str(value),
            Span::CodeBlock { code, .. } => {
                text.push_str(code);
                text.push('\n');
            }
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Indent { children, .. }
            | Span::Quote { children, .. }
            | Span::BlockQuote(children)
            | Span::Link { children, .. } => push_plain(text, children),
            Span::Heading { children, .. } => {
                push_plain(text, children);
                text.push('\n');
            }
            Span::Mention { name, .. } => {
                text.push('@');
                text.push_str(name);
            }
            Span::LineBreak | Span::Rule => text.push('\n'),
            Span::List {
                ordered,
                start,
                items,
            } => {
                for (offset, item) in items.iter().enumerate() {
                    if *ordered {
                        text.push_str(&format!("{}. ", *start as usize + offset));
                    } else {
                        text.push_str("- ");
                    }
                    push_plain(text, item);
                    text.push('\n');
                }
            }
            Span::Table { rows, .. } => {
                for row in rows {
                    for (index, cell) in row.iter().enumerate() {
                        if index > 0 {
                            text.push('\t');
                        }
                        push_plain(text, cell);
                    }
                    text.push('\n');
                }
            }
            Span::Image { .. } => {}
            Span::CustomEmoji { name, .. } => {
                text.push(':');
                text.push_str(name);
                text.push(':');
            }
        }
    }
}

/// Own, not deleted. Whether the conversation supports the write is the engine's call. The text of a
/// voice message is empty, and saving it would drop the recording.
pub fn can_edit(record: &MessageRecord, my_user_id: &str) -> bool {
    can_delete(record, my_user_id) && !record.attachments_json.contains(VOICE_CARD_TYPE)
}

pub fn can_delete(record: &MessageRecord, my_user_id: &str) -> bool {
    !record.deleted && record.sender_id.as_deref() == Some(my_user_id)
}

/// Position in the message plus an FNV-1a hash of the URL, so two GIFs from the same host never share an id.
fn image_id(position: usize, url: &str) -> String {
    let hash = url.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    format!("{position}-{hash:08x}")
}

fn dimension(attribute: Option<&str>, style: &str, property: &str) -> Option<u32> {
    let from_style = || {
        style.split(';').find_map(|declaration| {
            let (name, value) = declaration.split_once(':')?;
            (name.trim() == property).then(|| leading_number(value))?
        })
    };
    attribute
        .and_then(leading_number)
        .or_else(from_style)
        .filter(|pixels| *pixels > 0)
}

fn leading_number(text: &str) -> Option<u32> {
    let digits: String = text
        .trim()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

pub fn message_spans(record: &MessageRecord) -> Vec<Span> {
    spans_with_mentions(record, &mentions(record))
}

pub const PROFILE_LINK_PREFIX: &str = "teams-profile:";

/// Like `message_spans`, with the id of each user mention replaced by a profile link.
pub fn linked_message_spans(record: &MessageRecord) -> Vec<Span> {
    linked_message_spans_with(record, &|_| None, &no_forward_header)
}

/// Like `linked_message_spans`, but a quote shows `quoted_text(message_id)` when known instead of the one-line server preview, and a forward shows `forward_header(forward)` above the original.
pub fn linked_message_spans_with(
    record: &MessageRecord,
    quoted_text: &dyn Fn(&str) -> Option<String>,
    forward_header: &dyn Fn(&ForwardInfo) -> ForwardHeader,
) -> Vec<Span> {
    let infos = mentions(record);
    let mut spans = html_to_spans(&message_html(record, quoted_text, forward_header));
    merge_split_mentions(&mut spans, &infos);
    link_user_mentions(&mut spans, &infos);
    spans
}

/// The spans of `record` with its body replaced by the translated html.
pub fn translated_spans(
    record: &MessageRecord,
    translated_html: &str,
    forward_header: &dyn Fn(&ForwardInfo) -> ForwardHeader,
) -> Vec<Span> {
    let mut translated = record.clone();
    translated.body_html = translated_html.to_owned();
    linked_message_spans_with(&translated, &|_| None, forward_header)
}

/// A reply carries its own copy of the quoted sender's name, which can be wrong for a bot or missing. Each quote shows `sender_name(message_id)` when known instead, and no name rather than an id.
pub fn rename_quoted_senders<'a>(
    spans: &mut [Span],
    sender_name: impl Fn(&str) -> Option<&'a str>,
) {
    for span in spans {
        if let Span::Quote {
            message_id: Some(message_id),
            children,
        } = span
        {
            let Some(name) = sender_name(message_id) else {
                drop_unresolved_name(children);
                continue;
            };
            let name = Span::Bold(vec![Span::Text(name.to_owned())]);
            match children.first_mut() {
                Some(shown @ Span::Bold(_)) => *shown = name,
                _ => {
                    // Without a name, the space before the time was trimmed as the start of the quote.
                    if let Some(Span::Text(time)) = children.first_mut()
                        && !time.starts_with(char::is_whitespace)
                    {
                        time.insert(0, ' ');
                    }
                    children.insert(0, name);
                }
            }
        }
    }
}

fn drop_unresolved_name(quote: &mut Vec<Span>) {
    let unresolved = matches!(
        quote.first(),
        Some(Span::Bold(name))
            if matches!(name.first(), Some(Span::Text(text)) if text.trim_start().starts_with(UNRESOLVED_NAME_PREFIX))
    );
    if !unresolved {
        return;
    }
    quote.remove(0);
    if let Some(Span::Text(time)) = quote.first_mut() {
        *time = time.trim_start().to_owned();
    }
}

fn link_user_mentions(spans: &mut [Span], infos: &[MentionInfo]) {
    for span in spans {
        match span {
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Indent { children, .. }
            | Span::Heading { children, .. }
            | Span::Quote { children, .. }
            | Span::BlockQuote(children)
            | Span::Link { children, .. } => link_user_mentions(children, infos),
            Span::List { items, .. } => items
                .iter_mut()
                .for_each(|item| link_user_mentions(item, infos)),
            Span::Table { rows, .. } => rows
                .iter_mut()
                .flatten()
                .for_each(|cell| link_user_mentions(cell, infos)),
            Span::Mention { id, .. } => {
                let parsed: Option<i64> = id.as_deref().and_then(|id| id.parse().ok());
                let user_id = infos
                    .iter()
                    .find(|info| parsed.is_some() && info.id == parsed)
                    .and_then(|info| info.user_id.as_deref());
                if let Some(user_id) = user_id {
                    *id = Some(format!("{PROFILE_LINK_PREFIX}{user_id}"));
                }
            }
            _ => {}
        }
    }
}

fn spans_with_mentions(record: &MessageRecord, infos: &[MentionInfo]) -> Vec<Span> {
    let mut spans = html_to_spans(&with_inline_quotes(record, &|_| None));
    merge_split_mentions(&mut spans, infos);
    spans
}

/// The body with its quotes and forwards in place of their attachment tags.
pub fn message_html(
    record: &MessageRecord,
    quoted_text: &dyn Fn(&str) -> Option<String>,
    forward_header: &dyn Fn(&ForwardInfo) -> ForwardHeader,
) -> String {
    inline_forwards(
        record,
        with_inline_quotes(record, quoted_text),
        forward_header,
    )
}

fn has_inline_reply_quote(html: &str, message_id: &str) -> bool {
    let fragment = Html::parse_fragment(html);
    fragment
        .root_element()
        .descendants()
        .filter_map(ElementRef::wrap)
        .any(|element| is_reply_blockquote(&element) && element.attr("itemid") == Some(message_id))
}

fn with_inline_quotes(
    record: &MessageRecord,
    quoted_text: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut html = record.body_html.clone();
    for attachment in attachments(record) {
        let Some(mut quote) = attachment.quote else {
            continue;
        };
        quote.sender_name = resolved_name(quote.sender_name);
        if let Some(text) = quoted_text(&quote.message_id).filter(|text| !text.trim().is_empty()) {
            quote.preview = text;
        }
        let id = attachment.id.unwrap_or_else(|| quote.message_id.clone());
        let tag = format!("<attachment id=\"{id}\"></attachment>");
        let block = quote_html(&quote);
        if html.contains(&tag) {
            html = html.replacen(&tag, &block, 1);
        } else if !has_inline_reply_quote(&html, &quote.message_id) {
            html.insert_str(0, &block);
        }
    }
    html
}

pub fn quote_html(quote: &QuoteInfo) -> String {
    let sender = quote
        .sender_name
        .as_deref()
        .map(|name| format!("<strong itemprop=\"mri\">{}</strong>", escape_html(name)))
        .unwrap_or_default();
    let time = quote_millis(&quote.message_id)
        .map(|millis| format!(" <span itemprop=\"time\" itemid=\"{millis}\"></span>"))
        .unwrap_or_default();
    let preview = escape_html(quote.preview.trim()).replace('\n', "<br>");
    format!(
        "<blockquote itemscope=\"\" itemtype=\"http://{REPLY_ITEMTYPE}\" itemid=\"{}\">{sender}{time}<p itemprop=\"preview\">{preview}</p></blockquote>",
        escape_html(&quote.message_id),
    )
}

/// Lets the UI format quoted-message timestamps in the user's regional format.
pub fn set_quote_time_formatter(formatter: fn(DateTime<Utc>) -> String) {
    let _ = QUOTE_TIME_FORMATTER.set(formatter);
}

static QUOTE_TIME_FORMATTER: OnceLock<fn(DateTime<Utc>) -> String> = OnceLock::new();

fn quote_millis(message_id: &str) -> Option<i64> {
    let millis = message_id.parse::<i64>().ok()?;
    DateTime::from_timestamp_millis(millis)?;
    Some(millis)
}

pub(crate) fn quote_time(message_id: &str) -> Option<String> {
    let time = quote_millis(message_id).and_then(DateTime::from_timestamp_millis)?;
    let formatter = QUOTE_TIME_FORMATTER
        .get()
        .copied()
        .unwrap_or(fallback_quote_time);
    Some(formatter(time))
}

fn fallback_quote_time(time: DateTime<Utc>) -> String {
    time.with_timezone(&chrono::Local)
        .format("%d/%m/%Y %H:%M")
        .to_string()
}

/// The mentions of people and bots, to send back with an edit.
pub fn editable_mention_inputs(record: &MessageRecord) -> Vec<MentionInput> {
    let infos = mentions(record);
    let mut inputs = Vec::new();
    collect_editable_mentions(&spans_with_mentions(record, &infos), &infos, &mut inputs);
    inputs
}

fn collect_editable_mentions(
    spans: &[Span],
    infos: &[MentionInfo],
    inputs: &mut Vec<MentionInput>,
) {
    for span in spans {
        match span {
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Indent { children, .. }
            | Span::Heading { children, .. }
            | Span::Quote { children, .. }
            | Span::BlockQuote(children)
            | Span::Link { children, .. } => collect_editable_mentions(children, infos, inputs),
            Span::List { items, .. } => items
                .iter()
                .for_each(|item| collect_editable_mentions(item, infos, inputs)),
            Span::Table { rows, .. } => rows
                .iter()
                .flatten()
                .for_each(|cell| collect_editable_mentions(cell, infos, inputs)),
            Span::Mention { name, id } => {
                let parsed: Option<i64> = id.as_deref().and_then(|id| id.parse().ok());
                let info = infos
                    .iter()
                    .find(|info| parsed.is_some() && info.id == parsed);
                if let Some(user_id) = info.and_then(|info| info.user_id.as_deref()) {
                    inputs.push(MentionInput::user(user_id, name));
                } else if let Some(bot_id) = info.and_then(MentionInfo::bot_id) {
                    inputs.push(MentionInput::bot(bot_id, None, name));
                }
            }
            _ => {}
        }
    }
}

fn merge_split_mentions(spans: &mut Vec<Span>, mentions: &[MentionInfo]) {
    let target_of = |id: &Option<String>| -> Option<String> {
        let parsed: i64 = id.as_deref()?.parse().ok()?;
        mentions
            .iter()
            .find(|info| info.id == Some(parsed))?
            .target_id
            .clone()
    };
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for mut span in std::mem::take(spans) {
        match &mut span {
            Span::Bold(children)
            | Span::Italic(children)
            | Span::Strike(children)
            | Span::Superscript(children)
            | Span::Subscript(children)
            | Span::Sized(_, children)
            | Span::Underline(children)
            | Span::Colored { children, .. }
            | Span::Indent { children, .. }
            | Span::Heading { children, .. }
            | Span::Quote { children, .. }
            | Span::BlockQuote(children)
            | Span::Link { children, .. } => merge_split_mentions(children, mentions),
            Span::List { items, .. } => items
                .iter_mut()
                .for_each(|item| merge_split_mentions(item, mentions)),
            Span::Table { rows, .. } => rows
                .iter_mut()
                .flatten()
                .for_each(|cell| merge_split_mentions(cell, mentions)),
            Span::Mention { name, id } => {
                let continues = match merged.as_slice() {
                    [
                        ..,
                        Span::Mention {
                            id: previous_id, ..
                        },
                        Span::Text(gap),
                    ] => {
                        gap.trim().is_empty()
                            && target_of(id).is_some()
                            && target_of(previous_id) == target_of(id)
                    }
                    _ => false,
                };
                if continues {
                    merged.pop();
                    if let Some(Span::Mention {
                        name: previous_name,
                        ..
                    }) = merged.last_mut()
                    {
                        previous_name.push(' ');
                        previous_name.push_str(name);
                    }
                    continue;
                }
            }
            _ => {}
        }
        merged.push(span);
    }
    *spans = merged;
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;

    fn quote_info_name(name: &str) -> Option<String> {
        inline_reply_quote(&MessageRecord {
            body_html: quote_html(&QuoteInfo {
                message_id: "1700000000000".into(),
                preview: "Scheduled a meeting".into(),
                sender_name: Some(name.to_owned()),
            }),
            ..MessageRecord::default()
        })
        .unwrap()
        .sender_name
    }

    #[test]
    fn a_picture_is_known_by_its_graph_link_and_its_teams_link() {
        use base64::Engine as _;
        let view = |view: &str| format!("https://eu-api.asm.skype.com/v1/objects/0-a/views/{view}");
        let id = base64::engine::general_purpose::STANDARD
            .encode(format!("id=x,type=1,url={}", view("imgpsh_fullsize")));
        let graph = format!(
            "https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/{id}/$value"
        );
        let body = format!(r#"<p><img src="{graph}"></p>"#);
        let mut preserved = edit_preserved(&record(&body, "[]"));
        preserved
            .remove_pictures(&["https://eu-api.asm.skype.com/v1/objects/0-b/views/imgo".into()]);
        assert_eq!(preserved.media.len(), 1);
        preserved.remove_pictures(&[view("imgo")]);
        assert!(preserved.media.is_empty());
    }

    #[test]
    fn a_quote_without_a_name_gets_the_one_of_the_quoted_message() {
        let spans = |name: Option<&str>| {
            html_to_spans(&quote_html(&QuoteInfo {
                message_id: "1700000000000".into(),
                preview: "Scheduled a meeting".into(),
                sender_name: name.map(str::to_owned),
            }))
        };
        let ada = |id: &str| (id == "1700000000000").then_some("Ada Example");
        assert_eq!(quote_info_name("orgid:user-ada"), None, "an id is no name");
        for name in [None, Some("Wrong Bot")] {
            let mut renamed = spans(name);
            rename_quoted_senders(&mut renamed, ada);
            assert_eq!(renamed, spans(Some("Ada Example")));
        }
        let mut unknown = spans(None);
        rename_quoted_senders(&mut unknown, |_| None);
        assert_eq!(unknown, spans(None));
        let mut unresolved = spans(Some("orgid:user-ada"));
        rename_quoted_senders(&mut unresolved, |_| None);
        assert_eq!(unresolved, spans(None));
    }

    #[test]
    fn only_text_and_code_files_have_a_preview_language() {
        assert_eq!(preview_language("main.RS"), Some("rust"));
        assert_eq!(preview_language("tool.py"), Some("python"));
        assert_eq!(preview_language("README.md"), Some("markdown"));
        assert_eq!(preview_language("notes.txt"), Some(crate::PLAIN_LANGUAGE));
        assert_eq!(preview_language("run.sh"), Some("bash"));
        for name in [
            "a.docx", "a.xlsx", "a.pdf", "a.png", "a.zip", "a.mp4", "a.csv", "noext", "a.xyz",
            ".bashrc", "Makefile",
        ] {
            assert_eq!(preview_language(name), None, "{name}");
        }
    }

    #[test]
    fn files_without_a_known_extension_are_other_and_open_as_plain_text() {
        for name in [
            ".bashrc",
            "Makefile",
            "Dockerfile.dev",
            ".env.local",
            "base.apk",
            "notes.xyz",
        ] {
            assert_eq!(FileKind::from_name(name), FileKind::Other, "{name}");
        }
        for name in ["a.docx", "a.pdf"] {
            assert_ne!(FileKind::from_name(name), FileKind::Other, "{name}");
        }
    }

    fn record(body_html: &str, attachments_json: &str) -> MessageRecord {
        MessageRecord {
            subject: None,
            conversation_id: "c".to_owned(),
            message_id: "m".to_owned(),
            reply_to_id: None,
            sender_id: Some("u".to_owned()),
            sender_name: None,
            sender_application_id: None,
            links_json: "[]".to_owned(),
            created_at: Utc::now(),
            edited_at: None,
            deleted: false,
            body_html: body_html.to_owned(),
            attachments_json: attachments_json.to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        }
    }

    #[test]
    fn reaction_without_created_at_still_parses() {
        let mut stored = record("", "[]");
        stored.reactions_json =
            r#"[{"reaction_type":"like","user_id":"u","user_name":null}]"#.to_owned();
        let parsed = reactions(&stored);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].created_at, None);
    }

    #[test]
    fn an_ams_picture_has_a_full_size_view_kept_apart_from_the_inline_one() {
        let inline = ImageRef {
            id: "0-weu-d1-abc".into(),
            url: "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo".into(),
            width: Some(640),
            height: Some(360),
            alt: Some("image".into()),
        };
        let full = inline.full_size().unwrap();
        assert_eq!(
            full.key(),
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgpsh_fullsize_anim"
        );
        assert_ne!(full.key(), inline.key());
        assert_eq!((full.width, full.height), (None, None));
        assert_eq!(full.full_size(), None);
        let external = ImageRef {
            url: "https://example.com/a.png".into(),
            ..inline
        };
        assert_eq!(external.full_size(), None);
    }

    #[test]
    fn images_cover_hosted_contents_and_ams_and_skip_emoji() {
        let html = concat!(
            r#"<p>a</p><img src="https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/aWQ9/$value" style="width:300px; height: 120px">"#,
            r#"<img itemtype="http://schema.skype.com/AMSImage" src="https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo" width="64" height="auto">"#,
            r#"<img itemtype="http://schema.skype.com/Emoji" src="https://x/e.png" alt="x">"#,
            r#"<img itemtype="http://schema.skype.com/CustomEmoji" src="https://x/custom.png" alt="party">"#,
            r#"<img src="https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/aWQ9/$value">"#,
        );
        let found = images(&record(html, "[]"));
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].width, found[0].height), (Some(300), Some(120)));
        assert_eq!((found[1].width, found[1].height), (Some(64), None));
        assert!(found[0].id.starts_with("0-"));
        assert!(found[1].id.starts_with("1-"));
    }

    #[test]
    fn teams_gateway_pictures_and_clips_all_show_and_the_clips_play() {
        let object = |id: &str, view: &str| {
            format!("https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/{id}/views/{view}")
        };
        let picture = |id: &str| {
            format!(
                r#"<p><img src="{}" itemscope="" itemtype="http://schema.skype.com/AMSImage" style="width:250px; height:250px"></p>"#,
                object(id, "imgo")
            )
        };
        let clip = |id: &str| {
            format!(
                r#"<p><video src="{}" itemscope="" itemtype="http://schema.skype.com/AMSVideo" data-duration="PT14S" style="width:540px; height:960px"></video></p>"#,
                object(id, "video")
            )
        };
        let html = [
            picture("0-weu-d1-p1"),
            picture("0-weu-d1-p2"),
            clip("0-weu-d1-c1"),
            clip("0-weu-d1-c2"),
            clip("0-weu-d1-c3"),
        ]
        .concat();
        let shown = [
            object("0-weu-d1-p1", "imgo"),
            object("0-weu-d1-p2", "imgo"),
            object("0-weu-d1-c1", "thumbnail"),
            object("0-weu-d1-c2", "thumbnail"),
            object("0-weu-d1-c3", "thumbnail"),
        ];

        let span_images: Vec<String> = html_to_spans(&html)
            .into_iter()
            .filter_map(|span| match span {
                Span::Image { hosted_content_url } => Some(hosted_content_url),
                _ => None,
            })
            .collect();
        assert_eq!(span_images, shown);

        let found = images(&record(&html, "[]"));
        let urls: Vec<&str> = found.iter().map(|image| image.url.as_str()).collect();
        assert_eq!(urls, shown);
        for clip in &found[2..] {
            assert_eq!((clip.width, clip.height), (Some(540), Some(960)));
        }
        let played: Vec<Option<String>> = found.iter().map(ImageRef::video_url).collect();
        assert_eq!(
            played,
            [
                None,
                None,
                Some(object("0-weu-d1-c1", "video")),
                Some(object("0-weu-d1-c2", "video")),
                Some(object("0-weu-d1-c3", "video")),
            ]
        );
    }

    #[test]
    fn two_giphy_gifs_get_different_image_ids_and_the_gif_kind() {
        let html = concat!(
            r#"<img src="https://media0.giphy.com/media/abc/giphy.gif" alt="  dancing cat ">"#,
            r#"<img src="https://media1.giphy.com/media/def/giphy.gif">"#,
            r#"<img src="https://statics.teams.cdn.office.net/evergreen-assets/stickerassets/a/b.gif">"#,
            r#"<img src="https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/aWQ9/$value">"#,
        );
        let found = images(&record(html, "[]"));
        let ids: std::collections::HashSet<&str> =
            found.iter().map(|image| image.id.as_str()).collect();
        assert_eq!(ids.len(), 4);
        assert_eq!(found[0].id, images(&record(html, "[]"))[0].id);
        assert_eq!(found[0].alt.as_deref(), Some("dancing cat"));
        assert_eq!(found[1].alt, None);
        let kinds: Vec<ImageKind> = found.iter().map(ImageRef::kind).collect();
        assert_eq!(
            kinds,
            [
                ImageKind::Gif,
                ImageKind::Gif,
                ImageKind::Sticker,
                ImageKind::Inline
            ]
        );
    }

    #[test]
    fn readable_text_keeps_lines_lists_code_and_mentions_and_drops_the_reply_quote() {
        let html = concat!(
            r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="Q0"><strong itemprop="mri">Bob</strong><p itemprop="preview">old words</p></blockquote>"#,
            r#"<p>Hi <at id="0">Ada</at></p><ul><li>one</li><li>two</li></ul><pre>let x = 1;</pre><p>last</p>"#,
        );
        let json = r#"[{"user_id":"U1","name":"Ada","id":0,"target_id":"U1"}]"#;
        let text = readable_text(&with_mentions(html, json));
        assert!(!text.contains("old words"), "{text}");
        assert!(!text.contains("Bob"), "{text}");
        assert!(text.starts_with("Hi @Ada\n"), "{text}");
        assert!(text.contains("- one\n- two\n"), "{text}");
        assert!(text.contains("let x = 1;\n"), "{text}");
        assert!(text.ends_with("last"), "{text}");
    }

    #[test]
    fn a_quote_keeps_its_lines_and_shows_when_the_quoted_message_was_sent() {
        let html = quote_html(&QuoteInfo {
            message_id: "1760517360000".to_owned(),
            preview: "first link\nsecond link".to_owned(),
            sender_name: Some("Ada".to_owned()),
        });
        assert!(html.contains("first link<br>second link"), "{html}");
        assert!(
            html.contains(r#"<span itemprop="time" itemid="1760517360000"></span>"#),
            "{html}"
        );
        let without_time = quote_html(&QuoteInfo {
            message_id: "Q9".to_owned(),
            preview: "text".to_owned(),
            sender_name: None,
        });
        assert!(
            !without_time.contains("itemprop=\"time\""),
            "{without_time}"
        );
    }

    #[test]
    fn a_reply_blockquote_in_the_body_becomes_the_quote() {
        let html = format!(
            "{}<p>answer</p>",
            quote_html(&QuoteInfo {
                message_id: "Q9".to_owned(),
                preview: "a < b".to_owned(),
                sender_name: Some("Ada".to_owned()),
            })
        );
        let stored = record(&html, "[]");
        assert_eq!(
            message_quote(&stored),
            Some(QuoteInfo {
                message_id: "Q9".to_owned(),
                preview: "a < b".to_owned(),
                sender_name: Some("Ada".to_owned()),
            })
        );
        assert_eq!(readable_text(&stored), "answer");
        assert_eq!(message_quote(&record("<p>plain</p>", "[]")), None);
    }

    #[test]
    fn a_reply_blockquote_nested_in_a_normal_blockquote_is_not_the_quote() {
        let html = format!(
            "<blockquote>{}</blockquote><p>answer</p>",
            quote_html(&QuoteInfo {
                message_id: "Q9".to_owned(),
                preview: "inner".to_owned(),
                sender_name: None,
            })
        );
        assert_eq!(message_quote(&record(&html, "[]")), None);
    }

    #[test]
    fn readable_text_drops_the_stored_quote_and_card_text() {
        let json = r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"id":"Q1","quote":{"message_id":"Q1","preview":"quoted","sender_name":"Ada"}}]"#;
        let stored = record("<attachment id=\"Q1\"></attachment><p>answer</p>", json);
        assert_eq!(readable_text(&stored), "answer");
    }

    #[test]
    fn reactions_group_by_base_emoji_and_merge_skin_tones() {
        let mut stored = record("", "[]");
        stored.reactions_json = r#"[
            {"reaction_type":"like","user_id":"a"},
            {"reaction_type":"\ud83d\udc4d\ud83c\udffd","user_id":"me"},
            {"reaction_type":"\ud83d\udc4d","user_id":"b"},
            {"reaction_type":"heart","user_id":"a"},
            {"reaction_type":"\u2764\ufe0f","user_id":"c"}
        ]"#
        .to_owned();
        let summaries = reaction_summaries(&stored, Some("me"));
        assert_eq!(
            summaries,
            vec![
                ReactionSummary {
                    emoji: "\u{1F44D}".to_owned(),
                    count: 3,
                    mine: true
                },
                ReactionSummary {
                    emoji: "\u{2764}".to_owned(),
                    count: 2,
                    mine: false
                },
            ]
        );
        assert!(
            reaction_summaries(&stored, None)
                .iter()
                .all(|summary| !summary.mine)
        );
    }

    #[test]
    fn the_shortcut_knows_every_tag_that_holds_media() {
        for html in ["<img src=a>", "x<IMG/>", "<image src=a>", "<Video src=a>"] {
            assert!(has_media_tag(html), "{html}");
        }
        assert!(!has_media_tag("<p>an <b>image</b></p>"));
        assert!(!has_media_tag("<img"));
    }

    #[test]
    fn deleted_messages_have_no_images() {
        let mut deleted = record(r#"<img src="https://x/y">"#, "[]");
        deleted.deleted = true;
        assert!(images(&deleted).is_empty());
    }

    #[test]
    fn repeated_edits_keep_only_the_reply_and_the_attached_picture() {
        let quote = r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"><p itemprop="preview">it's hello</p></blockquote>"#;
        let mut message = record(
            &format!("{quote}<blockquote>old text</blockquote><img src=\"mine\">"),
            "[]",
        );
        for text in ["after", "again"] {
            message.body_html = edit_preserved(&message).wrap_body_html(text);
            assert_eq!(message.body_html.matches("<blockquote").count(), 1);
            assert_eq!(message_quote(&message).unwrap().preview, "it's hello");
            assert!(
                message
                    .body_html
                    .ends_with(&format!("</blockquote>{text}<p><img src=\"mine\"></p>"))
            );
        }
    }

    #[test]
    fn editing_does_not_copy_the_quoted_picture_into_the_answer() {
        let original = record(
            r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="42"><p itemprop="preview"><img src="quoted"></p></blockquote><p><img src="mine"></p>"#,
            "[]",
        );
        assert_eq!(
            edit_preserved(&original).with_media(""),
            r#"<p><img src="mine"></p>"#
        );
    }

    #[test]
    fn edits_keep_images_and_match_files_to_their_attachment_tags() {
        let html = "<p>text</p><p><img src=\"https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/9/$value\"></p><attachment id=\"G1\"></attachment>";
        let attachments = r#"[{"content_type":"reference","name":"a.pdf","url":"https://x/a.pdf","text":null,"id":"G1"}]"#;
        let preserved = edit_preserved(&record(html, attachments));
        assert!(
            preserved
                .with_media("")
                .starts_with("<p><img src=\"https://graph.microsoft.com/")
        );
        assert!(!preserved.with_media("").contains("text"));
        assert_eq!(preserved.files.len(), 1);
        assert_eq!(preserved.files[0].attachment_id, "G1");
        assert_eq!(preserved.files[0].content_url, "https://x/a.pdf");
        assert_eq!(preserved.files[0].name, "a.pdf");
        assert!(preserved.kept.is_empty());
    }

    #[test]
    fn edits_keep_an_inline_reply_quote_and_ignore_a_plain_blockquote() {
        let quote = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="170" onclick="evil()"><strong itemprop="mri" itemid="8:orgid:bob">Bob Sample</strong><span itemprop="time" itemid="1700000000000">12:01</span><p itemprop="preview">original</p><script>alert(1)</script><img src="https://eu-api.asm.skype.com/v1/objects/0-p/views/imgo"></blockquote>"#;
        let preserved = edit_preserved(&record(&format!("{quote}<p>answer</p>"), "[]"));
        assert!(preserved.quote_html.starts_with("<blockquote"));
        assert!(preserved.quote_html.contains(r#"itemid="170""#));
        assert!(preserved.quote_html.contains("Bob Sample"));
        assert!(
            preserved
                .quote_html
                .contains(r#"itemprop="mri" itemid="8:orgid:bob""#)
        );
        assert!(
            preserved
                .quote_html
                .contains(r#"<span itemprop="time" itemid="1700000000000"></span>"#)
        );
        assert!(preserved.quote_html.contains("original"));
        assert!(!preserved.quote_html.contains("answer"));
        assert!(!preserved.quote_html.contains("onclick"));
        assert!(!preserved.quote_html.contains("script"));
        assert!(!preserved.quote_html.contains("<img"));
        assert!(preserved.with_media("").is_empty());

        let plain = edit_preserved(&record("<blockquote>markdown quote</blockquote>", "[]"));
        assert!(plain.quote_html.is_empty());
        let lookalike = edit_preserved(&record(
            r#"<blockquote itemtype="http://evil.test/schema.skype.com/Reply" itemid="1"><p itemprop="preview">x</p></blockquote>"#,
            "[]",
        ));
        assert!(lookalike.quote_html.is_empty());
    }

    #[test]
    fn edits_keep_video_clips_in_the_message_body() {
        let clip = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-clip/views/video";
        let html = format!(
            r#"<p>caption</p><p><video src="{clip}" itemscope="" itemtype="http://schema.skype.com/AMSVideo" data-duration="PT14S" style="width:540px; height:960px"></video></p>"#
        );
        let preserved = edit_preserved(&record(&html, "[]"));
        assert!(preserved.with_media("").contains("<video"));
        assert!(preserved.with_media("").contains(clip));
        assert!(preserved.with_media("").contains("AMSVideo"));
        assert!(
            preserved
                .with_media("")
                .contains(r#"data-duration="PT14S""#)
        );
        assert!(!preserved.with_media("").contains("caption"));
        let mut message = record(&html, "[]");
        for text in ["<p>after</p>", "<p>again</p>"] {
            message.body_html = edit_preserved(&message).wrap_body_html(text);
            assert!(message.body_html.starts_with(text));
            assert_eq!(message.body_html.matches("<video").count(), 1);
            assert_eq!(message.body_html.matches(clip).count(), 1);
        }
        let empty = edit_preserved(&record("<p><video></video></p>", "[]"));
        assert!(empty.with_media("").is_empty());

        let self_closed = format!(r#"<p>before</p><p><video src="{clip}"/></p><p>after</p>"#);
        let preserved = edit_preserved(&record(&self_closed, "[]"));
        assert_eq!(preserved.with_media("").matches("<video").count(), 1);
        assert!(preserved.with_media("").contains(clip));
        assert!(!preserved.with_media("").contains("after"));

        let nested = format!(
            r#"<video src="{clip}"><img src="https://eu-api.asm.skype.com/v1/objects/0-p/views/imgo"></video>"#
        );
        let preserved = edit_preserved(&record(&nested, "[]"));
        assert_eq!(preserved.with_media("").matches("<video").count(), 1);
        assert!(!preserved.with_media("").contains("<img"));

        let handler = format!(r#"<video src="{clip}" onerror="alert(1)"></video>"#);
        let preserved = edit_preserved(&record(&handler, "[]"));
        assert!(preserved.with_media("").contains("<video"));
        assert!(!preserved.with_media("").contains("onerror"));
        assert!(!preserved.with_media("").contains("alert(1)"));

        let bad_scheme = edit_preserved(&record(
            r#"<video src="javascript:alert(1)"></video>"#,
            "[]",
        ));
        assert!(bad_scheme.with_media("").is_empty());

        let padded = format!(r#"<video src="  {clip}  "></video>"#);
        let preserved = edit_preserved(&record(&padded, "[]"));
        assert!(
            preserved
                .with_media("")
                .contains(&format!(r#"src="{clip}""#))
        );

        let fallback =
            r#"<video><img src="https://eu-api.asm.skype.com/v1/objects/0-p/views/imgo"></video>"#;
        let preserved = edit_preserved(&record(fallback, "[]"));
        assert!(preserved.with_media("").contains("<img"));
        assert!(!preserved.with_media("").contains("<video"));

        let two = format!(r#"<video src="{clip}"></video><video src="{clip}?b"></video>"#);
        let preserved = edit_preserved(&record(&two, "[]"));
        assert_eq!(preserved.with_media("").matches("<video").count(), 2);
        assert!(
            preserved.with_media("").find(clip).unwrap()
                < preserved.with_media("").find("?b").unwrap()
        );
    }

    const QUOTED_HTML: &str =
        "<attachment id=\"Q1\"></attachment><p>answer</p><attachment id=\"F1\"></attachment>";

    #[test]
    fn optimistic_edit_keeps_file_forward_and_card_for_the_work_edit() {
        let mut message = record(
            r#"<attachment id="forward"></attachment><attachment id="card"></attachment>old<attachment id="file"></attachment>"#,
            r#"[
                {"content_type":"forwardedMessageReference","id":"forward","content":"{}"},
                {"content_type":"application/vnd.microsoft.card.adaptive","id":"card","content":"{}"},
                {"content_type":"reference","id":"file","name":"notes.pdf","url":"https://example.test/notes.pdf"}
            ]"#,
        );
        message.body_html = edit_preserved(&message).wrap_body_html("changed");
        let work = edit_preserved(&message);
        assert_eq!(work.files.len(), 1);
        assert_eq!(work.files[0].attachment_id, "file");
        assert_eq!(work.kept.len(), 2);
        assert_eq!(work.kept[0].id, "forward");
        assert_eq!(work.kept[1].id, "card");
    }

    #[test]
    fn a_quoted_reply_keeps_its_quote_and_pairs_the_file_by_id() {
        let attachments = r#"[
            {"content_type":"messageReference","name":null,"url":null,"text":null,"id":"Q1","content":"{\"messageId\":\"Q1\",\"messagePreview\":\"hi\"}","quote":{"message_id":"Q1","preview":"hi","sender_name":null}},
            {"content_type":"reference","name":"a.pdf","url":"https://x/a.pdf","text":null,"id":"F1"}
        ]"#;
        let preserved = edit_preserved(&record(QUOTED_HTML, attachments));
        let mut message = record(
            &format!(
                r#"<blockquote itemtype="http://schema.skype.com/Reply" itemid="Q1">hi</blockquote>{QUOTED_HTML}"#
            ),
            attachments,
        );
        for text in ["after", "again"] {
            message.body_html = edit_preserved(&message).wrap_body_html(&format!("<p>{text}</p>"));
            assert_eq!(message.body_html, QUOTED_HTML.replace("answer", text));
            assert_eq!(
                with_inline_quotes(&message, &|_| None)
                    .matches("<blockquote")
                    .count(),
                1
            );
        }
        assert_eq!(preserved.files.len(), 1);
        assert_eq!(preserved.files[0].attachment_id, "F1");
        assert_eq!(preserved.kept.len(), 1);
        assert_eq!(preserved.kept[0].id, "Q1");
        assert_eq!(
            preserved.kept[0].content_type.as_deref(),
            Some("messageReference")
        );
        assert!(
            preserved.kept[0]
                .content
                .as_deref()
                .unwrap()
                .contains("messagePreview")
        );
    }

    #[test]
    fn records_cached_before_content_was_stored_leave_the_quote_out() {
        let attachments = r#"[
            {"content_type":"messageReference","name":null,"url":null,"text":null,"quote":{"message_id":"Q1","preview":"hi","sender_name":"Bob Sample"}},
            {"content_type":"reference","name":"a.pdf","url":"https://x/a.pdf","text":null}
        ]"#;
        let mut message = record(QUOTED_HTML, attachments);
        let preserved = edit_preserved(&message);
        assert_eq!(preserved.files[0].attachment_id, "F1");
        assert!(preserved.kept.is_empty());
        assert!(preserved.quote_html.contains(r#"itemid="Q1""#));
        assert!(preserved.quote_html.contains("Bob Sample"));
        let (wire_html, quoted) =
            crate::chatsvc_kept_html(&preserved.kept, &preserved.quote_html, "8:live:");
        assert!(wire_html.contains(r#"itemid="Q1""#));
        assert!(quoted.unwrap().contains(r#""messageId":"Q1""#));
        message.body_html = preserved.wrap_body_html("<p>edited</p>");
        assert_eq!(
            with_inline_quotes(&message, &|_| None)
                .matches("<blockquote")
                .count(),
            1
        );
    }

    #[test]
    fn editing_a_tagless_message_reference_still_keeps_its_quote_once() {
        let attachments = r#"[{"content_type":"messageReference","id":"1700000001000","content":"{\"messageId\":\"1700000001000\",\"messagePreview\":\"original\",\"messageSender\":{\"user\":{\"id\":\"8:orgid:ada\",\"displayName\":\"Ada\"}}}","quote":{"message_id":"1700000001000","preview":"original","sender_name":"Ada"}}]"#;
        let mut message = record("<p>answer</p>", attachments);
        let preserved = edit_preserved(&message);
        assert_eq!(preserved.kept.len(), 1);
        assert_eq!(preserved.kept[0].id, "1700000001000");
        let (wire_html, quoted) =
            crate::chatsvc_kept_html(&preserved.kept, &preserved.quote_html, "8:orgid:");
        assert!(wire_html.contains(r#"itemid="1700000001000""#));
        assert!(quoted.unwrap().contains(r#""sender":"8:orgid:ada""#));
        message.body_html = preserved.wrap_body_html("<p>changed</p>");
        assert_eq!(
            with_inline_quotes(&message, &|_| None)
                .matches("<blockquote")
                .count(),
            1
        );
    }

    #[test]
    fn sharepoint_videos_and_images_get_a_graph_thumbnail() {
        let card = |name: &str, url: &str| FileCard {
            name: name.to_owned(),
            kind: FileKind::from_name(name),
            content_type: Some("reference".to_owned()),
            size: None,
            open_url: url.to_owned(),
        };
        let sharepoint = "https://contoso.sharepoint.com/personal/a/Documents/clip.mp4";
        let preview = card("clip.mp4", sharepoint).preview().unwrap();
        assert!(
            preview
                .url
                .starts_with("https://graph.microsoft.com/v1.0/shares/u!")
        );
        assert!(
            preview
                .url
                .ends_with("/driveItem/thumbnails/0/large/content")
        );
        assert!(card("shot.PNG", sharepoint).preview().is_some());
        assert!(card("plan.docx", sharepoint).preview().is_some());
        assert!(card("report.pdf", sharepoint).preview().is_some());
        assert_eq!(card("bundle.zip", sharepoint).preview(), None);
        assert_eq!(
            card("clip.mov", "https://example.com/clip.mov").preview(),
            None
        );
        let ams = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-example";
        let ams_preview = card("shot.png", ams).preview().unwrap();
        assert_eq!(
            ams_preview.url,
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-example/views/original"
        );
        assert_eq!(card("report.pdf", ams).preview(), None);
        let onedrive = "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/Documents/Microsoft%20Teams%20Chat%20Files/shot.png#itemid=11111111-2222-3333-4444-555555555555";
        let onedrive_preview = card("shot.png", onedrive).preview().unwrap();
        assert_eq!(
            onedrive_preview.url,
            "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/_layouts/15/download.aspx?UniqueId=11111111-2222-3333-4444-555555555555&Translate=false&ApiVersion=2.0"
        );
        assert_eq!(card("report.pdf", onedrive).preview(), None);
    }

    #[test]
    fn file_kind_follows_the_extension_then_the_content_type() {
        let kind = |name: Option<&str>, content_type: &str| {
            AttachmentInfo {
                content_type: Some(content_type.to_owned()),
                name: name.map(str::to_owned),
                url: None,
                text: None,
                size: None,
                quote: None,
                id: None,
                content: None,
                unavailable: false,
                teams_app_id: None,
            }
            .file_kind()
        };
        assert_eq!(kind(Some("Plan.DOCX"), "reference"), FileKind::Word);
        assert_eq!(kind(Some("a.xlsx"), "reference"), FileKind::Excel);
        assert_eq!(kind(Some("a.pptx"), "reference"), FileKind::PowerPoint);
        assert_eq!(kind(Some("a.pdf"), "reference"), FileKind::Pdf);
        assert_eq!(kind(Some("a.PNG"), "reference"), FileKind::Image);
        assert_eq!(kind(Some("a.zip"), "reference"), FileKind::Archive);
        assert_eq!(kind(Some("a.bin"), "reference"), FileKind::Other);
        assert_eq!(kind(None, "image/png"), FileKind::Image);
        assert_eq!(kind(Some("noextension"), "reference"), FileKind::Other);
    }

    #[test]
    fn files_expose_name_kind_and_open_url() {
        let json = r#"[{"content_type":"reference","name":"Plan.docx","url":"https://x/Plan.docx","text":null},{"content_type":"messageReference","name":null,"url":null,"text":null}]"#;
        let found = files(&record("", json));
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].name.as_str(), found[0].kind),
            ("Plan.docx", FileKind::Word)
        );
        assert_eq!(found[0].open_url, "https://x/Plan.docx");
        assert_eq!(found[0].size, None);
    }

    #[test]
    fn a_loop_component_opens_its_component_url() {
        let json = r#"[{"content_type":"application/vnd.microsoft.card.fluidEmbedCard","name":null,"url":null,"text":null,"id":"placeholder","content":"{\"componentUrl\":\"https://x/loop.fluid\",\"sourceType\":\"Compose\"}"}]"#;
        let found = files(&record("", json));
        assert_eq!(found.len(), 1);
        assert_eq!(
            (
                found[0].name.as_str(),
                found[0].kind,
                found[0].open_url.as_str()
            ),
            ("Loop component", FileKind::Loop, "https://x/loop.fluid")
        );
    }

    #[test]
    fn copy_text_flattens_markup_and_keeps_mentions_and_lines() {
        let html = r#"<p>Hi <at id="0">Ada</at>, <b>look</b></p><p>second <a href="https://x">link</a></p>"#;
        let text = copy_text(&record(html, "[]"));
        assert!(text.starts_with("Hi @Ada, look"), "{text}");
        assert!(text.contains("second link"), "{text}");
        assert!(text.contains('\n'));
    }

    #[test]
    fn an_attachment_listed_twice_shows_once() {
        let card = r#"{"content_type":"application/vnd.microsoft.card.adaptive","name":null,"url":null,"text":"Jira","id":"app-preview-card-1"}"#;
        let file = r#"{"content_type":"reference","name":"a.pdf","url":"u","text":null}"#;
        let parsed = attachments(&record("", &format!("[{card},{card},{file},{file}]")));
        assert_eq!(parsed.len(), 3);
    }

    #[test]
    fn old_cached_attachments_still_parse() {
        let parsed = attachments(&record(
            "",
            r#"[{"content_type":"reference","name":"a.pdf","url":"u","text":null}]"#,
        ));
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].is_file());
        assert_eq!(parsed[0].size, None);
    }

    #[test]
    fn quote_references_are_extracted_from_the_message_reference_attachment() {
        let attachment = graph::Attachment {
            id: Some("1".to_owned()),
            content_type: Some("messageReference".to_owned()),
            content_url: None,
            name: None,
            teams_app_id: None,
            content: Some(
                r#"{"messageId":"1728","messagePreview":"Hello","messageSender":{"user":{"displayName":"Adele"}}}"#.to_owned(),
            ),
        };
        let info = crate::mapping::attachment_info(&attachment);
        assert_eq!(
            info.quote,
            Some(QuoteInfo {
                message_id: "1728".to_owned(),
                preview: "Hello".to_owned(),
                sender_name: Some("Adele".to_owned())
            })
        );
        let stored = record("", &serde_json::to_string(&[info]).unwrap());
        assert_eq!(quotes(&stored).len(), 1);
    }

    #[test]
    fn a_message_reference_renders_as_a_reply_quote_where_its_tag_sits() {
        let json = r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"id":"Q1","quote":{"message_id":"Q1","preview":"a < b","sender_name":"Ada"}}]"#;
        let stored = record(
            "<p></p><attachment id=\"Q1\"></attachment>\ntest<p></p>",
            json,
        );
        let spans = message_spans(&stored);
        let Some(Span::Quote { children, .. }) = spans.first() else {
            panic!("expected a reply quote first, got {spans:?}");
        };
        let mut quoted = String::new();
        push_plain(&mut quoted, children);
        assert!(quoted.contains("Ada"));
        assert!(quoted.contains("a < b"));
        let mut own = String::new();
        push_plain(&mut own, &spans[1..]);
        assert_eq!(own.trim(), "test");
    }

    #[test]
    fn a_message_reference_without_its_tag_still_shows_the_quote() {
        let json = r#"[{"content_type":"messageReference","name":null,"url":null,"text":null,"quote":{"message_id":"Q1","preview":"hi","sender_name":null}}]"#;
        let spans = message_spans(&record("<p>answer</p>", json));
        assert!(matches!(spans.first(), Some(Span::Quote { .. })));
    }

    fn with_mentions(body_html: &str, mentions_json: &str) -> MessageRecord {
        let mut stored = record(body_html, "[]");
        stored.mentions_json = mentions_json.to_owned();
        stored
    }

    fn mention_names(spans: &[Span]) -> Vec<&str> {
        spans
            .iter()
            .filter_map(|span| match span {
                Span::Mention { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn user_mentions_link_to_their_profile_and_groups_do_not() {
        let json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":null,"name":"Team","id":1,"target_id":"T1"}
        ]"#;
        let html = r#"<at id="0">Ada</at> <at id="1">Team</at>"#;
        let ids: Vec<Option<String>> = linked_message_spans(&with_mentions(html, json))
            .into_iter()
            .filter_map(|span| match span {
                Span::Mention { id, .. } => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            vec![Some("teams-profile:U1".to_owned()), Some("1".to_owned())]
        );
    }

    #[test]
    fn a_tag_mention_split_per_word_merges_into_one() {
        let json = r#"[
            {"user_id":null,"name":"Tip","id":0,"target_id":"T1"},
            {"user_id":null,"name":"of","id":1,"target_id":"T1"},
            {"user_id":null,"name":"the","id":2,"target_id":"T1"},
            {"user_id":null,"name":"day","id":3,"target_id":"T1"}
        ]"#;
        let html = r#"<p>Hey <at id="0">Tip</at> <at id="1">of</at> <at id="2">the</at> <at id="3">day</at>!</p>"#;
        let spans = message_spans(&with_mentions(html, json));
        assert_eq!(mention_names(&spans), vec!["Tip of the day"]);
        assert_eq!(
            copy_text(&with_mentions(html, json)),
            "Hey @Tip of the day!"
        );
    }

    #[test]
    fn a_two_word_user_name_merges_but_different_users_stay_apart() {
        let json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":"U1","name":"Lovelace","id":1,"target_id":"U1"},
            {"user_id":"U2","name":"Bob","id":2,"target_id":"U2"}
        ]"#;
        let html = r#"<at id="0">Ada</at> <at id="1">Lovelace</at> <at id="2">Bob</at>"#;
        let spans = message_spans(&with_mentions(html, json));
        assert_eq!(mention_names(&spans), vec!["Ada Lovelace", "Bob"]);
    }

    #[test]
    fn different_users_next_to_each_other_stay_two_mentions() {
        let json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":"U2","name":"Bob","id":1,"target_id":"U2"}
        ]"#;
        let html = r#"<at id="0">Ada</at> <at id="1">Bob</at>"#;
        let spans = message_spans(&with_mentions(html, json));
        assert_eq!(mention_names(&spans), vec!["Ada", "Bob"]);
    }

    #[test]
    fn nested_split_mentions_merge() {
        let json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":"U1","name":"Lovelace","id":1,"target_id":"U1"}
        ]"#;
        let html = r#"<b><at id="0">Ada</at> <at id="1">Lovelace</at></b>"#;
        let spans = message_spans(&with_mentions(html, json));
        let [Span::Bold(children)] = spans.as_slice() else {
            panic!("bold expected: {spans:?}")
        };
        assert_eq!(mention_names(children), vec!["Ada Lovelace"]);
    }

    #[test]
    fn old_mention_json_without_ids_merges_users_by_position() {
        let json = r#"[{"user_id":"U1","name":"Ada"},{"user_id":"U1","name":"Lovelace"},{"user_id":null,"name":"Tip"},{"user_id":null,"name":"day"}]"#;
        let html = r#"<at id="0">Ada</at> <at id="1">Lovelace</at> <at id="2">Tip</at> <at id="3">day</at>"#;
        let stored = with_mentions(html, json);
        let parsed = mentions(&stored);
        assert_eq!(
            (parsed[1].id, parsed[1].target_id.as_deref()),
            (Some(1), Some("U1"))
        );
        assert_eq!(
            mention_names(&message_spans(&stored)),
            vec!["Ada Lovelace", "Tip", "day"]
        );
    }

    #[test]
    fn an_edit_keeps_a_bot_mention_but_not_a_group_mention() {
        let json = r#"[
            {"user_id":null,"name":"Wiki","id":0,"target_id":"bot-1"},
            {"user_id":null,"name":"Everyone","id":1,"target_id":"19:g@thread.v2","group":true}
        ]"#;
        let html = r#"<at id="0">Wiki</at> and <at id="1">Everyone</at>"#;
        assert_eq!(
            editable_mention_inputs(&with_mentions(html, json)),
            vec![MentionInput::bot("bot-1", None, "Wiki")]
        );
    }

    #[test]
    fn edit_mentions_follow_the_merged_names() {
        let json = r#"[
            {"user_id":"U1","name":"Ada","id":0,"target_id":"U1"},
            {"user_id":"U1","name":"Lovelace","id":1,"target_id":"U1"},
            {"user_id":"U2","name":"Bob","id":2,"target_id":"U2"}
        ]"#;
        let html = r#"<at id="0">Ada</at> <at id="1">Lovelace</at> and <at id="2">Bob</at>"#;
        assert_eq!(
            editable_mention_inputs(&with_mentions(html, json)),
            vec![
                MentionInput::user("U1", "Ada Lovelace"),
                MentionInput::user("U2", "Bob"),
            ]
        );
    }

    #[test]
    fn edit_input_keeps_group_mentions() {
        let channel = MentionInfo {
            user_id: None,
            name: "General".into(),
            id: Some(0),
            target_id: Some("19:channel".into()),
            group: true,
            group_kind: Some(GroupMentionKind::Channel),
            shared_contact: false,
        };
        assert_eq!(
            channel.edit_input("General"),
            Some(MentionInput::channel("19:channel", "General"))
        );
        let everyone = MentionInfo {
            group_kind: Some(GroupMentionKind::Chat),
            target_id: Some("19:chat".into()),
            name: "Everyone".into(),
            ..channel.clone()
        };
        assert_eq!(
            everyone.edit_input("Everyone"),
            Some(MentionInput::everyone("19:chat", "Everyone"))
        );
        let team = MentionInfo {
            group_kind: Some(GroupMentionKind::Team),
            target_id: Some("team-1".into()),
            name: "Squad".into(),
            ..channel.clone()
        };
        assert_eq!(
            team.edit_input("Squad"),
            Some(MentionInput::team("team-1", "Squad"))
        );
        let tag = MentionInfo {
            group_kind: Some(GroupMentionKind::Tag),
            target_id: Some("tag-1".into()),
            name: "Design".into(),
            ..channel
        };
        assert_eq!(
            tag.edit_input("Design"),
            Some(MentionInput::tag("tag-1", "Design"))
        );
    }

    #[test]
    fn edit_input_keeps_a_bot_mention() {
        let bot = MentionInfo {
            user_id: None,
            name: "Wiki".into(),
            id: Some(0),
            target_id: Some("bot-1".into()),
            group: false,
            group_kind: None,
            shared_contact: false,
        };
        assert_eq!(
            bot.edit_input("Wiki"),
            Some(MentionInput::bot("bot-1", None, "Wiki"))
        );
    }
}

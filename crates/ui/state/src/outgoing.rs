use std::sync::Arc;

use chrono::{DateTime, Utc};
use gpui_kit::Image;
use serde::{Deserialize, Serialize};
use teams_core::{
    AnnouncementBanner, Draft, FileKind, FileReference, HostedImage, LinkPreview, MentionInput,
    MessageExtras, OBJECT_MARK, OutgoingCard, ShareRole, UploadedFile,
};

use store::MessageImportance;

use crate::remote_image::RemoteImage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    pub name: String,
    pub image: Arc<Image>,
    pub dimensions: Option<(u32, u32)>,
    /// What the picture shows, for people who cannot see it.
    pub alt: Option<String>,
}

/// One object in the text: uploaded bytes or a GIF or sticker the message links to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutgoingImage {
    Inline(InlineImage),
    Remote(RemoteImage),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingFile {
    pub name: String,
    pub size: u64,
    pub kind: FileKind,
    pub reference: FileReference,
    pub uploaded: Option<UploadedFile>,
    /// What the people of the chat may do with it. None when that is not up to this message.
    #[serde(default)]
    pub access: Option<ShareRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyPreview {
    pub message_id: String,
    pub author: String,
    pub excerpt: String,
}

/// How many messages one message can quote, as in Teams.
pub const MAX_REPLIES: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPreview {
    pub message_id: String,
    pub excerpt: String,
    pub scheduled: Option<DateTime<Utc>>,
    /// The edit shows the subject field of a channel post and saves its value.
    pub post: bool,
    pub kept: KeptAttachments,
}

/// What a sent message has beside its text when it is edited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptAttachments {
    /// The URLs of the pictures that went into the text. One that is gone from there is removed.
    pub placed: Vec<String>,
    pub files: bool,
    /// The ids of its files that the box shows as chips.
    pub shown_files: Vec<String>,
    /// Those of them that the user took out.
    pub removed_files: Vec<String>,
}

impl KeptAttachments {
    /// Whether the message still has a file of its own, so that it needs no text.
    pub fn keeps_files(&self) -> bool {
        self.files
            && (self.shown_files.is_empty() || self.removed_files.len() < self.shown_files.len())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outgoing {
    pub draft: Draft,
    pub subject: Option<String>,
    pub mentions: Vec<MentionInput>,
    /// The quoted messages, in the order they were added.
    pub replies: Vec<ReplyPreview>,
    pub edit: Option<EditPreview>,
    pub images: Vec<OutgoingImage>,
    pub files: Vec<OutgoingFile>,
    pub link_preview: Option<LinkPreview>,
    pub importance: MessageImportance,
    pub banner: Option<AnnouncementBanner>,
    /// A reply in a thread that goes to the chat as well.
    pub share_in_main: bool,
    /// Only the author and the moderators answer the post.
    pub limit_replies: bool,
    /// A new post goes to these channels as well.
    pub cross_post_channels: Vec<String>,
    /// What apps made for the message.
    pub cards: Vec<OutgoingCard>,
}

/// Teams shows a code block's language and Copy button only when a marker paragraph links to it.
/// The server adds the `x_` that Teams' own messages show on the marker's id.
fn link_code_blocks(html: &str) -> String {
    let mut linked = String::with_capacity(html.len());
    for (index, part) in html.split("<pre ").enumerate() {
        if index > 0 {
            // Derived from the body, so every html() of one message gives the same text.
            let id = code_block_id(html, index);
            linked.push_str(&format!(
                "<p itemtype=\"{}\" id=\"codeBlockEditor-{id}\">&nbsp;</p><pre itemid=\"codeBlockEditor-{id}\" ",
                teams_core::CODE_BLOCK_ITEMTYPE
            ));
        }
        linked.push_str(part);
    }
    linked
}

fn code_block_id(html: &str, index: usize) -> uuid::Uuid {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    (html, index).hash(&mut hasher);
    let high = hasher.finish();
    high.hash(&mut hasher);
    uuid::Uuid::from_u64_pair(high, hasher.finish())
}

/// Teams web: `maxMessageContentSize`, in bytes of the HTML.
const MAX_MESSAGE_CONTENT_BYTES: usize = 90_112;

impl Outgoing {
    /// The files the people of the chat may edit once the message is out.
    pub fn files_to_edit(&self) -> Vec<UploadedFile> {
        self.files
            .iter()
            .filter(|file| file.access == Some(ShareRole::Write))
            .filter_map(|file| file.uploaded.clone())
            .collect()
    }

    /// A message of text alone, formatted as the composer would.
    pub fn from_markdown(text: &str) -> Self {
        Self {
            draft: Draft::from_markdown(text),
            subject: None,
            mentions: Vec::new(),
            replies: Vec::new(),
            edit: None,
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: MessageImportance::default(),
            banner: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        }
    }

    /// Without list and quote markers, for previews.
    pub fn text(&self) -> String {
        self.draft.plain_text()
    }

    /// The body before mentions become `<at>` tags.
    pub fn html(&self) -> String {
        let mut html = String::new();
        let mut objects = self.images.iter();
        let mut uploaded = 0;
        for character in self.draft.to_html().chars() {
            if character != OBJECT_MARK {
                html.push(character);
                continue;
            }
            match objects.next() {
                Some(OutgoingImage::Inline(inline)) => {
                    uploaded += 1;
                    let alt = inline.alt.as_deref().map(teams_core::escape_html);
                    let alt = alt.map(|alt| format!(" alt=\"{alt}\"")).unwrap_or_default();
                    html.push_str(&format!(
                        "<img src=\"../hostedContents/{uploaded}/$value\"{alt}>"
                    ));
                }
                Some(OutgoingImage::Remote(remote)) => html.push_str(&remote.html()),
                None => {}
            }
        }
        link_code_blocks(&teams_core::emoticon_tags(
            &html,
            crate::emoticons::send_tag,
        ))
    }

    pub fn exceeds_message_size_limit(&self) -> bool {
        self.html().len() > MAX_MESSAGE_CONTENT_BYTES
    }

    pub fn has_attachments(&self) -> bool {
        !self.images.is_empty() || !self.files.is_empty() || !self.cards.is_empty()
    }

    pub fn extras(&self) -> MessageExtras {
        MessageExtras {
            importance: self.importance.stored(),
            kept: Vec::new(),
            images: self
                .images
                .iter()
                .filter_map(|outgoing| match outgoing {
                    OutgoingImage::Inline(inline) => Some(HostedImage {
                        content_type: inline.image.format.mime_type().to_owned(),
                        bytes: Arc::new(inline.image.bytes.clone()),
                    }),
                    OutgoingImage::Remote(_) => None,
                })
                .collect(),
            files: self
                .files
                .iter()
                .map(|file| file.reference.clone())
                .filter(|file| {
                    !(self.edit.as_ref())
                        .is_some_and(|edit| edit.kept.shown_files.contains(&file.attachment_id))
                })
                .collect(),
            removed_files: (self.edit.as_ref())
                .map(|edit| edit.kept.removed_files.clone())
                .unwrap_or_default(),
            new_file_count: 0,
            placed_pictures: (self.edit.as_ref())
                .map(|edit| {
                    // The local copy has an added GIF before Teams does.
                    let linked = self.images.iter().filter_map(|image| match image {
                        OutgoingImage::Remote(remote) => Some(remote.url.clone()),
                        OutgoingImage::Inline(_) => None,
                    });
                    edit.kept.placed.iter().cloned().chain(linked).collect()
                })
                .unwrap_or_default(),
            links_json: self.link_preview.as_ref().map(LinkPreview::links_json),
            cards: self.cards.clone(),
            share_in_main: self.share_in_main,
            limit_replies: self.limit_replies,
            cross_post_channels: self.cross_post_channels.clone(),
            client_message_id: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_code_block_gets_its_own_teams_marker() {
        let html = "<p>a</p><pre class=\"language-rs\"><code>x</code></pre><pre class=\"language-py\"><code>&lt;pre y</code></pre>";
        let linked = link_code_blocks(html);
        let ids: Vec<&str> = linked
            .split("itemid=\"codeBlockEditor-")
            .skip(1)
            .map(|rest| &rest[..36])
            .collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        for id in &ids {
            assert!(linked.contains(&format!(
                "<p itemtype=\"{}\" id=\"codeBlockEditor-{id}\">&nbsp;</p><pre itemid=\"codeBlockEditor-{id}\" class=",
                teams_core::CODE_BLOCK_ITEMTYPE
            )));
        }
        assert!(linked.contains("&lt;pre y"));
        assert_eq!(link_code_blocks(html), linked);
        assert_eq!(link_code_blocks("<p>no code</p>"), "<p>no code</p>");
    }

    fn empty_outgoing(draft: Draft) -> Outgoing {
        Outgoing {
            draft,
            subject: None,
            mentions: Vec::new(),
            replies: Vec::new(),
            edit: None,
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: MessageImportance::Normal,
            banner: None,
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        }
    }

    #[test]
    fn message_size_limit_allows_up_to_90112_bytes_and_rejects_above() {
        let markup = empty_outgoing(Draft::from_markdown("a")).html().len() - 1;
        let exact = "a".repeat(MAX_MESSAGE_CONTENT_BYTES - markup);
        let at_limit = empty_outgoing(Draft::from_markdown(&exact));
        assert_eq!(at_limit.html().len(), MAX_MESSAGE_CONTENT_BYTES);
        assert!(!at_limit.exceeds_message_size_limit());

        let over = format!("{exact}b");
        let above_limit = empty_outgoing(Draft::from_markdown(&over));
        assert_eq!(above_limit.html().len(), MAX_MESSAGE_CONTENT_BYTES + 1);
        assert!(above_limit.exceeds_message_size_limit());
    }
}

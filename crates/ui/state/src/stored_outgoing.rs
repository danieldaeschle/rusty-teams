use std::sync::Arc;

use gpui_kit::{Image, ImageFormat};
use serde::{Deserialize, Serialize};
use store::{AttachmentImage, MessageImportance};
use teams_core::{AnnouncementBanner, Draft, DraftLine, LinkPreview, MentionInput, OutgoingCard};

use crate::outgoing::{InlineImage, Outgoing, OutgoingFile, OutgoingImage, ReplyPreview};
use crate::remote_image::{RemoteImage, RemoteKind};

const IMAGE_FORMATS: [ImageFormat; 9] = [
    ImageFormat::Png,
    ImageFormat::Jpeg,
    ImageFormat::Webp,
    ImageFormat::Gif,
    ImageFormat::Svg,
    ImageFormat::Bmp,
    ImageFormat::Tiff,
    ImageFormat::Ico,
    ImageFormat::Pnm,
];

#[derive(Serialize, Deserialize)]
enum StoredObject {
    Inline,
    Gif(StoredRemote),
    Sticker(StoredRemote),
    Clip {
        still: StoredRemote,
        video: String,
        seconds: u32,
    },
}

#[derive(Serialize, Deserialize)]
struct StoredRemote {
    url: String,
    title: String,
    width: u32,
    height: u32,
}

#[derive(Serialize, Deserialize)]
struct StoredPreview {
    url: String,
    title: Option<String>,
    description: Option<String>,
    image_url: Option<String>,
    image_width: Option<u32>,
    image_height: Option<u32>,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    lines: Vec<DraftLine>,
    #[serde(default)]
    subject: Option<String>,
    mentions: Vec<MentionInput>,
    reply: Option<ReplyPreview>,
    /// The quotes after the first one, apart so that older versions still read `reply`.
    #[serde(default)]
    more_replies: Vec<ReplyPreview>,
    files: Vec<OutgoingFile>,
    objects: Vec<StoredObject>,
    /// One for each `Inline` object, apart so that older versions still read `objects`.
    #[serde(default)]
    alts: Vec<Option<String>>,
    preview: Option<StoredPreview>,
    #[serde(default)]
    importance: Option<String>,
    #[serde(default)]
    banner: Option<String>,
    #[serde(default)]
    share_in_main: bool,
    #[serde(default)]
    limit_replies: bool,
    #[serde(default)]
    cross_post_channels: Vec<String>,
    #[serde(default)]
    cards: Vec<OutgoingCard>,
}

pub struct StoredOutgoing {
    pub payload: String,
    pub images: Vec<AttachmentImage>,
}

pub fn encode(outgoing: &Outgoing) -> Option<StoredOutgoing> {
    let images = inline_images(outgoing).map(|inline| AttachmentImage {
        name: inline.name.clone(),
        format: inline.image.format.mime_type().to_owned(),
        bytes: inline.image.bytes.clone(),
        width: inline.dimensions.map(|(width, _)| width),
        height: inline.dimensions.map(|(_, height)| height),
    });
    Some(StoredOutgoing {
        payload: encode_payload(outgoing)?,
        images: images.collect(),
    })
}

pub fn inline_images(outgoing: &Outgoing) -> impl Iterator<Item = &InlineImage> {
    outgoing.images.iter().filter_map(|image| match image {
        OutgoingImage::Inline(inline) => Some(inline),
        OutgoingImage::Remote(_) => None,
    })
}

fn stored_object(image: &OutgoingImage) -> StoredObject {
    let OutgoingImage::Remote(remote) = image else {
        return StoredObject::Inline;
    };
    let stored = StoredRemote {
        url: remote.url.clone(),
        title: remote.title.clone(),
        width: remote.width,
        height: remote.height,
    };
    match &remote.kind {
        RemoteKind::Gif => StoredObject::Gif(stored),
        RemoteKind::Clip { video, seconds } => StoredObject::Clip {
            still: stored,
            video: video.clone(),
            seconds: *seconds,
        },
        // An edit is not stored; its picture would stay a link.
        RemoteKind::Sticker | RemoteKind::Sent(_) => StoredObject::Sticker(stored),
    }
}

/// Everything but the bytes of the pictures.
pub fn encode_payload(outgoing: &Outgoing) -> Option<String> {
    serde_json::to_string(&Payload {
        lines: outgoing.draft.to_lines(),
        subject: outgoing.subject.clone(),
        mentions: outgoing.mentions.clone(),
        reply: outgoing.replies.first().cloned(),
        more_replies: outgoing.replies.iter().skip(1).cloned().collect(),
        files: outgoing.files.clone(),
        objects: outgoing.images.iter().map(stored_object).collect(),
        alts: inline_images(outgoing)
            .map(|inline| inline.alt.clone())
            .collect(),
        preview: outgoing.link_preview.as_ref().map(|preview| StoredPreview {
            url: preview.url.clone(),
            title: preview.title.clone(),
            description: preview.description.clone(),
            image_url: preview.image_url.clone(),
            image_width: preview.image_width,
            image_height: preview.image_height,
        }),
        importance: outgoing.importance.stored().map(str::to_owned),
        banner: outgoing.banner.as_ref().map(AnnouncementBanner::content),
        share_in_main: outgoing.share_in_main,
        limit_replies: outgoing.limit_replies,
        cross_post_channels: outgoing.cross_post_channels.clone(),
        cards: outgoing.cards.clone(),
    })
    .ok()
}

fn inline_image(stored: &AttachmentImage, alt: Option<String>) -> Option<OutgoingImage> {
    let format = IMAGE_FORMATS
        .into_iter()
        .find(|format| format.mime_type() == stored.format)?;
    Some(OutgoingImage::Inline(InlineImage {
        name: stored.name.clone(),
        image: Arc::new(Image::from_bytes(format, stored.bytes.clone())),
        dimensions: stored.width.zip(stored.height),
        alt,
    }))
}

fn remote_image(kind: RemoteKind, stored: StoredRemote) -> OutgoingImage {
    OutgoingImage::Remote(RemoteImage {
        kind,
        url: stored.url,
        title: stored.title,
        width: stored.width,
        height: stored.height,
    })
}

pub fn decode(payload: &str, images: &[AttachmentImage]) -> Option<Outgoing> {
    let Payload {
        lines,
        subject,
        mentions,
        reply,
        more_replies,
        files,
        objects,
        alts,
        preview,
        importance,
        banner,
        share_in_main,
        limit_replies,
        cross_post_channels,
        cards,
    } = serde_json::from_str(payload).ok()?;
    let mut inline = images.iter();
    let mut alts = alts.into_iter();
    let images = objects
        .into_iter()
        .filter_map(|object| match object {
            StoredObject::Inline => {
                let alt = alts.next().flatten();
                inline.next().and_then(|image| inline_image(image, alt))
            }
            StoredObject::Gif(stored) => Some(remote_image(RemoteKind::Gif, stored)),
            StoredObject::Sticker(stored) => Some(remote_image(RemoteKind::Sticker, stored)),
            StoredObject::Clip {
                still,
                video,
                seconds,
            } => Some(remote_image(RemoteKind::Clip { video, seconds }, still)),
        })
        .collect();
    Some(Outgoing {
        draft: Draft::from_lines(&lines),
        subject,
        mentions,
        replies: reply.into_iter().chain(more_replies).collect(),
        edit: None,
        images,
        files,
        link_preview: preview.map(|preview| LinkPreview {
            url: preview.url,
            title: preview.title,
            description: preview.description,
            image_url: preview.image_url,
            image_width: preview.image_width,
            image_height: preview.image_height,
        }),
        importance: MessageImportance::from_stored(importance.as_deref()),
        banner: banner.as_deref().and_then(AnnouncementBanner::parse),
        share_in_main,
        limit_replies,
        cross_post_channels,
        cards,
    })
}

#[cfg(test)]
mod tests {
    use teams_core::{FileKind, FileReference, MarkKind};

    use super::*;

    fn outgoing() -> Outgoing {
        let mut draft = Draft::plain("hi @Ada Lovelace \u{FFFC}\nsecond");
        draft.toggle(0..2, MarkKind::Bold);
        draft.take_edits();
        Outgoing {
            draft,
            subject: Some("Release plan".to_owned()),
            mentions: vec![MentionInput::user("user-1", "Ada Lovelace")],
            replies: ["message-1", "message-2"]
                .map(|id| ReplyPreview {
                    message_id: id.to_owned(),
                    author: "Grace".to_owned(),
                    excerpt: "earlier".to_owned(),
                })
                .to_vec(),
            edit: None,
            images: vec![
                OutgoingImage::Inline(InlineImage {
                    name: "shot.png".to_owned(),
                    image: Arc::new(Image::from_bytes(ImageFormat::Png, vec![1, 2, 3])),
                    dimensions: Some((40, 30)),
                    alt: Some("A \"red\" van".to_owned()),
                }),
                OutgoingImage::Remote(RemoteImage {
                    kind: RemoteKind::Gif,
                    url: "https://example.test/a.gif".to_owned(),
                    title: "wave".to_owned(),
                    width: 100,
                    height: 80,
                }),
            ],
            files: vec![OutgoingFile {
                name: "plan.pdf".to_owned(),
                size: 12,
                kind: FileKind::Pdf,
                reference: FileReference {
                    attachment_id: "attachment-1".to_owned(),
                    content_url: "https://example.test/plan.pdf".to_owned(),
                    name: "plan.pdf".to_owned(),
                },
                uploaded: None,
                access: Some(teams_core::ShareRole::Write),
            }],
            link_preview: Some(LinkPreview {
                url: "https://a.example".to_owned(),
                title: Some("A".to_owned()),
                description: None,
                image_url: None,
                image_width: None,
                image_height: None,
            }),
            importance: Default::default(),
            banner: Some(AnnouncementBanner {
                title: "Ship it".to_owned(),
                background: teams_core::BannerBackground::Color("rose".to_owned()),
            }),
            share_in_main: false,
            limit_replies: true,
            cross_post_channels: vec!["19:other@thread.tacv2".into()],
            cards: Vec::new(),
        }
    }

    #[test]
    fn an_announcement_stays_out_of_the_graph_body() {
        let extras = outgoing().extras();
        assert!(extras.kept.is_empty());
        assert_eq!(extras.kept_html(), "");
    }

    #[test]
    fn an_outgoing_message_round_trips_with_formatting_mention_and_image() {
        let original = outgoing();
        let stored = encode(&original).unwrap();
        let restored = decode(&stored.payload, &stored.images).unwrap();
        assert_eq!(restored.draft.text(), original.draft.text());
        assert_eq!(restored.draft.to_html(), original.draft.to_html());
        assert!(restored.draft.to_html().contains("<b>"));
        assert_eq!(restored.subject, original.subject);
        assert!(restored.limit_replies);
        assert_eq!(restored.cross_post_channels, ["19:other@thread.tacv2"]);
        assert_eq!(restored.mentions, original.mentions);
        assert_eq!(restored.replies, original.replies);
        assert_eq!(restored.images, original.images);
        assert_eq!(restored.files, original.files);
        assert_eq!(restored.link_preview, original.link_preview);
        assert_eq!(restored.edit, None);
    }

    #[test]
    fn the_importance_survives_the_outbox_and_old_payloads_stay_standard() {
        let original = Outgoing {
            importance: MessageImportance::Urgent,
            ..outgoing()
        };
        let stored = encode(&original).unwrap();
        let decoded = decode(&stored.payload, &stored.images).unwrap();
        assert_eq!(decoded.importance, MessageImportance::Urgent);
        assert_eq!(decoded.extras().importance, Some("urgent"));
        let plain = encode(&outgoing()).unwrap();
        assert!(!plain.payload.contains("importance\":\""));
        assert_eq!(
            decode(&plain.payload, &plain.images).unwrap().importance,
            MessageImportance::Normal
        );
    }

    #[test]
    fn a_reply_to_thread_and_chat_stays_one_in_the_outbox() {
        let shares = |outgoing: &Outgoing, drop_key: bool| {
            let mut payload: serde_json::Value =
                serde_json::from_str(&encode(outgoing).unwrap().payload).unwrap();
            if drop_key {
                payload.as_object_mut().unwrap().remove("share_in_main");
            }
            let decoded = decode(&payload.to_string(), &[]).unwrap();
            decoded.extras().share_in_main
        };
        let both = Outgoing {
            share_in_main: true,
            ..outgoing()
        };
        assert!(shares(&both, false));
        assert!(!shares(&outgoing(), false));
        assert!(!shares(&both, true), "stored by an older version");
    }

    #[test]
    fn an_unreadable_payload_decodes_to_nothing() {
        assert!(decode("not json", &[]).is_none());
    }
}

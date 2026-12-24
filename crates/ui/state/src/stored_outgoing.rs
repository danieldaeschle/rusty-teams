use std::sync::Arc;

use gpui_kit::{Image, ImageFormat};
use serde::{Deserialize, Serialize};
use store::{AttachmentImage, MessageImportance};
use teams_core::{AnnouncementBanner, Draft, DraftLine, LinkPreview, MentionInput};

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
#[serde(untagged)]
enum StoredFiles {
    Legacy(Vec<OutgoingFile>),
    Deferred {
        version: u8,
        items: Vec<OutgoingFile>,
    },
}

#[derive(Serialize, Deserialize)]
struct Payload {
    lines: Vec<DraftLine>,
    #[serde(default)]
    subject: Option<String>,
    mentions: Vec<MentionInput>,
    reply: Option<ReplyPreview>,
    files: StoredFiles,
    objects: Vec<StoredObject>,
    preview: Option<StoredPreview>,
    #[serde(default)]
    importance: Option<String>,
    #[serde(default)]
    banner: Option<String>,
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
    match remote.kind {
        RemoteKind::Gif => StoredObject::Gif(stored),
        RemoteKind::Sticker => StoredObject::Sticker(stored),
    }
}

/// Everything but the bytes of the pictures.
pub fn encode_payload(outgoing: &Outgoing) -> Option<String> {
    serde_json::to_string(&Payload {
        lines: outgoing.draft.to_lines(),
        subject: outgoing.subject.clone(),
        mentions: outgoing.mentions.clone(),
        reply: outgoing.reply.clone(),
        files: if outgoing
            .files
            .iter()
            .any(|file| file.share_on_send.is_some())
        {
            StoredFiles::Deferred {
                version: 1,
                items: outgoing.files.clone(),
            }
        } else {
            StoredFiles::Legacy(outgoing.files.clone())
        },
        objects: outgoing.images.iter().map(stored_object).collect(),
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
    })
    .ok()
}

fn inline_image(stored: &AttachmentImage) -> Option<OutgoingImage> {
    let format = IMAGE_FORMATS
        .into_iter()
        .find(|format| format.mime_type() == stored.format)?;
    Some(OutgoingImage::Inline(InlineImage {
        name: stored.name.clone(),
        image: Arc::new(Image::from_bytes(format, stored.bytes.clone())),
        dimensions: stored.width.zip(stored.height),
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
        files,
        objects,
        preview,
        importance,
        banner,
    } = serde_json::from_str(payload).ok()?;
    let mut inline = images.iter();
    let images = objects
        .into_iter()
        .filter_map(|object| match object {
            StoredObject::Inline => inline.next().and_then(inline_image),
            StoredObject::Gif(stored) => Some(remote_image(RemoteKind::Gif, stored)),
            StoredObject::Sticker(stored) => Some(remote_image(RemoteKind::Sticker, stored)),
        })
        .collect();
    let files = match files {
        StoredFiles::Legacy(files)
        | StoredFiles::Deferred {
            version: 1,
            items: files,
        } => files,
        StoredFiles::Deferred { .. } => return None,
    };
    Some(Outgoing {
        draft: Draft::from_lines(&lines),
        subject,
        mentions,
        reply,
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
            reply: Some(ReplyPreview {
                message_id: "message-1".to_owned(),
                author: "Grace".to_owned(),
                excerpt: "earlier".to_owned(),
            }),
            edit: None,
            images: vec![
                OutgoingImage::Inline(InlineImage {
                    name: "shot.png".to_owned(),
                    image: Arc::new(Image::from_bytes(ImageFormat::Png, vec![1, 2, 3])),
                    dimensions: Some((40, 30)),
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
                share_on_send: None,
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
        assert_eq!(restored.mentions, original.mentions);
        assert_eq!(restored.reply, original.reply);
        assert_eq!(restored.images, original.images);
        assert_eq!(restored.files, original.files);
        assert_eq!(restored.link_preview, original.link_preview);
        assert_eq!(restored.edit, None);
    }

    #[test]
    fn cloud_file_sharing_survives_outbox_retries() {
        #[derive(Deserialize)]
        struct LegacyPayload {
            files: Vec<OutgoingFile>,
        }

        let mut original = outgoing();
        original.files[0].share_on_send = Some(teams_core::UploadedFile {
            drive_id: "drive".into(),
            item_id: "item".into(),
            name: "plan.pdf".into(),
            web_url: "https://example.test/plan.pdf".into(),
            web_dav_url: None,
            etag: "\"{attachment-1},1\"".into(),
            home_drive: false,
        });
        let stored = encode(&original).unwrap();
        let restored = decode(&stored.payload, &stored.images).unwrap();
        assert_eq!(restored.files, original.files);
        assert!(restored.files[0].uploaded.is_none());
        assert!(serde_json::from_str::<LegacyPayload>(&stored.payload).is_err());

        let legacy = encode(&outgoing()).unwrap();
        let mut old: serde_json::Value = serde_json::from_str(&legacy.payload).unwrap();
        old["files"][0]
            .as_object_mut()
            .unwrap()
            .remove("share_on_send");
        let legacy_payload: LegacyPayload = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(legacy_payload.files.len(), 1);
        let restored = decode(&old.to_string(), &legacy.images).unwrap();
        assert!(restored.files[0].share_on_send.is_none());

        let mut future: serde_json::Value = serde_json::from_str(&stored.payload).unwrap();
        future["files"]["version"] = 2.into();
        assert!(decode(&future.to_string(), &stored.images).is_none());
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
    fn an_unreadable_payload_decodes_to_nothing() {
        assert!(decode("not json", &[]).is_none());
    }
}
